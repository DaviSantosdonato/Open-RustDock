//! Quem atende em cada socket, um por vez, e até quando.
//!
//! Um contêiner que monta o socket fica preso a ele: se outro atendente criasse
//! um novo no lugar, o contêiner falaria com ninguém. Por isso, quem atende só
//! sai quando ninguém precisa, e na atualização o motor novo recebe o
//! mesmo socket já aberto.

use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, Write};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use rd_engine::Engine;

/// O socket e a vez, passados ao motor novo: `socket,vez`.
const HANDED: &str = "RUSTDOCK_SERVE_FDS";

#[derive(Clone, Copy, PartialEq)]
pub enum Until {
    /// Até alguém mandar parar: o serviço do Linux ou um terminal.
    Told,
    /// Enquanto o aplicativo estiver aberto ou alguém precisar.
    AppCloses,
    /// Enquanto alguém precisar.
    NotNeeded,
}

pub struct Turn {
    pub listener: UnixListener,
    lock: File,
    app_open: Arc<AtomicBool>,
}

fn beside(socket: &Path, end: &str) -> PathBuf {
    let mut name = OsString::from(socket);
    name.push(end);
    name.into()
}

fn open(path: &Path) -> Result<File> {
    OpenOptions::new().read(true).write(true).create(true).truncate(false).mode(0o600).open(path).with_context(|| format!("abrir {}", path.display()))
}

fn lock(file: &File, how: libc::c_int) -> bool {
    loop {
        if unsafe { libc::flock(file.as_raw_fd(), how) } == 0 {
            return true;
        }
        if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return false;
        }
    }
}

fn inherits(fd: RawFd, yes: bool) {
    unsafe { libc::fcntl(fd, libc::F_SETFD, if yes { 0 } else { libc::FD_CLOEXEC }) };
}

/// O que o motor antigo deixou para este. Precisa vir antes de qualquer outra
/// linha de execução.
fn handed() -> Option<(UnixListener, File)> {
    let text = std::env::var(HANDED).ok()?;
    std::env::remove_var(HANDED);
    let (listener, lock) = text.split_once(',')?;
    let (listener, lock): (RawFd, RawFd) = (listener.parse().ok()?, lock.parse().ok()?);
    let mut kind: libc::c_int = 0;
    let mut size = std::mem::size_of_val(&kind) as libc::socklen_t;
    let listening = unsafe { libc::getsockopt(listener, libc::SOL_SOCKET, libc::SO_ACCEPTCONN, (&raw mut kind).cast(), &mut size) } == 0 && kind == 1;
    if !listening || unsafe { libc::fcntl(lock, libc::F_GETFD) } < 0 {
        return None;
    }
    inherits(listener, false);
    inherits(lock, false);
    Some(unsafe { (UnixListener::from_raw_fd(listener), File::from_raw_fd(lock)) })
}

/// Quem nos abriu pode sumir: o terminal dele não pode nos levar junto.
fn detach() {
    extern "C" fn nothing(_: libc::c_int) {}
    unsafe {
        libc::setsid();
        // Uma função, e não SIG_IGN, que passaria para os contêineres.
        libc::signal(libc::SIGHUP, nothing as extern "C" fn(libc::c_int) as libc::sighandler_t);
        if let Ok(null) = OpenOptions::new().write(true).open("/dev/null") {
            libc::dup2(null.as_raw_fd(), 1);
            libc::dup2(null.as_raw_fd(), 2);
        }
    }
}

fn listen(socket: &Path) -> Result<UnixListener> {
    let _ = std::fs::remove_file(socket);
    // Quem fala com o motor manda no computador: o socket nasce fechado.
    let before = unsafe { libc::umask(0o177) };
    let listener = UnixListener::bind(socket).with_context(|| format!("atender em {}", socket.display()));
    unsafe { libc::umask(before) };
    let listener = listener?;
    std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

/// Espera a vez de atender. `meanwhile` roda uma vez, logo no começo.
pub fn take(socket: &Path, until: Until, meanwhile: impl FnOnce()) -> Result<Turn> {
    let handed = handed();
    if until != Until::Told {
        detach();
    }
    let app_open = Arc::new(AtomicBool::new(until == Until::AppCloses));
    let leading = Arc::new(AtomicBool::new(handed.is_some()));
    if until == Until::AppCloses {
        let (app_open, leading) = (app_open.clone(), leading.clone());
        std::thread::spawn(move || {
            let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
            app_open.store(false, Ordering::SeqCst);
            if !leading.load(Ordering::SeqCst) {
                std::process::exit(0);
            }
        });
    }
    if let Some((listener, lock)) = handed {
        meanwhile();
        return Ok(Turn { listener, lock, app_open });
    }
    let mut turn = open(&beside(socket, ".vez"))?;
    if !lock(&turn, libc::LOCK_EX | libc::LOCK_NB) {
        let mut who = String::new();
        turn.read_to_string(&mut who)?;
        if until == Until::NotNeeded || until == Until::Told && who != "enquanto precisar" {
            bail!("já há alguém atendendo em {}", socket.display());
        }
        // Enquanto o aplicativo está aberto, quem atende não vai embora.
        let app = if until == Until::AppCloses { Some(open(&beside(socket, ".aplicativo"))?).filter(|f| lock(f, libc::LOCK_SH)) } else { None };
        println!("um contêiner já chamou um atendente em {}; este assume quando ele sair", socket.display());
        meanwhile();
        if !lock(&turn, libc::LOCK_EX) {
            bail!("esperar a vez de atender: {}", std::io::Error::last_os_error());
        }
        drop(app);
    } else if UnixStream::connect(socket).is_ok() {
        // Um motor de antes da 0.4.0, que não marca a vez.
        bail!("já há alguém atendendo em {}", socket.display());
    } else {
        meanwhile();
    }
    leading.store(true, Ordering::SeqCst);
    turn.set_len(0)?;
    turn.rewind()?;
    turn.write_all(if until == Until::Told { "até mandarem parar" } else { "enquanto precisar" }.as_bytes())?;
    Ok(Turn { listener: listen(socket)?, lock: turn, app_open })
}

/// Espera ser o único a cuidar do cluster, do Hub e do time desta pasta: pode
/// haver um atendente em cada socket. Vale enquanto o arquivo ficar aberto.
pub fn sole(root: &Path) -> Result<File> {
    let turn = open(&root.join("atendente.vez"))?;
    if !lock(&turn, libc::LOCK_EX) {
        bail!("esperar a vez de cuidar da pasta: {}", std::io::Error::last_os_error());
    }
    Ok(turn)
}

/// Um contêiner que fala com o motor, ou o Hub próprio e a porta do time, que
/// moram nele.
fn someone_needs(engine: &Engine, socket: &Path) -> bool {
    if crate::hub::Hub::of(engine).config().on || crate::team::Team::of(engine).config().on {
        return true;
    }
    let uses = |m: &rd_engine::container::MountSpec| m.kind == "bind" && socket.as_os_str() == m.source.as_str();
    engine.list_containers(false).map_or(true, |list| list.iter().any(|c| c.state.status.is_active() && c.config.mounts.iter().any(uses)))
}

impl Turn {
    /// Cuida da hora de sair e de dar lugar ao motor novo. `busy` diz se há
    /// alguém no meio de um pedido.
    pub fn watch(&self, engine: Engine, socket: &Path, busy: impl Fn() -> bool + Send + 'static) {
        let (listener, turn) = (self.listener.as_raw_fd(), self.lock.as_raw_fd());
        let (app_open, socket) = (self.app_open.clone(), socket.to_path_buf());
        std::thread::spawn(move || {
            let mut idle = 0;
            loop {
                std::thread::sleep(Duration::from_secs(2));
                if busy() {
                    idle = 0;
                    continue;
                }
                let me = std::fs::read_link("/proc/self/exe").unwrap_or_default();
                if let Some(new) = me.to_string_lossy().strip_suffix(" (deleted)") {
                    become_new(Path::new(new), listener, turn);
                }
                let app = app_open.load(Ordering::SeqCst) || open(&beside(&socket, ".aplicativo")).is_ok_and(|f| !lock(&f, libc::LOCK_EX | libc::LOCK_NB));
                idle = if app || someone_needs(&engine, &socket) { 0 } else { idle + 1 };
                // Três vezes: um contêiner pode estar no meio da partida.
                if idle == 3 {
                    std::process::exit(0);
                }
            }
        });
    }
}

/// O motor foi trocado: este processo vira o novo, com o socket ainda aberto.
fn become_new(program: &Path, listener: RawFd, turn: RawFd) {
    if !program.is_file() {
        return;
    }
    inherits(listener, true);
    inherits(turn, true);
    let error = std::process::Command::new(program).args(std::env::args_os().skip(1)).env(HANDED, format!("{listener},{turn}")).exec();
    inherits(listener, false);
    inherits(turn, false);
    eprintln!("não deu para abrir o motor novo: {error}");
}
