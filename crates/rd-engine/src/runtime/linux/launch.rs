//! Abre o próprio rustdock em outro processo e conversa com ele por um canal.
//!
//! O pedido vai pelo canal, não por arquivo: senhas em variáveis de ambiente
//! não passam pelo disco. A resposta é o motivo da falha, ou nada: o canal
//! fecha sozinho no instante em que o programa pedido começa.

use std::fs::File;
use std::io::{self, Read, Write};
use std::mem::size_of;
use std::net::Shutdown;
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::sys::{check, die_with_parent, set_cloexec, unshare};

const CHANNEL: &str = "RUSTDOCK_CANAL";

/// O programa não chegou a rodar.
#[derive(Debug, Serialize, Deserialize)]
pub struct Failure {
    /// Como no shell: 127 quando não existe, 126 quando não deixa rodar.
    pub code: i32,
    pub reason: String,
}

impl Failure {
    pub fn new(code: i32, reason: impl std::fmt::Display) -> Failure {
        Failure { code, reason: reason.to_string() }
    }
}

impl From<io::Error> for Failure {
    fn from(e: io::Error) -> Self {
        Failure::new(126, e)
    }
}

pub struct Launched {
    pub child: Child,
    channel: UnixStream,
}

/// Abre `rustdock <role>` já dentro de namespaces novos.
pub fn launch(role: &str, namespaces: libc::c_int, prepare: impl FnOnce(&mut Command)) -> io::Result<Launched> {
    let (ours, theirs) = UnixStream::pair()?;
    let fd = theirs.as_raw_fd();
    let mut cmd = Command::new("/proc/self/exe");
    cmd.arg(role).env_clear().env(CHANNEL, fd.to_string());
    prepare(&mut cmd);
    let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
    unsafe {
        cmd.pre_exec(move || {
            die_with_parent()?;
            unshare(namespaces)?;
            if namespaces & libc::CLONE_NEWUSER != 0 {
                // Sem root: quem chamou vira o root daqui de dentro.
                std::fs::write("/proc/self/setgroups", "deny")?;
                std::fs::write("/proc/self/uid_map", format!("0 {uid} 1"))?;
                std::fs::write("/proc/self/gid_map", format!("0 {gid} 1"))?;
            }
            set_cloexec(fd, false)
        });
    }
    let child = cmd.spawn()?;
    Ok(Launched { child, channel: ours })
}

impl Launched {
    /// Manda o pedido e espera o programa começar, ou o motivo de não começar.
    /// Devolve o terminal, se o contêiner criou um.
    pub fn begin(&mut self, spec: &impl Serialize) -> Result<Option<File>, Failure> {
        let request = serde_json::to_vec(spec).map_err(io::Error::from)?;
        let sent = self.channel.write_all(&request).and_then(|()| self.channel.shutdown(Shutdown::Write));
        let (mut answer, mut terminal) = (Vec::new(), None);
        loop {
            let (bytes, file) = receive(&self.channel)?;
            if bytes.is_empty() {
                break;
            }
            match file {
                Some(file) => terminal = Some(file),
                None => answer.extend(bytes),
            }
        }
        if answer.is_empty() {
            sent?;
            return Ok(terminal);
        }
        Err(serde_json::from_slice(&answer).unwrap_or_else(|_| Failure::new(126, "o processo do contêiner parou no meio")))
    }

    pub fn pid(&self) -> i32 {
        self.child.id() as i32
    }

    pub fn wait(mut self) -> i32 {
        self.child.wait().map(crate::container::exit_code_of).unwrap_or(1)
    }
}

/// Espaço para um arquivo aberto viajar junto com a mensagem.
#[repr(C, align(8))]
struct Parcel([u8; 24]);

fn message(byte: &mut libc::iovec, parcel: &mut Parcel) -> libc::msghdr {
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = byte;
    msg.msg_iovlen = 1;
    msg.msg_control = parcel.0.as_mut_ptr().cast();
    msg.msg_controllen = unsafe { libc::CMSG_SPACE(size_of::<RawFd>() as u32) } as _;
    msg
}

fn receive(channel: &UnixStream) -> io::Result<(Vec<u8>, Option<File>)> {
    let mut buf = vec![0u8; 4096];
    let mut parcel = Parcel([0; 24]);
    let mut part = libc::iovec { iov_base: buf.as_mut_ptr().cast(), iov_len: buf.len() };
    let mut msg = message(&mut part, &mut parcel);
    let n = loop {
        let n = unsafe { libc::recvmsg(channel.as_raw_fd(), &mut msg, libc::MSG_CMSG_CLOEXEC) };
        match io::Error::last_os_error() {
            _ if n >= 0 => break n as usize,
            e if e.kind() == io::ErrorKind::Interrupted => {}
            e => return Err(e),
        }
    };
    buf.truncate(n);
    let file = unsafe {
        let head = libc::CMSG_FIRSTHDR(&msg);
        let is_file = !head.is_null() && (*head).cmsg_level == libc::SOL_SOCKET && (*head).cmsg_type == libc::SCM_RIGHTS;
        is_file.then(|| File::from_raw_fd(libc::CMSG_DATA(head).cast::<RawFd>().read_unaligned()))
    };
    Ok((buf, file))
}

/// Desistir no meio não deixa processo para trás.
impl Drop for Launched {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// O outro lado do canal, no processo aberto por `launch`.
pub struct Channel(UnixStream);

impl Channel {
    pub fn receive<T: DeserializeOwned>() -> Result<(Channel, T), Failure> {
        let fd: RawFd = std::env::var(CHANNEL)
            .ok()
            .and_then(|v| v.parse().ok())
            .ok_or_else(|| Failure::new(126, "este comando é interno do rustdock"))?;
        set_cloexec(fd, true)?;
        let mut stream = unsafe { UnixStream::from_raw_fd(fd) };
        let mut request = Vec::new();
        stream.read_to_end(&mut request)?;
        let spec = serde_json::from_slice(&request).map_err(io::Error::from)?;
        Ok((Channel(stream), spec))
    }

    /// Entrega um arquivo aberto a quem está do outro lado.
    pub fn give(&self, file: &File) -> io::Result<()> {
        let mut byte = 0u8;
        let mut parcel = Parcel([0; 24]);
        let mut part = libc::iovec { iov_base: (&mut byte as *mut u8).cast(), iov_len: 1 };
        let msg = message(&mut part, &mut parcel);
        unsafe {
            let head = libc::CMSG_FIRSTHDR(&msg);
            (*head).cmsg_level = libc::SOL_SOCKET;
            (*head).cmsg_type = libc::SCM_RIGHTS;
            (*head).cmsg_len = libc::CMSG_LEN(size_of::<RawFd>() as u32) as _;
            libc::CMSG_DATA(head).cast::<RawFd>().write_unaligned(file.as_raw_fd());
            check(libc::sendmsg(self.0.as_raw_fd(), &msg, 0) as libc::c_int).map(drop)
        }
    }

    /// Fecha só neste processo. Quem chama nunca mais usa o canal.
    pub fn close(&self) {
        unsafe { libc::close(self.0.as_raw_fd()) };
    }

    pub fn fail(mut self, failure: &Failure) -> i32 {
        let _ = self.0.write_all(&serde_json::to_vec(failure).unwrap_or_default());
        failure.code
    }
}
