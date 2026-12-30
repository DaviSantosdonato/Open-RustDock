//! O atendente da API do Docker, para contêineres que conversam com o motor.

use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::sys::{self, is_root};
use crate::container::ContainerRecord;
use crate::Engine;
use rd_core::error::{Error, Result};

/// Onde ele atende se ninguém disser outro lugar.
pub fn default_socket() -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !is_root() && !d.is_empty()) {
        Some(dir) => PathBuf::from(dir).join("rustdock.sock"),
        None if is_root() => "/run/rustdock.sock".into(),
        None => std::env::temp_dir().join(format!("rustdock-{}.sock", unsafe { libc::getuid() })),
    }
}

/// Um contêiner que monta o socket precisa de alguém do outro lado. Se não há
/// ninguém, chama um, que vai embora quando nenhum contêiner precisar mais.
pub fn call_if_needed(engine: &Engine, rec: &ContainerRecord) -> Result<()> {
    let socket = default_socket();
    let uses = rec.config.mounts.iter().any(|m| m.kind == "bind" && socket.as_os_str() == m.source.as_str());
    if uses { call(engine) } else { Ok(()) }
}

/// Deixa alguém atendendo.
pub fn call(engine: &Engine) -> Result<()> {
    let socket = default_socket();
    if UnixStream::connect(&socket).is_ok() {
        return Ok(());
    }
    let mut cmd = Command::new("/proc/self/exe");
    cmd.args(["serve", "--while-needed", "--no-restart"]).env("RUSTDOCK_HOME", engine.store.root()).current_dir("/");
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    unsafe { cmd.pre_exec(|| sys::check(libc::setsid()).map(drop)) };
    let mut child = cmd.spawn().map_err(|e| Error::other(format!("abrir o atendente do motor: {e}")))?;
    std::thread::spawn(move || child.wait());
    let until = Instant::now() + Duration::from_secs(10);
    while UnixStream::connect(&socket).is_err() {
        if Instant::now() > until {
            return Err(Error::other(format!("o motor não começou a atender em {}", socket.display())));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}
