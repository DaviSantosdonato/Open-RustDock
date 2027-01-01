//! Ingress: a entrada por nome de site. Uma porta só, a 80 ou a 443, atende
//! vários sites e manda cada visita para o Service certo.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::convert::Infallible;
use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Empty, Full};
use hyper::body::{Body, Bytes, Incoming};
use hyper::header::{HeaderMap, HeaderName, HeaderValue, CONNECTION, HOST, UPGRADE};
use hyper::{Request, Response, StatusCode, Uri};
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::Client;
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use rustls::ServerConfig;
use serde_json::{json, Value};

use super::policy::{Shared, TCP};
use super::store::{leaving, list, name, space, text, uid};
use super::{base64, tls, Cluster};

/// Quem cuida dos Ingress daqui.
pub const CONTROLLER: &str = "openworld.dev/rustdock-ingress";
pub const CLASS: &str = "rustdock";

/// Para onde vai uma porta de um Service, pelo namespace e pelo nome dele.
pub type Served = HashMap<(String, String), Vec<(u16, String, Vec<SocketAddr>)>>;

#[derive(Clone, PartialEq)]
struct Path {
    path: String,
    exact: bool,
    ends: Vec<SocketAddr>,
}

impl Path {
    /// `/loja` serve para `/loja/x`, mas não para `/lojas`.
    fn fits(&self, asked: &str) -> bool {
        if self.exact {
            return asked == self.path;
        }
        let base = self.path.trim_end_matches('/');
        asked.strip_prefix(base).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    }
}

#[derive(Default, PartialEq, Clone)]
struct Table {
    /// Os caminhos de cada site; o site vazio é qualquer um.
    sites: HashMap<String, Vec<Path>>,
    /// Quem atende o que ninguém mais quis.
    rest: Option<Vec<SocketAddr>>,
}

/// `a.b.c` também é `*.b.c`.
fn wild(host: &str) -> Option<String> {
    host.split_once('.').map(|(_, rest)| format!("*.{rest}"))
}

impl Table {
    fn find(&self, host: &str, path: &str) -> Option<&[SocketAddr]> {
        let site = self.sites.get(host).or_else(|| self.sites.get(&wild(host)?)).or_else(|| self.sites.get(""));
        // O caminho exato ganha; depois, o mais comprido.
        let best = site.into_iter().flatten().filter(|p| p.fits(path)).max_by_key(|p| (p.exact, p.path.len()));
        best.map(|p| p.ends.as_slice()).or(self.rest.as_deref())
    }
}

#[derive(Default)]
struct Certificates {
    sites: RwLock<HashMap<String, Arc<CertifiedKey>>>,
    other: RwLock<Option<Arc<CertifiedKey>>>,
}

impl std::fmt::Debug for Certificates {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("Certificates")
    }
}

impl ResolvesServerCert for Certificates {
    fn resolve(&self, hello: ClientHello) -> Option<Arc<CertifiedKey>> {
        let host = hello.server_name().unwrap_or("").to_ascii_lowercase();
        let sites = self.sites.read().ok()?;
        sites.get(&host).or_else(|| sites.get(&wild(&host)?)).or_else(|| sites.get("")).cloned().or_else(|| self.other.read().ok()?.clone())
    }
}

/// O que os atendentes consultam a cada visita.
struct Desk {
    table: RwLock<Table>,
    certificates: Arc<Certificates>,
    rules: Shared,
    host: Ipv4Addr,
    /// O endereço que as regras de rede conhecem como o do Ingress.
    own: Ipv4Addr,
    turn: AtomicUsize,
    client: Client<HttpConnector, Answer>,
}

/// A entrada de pé. Fecha as portas quando sai de uso.
pub struct Front {
    runtime: Option<tokio::runtime::Runtime>,
    desk: Arc<Desk>,
    plain: bool,
    safe: bool,
    /// O que já foi reclamado, para não repetir.
    said: BTreeSet<String>,
    /// De que foram feitos os certificados em uso.
    made_of: Option<Value>,
}

impl Drop for Front {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

/// É nosso? Uma classe de outro programa instalado no cluster fica para ele.
fn ours(c: &Cluster, i: &Value) -> bool {
    let class = match text(i, "/spec/ingressClassName") {
        "" => i["metadata"]["annotations"]["kubernetes.io/ingress.class"].as_str().unwrap_or(""),
        class => class,
    };
    c.store.get("IngressClass", "", class).is_none_or(|k| text(&k, "/spec/controller") == CONTROLLER)
}

fn table(all: &[Value], served: &Served) -> Table {
    let mut out = Table::default();
    for i in all {
        let ends = |backend: &Value| -> Vec<SocketAddr> {
            let (service, port) = (&backend["service"], &backend["service"]["port"]);
            let ports = served.get(&(space(i).to_string(), text(service, "/name").to_string()));
            ports.into_iter().flatten().find(|(n, title, _)| port["number"].as_u64() == Some(u64::from(*n)) || !title.is_empty() && text(port, "/name") == title).map(|(_, _, ends)| ends.clone()).unwrap_or_default()
        };
        if let Some(rest) = i["spec"].get("defaultBackend") {
            out.rest.get_or_insert_with(|| ends(rest));
        }
        for rule in list(i, "/spec/rules") {
            let site = out.sites.entry(text(rule, "/host").to_ascii_lowercase()).or_default();
            for p in list(rule, "/http/paths") {
                let one = Path { path: text(p, "/path").into(), exact: text(p, "/pathType") == "Exact", ends: ends(&p["backend"]) };
                // Dois pedidos do mesmo caminho: vale o mais antigo.
                if !site.iter().any(|o| o.path == one.path && o.exact == one.exact) {
                    site.push(one);
                }
            }
        }
    }
    out
}

/// Os certificados pedidos: de um Secret, ou feitos por nós quando ele falta.
fn certify(c: &Cluster, all: &[Value], made_of: &mut Option<Value>, out: &Certificates) -> Vec<(Value, String)> {
    let mut wanted: BTreeMap<String, (String, String)> = BTreeMap::new();
    let (mut own, mut missing): (BTreeSet<String>, Vec<(Value, String)>) = Default::default();
    for i in all {
        own.extend(list(i, "/spec/rules").iter().map(|r| text(r, "/host").to_ascii_lowercase()).filter(|h| !h.is_empty()));
        for t in list(i, "/spec/tls") {
            let title = text(t, "/secretName");
            let secret = c.store.get("Secret", space(i), title);
            let part = |k: &str| secret.as_ref().and_then(|s| base64::decode(s["data"][k].as_str()?)).and_then(|b| String::from_utf8(b).ok());
            let mut hosts: Vec<String> = list(t, "/hosts").iter().filter_map(|h| h.as_str()).map(str::to_ascii_lowercase).collect();
            if hosts.is_empty() {
                // Sem dizer quais, vale para os das regras.
                hosts = list(i, "/spec/rules").iter().map(|r| text(r, "/host").to_ascii_lowercase()).collect();
            }
            match (part("tls.crt"), part("tls.key")) {
                (Some(cert), Some(key)) => {
                    for h in &hosts {
                        wanted.entry(h.clone()).or_insert((cert.clone(), key.clone()));
                    }
                }
                _ if title.is_empty() => {}
                _ => missing.push((i.clone(), format!("o Secret \"{title}\" com o certificado (tls.crt e tls.key) não existe; usando um certificado deste cluster"))),
            }
            own.extend(hosts.into_iter().filter(|h| !h.is_empty()));
        }
    }
    let now = json!([wanted, own]);
    if made_of.as_ref() != Some(&now) {
        let mut sites = HashMap::new();
        for (host, (cert, key)) in wanted {
            match tls::loaded(&cert, &key) {
                Ok(pair) => drop(sites.insert(host, Arc::new(pair))),
                Err(e) => c.complain(&format!("o certificado de {host} não serve: {e:#}")),
            }
        }
        let names: Vec<&str> = own.iter().map(String::as_str).chain(["localhost"]).collect();
        let other = tls::own_authority(&super::folder(&c.engine)).and_then(|(_, key)| tls::minted(&key, &[Ipv4Addr::LOCALHOST.into()], &names));
        match other {
            Ok(pair) => *out.other.write().unwrap() = Some(Arc::new(pair)),
            Err(e) => c.complain(&format!("o certificado dos sites não foi feito: {e:#}")),
        }
        *out.sites.write().unwrap() = sites;
        *made_of = Some(now);
    }
    missing
}

fn status_of(c: &Cluster, plain: bool, safe: bool) -> Value {
    let ports: Vec<Value> = [(plain, c.config.http), (safe, c.config.https)].into_iter().filter(|p| p.0).map(|(_, port)| json!({"port": port, "protocol": "TCP"})).collect();
    if ports.is_empty() { json!({"loadBalancer": {}}) } else { json!({"loadBalancer": {"ingress": [{"hostname": "localhost", "ports": ports}]}}) }
}

/// Com vários gerentes, a cabeça só anota: quem abre as portas é cada um.
pub fn promise(c: &Cluster) {
    let status = status_of(c, true, true);
    for i in c.store.list("Ingress", "").iter().filter(|i| !leaving(i) && ours(c, i) && i["status"] != status) {
        c.store.change("Ingress", space(i), name(i), |i| i["status"] = status.clone());
    }
}

/// Deixa a entrada igual ao que os Ingress pedem agora.
pub fn sync(c: &Cluster, front: &mut Option<Front>, served: &Served) {
    let mut all: Vec<Value> = c.store.list("Ingress", "").into_iter().filter(|i| !leaving(i) && ours(c, i)).collect();
    if all.is_empty() {
        *front = None;
        return;
    }
    all.sort_by_key(|i| (text(i, "/metadata/creationTimestamp").to_string(), uid(i).to_string()));
    if front.is_none() {
        match Front::open(c) {
            Ok(new) => *front = Some(new),
            Err(e) => return c.complain(&format!("abrir a entrada dos sites: {e}")),
        }
    }
    let Some(front) = front else { return };
    let new = table(&all, served);
    if *front.desk.table.read().unwrap() != new {
        *front.desk.table.write().unwrap() = new;
    }
    let mut trouble = certify(c, &all, &mut front.made_of, &front.desk.certificates.clone());
    for (port, safe) in [(c.config.http, false), (c.config.https, true)] {
        if !(if safe { front.safe } else { front.plain }) {
            match front.listen(port, safe) {
                Ok(()) => *(if safe { &mut front.safe } else { &mut front.plain }) = true,
                Err(e) => trouble.extend(all.iter().map(|i| (i.clone(), format!("a porta {port} do computador não abriu: {e}; escolha outra com `rustdock kube on --porta-{}`", if safe { "https" } else { "http" })))),
            }
        }
    }
    for i in &all {
        if let Some(k) = i["metadata"]["annotations"].as_object().into_iter().flatten().map(|(k, _)| k).find(|k| k.contains("ingress.kubernetes.io/") && !k.starts_with("ingressclass.")) {
            trouble.push((i.clone(), format!("a anotação {k} é de outro programa de Ingress e não tem efeito aqui")));
        }
        let status = status_of(c, front.plain, front.safe);
        if c.link.is_none() && i["status"] != status {
            c.store.change("Ingress", space(i), name(i), |i| i["status"] = status);
        }
    }
    for (about, what) in trouble {
        if front.said.insert(format!("{}{what}", uid(&about))) {
            if c.link.is_some() {
                // Aviso de site não passa pelo relato dos pods.
                eprintln!("kubernetes: Ingress {}/{}: {what}", space(&about), name(&about));
            }
            c.event(&about, "Warning", "Ingress", &what, "ingress-controller", String::new());
        }
    }
}

impl Front {
    fn open(c: &Cluster) -> std::io::Result<Front> {
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).thread_name("ingress").enable_all().build()?;
        let mut connector = HttpConnector::new();
        connector.set_connect_timeout(Some(Duration::from_secs(5)));
        connector.set_nodelay(true);
        let client = Client::builder(TokioExecutor::new()).pool_idle_timeout(Duration::from_secs(20)).pool_timer(TokioTimer::new()).build(connector);
        let at = c.net.places();
        let desk = Arc::new(Desk { table: RwLock::default(), certificates: Arc::default(), rules: c.net.rules(), host: at.host, own: at.ingress, turn: AtomicUsize::new(0), client });
        Ok(Front { runtime: Some(runtime), desk, plain: false, safe: false, said: BTreeSet::new(), made_of: None })
    }

    fn listen(&self, port: u16, safe: bool) -> std::io::Result<()> {
        let Some(runtime) = &self.runtime else { return Ok(()) };
        let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, port))?;
        listener.set_nonblocking(true)?;
        let _inside = runtime.enter();
        let listener = tokio::net::TcpListener::from_std(listener)?;
        let acceptor = if safe { Some(tls_door(self.desk.certificates.clone())?) } else { None };
        let desk = self.desk.clone();
        runtime.spawn(async move {
            loop {
                let Ok((stream, from)) = listener.accept().await else {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                };
                let _ = stream.set_nodelay(true);
                let (desk, acceptor) = (desk.clone(), acceptor.clone());
                tokio::spawn(async move {
                    match acceptor {
                        None => converse(stream, desk, from, port, false).await,
                        Some(acceptor) => {
                            if let Ok(Ok(stream)) = tokio::time::timeout(Duration::from_secs(10), acceptor.accept(stream)).await {
                                converse(stream, desk, from, port, true).await;
                            }
                        }
                    }
                });
            }
        });
        Ok(())
    }
}

fn tls_door(certificates: Arc<Certificates>) -> std::io::Result<tokio_rustls::TlsAcceptor> {
    let mut config = ServerConfig::builder_with_provider(tls::provider()).with_safe_default_protocol_versions().map_err(std::io::Error::other)?.with_no_client_auth().with_cert_resolver(certificates);
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(tokio_rustls::TlsAcceptor::from(Arc::new(config)))
}

type Answer = BoxBody<Bytes, hyper::Error>;

async fn converse(stream: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static, desk: Arc<Desk>, from: SocketAddr, port: u16, safe: bool) {
    let service = hyper::service::service_fn(move |r| {
        let desk = desk.clone();
        async move { Ok::<_, Infallible>(pass(r, &desk, from, port, safe).await) }
    });
    // Quem abre a conexão e não diz nada não segura a entrada.
    let _ = hyper::server::conn::http1::Builder::new().timer(TokioTimer::new()).header_read_timeout(Duration::from_secs(30)).serve_connection(TokioIo::new(stream), service).with_upgrades().await;
}

fn say(code: StatusCode, what: &'static str) -> Response<Answer> {
    let mut r = Response::new(Full::new(Bytes::from_static(what.as_bytes())).map_err(|e| match e {}).boxed());
    *r.status_mut() = code;
    r.headers_mut().insert(hyper::header::CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=utf-8"));
    r
}

/// Cabeçalhos que só valem para uma das conexões. Devolve a troca de
/// protocolo pedida, se houver.
fn clean(headers: &mut HeaderMap) -> Option<HeaderValue> {
    let listed: Vec<String> = headers.get_all(CONNECTION).iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(',')).map(|w| w.trim().to_ascii_lowercase()).collect();
    let upgrade = headers.get(UPGRADE).cloned().filter(|_| listed.iter().any(|w| w == "upgrade"));
    for one in listed.iter().map(String::as_str).chain(["connection", "keep-alive", "proxy-connection", "te", "trailer", "transfer-encoding", "upgrade", "expect"]) {
        // O dono do site não pode ser trocado por este caminho.
        if let Ok(name) = HeaderName::from_bytes(one.as_bytes()).map_err(drop).and_then(|n| if n == HOST { Err(()) } else { Ok(n) }) {
            headers.remove(name);
        }
    }
    if let Some(upgrade) = &upgrade {
        headers.insert(CONNECTION, HeaderValue::from_static("upgrade"));
        headers.insert(UPGRADE, upgrade.clone());
    }
    upgrade
}

async fn pass(mut r: Request<Incoming>, desk: &Desk, from: SocketAddr, port: u16, safe: bool) -> Response<Answer> {
    let full = r.uri().authority().map(|a| a.to_string()).or_else(|| r.headers().get(HOST)?.to_str().ok().map(String::from)).unwrap_or_default();
    let host = full.parse::<hyper::http::uri::Authority>().map_or(String::new(), |a| a.host().trim_end_matches('.').to_ascii_lowercase());
    // Um pod que não pode sair também não sai por aqui.
    if let (std::net::IpAddr::V4(visitor), Ok(rules)) = (from.ip(), desk.rules.lock()) {
        if !rules.allow(desk.host, visitor, desk.own, TCP, port) {
            return say(StatusCode::FORBIDDEN, "403: uma NetworkPolicy não deixa este pod chegar aqui.\n");
        }
    }
    let found = desk.table.read().ok().and_then(|t| t.find(&host, r.uri().path()).map(<[SocketAddr]>::to_vec));
    let Some(mut ends) = found else { return say(StatusCode::NOT_FOUND, "404: nenhum Ingress atende neste endereço.\n") };
    if let Ok(rules) = desk.rules.lock() {
        ends.retain(|e| matches!(e, SocketAddr::V4(e) if rules.allow(desk.host, desk.own, *e.ip(), TCP, e.port())));
    }
    if ends.is_empty() {
        return say(StatusCode::SERVICE_UNAVAILABLE, "503: nenhum pod pronto para atender.\n");
    }
    let first = desk.turn.fetch_add(1, Ordering::Relaxed) % ends.len();
    ends.rotate_left(first);

    let upgrade = clean(r.headers_mut());
    let back = upgrade.as_ref().map(|_| hyper::upgrade::on(&mut r));
    let path = r.uri().path_and_query().map_or("/", |p| p.as_str()).to_string();
    let (mut parts, body) = r.into_parts();
    parts.extensions.clear();
    parts.version = hyper::Version::HTTP_11;
    // O que o visitante disser sobre si mesmo não vale: quem sabe é esta porta.
    parts.headers.remove("forwarded");
    for (name, value) in [("x-forwarded-for", from.ip().to_string()), ("x-real-ip", from.ip().to_string()), ("x-forwarded-proto", if safe { "https" } else { "http" }.into()), ("x-forwarded-host", full.clone()), ("x-forwarded-port", port.to_string()), ("host", full)] {
        match HeaderValue::from_str(&value) {
            Ok(value) => drop(parts.headers.insert(HeaderName::from_static(name), value)),
            Err(_) => return say(StatusCode::BAD_REQUEST, "400: pedido inválido.\n"),
        }
    }
    // Sem corpo dá para tentar o próximo pod; com corpo, ele já foi.
    let empty = body.is_end_stream();
    let mut body = Some(body.boxed());
    for (i, end) in ends.iter().take(if empty { 3 } else { 1 }).enumerate() {
        let Ok(uri) = format!("http://{end}{path}").parse::<Uri>() else { return say(StatusCode::BAD_REQUEST, "400: pedido inválido.\n") };
        parts.uri = uri;
        let body = if empty { Empty::new().map_err(|e| match e {}).boxed() } else { body.take().unwrap_or_else(|| Empty::new().map_err(|e| match e {}).boxed()) };
        match desk.client.request(Request::from_parts(parts.clone(), body)).await {
            Ok(mut answer) => {
                let switched = answer.status() == StatusCode::SWITCHING_PROTOCOLS;
                let there = switched.then(|| hyper::upgrade::on(&mut answer));
                clean(answer.headers_mut());
                if let (Some(back), Some(there)) = (back, there) {
                    tokio::spawn(async move {
                        if let (Ok(a), Ok(b)) = tokio::join!(back, there) {
                            let _ = tokio::io::copy_bidirectional(&mut TokioIo::new(a), &mut TokioIo::new(b)).await;
                        }
                    });
                }
                return answer.map(|b| b.boxed());
            }
            Err(e) if e.is_connect() && empty && i + 1 < ends.len().min(3) => {}
            Err(_) => break,
        }
    }
    say(StatusCode::BAD_GATEWAY, "502: o pod não respondeu.\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_visit_finds_its_service() {
        let end = |n: u8| SocketAddr::from(([10, 0, 0, n], 80));
        let served: Served = [("site", 1), ("loja", 2), ("resto", 3)].map(|(s, n)| (("a".to_string(), s.to_string()), vec![(80, "web".to_string(), vec![end(n)])])).into();
        let to = |s: &str| json!({"service": {"name": s, "port": {"number": 80}}});
        let i = json!({"metadata": {"name": "i", "namespace": "a"}, "spec": {"defaultBackend": {"service": {"name": "resto", "port": {"name": "web"}}}, "rules": [
            {"host": "Site.com", "http": {"paths": [{"path": "/", "pathType": "Prefix", "backend": to("site")}, {"path": "/loja", "pathType": "Prefix", "backend": to("loja")}, {"path": "/loja/x", "pathType": "Exact", "backend": to("site")}]}},
            {"host": "*.site.com", "http": {"paths": [{"path": "/v1/", "pathType": "Prefix", "backend": to("loja")}]}}]}});
        let t = table(&[i], &served);
        let at = |h: &str, p: &str| t.find(h, p).map(|e| e[0]);
        assert_eq!([at("site.com", "/"), at("site.com", "/loja"), at("site.com", "/loja/y"), at("site.com", "/lojas"), at("site.com", "/loja/x")], [1, 2, 2, 1, 1].map(|n| Some(end(n))));
        assert_eq!([at("a.site.com", "/v1"), at("a.site.com", "/v2"), at("a.b.site.com", "/v1"), at("outro", "/")], [2, 3, 3, 3].map(|n| Some(end(n))));
        assert_eq!(Table::default().find("x", "/"), None);
    }

    #[test]
    fn a_visitor_cannot_hide_the_host() {
        let mut h = HeaderMap::new();
        for (k, v) in [("connection", "close, x-segredo, host"), ("x-segredo", "1"), ("host", "a"), ("upgrade", "websocket"), ("te", "trailers")] {
            h.insert(HeaderName::from_static(k), HeaderValue::from_static(v));
        }
        assert!(clean(&mut h).is_none() && h.len() == 1 && h["host"] == "a");
        h.insert(CONNECTION, HeaderValue::from_static("Upgrade"));
        h.insert(UPGRADE, HeaderValue::from_static("websocket"));
        assert!(clean(&mut h).is_some() && h[CONNECTION] == "upgrade" && h[UPGRADE] == "websocket");
    }
}
