//! Netlink (rtnetlink) puro via libc: sem `ip`, sem `brctl`, sem dependências.
//!
//! Cria bridges e pares veth, move interfaces entre namespaces de rede, sobe
//! links e atribui endereços IPv4 e rotas padrão. Usado pelo runtime Linux.

use std::ffi::CString;
use std::io;
use std::mem;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

const NLMSG_ERROR: u16 = 2;
const NLMSG_DONE: u16 = 3;
const NLM_F_REQUEST: u16 = 0x01;
const NLM_F_ACK: u16 = 0x04;
const NLM_F_EXCL: u16 = 0x200;
const NLM_F_CREATE: u16 = 0x400;

const RTM_NEWLINK: u16 = 16;
const RTM_DELLINK: u16 = 17;
const RTM_NEWADDR: u16 = 20;
const RTM_NEWROUTE: u16 = 24;

const IFLA_ADDRESS: u16 = 1;
const IFLA_IFNAME: u16 = 3;
const IFLA_MASTER: u16 = 10;
const IFLA_LINKINFO: u16 = 18;
const IFLA_NET_NS_PID: u16 = 19;

const IFLA_INFO_KIND: u16 = 1;
const IFLA_INFO_DATA: u16 = 2;
const VETH_INFO_PEER: u16 = 1;

const IFA_ADDRESS: u16 = 1;
const IFA_LOCAL: u16 = 2;

const RTA_DST: u16 = 1;
const RTA_GATEWAY: u16 = 5;
const RTA_OIF: u16 = 4;

const AF_INET: u8 = 2;
const AF_UNSPEC: u8 = 0;
const IFF_UP: u32 = 0x1;
const RT_TABLE_MAIN: u8 = 254;
const RTPROT_BOOT: u8 = 3;
const RT_SCOPE_UNIVERSE: u8 = 0;
const RTN_UNICAST: u8 = 1;

#[repr(C)]
#[derive(Clone, Copy)]
struct NlMsgHdr {
    len: u32,
    ty: u16,
    flags: u16,
    seq: u32,
    pid: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct IfInfoMsg {
    family: u8,
    pad: u8,
    ty: u16,
    index: i32,
    flags: u32,
    change: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct IfAddrMsg {
    family: u8,
    prefixlen: u8,
    flags: u8,
    scope: u8,
    index: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct RtMsg {
    family: u8,
    dst_len: u8,
    src_len: u8,
    tos: u8,
    table: u8,
    protocol: u8,
    scope: u8,
    ty: u8,
    flags: u32,
}

#[repr(C)]
struct SockAddrNl {
    family: u16,
    pad: u16,
    pid: u32,
    groups: u32,
}

/// Monta uma mensagem netlink com alinhamento correto de atributos.
pub(crate) struct Msg {
    buf: Vec<u8>,
}

impl Msg {
    pub(crate) fn new(ty: u16, flags: u16, seq: u32) -> Self {
        let hdr = NlMsgHdr { len: 0, ty, flags, seq, pid: 0 };
        let mut buf = Vec::with_capacity(256);
        buf.extend_from_slice(as_bytes(&hdr));
        Msg { buf }
    }

    pub(crate) fn push_bytes(&mut self, data: &[u8]) {
        self.buf.extend_from_slice(data);
    }

    /// Atributo simples `rtattr { len, type } + payload` com padding de 4.
    pub(crate) fn attr(&mut self, ty: u16, data: &[u8]) {
        let len = (mem::size_of::<RtAttr>() + data.len()) as u16;
        self.buf.extend_from_slice(as_bytes(&RtAttr { len, ty }));
        self.buf.extend_from_slice(data);
        let pad = padding(data.len());
        self.buf.extend(std::iter::repeat(0u8).take(pad));
    }

    pub(crate) fn attr_str(&mut self, ty: u16, s: &str) {
        let mut z = s.as_bytes().to_vec();
        z.push(0);
        self.attr(ty, &z);
    }

    fn attr_u32(&mut self, ty: u16, v: u32) {
        self.attr(ty, &v.to_ne_bytes());
    }

    fn attr_i32(&mut self, ty: u16, v: i32) {
        self.attr(ty, &v.to_ne_bytes());
    }

    /// Atributo aninhado: o chamador preenche com `nest` e o tamanho é corrigido.
    pub(crate) fn nest(&mut self, ty: u16) -> Nest {
        let pos = self.buf.len();
        self.buf.extend_from_slice(as_bytes(&RtAttr { len: 0, ty }));
        Nest { pos }
    }

    pub(crate) fn end_nest(&mut self, n: Nest) {
        let len = (self.buf.len() - n.pos) as u16;
        self.buf[n.pos..n.pos + 2].copy_from_slice(&len.to_ne_bytes());
        let pad = padding(len as usize - mem::size_of::<RtAttr>());
        self.buf.extend(std::iter::repeat(0u8).take(pad));
    }

    pub(crate) fn finish(mut self) -> Vec<u8> {
        let len = self.buf.len() as u32;
        self.buf[0..4].copy_from_slice(&len.to_ne_bytes());
        self.buf
    }
}

pub(crate) struct Nest {
    pos: usize,
}

#[repr(C)]
struct RtAttr {
    len: u16,
    ty: u16,
}

fn padding(payload_len: usize) -> usize {
    // rtattr já tem 4 bytes; o payload também é alinhado em 4.
    (4 - (payload_len % 4)) % 4
}

fn as_bytes<T>(v: &T) -> &[u8] {
    unsafe { std::slice::from_raw_parts((v as *const T) as *const u8, mem::size_of::<T>()) }
}

pub struct Netlink {
    fd: OwnedFd,
    seq: u32,
}

impl Netlink {
    pub fn open() -> io::Result<Self> {
        let raw = unsafe { libc::socket(libc::AF_NETLINK, libc::SOCK_RAW | libc::SOCK_CLOEXEC, libc::NETLINK_ROUTE) };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        let addr = SockAddrNl { family: libc::AF_NETLINK as u16, pad: 0, pid: 0, groups: 0 };
        let r = unsafe { libc::bind(fd.as_raw_fd(), &addr as *const SockAddrNl as *const libc::sockaddr, mem::size_of::<SockAddrNl>() as u32) };
        if r < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Netlink { fd, seq: 1 })
    }

    /// Envia e espera o ACK; devolve o errno do kernel em caso de erro.
    fn talk(&mut self, msg: Vec<u8>) -> io::Result<()> {
        let addr = SockAddrNl { family: libc::AF_NETLINK as u16, pad: 0, pid: 0, groups: 0 };
        let n = unsafe { libc::sendto(self.fd.as_raw_fd(), msg.as_ptr() as *const libc::c_void, msg.len(), 0, &addr as *const SockAddrNl as *const libc::sockaddr, mem::size_of::<SockAddrNl>() as u32) };
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut buf = [0u8; 8192];
        loop {
            let r = unsafe { libc::recv(self.fd.as_raw_fd(), buf.as_mut_ptr() as *mut libc::c_void, buf.len(), 0) };
            if r < 0 {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(e);
            }
            let mut off = 0usize;
            let len = r as usize;
            while off + mem::size_of::<NlMsgHdr>() <= len {
                let hdr = unsafe { std::ptr::read_unaligned(buf[off..].as_ptr() as *const NlMsgHdr) };
                if hdr.len as usize > len - off || (hdr.len as usize) < mem::size_of::<NlMsgHdr>() {
                    break;
                }
                if hdr.ty == NLMSG_ERROR {
                    let err = unsafe { std::ptr::read_unaligned(buf[off + mem::size_of::<NlMsgHdr>()..].as_ptr() as *const i32) };
                    if err == 0 {
                        return Ok(());
                    }
                    return Err(io::Error::from_raw_os_error(-err));
                }
                if hdr.ty == NLMSG_DONE {
                    return Ok(());
                }
                if hdr.seq == self.seq && hdr.ty != NLMSG_ERROR {
                    return Ok(());
                }
                let step = (hdr.len as usize + 3) & !3;
                off += step;
            }
        }
    }

    fn next_seq(&mut self) -> u32 {
        let s = self.seq;
        self.seq = self.seq.wrapping_add(1).max(1);
        s
    }

    fn base_flags() -> u16 {
        NLM_F_REQUEST | NLM_F_ACK | NLM_F_CREATE | NLM_F_EXCL
    }

    // ---------- operações ----------

    pub fn create_bridge(&mut self, name: &str) -> io::Result<()> {
        let seq = self.next_seq();
        let mut m = Msg::new(RTM_NEWLINK, Self::base_flags(), seq);
        m.push_bytes(as_bytes(&IfInfoMsg { family: AF_UNSPEC, pad: 0, ty: 0, index: 0, flags: 0, change: 0 }));
        m.attr_str(IFLA_IFNAME, name);
        let li = m.nest(IFLA_LINKINFO);
        m.attr_str(IFLA_INFO_KIND, "bridge");
        m.end_nest(li);
        self.talk(m.finish())
    }

    pub fn create_veth(&mut self, host_name: &str, peer_name: &str) -> io::Result<()> {
        let seq = self.next_seq();
        let mut m = Msg::new(RTM_NEWLINK, Self::base_flags(), seq);
        m.push_bytes(as_bytes(&IfInfoMsg { family: AF_UNSPEC, pad: 0, ty: 0, index: 0, flags: 0, change: 0 }));
        m.attr_str(IFLA_IFNAME, host_name);
        let li = m.nest(IFLA_LINKINFO);
        m.attr_str(IFLA_INFO_KIND, "veth");
        let data = m.nest(IFLA_INFO_DATA);
        // VETH_INFO_PEER carrega um ifinfomsg seguido dos atributos do par.
        let peer = m.nest(VETH_INFO_PEER);
        m.push_bytes(as_bytes(&IfInfoMsg { family: AF_UNSPEC, pad: 0, ty: 0, index: 0, flags: 0, change: 0 }));
        m.attr_str(IFLA_IFNAME, peer_name);
        m.end_nest(peer);
        m.end_nest(data);
        m.end_nest(li);
        self.talk(m.finish())
    }

    fn set_link_attr(&mut self, index: i32, ty: u16, value: &[u8]) -> io::Result<()> {
        let seq = self.next_seq();
        let mut m = Msg::new(RTM_NEWLINK, NLM_F_REQUEST | NLM_F_ACK, seq);
        m.push_bytes(as_bytes(&IfInfoMsg { family: AF_UNSPEC, pad: 0, ty: 0, index, flags: 0, change: 0 }));
        m.attr(ty, value);
        self.talk(m.finish())
    }

    pub fn set_master(&mut self, index: i32, master_index: u32) -> io::Result<()> {
        self.set_link_attr(index, IFLA_MASTER, &master_index.to_ne_bytes())
    }

    pub fn set_netns_pid(&mut self, index: i32, pid: i32) -> io::Result<()> {
        self.set_link_attr(index, IFLA_NET_NS_PID, &pid.to_ne_bytes())
    }

    pub fn delete_link(&mut self, name: &str) -> io::Result<()> {
        let idx = if_index(name)?;
        let seq = self.next_seq();
        let mut m = Msg::new(RTM_DELLINK, NLM_F_REQUEST | NLM_F_ACK, seq);
        m.push_bytes(as_bytes(&IfInfoMsg { family: AF_UNSPEC, pad: 0, ty: 0, index: idx, flags: 0, change: 0 }));
        self.talk(m.finish())
    }

    pub fn set_up(&mut self, index: i32) -> io::Result<()> {
        let seq = self.next_seq();
        let mut m = Msg::new(RTM_NEWLINK, NLM_F_REQUEST | NLM_F_ACK, seq);
        m.push_bytes(as_bytes(&IfInfoMsg { family: AF_UNSPEC, pad: 0, ty: 0, index, flags: IFF_UP, change: IFF_UP }));
        self.talk(m.finish())
    }

    pub fn add_ipv4(&mut self, index: i32, addr: [u8; 4], prefix: u8) -> io::Result<()> {
        let seq = self.next_seq();
        let mut m = Msg::new(RTM_NEWADDR, Self::base_flags(), seq);
        m.push_bytes(as_bytes(&IfAddrMsg { family: AF_INET, prefixlen: prefix, flags: 0, scope: RT_SCOPE_UNIVERSE, index: index as u32 }));
        m.attr(IFA_LOCAL, &addr);
        m.attr(IFA_ADDRESS, &addr);
        self.talk(m.finish())
    }

    pub fn add_default_route(&mut self, index: i32, gateway: [u8; 4]) -> io::Result<()> {
        let seq = self.next_seq();
        let mut m = Msg::new(RTM_NEWROUTE, Self::base_flags(), seq);
        m.push_bytes(as_bytes(&RtMsg {
            family: AF_INET,
            dst_len: 0,
            src_len: 0,
            tos: 0,
            table: RT_TABLE_MAIN,
            protocol: RTPROT_BOOT,
            scope: RT_SCOPE_UNIVERSE,
            ty: RTN_UNICAST,
            flags: 0,
        }));
        m.attr(RTA_GATEWAY, &gateway);
        m.attr_u32(RTA_OIF, index as u32);
        let _ = RTA_DST;
        self.talk(m.finish())
    }
}

/// Índice de uma interface de rede pelo nome (via libc, sem abrir socket).
pub fn if_index(name: &str) -> io::Result<i32> {
    let c = CString::new(name).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "nome com NUL"))?;
    let idx = unsafe { libc::if_nametoindex(c.as_ptr()) };
    if idx == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(idx as i32)
    }
}

/// Existe interface com esse nome?
pub fn if_exists(name: &str) -> bool {
    if_index(name).is_ok()
}

/// SO_PEERCRED não; só reexporta o tipo de erro para facilitar o uso no runtime.
pub type NlResult<T> = std::result::Result<T, io::Error>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn padding_rules() {
        assert_eq!(padding(0), 0);
        assert_eq!(padding(1), 3);
        assert_eq!(padding(4), 0);
        assert_eq!(padding(5), 3);
    }

    #[test]
    fn message_header_len_is_filled() {
        let mut m = Msg::new(RTM_NEWLINK, 0, 7);
        m.attr_str(IFLA_IFNAME, "x");
        let b = m.finish();
        assert_eq!(u32::from_ne_bytes(b[0..4].try_into().unwrap()) as usize, b.len());
        assert_eq!(&b[20..21], b"x");
        assert_eq!(b[21], 0);
        assert_eq!(b.len(), 24);
    }
}
