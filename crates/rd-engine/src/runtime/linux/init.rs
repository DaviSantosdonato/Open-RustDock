//! O processo `__init`: fica do lado de fora repassando sinais, enquanto o
//! filho monta o contêiner por dentro e vira o programa pedido, como processo 1.

use std::convert::Infallible;
use std::ffi::CString;
use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use rd_core::error::{Error, Result};

use super::launch::{launch, Channel, Failure, Launched};
use super::sys::{self, check, cstring, Doing};
use super::{host_net, identity, rootfs};
use crate::runtime::{InitSpec, Listen, Program, Rootfs, StepNetwork, StepSpec};

const DEFAULT_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

/// Namespaces de todo contêiner. A rede e o usuário dependem do caso.
pub const ISOLATED: libc::c_int = libc::CLONE_NEWNS | libc::CLONE_NEWUTS | libc::CLONE_NEWIPC | libc::CLONE_NEWPID;

pub fn init_main() -> i32 {
    let (channel, spec) = match Channel::receive::<InitSpec>() {
        Ok(got) => got,
        Err(e) => return e.code,
    };
    // Só agora: o supervisor já nos pôs no grupo de limites deste contêiner.
    let _ = sys::unshare(libc::CLONE_NEWCGROUP);
    // Os de outro contêiner no lugar dos próprios.
    for (pid, name) in [(spec.share_pid, "pid_for_children"), (spec.share_ipc, "ipc"), (spec.share_net, "net")] {
        let Some(pid) = pid else { continue };
        let joined = File::open(format!("/proc/{pid}/ns/{name}")).and_then(|space| check(unsafe { libc::setns(space.as_raw_fd(), 0) }));
        if let Err(e) = joined {
            return channel.fail(&Failure::new(126, format!("dividir com o outro contêiner: {e}")));
        }
    }
    match sys::fork() {
        Err(e) => channel.fail(&e.into()),
        Ok(None) => {
            let Err(failure) = become_program(&channel, &spec);
            unsafe { libc::_exit(channel.fail(&failure)) }
        }
        Ok(Some(pid)) => {
            drop(channel);
            sys::forward_signals(pid, sys::all_signals());
            sys::wait(pid)
        }
    }
}

fn become_program(channel: &Channel, spec: &InitSpec) -> std::result::Result<Infallible, Failure> {
    sys::die_with_parent()?;
    if let Some(score) = spec.extra.oom_score_adj {
        std::fs::write("/proc/self/oom_score_adj", score.to_string()).doing("mudar a nota de falta de memória")?;
    }
    let name = cstring(&spec.hostname)?;
    check(unsafe { libc::sethostname(name.as_ptr(), spec.hostname.len()) }).doing("definir o nome da máquina")?;
    rootfs::detach_from_host()?;
    let network = host_net::configure_inside(&spec.bridges).doing("ligar a rede");
    // Na rede do computador o `lo` já existe e não é nosso para mexer.
    if !spec.bridges.is_empty() {
        network?;
    }
    match rootfs::enter(spec)? {
        Some(pty) => {
            pty.take().doing("ligar o terminal")?;
            channel.give(&pty.master).doing("entregar o terminal")?;
        }
        // Sessão própria: o Ctrl+C chega uma vez só, repassado pelo `__init`.
        None => check(unsafe { libc::setsid() }).map(drop)?,
    }
    if spec.extra.init {
        reap(channel, spec.program.tty)?;
    }
    run(&spec.program)
}

/// Fica como processo 1, repassando sinais e recolhendo quem ficar órfão. Só o
/// filho volta daqui, para virar o programa.
fn reap(channel: &Channel, tty: bool) -> io::Result<()> {
    let Some(pid) = sys::fork()? else {
        // Grupo próprio: o Ctrl+C do terminal chega só ao programa.
        unsafe {
            libc::setpgid(0, 0);
            if tty {
                libc::signal(libc::SIGTTOU, libc::SIG_IGN);
                libc::tcsetpgrp(0, libc::getpid());
            }
        }
        return Ok(());
    };
    channel.close();
    sys::forward_signals(pid, sys::all_signals());
    loop {
        let mut status = 0;
        let who = unsafe { libc::waitpid(-1, &mut status, 0) };
        if who == pid {
            let code = if libc::WIFSIGNALED(status) { 128 + libc::WTERMSIG(status) } else { libc::WEXITSTATUS(status) };
            unsafe { libc::_exit(code) };
        }
        if who < 0 && io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            unsafe { libc::_exit(1) };
        }
    }
}

/// Troca este processo pelo programa. Só volta se não der certo.
pub fn run(program: &Program) -> std::result::Result<Infallible, Failure> {
    let mut user = identity::find_user(program.user.as_deref().unwrap_or(""))?;
    user.join_groups(&program.guard.groups)?;
    let env = user.complete_env(program.env.clone());
    unsafe { libc::umask(0o022) };
    rootfs::work_in(&program.workdir)?;
    let path = find_program(&program.argv, env.get("PATH").map_or(DEFAULT_PATH, String::as_str))?;

    let strings = |list: Vec<String>| list.into_iter().map(cstring).collect::<io::Result<Vec<CString>>>();
    let argv = strings(program.argv.clone())?;
    let env = strings(env.into_iter().map(|(k, v)| format!("{k}={v}")).collect())?;
    let pointers = |list: &[CString]| list.iter().map(|s| s.as_ptr()).chain([std::ptr::null()]).collect::<Vec<_>>();
    let file = cstring(path.as_os_str().as_bytes())?;

    user.become_it(&program.guard)?;
    // Trocar de usuário apaga este pedido, por isso ele se repete aqui.
    sys::die_with_parent()?;
    sys::default_signals();
    sys::close_on_exec_all();
    unsafe { libc::execve(file.as_ptr(), pointers(&argv).as_ptr(), pointers(&env).as_ptr()) };
    let error = io::Error::last_os_error();
    let shown = path.display();
    Err(match error.raw_os_error() {
        // O arquivo existe: o que falta é quem o interpreta.
        Some(libc::ENOENT) => Failure::new(127, format!("{shown} precisa de um interpretador que a imagem não tem")),
        Some(libc::ENOEXEC) => Failure::new(126, format!("{shown} é um programa para outro tipo de processador; para rodar assim mesmo, falta um emulador: rustdock run --rm --privileged tonistiigi/binfmt --install all")),
        Some(libc::EACCES) => Failure::new(126, format!("sem permissão para executar {shown}")),
        _ => Failure::new(126, format!("executar {shown}: {error}")),
    })
}

fn find_program(argv: &[String], path: &str) -> std::result::Result<PathBuf, Failure> {
    let name = argv.first().filter(|n| !n.is_empty()).ok_or_else(|| Failure::new(126, "nenhum comando para rodar"))?;
    let missing = || Failure::new(127, format!("comando não encontrado na imagem: {name}"));
    if name.contains('/') {
        return if Path::new(name).exists() { Ok(name.into()) } else { Err(missing()) };
    }
    let runs = |p: &PathBuf| p.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
    path.split(':').map(|dir| Path::new(if dir.is_empty() { "." } else { dir }).join(name)).find(runs).ok_or_else(missing)
}

/// Roda um `RUN` do Dockerfile, com a saída na tela.
pub fn run_step(step: &StepSpec, listen: Option<Listen>) -> Result<i32> {
    let (from, to) = match &listen {
        Some(_) => io::pipe().map(|(from, to)| (Some(from), Some(to))).map_err(|e| Error::other(e.to_string()))?,
        None => (None, None),
    };
    let network = if matches!(step.network, StepNetwork::Host) { 0 } else { libc::CLONE_NEWNET };
    let user = if sys::is_root() { 0 } else { libc::CLONE_NEWUSER };
    let mut run = launch("__init", ISOLATED | user | network, |cmd| {
        cmd.stdin(Stdio::null());
        if let Some((out, err)) = to.and_then(|to| Some((to.try_clone().ok()?, to))) {
            cmd.stdout(out).stderr(err);
        }
    })
    .map_err(|e| Error::other(format!("preparar o passo: {e}")))?;
    let failed = |e: io::Error| Error::other(format!("dar rede ao passo: {e}"));
    let (_cable, bridges) = match &step.network {
        StepNetwork::Own(net, ends) => (Some(host_net::Cable::plug(net, 0, "passo", run.pid(), &mut Vec::new()).map_err(failed)?), vec![ends.clone()]),
        _ => (None, Vec::new()),
    };
    let spec = InitSpec {
        rootfs: Rootfs::Folder(step.rootfs.clone()),
        hostname: "rustdock-build".into(),
        mounts: step.mounts.clone(),
        bridges,
        program: step.program.clone(),
        extra: Default::default(),
        share_pid: None,
        share_ipc: None,
        share_net: None,
        secrets: Vec::new(),
    };
    match run.begin(&spec) {
        Ok(_) => {
            if let (Some(mut listen), Some(from)) = (listen, from) {
                follow(&mut run, from, &mut listen);
            }
            Ok(run.wait())
        }
        Err(failure) => Err(Error::other(failure.reason)),
    }
}

/// Repassa a saída até o comando acabar, e com ele todos os que ele abriu.
fn follow(run: &mut Launched, mut from: io::PipeReader, listen: &mut Listen) {
    let mut buffer = [0; 16 * 1024];
    let mut stopped = false;
    loop {
        if !stopped && (listen.stopped)() {
            stopped = true;
            let _ = run.child.kill();
        }
        let mut fd = libc::pollfd { fd: from.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        if unsafe { libc::poll(&mut fd, 1, 200) } <= 0 {
            continue;
        }
        match io::Read::read(&mut from, &mut buffer) {
            Ok(0) => return,
            Ok(n) => (listen.say)(&buffer[..n]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_programs_like_a_shell() {
        let find = |name: &str| find_program(&[name.to_string()], "/nada:/bin:/usr/bin");
        assert!(find("sh").unwrap().ends_with("sh"));
        assert_eq!(find("/bin/sh").unwrap(), PathBuf::from("/bin/sh"));
        assert_eq!(find("nao-existe").unwrap_err().code, 127);
        assert_eq!(find_program(&[], "/bin").unwrap_err().code, 126);
    }
}
