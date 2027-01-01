//! O `docker build` de hoje e o `docker buildx`: eles falam o idioma do
//! BuildKit. Aqui ele vira o nosso construtor; a conversa fica nos arquivos ao
//! lado.

mod grpc;
mod run;
mod session;
mod windows;
mod wire;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use bytes::Bytes;
use h2::server::SendResponse;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{oneshot, watch};

use super::http::{Conn, Request};
use super::{wrong, Api};
use crate::team::{record, Who};
use grpc::{accept, fault, runtime, Input, Output, Result, NOT_FOUND, UNIMPLEMENTED, UNKNOWN};
use session::Session;
use wire::*;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// As conversas e os builds de agora.
pub struct Hub {
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    builds: Mutex<HashMap<String, Arc<Build>>>,
    /// Muda quando chega uma conversa ou um build.
    news: watch::Sender<()>,
}

impl Default for Hub {
    fn default() -> Hub {
        Hub { sessions: Mutex::default(), builds: Mutex::default(), news: watch::Sender::new(()) }
    }
}

impl Hub {
    /// Cada parte chega por uma conexão, em qualquer ordem: espera um pouco.
    async fn wait<T>(&self, what: &str, get: impl Fn() -> Option<T>) -> Result<T> {
        let mut news = self.news.subscribe();
        let found = tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                if let Some(found) = get() {
                    return found;
                }
                let _ = news.changed().await;
            }
        });
        found.await.map_err(|_| fault(NOT_FOUND, format!("{what} não apareceu")))
    }

    /// Deixa a conversa à mão enquanto ela durar.
    async fn talk(&self, id: String, stream: impl AsyncRead + AsyncWrite + Unpin) {
        struct Gone<'a>(&'a Hub, String);
        impl Drop for Gone<'_> {
            fn drop(&mut self) {
                lock(&self.0.sessions).remove(&self.1);
            }
        }
        let Ok((session, conn)) = Session::open(stream).await else { return };
        lock(&self.sessions).insert(id.clone(), Arc::new(session));
        let _gone = Gone(self, id);
        self.news.send_replace(());
        conn.await;
    }

    async fn build(&self, id: &str) -> Result<Arc<Build>> {
        self.wait("o build", || lock(&self.builds).get(id).cloned()).await
    }

    async fn session(&self, id: &str) -> Result<Arc<Session>> {
        self.wait("a conversa com quem pediu o build", || lock(&self.sessions).get(id).cloned()).await
    }
}

pub struct Build {
    request: SolveRequest,
    /// Tudo o que já foi contado, para quem chegar depois.
    said: Mutex<Vec<Status>>,
    news: watch::Sender<()>,
    over: AtomicBool,
    stop: AtomicBool,
    exported: Mutex<HashMap<String, String>>,
    /// O que o `Solve` de fora responde.
    answer: Mutex<Option<oneshot::Sender<Result<()>>>>,
}

impl Build {
    fn say(&self, status: Status) {
        lock(&self.said).push(status);
        self.news.send_replace(());
    }

    fn finish(&self, result: Result<()>) {
        self.over.store(true, Ordering::SeqCst);
        self.news.send_replace(());
        if let Some(answer) = lock(&self.answer).take() {
            let _ = answer.send(result);
        }
    }
}

fn stamp(at: SystemTime) -> Option<Timestamp> {
    let since = at.duration_since(SystemTime::UNIX_EPOCH).ok()?;
    Some(Timestamp { seconds: since.as_secs() as i64, nanos: since.subsec_nanos() as i32 })
}

/// Entrega a conexão a quem fala HTTP/2.
fn upgrade(r: &Request, c: &mut Conn) -> anyhow::Result<std::os::unix::net::UnixStream> {
    if !r.header("upgrade").eq_ignore_ascii_case("h2c") {
        return Err(wrong(400, "este endereço só atende HTTP/2 (Upgrade: h2c)"));
    }
    let stream = c.take_over(r, "application/grpc")?;
    stream.set_nonblocking(true)?;
    Ok(stream)
}

/// `/session`: quem pediu o build passa a responder aos nossos pedidos.
pub fn session(api: &Api, r: &Request, c: &mut Conn) -> anyhow::Result<()> {
    let id = r.header("x-docker-expose-session-uuid").to_string();
    if id.is_empty() {
        return Err(wrong(400, "falta o nome da sessão"));
    }
    let stream = upgrade(r, c)?;
    let hub = api.buildkit.clone();
    runtime().block_on(async move {
        hub.talk(id, tokio::net::UnixStream::from_std(stream)?).await;
        Ok(())
    })
}

/// A mesma conversa por dentro do `/grpc`, como o `buildx bake` prefere.
async fn inner_session(hub: &Hub, id: String, input: &mut Input, output: &mut Output) -> Result<()> {
    let (near, far) = tokio::io::duplex(256 * 1024);
    let (mut from, mut to) = tokio::io::split(near);
    let inward = async {
        while let Some(piece) = input.next::<wire::Bytes>().await? {
            if to.write_all(&piece.data).await.is_err() {
                break;
            }
        }
        Ok(())
    };
    let outward = async {
        let mut buffer = vec![0; 64 * 1024];
        while let Ok(n @ 1..) = from.read(&mut buffer).await {
            output.send(&wire::Bytes { data: buffer[..n].to_vec() }).await?;
        }
        Ok(())
    };
    tokio::select! {
        () = hub.talk(id, far) => Ok(()),
        result = inward => result,
        result = outward => result,
    }
}

/// `/grpc`: os pedidos de quem constrói.
pub fn control(api: &Arc<Api>, r: &Request, c: &mut Conn) -> anyhow::Result<()> {
    let who = Arc::new(c.who.clone());
    let stream = upgrade(r, c)?;
    runtime().block_on(async move {
        let (from, mut to) = tokio::net::UnixStream::from_std(stream)?.into_split();
        let (stream, near) = tokio::net::UnixStream::pair()?;
        let (mut answers, requests) = near.into_split();
        tokio::spawn(windows::fix(from, requests));
        tokio::spawn(async move {
            let _ = tokio::io::copy(&mut answers, &mut to).await;
            let _ = to.shutdown().await;
        });
        let mut builder = h2::server::Builder::new();
        builder.initial_window_size(1 << 20).initial_connection_window_size(4 << 20);
        let Ok(mut conn) = builder.handshake::<_, Bytes>(stream).await else { return Ok(()) };
        while let Some(Ok((request, respond))) = conn.accept().await {
            tokio::spawn(answer(api.clone(), who.clone(), request, respond));
        }
        Ok(())
    })
}

async fn answer(api: Arc<Api>, who: Arc<Who>, request: http::Request<h2::RecvStream>, mut respond: SendResponse<Bytes>) {
    let method = request.uri().path().trim_start_matches('/').to_string();
    let header = |name: &str| request.headers().get(name).and_then(|v| v.to_str().ok()).map(String::from);
    let id = header("buildkit-controlapi-buildid").or_else(|| header("x-docker-expose-session-uuid")).unwrap_or_default();
    let mut input = Input::new(request.into_body());
    let Ok(mut output) = accept(&mut respond) else { return };
    let result = route(&api, &who, &method, &id, &mut input, &mut output).await;
    output.end(result);
}

async fn route(api: &Arc<Api>, who: &Arc<Who>, method: &str, id: &str, input: &mut Input, output: &mut Output) -> Result<()> {
    let hub = &api.buildkit;
    match method {
        "moby.buildkit.v1.Control/Solve" => solve(api, who, input.one().await?, output).await,
        "moby.buildkit.v1.Control/Session" => inner_session(hub, id.into(), input, output).await,
        "moby.buildkit.v1.Control/Status" => {
            let request: StatusRequest = input.one().await?;
            follow(&*hub.build(&request.id).await?, output).await
        }
        "moby.buildkit.v1.Control/ListWorkers" => output.send(&Workers { list: vec![worker(api)] }).await,
        "moby.buildkit.v1.Control/Info" => output.send(&Info { version: Some(about()) }).await,
        "moby.buildkit.v1.Control/DiskUsage" => output.send(&Usages { list: tokio::task::block_in_place(|| api.engine_for(who).map(|e| e.build_cache())).unwrap_or_default().into_iter().map(usage).collect() }).await,
        "moby.buildkit.v1.Control/Prune" => {
            let request: PruneRequest = input.one().await?;
            // Na dúvida sobre o que pode ir, não vai nada.
            if request.filters.iter().any(|f| !f.is_empty()) || request.reserved != 0 || request.max_used != 0 || request.min_free != 0 {
                return Err(fault(UNKNOWN, "para limpar o cache de build só há o filtro until"));
            }
            let unused_for = u64::try_from(request.keep_for).ok().filter(|n| *n > 0).map(Duration::from_nanos);
            let gone = tokio::task::block_in_place(|| anyhow::Ok(api.engine_for(who)?.clear_build_cache(unused_for)?)).map_err(|e| fault(UNKNOWN, e.to_string()))?;
            for item in gone {
                output.send(&usage(item)).await?;
            }
            Ok(())
        }
        // Não guardamos os builds antigos: a lista é vazia.
        "moby.buildkit.v1.Control/ListenBuildHistory" => Ok(()),

        "moby.buildkit.v1.frontend.LLBBridge/Ping" => {
            hub.build(id).await?;
            let caps = ["solve.base", "return", "returnmap", "proto.refarray", "readfile", "statfile", "gateway.solve.metadata", "gateway.solve.evaluate", "gateway.evaluate", "gateway.warnings"];
            let frontend = caps.map(|id| Cap { id: id.into(), enabled: true }).to_vec();
            output.send(&Pong { frontend, steps: Vec::new(), workers: vec![worker(api)] }).await
        }
        "moby.buildkit.v1.frontend.LLBBridge/Solve" => {
            let (build, request) = (hub.build(id).await?, input.one::<BuildRequest>().await?);
            if request.frontend.is_empty() {
                // O buildx quer olhar um repositório antes, atrás de regras
                // de build. Quem confere isso é o build, ao baixar tudo.
                let built = Some(Ref { id: "antes".into() });
                return output.send(&BuildResponse { result: Some(Outcome { built, metadata: HashMap::new() }) }).await;
            }
            let exported = work(api, who, &build, request.attrs, output).await?;
            *lock(&build.exported) = exported;
            let built = Some(Ref { id: build.request.id.clone() });
            output.send(&BuildResponse { result: Some(Outcome { built, metadata: HashMap::new() }) }).await
        }
        "moby.buildkit.v1.frontend.LLBBridge/StatFile" | "moby.buildkit.v1.frontend.LLBBridge/ReadFile" => {
            Err(fault(NOT_FOUND, "no such file or directory"))
        }
        "moby.buildkit.v1.frontend.LLBBridge/Return" => {
            let (build, request) = (hub.build(id).await?, input.one::<ReturnRequest>().await?);
            build.finish(request.error.filter(|e| e.code != 0).map_or(Ok(()), |e| Err(fault(e.code, e.message))));
            output.send(&Empty {}).await
        }
        "moby.buildkit.v1.frontend.LLBBridge/Evaluate" | "moby.buildkit.v1.frontend.LLBBridge/Warn" => output.send(&Empty {}).await,
        other => Err(fault(UNIMPLEMENTED, format!("não atendemos {other}"))),
    }
}

/// Fica aberto até o fim do build. Se quem pediu desistir, o build para.
async fn solve(api: &Arc<Api>, who: &Arc<Who>, request: SolveRequest, output: &mut Output) -> Result<()> {
    let names = request.exporters.iter().map(|e| &e.attrs).chain([&request.old_exporter_attrs]).filter_map(|a| a.get("name").cloned()).collect::<Vec<_>>().join(", ");
    let result = attempt(api, who, request, output).await;
    let why = result.as_ref().err().map_or(String::new(), |e| e.text.clone());
    record::write(api.engine.store.root(), who, "construir imagem", &names, if result.is_ok() { "ok" } else { "erro" }, &why);
    result
}

async fn attempt(api: &Arc<Api>, who: &Arc<Who>, request: SolveRequest, output: &mut Output) -> Result<()> {
    let hub = api.buildkit.clone();
    let (tell, mut told) = oneshot::channel();
    let id = request.id.clone();
    let build = Arc::new(Build {
        request,
        said: Mutex::default(),
        news: watch::Sender::new(()),
        over: AtomicBool::new(false),
        stop: AtomicBool::new(false),
        exported: Mutex::default(),
        answer: Mutex::new(Some(tell)),
    });
    lock(&hub.builds).insert(id.clone(), build.clone());
    hub.news.send_replace(());
    // O `Status` pode chegar depois do fim: a lembrança dura um pouco mais.
    let forget = |after| {
        let hub = hub.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(after)).await;
            lock(&hub.builds).remove(&id);
        });
    };

    let result = if build.request.frontend.is_empty() {
        tokio::select! {
            result = &mut told => result.unwrap_or_else(|_| Err(fault(UNKNOWN, "o build sumiu"))),
            () = output.dropped() => Err(fault(UNKNOWN, "build cancelado")),
        }
    } else {
        // Sem ninguém no meio: o próprio pedido traz o Dockerfile.
        let attrs = build.request.attrs.clone();
        work(api, who, &build, attrs, output).await.map(|exported| *lock(&build.exported) = exported)
    };
    build.stop.store(result.is_err(), Ordering::SeqCst);
    build.finish(Ok(()));
    forget(30);
    result?;
    let exported = lock(&build.exported).clone();
    output.send(&SolveResponse { exported }).await
}

/// Constrói em uma thread comum, porque os passos esperam uns pelos outros.
async fn work(api: &Arc<Api>, who: &Arc<Who>, build: &Arc<Build>, attrs: HashMap<String, String>, output: &mut Output) -> Result<HashMap<String, String>> {
    let session = api.buildkit.session(&build.request.session).await?;
    let (tell, mut told) = oneshot::channel();
    let (api, its, who) = (api.clone(), build.clone(), who.clone());
    std::thread::spawn(move || {
        let _ = tell.send(api.engine_for(&who).and_then(|engine| run::run(&engine, session, &its, &attrs)));
    });
    let gone = |_| fault(UNKNOWN, "o build parou no meio");
    let result = tokio::select! {
        result = &mut told => result,
        () = output.dropped() => {
            build.stop.store(true, Ordering::SeqCst);
            told.await
        }
    };
    result.map_err(gone)?.map_err(|e| fault(UNKNOWN, crate::output::explain(&e)))
}

/// Conta o que já aconteceu e o que for acontecendo.
async fn follow(build: &Build, output: &mut Output) -> Result<()> {
    let mut news = build.news.subscribe();
    let mut next = 0;
    loop {
        news.borrow_and_update();
        let over = build.over.load(Ordering::SeqCst);
        let fresh: Vec<Status> = lock(&build.said)[next..].to_vec();
        next += fresh.len();
        for status in &fresh {
            output.send(status).await?;
        }
        if over {
            return Ok(());
        }
        tokio::select! {
            _ = news.changed() => {}
            () = output.dropped() => return Ok(()),
        }
    }
}

fn about() -> Version {
    Version {
        package: "gitlab.com/openworld-lab-group/Open-RustDock".into(),
        version: format!("v{}", env!("CARGO_PKG_VERSION")),
        revision: option_env!("RD_COMMIT").unwrap_or("dev").into(),
    }
}

fn worker(api: &Api) -> Worker {
    let platform = |p: rd_core::Platform| Platform { architecture: p.architecture, os: p.os, variant: p.variant.unwrap_or_default() };
    let platforms = rd_core::Platform::runnable().into_iter().map(platform).collect();
    let gateway = ("org.mobyproject.buildkit.worker.moby.host-gateway-ip".to_string(), "127.0.0.1".to_string());
    // É por este rótulo que o buildx sabe que guardamos imagens com várias
    // plataformas e que entregamos `type=oci` e `type=docker`.
    let many = ("org.mobyproject.buildkit.worker.snapshotter".to_string(), "overlayfs".to_string());
    let id = rd_core::Digest::sha256_bytes(api.engine.store.root().to_string_lossy().as_bytes()).hex()[..25].to_string();
    Worker { id, labels: [gateway, many].into(), platforms, version: Some(about()) }
}

fn usage(c: rd_engine::build::Cached) -> Usage {
    Usage { id: c.id, size: c.size as i64, created: stamp(c.used), used: stamp(c.used), description: c.about, kind: c.kind.into() }
}
