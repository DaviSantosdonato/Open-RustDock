//! Chamadas ao kernel com erro de verdade em vez de códigos soltos.

use std::ffi::CString;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::{AtomicI32, Ordering};

use rd_core::error::{Error, Result};

/// Acrescenta o que estava sendo feito, mantendo o tipo do erro.
pub trait Doing<T> {
    fn doing(self, what: impl std::fmt::Display) -> io::Result<T>;
}

impl<T> Doing<T> for io::Result<T> {
    fn doing(self, what: impl std::fmt::Display) -> io::Result<T> {
        self.map_err(|e| io::Error::new(e.kind(), format!("{what}: {e}")))
    }
}

/// Resultado de uma chamada C que devolve -1 quando falha.
pub fn check(ret: libc::c_int) -> io::Result<libc::c_int> {
    if ret < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(ret)
    }
}

pub fn invalid(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg.into())
}

pub fn cstring(bytes: impl AsRef<[u8]>) -> io::Result<CString> {
    CString::new(bytes.as_ref()).map_err(|_| invalid("texto com byte nulo no meio"))
}

pub fn cpath(path: &Path) -> io::Result<CString> {
    cstring(path.as_os_str().as_bytes())
}

pub fn is_root() -> bool {
    unsafe { libc::geteuid() == 0 }
}

pub fn unshare(flags: libc::c_int) -> io::Result<()> {
    check(unsafe { libc::unshare(flags) }).map(drop)
}

/// Quando o processo pai morrer, este recebe SIGKILL: nada fica rodando solto.
pub fn die_with_parent() -> io::Result<()> {
    check(unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) }).map(drop)
}

pub fn set_cloexec(fd: RawFd, on: bool) -> io::Result<()> {
    check(unsafe { libc::fcntl(fd, libc::F_SETFD, if on { libc::FD_CLOEXEC } else { 0 }) }).map(drop)
}

pub fn dup(fd: RawFd) -> io::Result<OwnedFd> {
    let new = check(unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) })?;
    Ok(unsafe { OwnedFd::from_raw_fd(new) })
}

pub fn pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0; 2];
    check(unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) })?;
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

/// Troca a saída padrão por `/dev/null`, soltando quem esperava por ela.
pub fn close_stdout() {
    if let Ok(null) = std::fs::OpenOptions::new().write(true).open("/dev/null") {
        unsafe { libc::dup2(null.as_raw_fd(), 1) };
    }
}

/// Divide o processo. No filho só existe a linha de execução que chamou.
/// No filho devolve `None`.
pub fn fork() -> io::Result<Option<libc::pid_t>> {
    let pid = check(unsafe { libc::fork() })?;
    Ok((pid != 0).then_some(pid))
}

/// Espera o processo terminar e devolve o código, como o shell: 128 + sinal.
pub fn wait(pid: libc::pid_t) -> i32 {
    let mut status = 0;
    loop {
        match check(unsafe { libc::waitpid(pid, &mut status, 0) }) {
            Ok(_) if libc::WIFEXITED(status) => return libc::WEXITSTATUS(status),
            Ok(_) if libc::WIFSIGNALED(status) => return 128 + libc::WTERMSIG(status),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return 1,
        }
    }
}

/// Manda um sinal. Processo que já acabou não é erro.
pub fn signal(pid: i32, sig: i32) -> Result<()> {
    if pid <= 0 {
        return Err(Error::other("processo inválido"));
    }
    match check(unsafe { libc::kill(pid, sig) }) {
        Err(e) if e.raw_os_error() != Some(libc::ESRCH) => {
            Err(Error::other(format!("não deu para enviar o sinal {sig} ao processo {pid}: {e}")))
        }
        _ => Ok(()),
    }
}

static FORWARD_TO: AtomicI32 = AtomicI32::new(0);

extern "C" fn forward(sig: libc::c_int) {
    let pid = FORWARD_TO.load(Ordering::SeqCst);
    if pid > 0 {
        unsafe { libc::kill(pid, sig) };
    }
}

pub fn on_signal(sig: libc::c_int, handler: libc::sighandler_t) {
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = handler;
        action.sa_flags = libc::SA_RESTART;
        libc::sigemptyset(&mut action.sa_mask);
        libc::sigaction(sig, &action, std::ptr::null_mut());
    }
}

/// Todos os que alguém pode mandar de propósito. Ficam de fora os que o kernel
/// usa para falhas, filhos e terminal, e os reservados pela biblioteca C.
pub fn all_signals() -> impl Iterator<Item = libc::c_int> {
    use libc::*;
    const KEEP_OUT: [c_int; 13] = [SIGKILL, SIGSTOP, SIGCHLD, SIGILL, SIGTRAP, SIGBUS, SIGFPE, SIGSEGV, SIGTSTP, SIGTTIN, SIGTTOU, 32, 33];
    (1..=64).filter(|s| !KEEP_OUT.contains(s))
}

/// Repassa os sinais da lista para `pid` na hora em que chegam.
pub fn forward_signals(pid: libc::pid_t, signals: impl IntoIterator<Item = libc::c_int>) {
    FORWARD_TO.store(pid, Ordering::SeqCst);
    for sig in signals {
        on_signal(sig, forward as *const () as libc::sighandler_t);
    }
}

/// O programa do contêiner começa com os sinais como o Linux entrega a todos.
pub fn default_signals() {
    unsafe {
        for sig in 1..32 {
            libc::signal(sig, libc::SIG_DFL);
        }
        let mut none: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut none);
        libc::sigprocmask(libc::SIG_SETMASK, &none, std::ptr::null_mut());
    }
}

/// Nenhum arquivo aberto do motor chega ao programa do contêiner.
pub fn close_on_exec_all() {
    const CLOSE_RANGE_CLOEXEC: libc::c_uint = 4;
    let ok = unsafe { libc::syscall(libc::SYS_close_range, 3 as libc::c_uint, libc::c_uint::MAX, CLOSE_RANGE_CLOEXEC) } == 0;
    if !ok {
        for fd in 3..1024 {
            let _ = set_cloexec(fd, true);
        }
    }
}
