//! Terminais: o par criado para o contêiner e o terminal de quem chamou.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::sync::atomic::{AtomicI32, Ordering};

use super::sys::{check, dup, on_signal};

/// Lado do motor e lado do programa.
pub struct Pty {
    pub master: File,
    pub slave: File,
}

impl Pty {
    pub fn open() -> io::Result<Pty> {
        unsafe {
            let master = File::from_raw_fd(check(libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC))?);
            let fd = master.as_raw_fd();
            check(libc::grantpt(fd))?;
            check(libc::unlockpt(fd))?;
            let mut number: libc::c_uint = 0;
            check(libc::ioctl(fd, libc::TIOCGPTN as _, &mut number))?;
            let slave = OpenOptions::new().read(true).write(true).custom_flags(libc::O_NOCTTY).open(format!("/dev/pts/{number}"))?;
            Ok(Pty { master, slave })
        }
    }
}

/// A entrada padrão vira o terminal de controle deste processo.
pub fn take_control() -> io::Result<()> {
    unsafe {
        check(libc::setsid())?;
        check(libc::ioctl(0, libc::TIOCSCTTY as _, 0)).map(drop)
    }
}

pub fn is_tty(fd: RawFd) -> bool {
    unsafe { libc::isatty(fd) == 1 }
}

static RESIZE: AtomicI32 = AtomicI32::new(-1);

extern "C" fn on_resize(_: libc::c_int) {
    copy_size(RESIZE.load(Ordering::SeqCst));
}

fn copy_size(master: RawFd) {
    unsafe {
        let mut size: libc::winsize = std::mem::zeroed();
        if master >= 0 && libc::ioctl(0, libc::TIOCGWINSZ as _, &mut size) == 0 && size.ws_row > 0 {
            libc::ioctl(master, libc::TIOCSWINSZ as _, &size);
        }
    }
}

/// Liga o terminal de quem chamou ao do contêiner enquanto existir: teclas
/// passam direto e o tamanho da janela acompanha.
pub struct Bridge {
    saved: Option<libc::termios>,
}

impl Bridge {
    pub fn connect(master: &File) -> io::Result<Bridge> {
        let mut input = File::from(dup(0)?);
        let mut keys = master.try_clone()?;
        copy_size(master.as_raw_fd());
        RESIZE.store(master.as_raw_fd(), Ordering::SeqCst);
        on_signal(libc::SIGWINCH, on_resize as *const () as libc::sighandler_t);
        let saved = is_tty(0).then(|| unsafe {
            let mut mode: libc::termios = std::mem::zeroed();
            libc::tcgetattr(0, &mut mode);
            let before = mode;
            libc::cfmakeraw(&mut mode);
            libc::tcsetattr(0, libc::TCSANOW, &mode);
            before
        });
        std::thread::spawn(move || pump(&mut input, |b| keys.write_all(b)));
        Ok(Bridge { saved })
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        RESIZE.store(-1, Ordering::SeqCst);
        if let Some(mode) = &self.saved {
            unsafe { libc::tcsetattr(0, libc::TCSANOW, mode) };
        }
    }
}

/// Copia até o outro lado fechar. Um terminal fechado responde com erro, não
/// com fim de arquivo, por isso o erro também é um fim normal.
pub fn pump(from: &mut impl Read, mut to: impl FnMut(&[u8]) -> io::Result<()>) {
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match from.read(&mut buf) {
            Ok(0) => return,
            Ok(n) if to(&buf[..n]).is_err() => return,
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}
