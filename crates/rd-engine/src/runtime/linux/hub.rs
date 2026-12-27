//! O lado do supervisor de `container::attach`: reparte a saída entre quem
//! está acompanhando e junta o que cada um digita.

use std::fs::{self, File};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rd_core::error::{Error, Result};

use crate::container::attach::{frame, read_frame, END, INPUT, RESIZE, SOCKET, WAITING};
use crate::Engine;

pub struct Hub {
    clients: Mutex<Vec<UnixStream>>,
    input: Mutex<Option<File>>,
    /// O terminal do contêiner, para acompanhar o tamanho da janela.
    terminal: Option<File>,
    once: bool,
}

/// Um endereço de socket tem no máximo 108 letras. Pela pasta já aberta o
/// caminho fica curto, qualquer que seja o lugar do armazenamento.
fn short<T>(path: &Path, act: impl FnOnce(&Path) -> io::Result<T>) -> io::Result<T> {
    let dir = File::open(path.parent().unwrap_or(Path::new("/")))?;
    act(&PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd())).join(path.file_name().unwrap_or_default()))
}

/// Enquanto existir, novas pessoas podem acompanhar.
pub struct Open {
    hub: Arc<Hub>,
    listener: Option<UnixListener>,
    path: PathBuf,
}

impl Hub {
    /// `input` é a entrada do programa e `terminal` o terminal dele, se houver.
    pub fn open(dir: &Path, input: Option<File>, terminal: Option<File>, once: bool) -> Open {
        let hub = Arc::new(Hub { clients: Mutex::default(), input: Mutex::new(input), terminal, once });
        for waiting in fs::read_dir(dir.join(WAITING)).into_iter().flatten().flatten() {
            if let Ok(client) = short(&waiting.path(), |p| UnixStream::connect(p)) {
                hub.clone().join(client);
            }
            let _ = fs::remove_file(waiting.path());
        }
        let path = dir.join(SOCKET);
        let _ = fs::remove_file(&path);
        let listener = short(&path, |p| UnixListener::bind(p)).ok();
        if let Some(listener) = listener.as_ref().and_then(|l| l.try_clone().ok()) {
            let hub = hub.clone();
            std::thread::spawn(move || {
                while let Ok((client, _)) = listener.accept() {
                    hub.clone().join(client);
                }
            });
        }
        Open { hub, listener, path }
    }

    fn join(self: Arc<Self>, client: UnixStream) {
        // Quem parou de ler não pode travar o contêiner para sempre.
        let _ = client.set_write_timeout(Some(Duration::from_secs(10)));
        let Ok(mut from) = client.try_clone() else { return };
        self.clients.lock().unwrap().push(client);
        std::thread::spawn(move || {
            while let Ok(Some((kind, bytes))) = read_frame(&mut from) {
                match kind {
                    INPUT => {
                        // Fora da trava: um programa que não lê seguraria os outros.
                        let to = self.input.lock().unwrap().as_ref().and_then(|f| f.try_clone().ok());
                        let _ = to.map(|mut f| f.write_all(&bytes));
                    }
                    END if self.once => drop(self.input.lock().unwrap().take()),
                    RESIZE if bytes.len() == 4 => self.resize(&bytes),
                    _ => {}
                }
            }
        });
    }

    fn resize(&self, bytes: &[u8]) {
        let Some(terminal) = &self.terminal else { return };
        let number = |at: usize| u16::from_be_bytes([bytes[at], bytes[at + 1]]);
        let size = libc::winsize { ws_row: number(0), ws_col: number(2), ws_xpixel: 0, ws_ypixel: 0 };
        unsafe { libc::ioctl(terminal.as_raw_fd(), libc::TIOCSWINSZ as _, &size) };
    }

    pub fn send(&self, stream: u8, bytes: &[u8]) {
        let mut clients = self.clients.lock().unwrap();
        if clients.is_empty() {
            return;
        }
        let packet = frame(stream, bytes);
        clients.retain_mut(|c| c.write_all(&packet).is_ok());
    }
}

impl Open {
    pub fn hub(&self) -> Arc<Hub> {
        self.hub.clone()
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
        if let Some(listener) = &self.listener {
            unsafe { libc::shutdown(listener.as_raw_fd(), libc::SHUT_RDWR) };
        }
        for client in self.hub.clients.lock().unwrap().drain(..) {
            let _ = client.shutdown(std::net::Shutdown::Both);
        }
        self.hub.input.lock().unwrap().take();
    }
}

/// Liga em um contêiner que está rodando.
pub fn attach(engine: &Engine, id: &str) -> Result<UnixStream> {
    let path = engine.container_dir(id).join(SOCKET);
    let stream = short(&path, |p| UnixStream::connect(p)).map_err(|_| Error::other("este contêiner não pode ser acompanhado agora"))?;
    engine.container_event(&engine.get_container(id)?, "attach", &[]);
    Ok(stream)
}

/// Fica na fila de um contêiner que ainda vai ser ligado. A conexão chega
/// antes de o programa escrever a primeira letra.
pub fn wait_attach(engine: &Engine, id: &str) -> Result<(UnixListener, PathBuf)> {
    let dir = engine.container_dir(id).join(WAITING);
    let _ = fs::create_dir(&dir);
    let path = dir.join(rd_core::store::random_hex(6));
    let listener = short(&path, |p| UnixListener::bind(p)).map_err(|e| Error::io(&path, e))?;
    Ok((listener, path))
}
