//! `__exec`: entra nos namespaces de um contêiner em execução (setns + chroot
//! no rootfs dele) e roda um comando com o usuário/ambiente pedidos.

use std::env::set_current_dir;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::Path;
use std::time::Duration;

use rd_core::error::{Error, Result};

use crate::runtime::linux::helpers::*;
use crate::runtime::linux::init::{env_with_user, reset_signal_handlers_for_child};
use crate::runtime::ExecSpec;

fn open_ns(path: &str) -> io::Result<OwnedFd> {
    let c = cstr(path);
    let fd = unsafe { libc::open(c.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC) };
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }
}

fn open_dir(path: &str) -> io::Result<OwnedFd> {
    let c = cstr(path);
    let fd = unsafe { libc::open(c.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC) };
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }
}

fn setns_fd(fd: RawFd) -> io::Result<()> {
    if unsafe { libc::setns(fd, 0) } != 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn wait_pid_raw(pid: libc::pid_t) -> i32 {
    let mut status: libc::c_int = 0;
    loop {
        let r = unsafe { libc::waitpid(pid, &mut status, 0) };
        if r == pid {
            return raw_status_to_code(status);
        }
        if r < 0 {
            let e = io::Error::last_os_error();
            if e.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return 1;
        }
    }
}

fn fail(msg: &str, code: i32) -> ! {
    eprintln!("rustdock: {msg}");
    unsafe { libc::_exit(code) };
}

/// Processo `__exec`: lê o ExecSpec, entra nos namespaces do contêiner e roda.
pub fn exec_process(spec_path: &Path) -> Result<i32> {
    let spec: ExecSpec = serde_json::from_slice(&fs::read(spec_path).map_err(|e| Error::io(spec_path, e))?)
        .map_err(|e| Error::Corrupt(format!("spec do exec inválido: {e}")))?;
    if spec.argv.is_empty() {
        return Err(Error::other("nenhum comando para executar"));
    }
    let pid = spec.pid;
    let root_fd = open_dir(&format!("/proc/{pid}/root"))
        .map_err(|e| Error::other(format!("o contêiner não está mais rodando (pid {pid}): {e}")))?;
    let ns_user = if spec.rootless { Some(open_ns(&format!("/proc/{pid}/ns/user"))) } else { None };
    let ns_mnt = open_ns(&format!("/proc/{pid}/ns/mnt"));
    let ns_uts = open_ns(&format!("/proc/{pid}/ns/uts"));
    let ns_ipc = open_ns(&format!("/proc/{pid}/ns/ipc"));
    let ns_net = open_ns(&format!("/proc/{pid}/ns/net"));
    // O pid guardado é o do __init, que fica fora do namespace; os filhos estão dentro.
    let ns_pid = open_ns(&format!("/proc/{pid}/ns/pid_for_children"));
    let ns_user = ns_user.transpose().map_err(|e| Error::other(format!("namespace user: {e}")))?;
    let ns_mnt = ns_mnt.map_err(|e| Error::other(format!("namespace mnt: {e}")))?;
    let ns_uts = ns_uts.map_err(|e| Error::other(format!("namespace uts: {e}")))?;
    let ns_ipc = ns_ipc.map_err(|e| Error::other(format!("namespace ipc: {e}")))?;
    let ns_net = ns_net.map_err(|e| Error::other(format!("namespace net: {e}")))?;
    let ns_pid = ns_pid.map_err(|e| Error::other(format!("namespace pid: {e}")))?;

    // O pty é alocado antes do setns (usa o /dev do host).
    let pty = if spec.tty {
        Some(open_pty().map_err(|e| Error::other(format!("alocar pty: {e}")))?)
    } else {
        None
    };

    if let Some(fd) = &ns_user {
        setns_fd(fd.as_raw_fd()).map_err(|e| Error::other(format!("entrar no user namespace do contêiner: {e} (o contêiner foi criado sem root?)")))?;
    }
    setns_fd(ns_mnt.as_raw_fd()).map_err(|e| Error::other(format!("entrar no namespace mount: {e}")))?;
    setns_fd(ns_uts.as_raw_fd()).map_err(|e| Error::other(format!("entrar no namespace uts: {e}")))?;
    setns_fd(ns_ipc.as_raw_fd()).map_err(|e| Error::other(format!("entrar no namespace ipc: {e}")))?;
    setns_fd(ns_net.as_raw_fd()).map_err(|e| Error::other(format!("entrar no namespace net: {e}")))?;
    setns_fd(ns_pid.as_raw_fd()).map_err(|e| Error::other(format!("entrar no namespace pid: {e}")))?;

    // A partir daqui, filhos entram no namespace de PID do contêiner.
    let child = unsafe { libc::fork() };
    if child < 0 {
        return Err(Error::other(format!("fork: {}", io::Error::last_os_error())));
    }
    if child == 0 {
        // ---------- filho: agora está no namespace de PID do contêiner ----------
        if let Some((master, slave)) = &pty {
            let sfd = slave.as_raw_fd();
            unsafe {
                libc::setsid();
                libc::dup2(sfd, 0);
                libc::dup2(sfd, 1);
                libc::dup2(sfd, 2);
                if sfd > 2 {
                    libc::close(sfd);
                }
                libc::ioctl(0, libc::TIOCSCTTY as _, 0);
                libc::close(master.as_raw_fd());
            }
        }
        reset_signal_handlers_for_child();
        unsafe {
            if libc::fchdir(root_fd.as_raw_fd()) != 0 {
                fail("não deu para entrar no rootfs do contêiner", 126);
            }
            let dot = cstr(".");
            if libc::chroot(dot.as_ptr()) != 0 {
                fail("chroot no rootfs do contêiner falhou", 126);
            }
            let slash = cstr("/");
            libc::chdir(slash.as_ptr());
        }
        let wd = if spec.workdir.is_empty() { "/" } else { spec.workdir.as_str() };
        if set_current_dir(wd).is_err() {
            let _ = set_current_dir("/");
        }
        let resolved = match resolve_user(spec.user.as_deref().unwrap_or("")) {
            Ok(u) => u,
            Err(e) => fail(&format!("usuário: {e}"), 126),
        };
        let env = env_with_user(spec.env.clone(), &resolved);
        if let Err(e) = apply_user(&resolved) {
            fail(&format!("trocar para o usuário: {e}"), 126);
        }
        exec_or_die(&spec.argv, &env, "rustdock: ");
    }

    // ---------- pai ----------
    drop(root_fd);
    drop(ns_user);
    drop(ns_mnt);
    drop(ns_uts);
    drop(ns_ipc);
    drop(ns_net);
    drop(ns_pid);

    if let Some((master, slave)) = pty {
        drop(slave);
        let mfd = master.as_raw_fd();
        copy_winsize(0, mfd);
        let _raw = if is_tty(0) { Some(RawMode::enable(0)) } else { None };

        // teclado -> pty master
        if let (Ok(src_owned), Ok(dst_clone)) = (dup_cloexec(0), master.try_clone()) {
            let mut src = File::from(src_owned);
            let mut dst = dst_clone;
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                loop {
                    match src.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            if dst.write_all(&buf[..n]).is_err() {
                                break;
                            }
                        }
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
            });
        }
        // pty master -> stdout
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        if let Ok(out_owned) = dup_cloexec(1) {
            let mut src = master;
            let mut out = File::from(out_owned);
            let done2 = done.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 65536];
                loop {
                    match src.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            if out.write_all(&buf[..n]).is_err() {
                                break;
                            }
                            let _ = out.flush();
                        }
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        Err(_) => break, // EIO: filho fechou o slave
                    }
                }
                done2.store(true, std::sync::atomic::Ordering::SeqCst);
            });
        }
        let code = wait_pid_raw(child);
        for _ in 0..40 {
            if done.load(std::sync::atomic::Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        return Ok(code);
    }

    Ok(wait_pid_raw(child))
}
