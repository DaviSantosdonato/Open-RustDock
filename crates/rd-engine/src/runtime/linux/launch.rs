//! Abre o próprio rustdock em outro processo e conversa com ele por um canal.
//!
//! O pedido vai pelo canal, não por arquivo: senhas em variáveis de ambiente
//! não passam pelo disco. A resposta é o motivo da falha, ou nada: o canal
//! fecha sozinho no instante em que o programa pedido começa.

use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::sys::{die_with_parent, set_cloexec, unshare};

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
    child: Child,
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
    pub fn begin(&mut self, spec: &impl Serialize) -> Result<(), Failure> {
        let request = serde_json::to_vec(spec).map_err(io::Error::from)?;
        let sent = self.channel.write_all(&request).and_then(|()| self.channel.shutdown(Shutdown::Write));
        let mut answer = Vec::new();
        self.channel.read_to_end(&mut answer)?;
        if answer.is_empty() {
            return Ok(sent?);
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

    pub fn fail(mut self, failure: &Failure) -> i32 {
        let _ = self.0.write_all(&serde_json::to_vec(failure).unwrap_or_default());
        failure.code
    }
}
