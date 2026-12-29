//! `serve`: atende os programas que conversam com o Docker, no mesmo idioma
//! que ele fala (a Docker Engine API), e religa os contêineres quando o
//! computador liga.

mod buildkit;
mod containers;
pub mod create;
pub mod exec;
pub mod http;
mod images;
mod metrics;
mod system;
mod wait;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use rd_core::Error;
use rd_engine::filter::Filters;
use rd_engine::runtime::is_root;
use rd_engine::Engine;
use serde_json::json;

use http::{Conn, Request};

/// A versão da API do Docker que entendemos.
pub const API: &str = "1.47";
pub const API_MIN: &str = "1.24";

pub struct Api {
    pub engine: Engine,
    pub execs: Mutex<HashMap<String, Arc<exec::Exec>>>,
    pub buildkit: Arc<buildkit::Hub>,
    /// Conexões abertas agora.
    open: AtomicUsize,
}

pub fn default_socket() -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !is_root() && !d.is_empty()) {
        Some(dir) => PathBuf::from(dir).join("rustdock.sock"),
        None if is_root() => "/run/rustdock.sock".into(),
        None => std::env::temp_dir().join(format!("rustdock-{}.sock", unsafe { libc::getuid() })),
    }
}

pub fn serve(socket: Option<PathBuf>, restore: bool, metrics: Option<SocketAddr>, while_stdin: bool) -> Result<i32> {
    rd_engine::runtime::ensure_supported()?;
    let socket = socket.unwrap_or_else(default_socket);
    if UnixStream::connect(&socket).is_ok() {
        bail!("já há alguém atendendo em {}", socket.display());
    }
    let api = Arc::new(Api { engine: Engine::open()?, execs: Mutex::default(), buildkit: Arc::default(), open: AtomicUsize::new(0) });
    let _ = std::fs::remove_file(&socket);
    // Quem fala com o motor manda no computador: o socket nasce fechado.
    let before = unsafe { libc::umask(0o177) };
    let listener = UnixListener::bind(&socket).with_context(|| format!("atender em {}", socket.display()));
    unsafe { libc::umask(before) };
    let listener = listener?;
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;
    let _ = crate::parse::SOCKET.set(std::path::absolute(&socket)?);
    println!("atendendo em unix://{}", socket.display());
    let asked = std::env::var("RUSTDOCK_METRICS").ok().filter(|m| !m.is_empty());
    let asked = asked.map(|m| m.parse().with_context(|| format!("RUSTDOCK_METRICS={m} não é um endereço como 127.0.0.1:9323"))).transpose()?;
    if let Some(address) = metrics.or(asked) {
        metrics::listen(api.engine.store.root().to_path_buf(), address)?;
    }
    if restore {
        let api = api.clone();
        std::thread::spawn(move || {
            for (name, result) in api.engine.start_after_boot() {
                match result {
                    Ok(()) => println!("religado: {name}"),
                    Err(e) => eprintln!("não deu para religar {name}: {e}"),
                }
            }
        });
    }
    let root = api.engine.store.root().to_path_buf();
    std::thread::spawn(move || crate::kube::watch(root));
    if while_stdin {
        std::thread::spawn(|| {
            let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
            std::process::exit(0);
        });
        let api = api.clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_secs(2));
            // Quem nos abriu abre o motor novo no lugar.
            let replaced = std::fs::read_link("/proc/self/exe").is_ok_and(|p| p.to_string_lossy().ends_with(" (deleted)"));
            if replaced && api.open.load(Ordering::SeqCst) == 0 {
                std::process::exit(0);
            }
        });
    }
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let api = api.clone();
        api.open.fetch_add(1, Ordering::SeqCst);
        std::thread::spawn(move || {
            if let Ok(mut conn) = Conn::new(stream) {
                while let Ok(Some(request)) = conn.next_request() {
                    if answer(&api, &request, &mut conn).is_err() || !conn.keep {
                        break;
                    }
                }
            }
            api.open.fetch_sub(1, Ordering::SeqCst);
        });
    }
    Ok(0)
}

/// Liga a entrada e a saída deste programa ao socket, para quem só consegue
/// abrir um processo, como o aplicativo do Windows.
pub fn dial(socket: Option<PathBuf>) -> Result<i32> {
    let socket = socket.unwrap_or_else(default_socket);
    // O motor pode estar acabando de ligar.
    let mut stream = UnixStream::connect(&socket);
    for _ in 0..100 {
        if stream.is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
        stream = UnixStream::connect(&socket);
    }
    let stream = stream.with_context(|| format!("falar com o motor em {}", socket.display()))?;
    // Quem nos abriu foi embora: sem isto, um `events` ficaria para sempre.
    std::thread::spawn(|| {
        let mut fd = libc::pollfd { fd: 1, events: 0, revents: 0 };
        unsafe { libc::poll(&mut fd, 1, -1) };
        std::process::exit(0);
    });
    let (mut from, mut to) = (stream.try_clone()?, stream);
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut std::io::stdin().lock(), &mut to);
        let _ = to.shutdown(std::net::Shutdown::Write);
    });
    let mut out = std::io::stdout().lock();
    let mut buffer = [0; 32 * 1024];
    loop {
        match std::io::Read::read(&mut from, &mut buffer) {
            Ok(0) | Err(_) => return Ok(0),
            Ok(n) => std::io::Write::write_all(&mut out, &buffer[..n]).and_then(|()| std::io::Write::flush(&mut out))?,
        }
    }
}

fn answer(api: &Arc<Api>, request: &Request, conn: &mut Conn) -> std::io::Result<()> {
    let result = route(api, request, conn);
    let Err(e) = result else { return Ok(()) };
    if conn.started {
        // O começo da resposta já foi: só resta cortar.
        return Err(std::io::Error::other(e.to_string()));
    }
    let mut text = crate::output::explain(&e);
    // É por estas palavras que o cliente do Docker escolhe entre sair com 127 e 126.
    match e.downcast_ref() {
        Some(Error::Program { code: 127, .. }) => text.push_str(" (executable file not found in $PATH)"),
        Some(Error::Program { code: 126, .. }) => text.push_str(" (permission denied)"),
        _ => {}
    }
    conn.json(status_of(&e), &json!({"message": text}))
}

/// Os programas decidem pelo número, não pela frase.
fn status_of(e: &anyhow::Error) -> u16 {
    if let Some(Wrong(code, _)) = e.downcast_ref() {
        return *code;
    }
    if let Some(Error::ImageNotFound(_) | Error::TagNotFound(_)) = e.downcast_ref() {
        return 404;
    }
    if let Some(Error::Program { .. } | Error::InvalidReference(_) | Error::InvalidPlatform(_)) = e.downcast_ref() {
        return 400;
    }
    let text = format!("{e:#}");
    let has = |pieces: &[&str]| pieces.iter().any(|p| text.contains(p));
    if has(&["não encontrado: ", "não existe: ", "não existe no contêiner", "não existe localmente"]) {
        404
    } else if has(&["já existe", "em execução", "está pausado", "em uso", "ainda tem contêineres", "já está na rede", "não está na rede"]) {
        409
    } else if has(&["inválid", "desconhecid", "não existe aqui", "não entendi", "precisa começar"]) {
        400
    } else {
        500
    }
}

/// Um erro com o número da resposta já escolhido.
#[derive(Debug)]
pub struct Wrong(pub u16, pub String);

impl std::fmt::Display for Wrong {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.1)
    }
}

impl std::error::Error for Wrong {}

pub fn wrong(code: u16, text: impl Into<String>) -> anyhow::Error {
    anyhow!(Wrong(code, text.into()))
}

pub fn filters(r: &Request) -> Result<Filters> {
    Ok(Filters::from_json(r.q("filters"))?)
}

fn route(api: &Arc<Api>, r: &Request, c: &mut Conn) -> Result<()> {
    let parts: Vec<&str> = r.path.split('/').filter(|p| !p.is_empty()).collect();
    match (r.method.as_str(), parts.as_slice()) {
        ("GET" | "HEAD", ["_ping"]) => system::ping(r, c),
        ("GET", ["version"]) => system::version(c),
        ("GET", ["info"]) => system::info(api, c),
        ("GET", ["metrics"]) => Ok(c.typed(&metrics::page(&api.engine)?, metrics::KIND)?),
        ("GET", ["events"]) => system::events(api, r, c),
        ("GET", ["system", "df"]) => system::df(api, c),
        ("POST", ["auth"]) => system::login(api, c),
        ("GET", ["plugins"]) => Ok(c.json(200, &json!([]))?),

        ("GET", ["networks"]) => system::networks(api, r, c),
        ("POST", ["networks", "create"]) => system::create_network(api, c),
        ("POST", ["networks", "prune"]) => system::prune_networks(api, r, c),
        ("GET", ["networks", id]) => Ok(c.json(200, &api.engine.network_view(&api.engine.get_network(id)?)?)?),
        ("DELETE", ["networks", id]) => {
            api.engine.remove_network(id)?;
            Ok(c.empty(204)?)
        }
        ("POST", ["networks", id, "connect"]) => system::connect(api, id, c),
        ("POST", ["networks", id, "disconnect"]) => system::disconnect(api, id, c),
        ("GET", ["volumes"]) => system::volumes(api, r, c),
        ("POST", ["volumes", "create"]) => system::create_volume(api, c),
        ("POST", ["volumes", "prune"]) => system::prune_volumes(api, r, c),
        ("GET", ["volumes", name]) => Ok(c.json(200, &api.engine.volume_view(&api.engine.get_volume(name)?))?),
        ("DELETE", ["volumes", name]) => {
            api.engine.remove_volume(name, r.yes("force"))?;
            Ok(c.empty(204)?)
        }

        ("GET", ["containers", "json"]) => containers::list(api, r, c),
        ("POST", ["containers", "create"]) => create::create(api, r, c),
        ("POST", ["containers", "prune"]) => containers::prune(api, r, c),
        ("DELETE", ["containers", id]) => {
            api.engine.remove_container(name(id), r.yes("force"), r.yes("v"))?;
            Ok(c.empty(204)?)
        }
        (method, ["containers", id, what]) => containers::one(api, r, c, method, name(id), what),
        ("POST", ["commit"]) => containers::commit(api, r, c),
        ("POST", ["exec", id, "start"]) => exec::start(api, id, r, c),
        ("POST", ["exec", id, "resize"]) => exec::resize(api, id, r, c),
        ("GET", ["exec", id, "json"]) => exec::inspect(api, id, c),

        ("POST", ["build"]) => images::build(api, r, c),
        ("POST", ["build", "prune"]) => images::prune_build(api, r, c),
        (method, ["images", rest @ ..]) => images::route(api, r, c, method, rest),
        ("POST", ["session"]) => buildkit::session(api, r, c),
        ("POST", ["grpc"]) => buildkit::control(api, r, c),
        (_, ["swarm" | "services" | "nodes" | "secrets" | "configs" | "tasks", ..]) => Err(wrong(503, "vários servidores juntos (swarm) ainda não funcionam no Open RustDock")),
        (method, _) => Err(wrong(404, format!("não atendemos {method} /{}", parts.join("/")))),
    }
}

/// O Docker aceita `/nome`, que é como ele mesmo mostra.
fn name(id: &str) -> &str {
    id.trim_start_matches('/')
}
