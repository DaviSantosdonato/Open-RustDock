//! O processo `__init`: fica do lado de fora repassando sinais, enquanto o
//! filho monta o contêiner por dentro e vira o programa pedido, como processo 1.

use std::convert::Infallible;
use std::ffi::CString;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use rd_core::error::{Error, Result};

use super::launch::{launch, Channel, Failure};
use super::sys::{self, check, cstring, Doing};
use super::{host_net, identity, rootfs};
use crate::runtime::{InitSpec, Program, Rootfs, StepSpec};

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
    let name = cstring(&spec.hostname)?;
    check(unsafe { libc::sethostname(name.as_ptr(), spec.hostname.len()) }).doing("definir o nome da máquina")?;
    rootfs::detach_from_host()?;
    if let Some(net) = &spec.bridge {
        host_net::configure_inside(Some(net)).doing("ligar a rede")?;
    } else {
        // Na rede do computador o `lo` já existe e não é nosso para mexer.
        let _ = host_net::configure_inside(None);
    }
    match rootfs::enter(&spec.rootfs, &spec.mounts, spec.program.tty)? {
        Some(pty) => {
            pty.take().doing("ligar o terminal")?;
            channel.give(&pty.master).doing("entregar o terminal")?;
        }
        // Sessão própria: o Ctrl+C chega uma vez só, repassado pelo `__init`.
        None => check(unsafe { libc::setsid() }).map(drop)?,
    }
    run(&spec.program)
}

/// Troca este processo pelo programa. Só volta se não der certo.
pub fn run(program: &Program) -> std::result::Result<Infallible, Failure> {
    let user = identity::find_user(program.user.as_deref().unwrap_or(""))?;
    let env = user.complete_env(program.env.clone());
    unsafe { libc::umask(0o022) };
    rootfs::work_in(&program.workdir)?;
    let path = find_program(&program.argv, env.get("PATH").map_or(DEFAULT_PATH, String::as_str))?;

    let strings = |list: Vec<String>| list.into_iter().map(cstring).collect::<io::Result<Vec<CString>>>();
    let argv = strings(program.argv.clone())?;
    let env = strings(env.into_iter().map(|(k, v)| format!("{k}={v}")).collect())?;
    let pointers = |list: &[CString]| list.iter().map(|s| s.as_ptr()).chain([std::ptr::null()]).collect::<Vec<_>>();
    let file = cstring(path.as_os_str().as_bytes())?;

    user.become_it()?;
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
        Some(libc::ENOEXEC) => Failure::new(126, format!("{shown} não é um programa para este tipo de processador")),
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

/// Roda um `RUN` do Dockerfile, com a rede do computador e a saída na tela.
pub fn run_step(step: &StepSpec) -> Result<i32> {
    let user = if sys::is_root() { 0 } else { libc::CLONE_NEWUSER };
    let mut run = launch("__init", ISOLATED | user, |cmd| {
        cmd.stdin(Stdio::null());
    })
    .map_err(|e| Error::other(format!("preparar o passo: {e}")))?;
    let spec = InitSpec {
        rootfs: Rootfs::Folder(step.rootfs.clone()),
        hostname: "rustdock-build".into(),
        mounts: step.mounts.clone(),
        bridge: None,
        program: step.program.clone(),
    };
    match run.begin(&spec) {
        Ok(_) => Ok(run.wait()),
        Err(failure) => Err(Error::other(failure.reason)),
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
