//! Conversa com o kernel para criar e ligar interfaces de rede, sem depender
//! dos programas `ip`, `brctl` ou `nft` instalados.

use std::io;
use std::net::IpAddr;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

const REQUEST: u16 = 0x01;
const ACK: u16 = 0x04;
const EXCL: u16 = 0x200;
const CREATE: u16 = 0x400;

/// Uma mensagem com atributos, no formato e alinhamento que o kernel espera.
pub(crate) struct Msg {
    buf: Vec<u8>,
}

pub(crate) struct Nest(usize);

impl Msg {
    pub(crate) fn new(ty: u16, flags: u16, seq: u32) -> Self {
        let mut buf = Vec::with_capacity(256);
        buf.extend(0u32.to_ne_bytes());
        buf.extend(ty.to_ne_bytes());
        buf.extend(flags.to_ne_bytes());
        buf.extend(seq.to_ne_bytes());
        buf.extend(0u32.to_ne_bytes());
        Msg { buf }
    }

    pub(crate) fn push_bytes(&mut self, data: &[u8]) {
        self.buf.extend_from_slice(data);
    }

    pub(crate) fn attr(&mut self, ty: u16, data: &[u8]) {
        let n = self.nest(ty);
        self.push_bytes(data);
        self.end_nest(n);
    }

    pub(crate) fn attr_str(&mut self, ty: u16, text: &str) {
        let n = self.nest(ty);
        self.push_bytes(text.as_bytes());
        self.buf.push(0);
        self.end_nest(n);
    }

    pub(crate) fn nest(&mut self, ty: u16) -> Nest {
        let start = self.buf.len();
        self.buf.extend(0u16.to_ne_bytes());
        self.buf.extend(ty.to_ne_bytes());
        Nest(start)
    }

    pub(crate) fn end_nest(&mut self, Nest(start): Nest) {
        let len = (self.buf.len() - start) as u16;
        self.buf[start..start + 2].copy_from_slice(&len.to_ne_bytes());
        self.buf.resize(self.buf.len().next_multiple_of(4), 0);
    }

    pub(crate) fn finish(mut self) -> Vec<u8> {
        let len = self.buf.len() as u32;
        self.buf[..4].copy_from_slice(&len.to_ne_bytes());
        self.buf
    }
}

/// Canal com uma parte do kernel. Nunca espera para sempre.
pub(crate) struct Socket(OwnedFd);

impl Socket {
    pub(crate) fn open(family: libc::c_int) -> io::Result<Socket> {
        let raw = unsafe { libc::socket(libc::AF_NETLINK, libc::SOCK_RAW | libc::SOCK_CLOEXEC, family) };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        let limit = libc::timeval { tv_sec: 5, tv_usec: 0 };
        let size = std::mem::size_of::<libc::timeval>() as libc::socklen_t;
        unsafe { libc::setsockopt(fd.as_raw_fd(), libc::SOL_SOCKET, libc::SO_RCVTIMEO, (&limit as *const libc::timeval).cast(), size) };
        Ok(Socket(fd))
    }

    /// Envia e espera a confirmação da mensagem `last`. Um erro em qualquer
    /// mensagem do lote chega antes dela.
    pub(crate) fn send(&self, bytes: &[u8], last: u32) -> io::Result<()> {
        let fd = self.0.as_raw_fd();
        // Um lote maior que o espaço de sempre seria recusado.
        if bytes.len() > 100_000 {
            let room = bytes.len() as libc::c_int * 2;
            unsafe { libc::setsockopt(fd, libc::SOL_SOCKET, libc::SO_SNDBUFFORCE, (&room as *const libc::c_int).cast(), std::mem::size_of::<libc::c_int>() as libc::socklen_t) };
        }
        if unsafe { libc::send(fd, bytes.as_ptr().cast(), bytes.len(), 0) } < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut buf = [0u8; 8192];
        loop {
            let n = unsafe { libc::recv(fd, buf.as_mut_ptr().cast(), buf.len(), 0) };
            if n < 0 {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(e);
            }
            let mut rest = &buf[..n as usize];
            while let Some((seq, errno, len)) = parse_ack(rest) {
                if errno != 0 {
                    return Err(io::Error::from_raw_os_error(-errno));
                }
                if seq == last {
                    return Ok(());
                }
                rest = rest.get(len..).unwrap_or(&[]);
            }
        }
    }
}

/// Lê uma resposta: sequência, errno negativo (0 = certo) e tamanho alinhado.
fn parse_ack(b: &[u8]) -> Option<(u32, i32, usize)> {
    let word = |at: usize| b.get(at..at + 4).map(|w| [w[0], w[1], w[2], w[3]]);
    let len = u32::from_ne_bytes(word(0)?) as usize;
    let seq = u32::from_ne_bytes(word(8)?);
    let errno = i32::from_ne_bytes(word(16)?);
    (len >= 20).then_some((seq, errno, len.next_multiple_of(4)))
}

fn interface(ty: u16, flags: u16, index: u32, up: bool) -> Msg {
    let mut m = Msg::new(ty, REQUEST | ACK | flags, 1);
    let up = u32::from(up) * libc::IFF_UP as u32;
    m.push_bytes(&[0; 4]);
    for word in [index, up, up] {
        m.push_bytes(&word.to_ne_bytes());
    }
    m
}

/// As interfaces de rede do namespace em que foi aberto.
pub(crate) struct Links(Socket);

impl Links {
    pub(crate) fn open() -> io::Result<Links> {
        Socket::open(libc::NETLINK_ROUTE).map(Links)
    }

    fn send(&self, m: Msg) -> io::Result<()> {
        self.0.send(&m.finish(), 1)
    }

    pub(crate) fn create_bridge(&self, name: &str) -> io::Result<()> {
        let mut m = interface(libc::RTM_NEWLINK, CREATE | EXCL, 0, true);
        m.attr_str(libc::IFLA_IFNAME, name);
        let info = m.nest(libc::IFLA_LINKINFO);
        m.attr_str(libc::IFLA_INFO_KIND, "bridge");
        m.end_nest(info);
        self.send(m)
    }

    /// Um cabo com duas pontas: `name` ligada na bridge e `inner` já dentro da
    /// rede do processo `pid`.
    pub(crate) fn create_cable(&self, name: &str, bridge: u32, inner: &str, pid: i32) -> io::Result<()> {
        const PEER: u16 = 1;
        let mut m = interface(libc::RTM_NEWLINK, CREATE | EXCL, 0, true);
        m.attr_str(libc::IFLA_IFNAME, name);
        m.attr(libc::IFLA_MASTER, &bridge.to_ne_bytes());
        let info = m.nest(libc::IFLA_LINKINFO);
        m.attr_str(libc::IFLA_INFO_KIND, "veth");
        let data = m.nest(libc::IFLA_INFO_DATA);
        let peer = m.nest(PEER);
        m.push_bytes(&[0; 16]);
        m.attr_str(libc::IFLA_IFNAME, inner);
        m.attr(libc::IFLA_NET_NS_PID, &pid.to_ne_bytes());
        m.end_nest(peer);
        m.end_nest(data);
        m.end_nest(info);
        self.send(m)
    }

    pub(crate) fn set_up(&self, index: u32) -> io::Result<()> {
        self.send(interface(libc::RTM_NEWLINK, 0, index, true))
    }

    /// Troca o endereço físico da placa.
    pub(crate) fn set_mac(&self, index: u32, mac: [u8; 6]) -> io::Result<()> {
        let mut m = interface(libc::RTM_NEWLINK, 0, index, false);
        m.attr(libc::IFLA_ADDRESS, &mac);
        self.send(m)
    }

    pub(crate) fn delete(&self, name: &str) -> io::Result<()> {
        self.send(interface(libc::RTM_DELLINK, 0, index_of(name)?, false))
    }

    pub(crate) fn add_address(&self, index: u32, ip: IpAddr, prefix: u8) -> io::Result<()> {
        // Sem a espera de um segundo em que o IPv6 procura um endereço repetido.
        const NO_WAIT: u8 = 0x02;
        let mut m = Msg::new(libc::RTM_NEWADDR, REQUEST | ACK | CREATE | EXCL, 1);
        m.push_bytes(&[family(ip), prefix, if ip.is_ipv6() { NO_WAIT } else { 0 }, 0]);
        m.push_bytes(&index.to_ne_bytes());
        m.attr(libc::IFA_LOCAL, &octets(ip));
        m.attr(libc::IFA_ADDRESS, &octets(ip));
        self.send(m)
    }

    /// O caminho até uma faixa direto pela interface, saindo com o endereço `from`.
    pub(crate) fn add_direct_route(&self, index: u32, (base, prefix): (IpAddr, u8), from: IpAddr) -> io::Result<()> {
        let mut m = Msg::new(libc::RTM_NEWROUTE, REQUEST | ACK | CREATE | EXCL, 1);
        m.push_bytes(&[family(base), prefix, 0, 0, libc::RT_TABLE_MAIN, libc::RTPROT_BOOT, libc::RT_SCOPE_LINK, libc::RTN_UNICAST]);
        m.push_bytes(&[0; 4]);
        m.attr(libc::RTA_DST, &octets(base));
        m.attr(libc::RTA_PREFSRC, &octets(from));
        m.attr(libc::RTA_OIF, &index.to_ne_bytes());
        self.send(m)
    }

    pub(crate) fn set_mtu(&self, index: u32, size: u32) -> io::Result<()> {
        let mut m = interface(libc::RTM_NEWLINK, 0, index, false);
        m.attr(libc::IFLA_MTU, &size.to_ne_bytes());
        self.send(m)
    }

    pub(crate) fn add_default_route(&self, index: u32, gateway: IpAddr) -> io::Result<()> {
        self.add_route(index, gateway, None)
    }

    /// O caminho até uma faixa; sem ela, até todo o resto.
    pub(crate) fn add_route(&self, index: u32, gateway: IpAddr, to: Option<(IpAddr, u8)>) -> io::Result<()> {
        let mut m = Msg::new(libc::RTM_NEWROUTE, REQUEST | ACK | CREATE | EXCL, 1);
        m.push_bytes(&[family(gateway), to.map_or(0, |t| t.1), 0, 0, libc::RT_TABLE_MAIN, libc::RTPROT_BOOT, libc::RT_SCOPE_UNIVERSE, libc::RTN_UNICAST]);
        m.push_bytes(&[0; 4]);
        if let Some((base, _)) = to {
            m.attr(libc::RTA_DST, &octets(base));
        }
        m.attr(libc::RTA_GATEWAY, &octets(gateway));
        m.attr(libc::RTA_OIF, &index.to_ne_bytes());
        self.send(m)
    }
}

fn family(ip: IpAddr) -> u8 {
    (if ip.is_ipv4() { libc::AF_INET } else { libc::AF_INET6 }) as u8
}

pub(crate) fn octets(ip: IpAddr) -> Vec<u8> {
    match ip {
        IpAddr::V4(ip) => ip.octets().into(),
        IpAddr::V6(ip) => ip.octets().into(),
    }
}

pub(crate) fn index_of(name: &str) -> io::Result<u32> {
    let c = std::ffi::CString::new(name)?;
    match unsafe { libc::if_nametoindex(c.as_ptr()) } {
        0 => Err(io::Error::last_os_error()),
        index => Ok(index),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_are_aligned_and_sized() {
        let mut m = Msg::new(16, 0, 7);
        m.attr_str(3, "x");
        let b = m.finish();
        assert_eq!(b.len(), 24);
        assert_eq!(u32::from_ne_bytes(b[0..4].try_into().unwrap()), 24);
        assert_eq!(u16::from_ne_bytes(b[16..18].try_into().unwrap()), 6);
        assert_eq!(&b[20..], b"x\0\0\0");
        assert_eq!(interface(16, 0, 9, true).finish().len(), 32);
    }

    #[test]
    fn answers_reject_short_input() {
        let mut b = Vec::new();
        for w in [36u32, 2, 5, 0, (-17i32) as u32] {
            b.extend(w.to_ne_bytes());
        }
        assert_eq!(parse_ack(&b), Some((5, -17, 36)));
        assert_eq!(parse_ack(&b[..12]), None);
    }
}
