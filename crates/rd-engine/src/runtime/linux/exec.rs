//! `rustdock exec`: mais um programa dentro de um contêiner que já roda.

use std::convert::Infallible;
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::fd::AsRawFd;

use rd_core::error::{Error, Result};

use super::launch::{launch, Channel, Failure};
use super::sys::{self, check, Doing};
use super::terminal::{self, pump, Pty};
use crate::runtime::ExecSpec;
use crate::Engine;

/// Abre um processo próprio para entrar no contêiner: trocar de namespace só
/// é permitido a processos com uma linha de execução.
pub fn enter(_: &Engine, spec: &ExecSpec) -> Result<i32> {
    let mut run = launch("__exec", 0, |_| {}).map_err(|e| Error::other(format!("abrir o comando: {e}")))?;
    // Ctrl+C é para o programa de dentro, que divide este terminal.
    sys::on_signal(libc::SIGINT, libc::SIG_IGN);
    sys::on_signal(libc::SIGQUIT, libc::SIG_IGN);
    match run.begin(spec) {
        Ok(()) => Ok(run.wait()),
        Err(failure) => {
            eprintln!("rustdock: {}", failure.reason);
            Ok(failure.code)
        }
    }
}

pub fn exec_main() -> Result<i32> {
    let (channel, spec) = match Channel::receive::<ExecSpec>() {
        Ok(got) => got,
        Err(e) => return Err(Error::other(e.reason)),
    };
    // O terminal vem do computador, antes de entrar no contêiner.
    let pty = match spec.program.tty.then(Pty::open).transpose() {
        Ok(pty) => pty,
        Err(e) => return Ok(channel.fail(&e.into())),
    };
    if let Err(e) = join(&spec) {
        return Ok(channel.fail(&Failure::new(126, format!("entrar no contêiner: {e}"))));
    }
    match sys::fork() {
        Err(e) => Ok(channel.fail(&e.into())),
        Ok(None) => {
            let Err(failure) = become_program(&spec, pty);
            unsafe { libc::_exit(channel.fail(&failure)) }
        }
        Ok(Some(pid)) => {
            drop(channel);
            sys::forward_signals(pid, &[libc::SIGHUP, libc::SIGTERM]);
            let Some(Pty { mut master, slave }) = pty else { return Ok(sys::wait(pid)) };
            drop(slave);
            let _bridge = terminal::Bridge::connect(&master);
            let mut out = io::stdout();
            pump(&mut master, |b| out.write_all(b).and_then(|()| out.flush()));
            Ok(sys::wait(pid))
        }
    }
}

fn join(spec: &ExecSpec) -> io::Result<()> {
    // Vale o mesmo limite de memória e CPU do contêiner.
    if let Some(group) = &spec.cgroup {
        fs::write(group.join("cgroup.procs"), "0").doing("entrar nos limites do contêiner")?;
    }
    let open = |name: &str| File::open(format!("/proc/{}/ns/{name}", spec.pid));
    // O processo guardado é o `__init`, que fica fora: os filhos é que estão
    // no namespace de processos do contêiner. O de arquivos vai por último,
    // porque leva embora o /proc por onde os outros são abertos.
    let user = if spec.rootless { Some("user") } else { None };
    let spaces = user.into_iter().chain(["cgroup", "uts", "ipc", "net", "pid_for_children", "mnt"]).map(open).collect::<io::Result<Vec<_>>>()?;
    for space in spaces {
        check(unsafe { libc::setns(space.as_raw_fd(), 0) })?;
    }
    Ok(())
}

fn become_program(spec: &ExecSpec, pty: Option<Pty>) -> std::result::Result<Infallible, Failure> {
    sys::die_with_parent()?;
    if let Some(pty) = pty {
        for fd in 0..3 {
            check(unsafe { libc::dup2(pty.slave.as_raw_fd(), fd) })?;
        }
        terminal::take_control().doing("ligar o terminal")?;
    }
    super::init::run(&spec.program)
}
