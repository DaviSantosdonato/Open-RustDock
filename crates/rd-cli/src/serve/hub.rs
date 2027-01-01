//! O Hub próprio atendendo: a parte da OCI Distribution (a Docker Registry
//! API v2) que o `push` e o `pull` de qualquer programa usam.

mod door;

use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, ErrorKind, Read, Seek, SeekFrom};
use std::net::{IpAddr, Ipv4Addr, TcpListener};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use rd_core::store::random_hex;
use rd_core::Digest;
use serde_json::{json, Value};

use self::door::{Clock, Door};
use super::http::{Conn, Request};
use crate::hub::{good_name, refused, Config, Hub, Refused, State};

const EVERY: Duration = Duration::from_millis(300);
const MANIFEST_LIMIT: u64 = 8 * 1024 * 1024;

/// Liga e desliga conforme o que está pedido no arquivo.
pub fn watch(root: PathBuf) {
    let hub = Arc::new(Hub::at(&root));
    let say = |state: &str, error: String, asked: &str| hub.save_state(&State { state: state.into(), error, asked: asked.into(), engine: std::process::id() });
    let mut failed: Option<Config> = None;
    loop {
        let config = hub.config();
        if !config.on {
            failed = None;
            say("off", String::new(), &config.asked);
        } else if failed.as_ref() != Some(&config) {
            let ready = TcpListener::bind((Ipv4Addr::LOCALHOST, config.port)).and_then(|l| l.set_nonblocking(true).map(|()| l)).map_err(|e| match e.kind() {
                ErrorKind::AddrInUse => format!("a porta {} do computador já está em uso; escolha outra com `rustdock hub on --porta 5001`", config.port),
                _ => format!("não deu para atender na porta {}: {e}", config.port),
            });
            let door = || config.net.then(|| Door::open(&hub, &root, config.net_port)).transpose().map_err(|e| format!("{e:#}"));
            match ready.and_then(|listener| Ok((listener, door()?))) {
                Ok((listener, door)) => {
                    say("on", String::new(), &config.asked);
                    attend(&hub, &listener, &config, door.as_deref());
                    continue;
                }
                Err(why) => {
                    say("error", why, &config.asked);
                    failed = Some(config);
                }
            }
        }
        std::thread::sleep(EVERY);
    }
}

/// Atende até o pedido mudar.
fn attend(hub: &Arc<Hub>, listener: &TcpListener, config: &Config, door: Option<&Door>) {
    let stop = Arc::new(AtomicBool::new(false));
    let (mut clock, mut tidied) = (Clock::new(), Instant::now());
    while hub.config() == *config {
        let mut fd = libc::pollfd { fd: listener.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        unsafe { libc::poll(&mut fd, 1, EVERY.as_millis() as i32) };
        while let Ok((stream, _)) = listener.accept() {
            let (hub, stop) = (hub.clone(), stop.clone());
            let _ = stream.set_nonblocking(false).and_then(|()| stream.set_nodelay(true));
            // Para o sistema, ler e escrever num TCP ou num socket local é igual.
            std::thread::spawn(move || converse(&hub, UnixStream::from(OwnedFd::from(stream)), &stop));
        }
        if let Some(door) = door {
            clock.tick(door);
        }
        // Envios que pararam no meio não ocupam o disco para sempre.
        if tidied.elapsed() > Duration::from_secs(3600) {
            tidied = Instant::now();
            let _ = hub.tidy();
        }
    }
    stop.store(true, Ordering::SeqCst);
    if let Some(door) = door {
        door.close();
    }
}

fn converse(hub: &Hub, stream: UnixStream, stop: &AtomicBool) {
    // Parada, sem pedir nada, uma conexão não segura o Hub ligado.
    let idle = Some(Duration::from_secs(2));
    let _ = stream.set_read_timeout(idle);
    let Ok(mut conn) = Conn::new(stream) else { return };
    loop {
        match conn.reader.fill_buf() {
            Ok([]) => return,
            Ok(_) => {}
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) && !stop.load(Ordering::SeqCst) => continue,
            Err(_) => return,
        }
        let _ = conn.reader.get_ref().set_read_timeout(Some(Duration::from_secs(300)));
        let Ok(Some(request)) = conn.next_request() else { return };
        if answer(hub, None, &request, &mut conn).is_err() || !conn.keep || stop.load(Ordering::SeqCst) {
            return;
        }
        let _ = conn.reader.get_ref().set_read_timeout(idle);
    }
}

/// `door` é por onde veio quem é do time; sem ela, é este computador.
fn answer(hub: &Hub, door: Option<&Door>, r: &Request, c: &mut Conn) -> io::Result<()> {
    let Err(e) = route(hub, door, r, c) else { return Ok(()) };
    if c.started {
        return Err(io::Error::other(e.to_string()));
    }
    let (status, code) = e.downcast_ref().map_or((500, "UNKNOWN"), |Refused(status, code, _)| (*status, *code));
    let body = json!({"errors": [{"code": code, "message": format!("{e:#}")}]}).to_string();
    let body = if r.method == "HEAD" { "" } else { &body };
    c.reply(status, &[("Content-Type", "application/json")], body.as_bytes())
}

/// Uma página aberta no navegador não pode mexer no Hub por trás da pessoa.
fn from_a_page(r: &Request, door: Option<&Door>) -> bool {
    let host = r.header("host");
    let name = host.rsplit_once(':').filter(|(_, port)| port.bytes().all(|b| b.is_ascii_digit())).map_or(host, |h| h.0);
    let ours = !name.contains('.') || name.ends_with(".internal") || name.trim_matches(['[', ']']).parse::<IpAddr>().is_ok();
    // Pela rede o nome pode ser qualquer um: quem protege é a senha.
    !r.header("origin").is_empty() || door.is_none() && !ours
}

fn digest(text: &str) -> Result<Digest> {
    text.parse().map_err(|_| refused(400, "DIGEST_INVALID", "digest inválido"))
}

fn route(hub: &Hub, door: Option<&Door>, r: &Request, c: &mut Conn) -> Result<()> {
    if from_a_page(r, door) {
        return Err(refused(403, "DENIED", "o Hub não atende páginas da internet"));
    }
    let parts: Vec<&str> = r.path.split('/').filter(|p| !p.is_empty()).collect();
    let who = c.who.clone();
    let name = |parts: &[&str]| {
        let name = parts.join("/");
        if !good_name(&name) {
            return Err(refused(400, "NAME_INVALID", "nome inválido"));
        }
        if let Some(door) = door {
            door.allow(&who, &name, !matches!(r.method.as_str(), "GET" | "HEAD"))?;
        }
        Ok(name)
    };
    let note = |what: &str, on: String| {
        if let Some(door) = door {
            door.done(&who, what, &on);
        }
    };
    match (r.method.as_str(), parts.as_slice()) {
        ("GET" | "HEAD", [] | ["v2"]) => Ok(c.reply(200, &[("Content-Type", "application/json")], if r.method == "HEAD" { b"" } else { b"{}" })?),
        ("GET", ["_catalog"]) => page(c, r, "/v2/_catalog", hub.index()?.into_keys().filter(|n| door.is_none() || door::reads(&who, n)).collect(), |names| json!({"repositories": names})),
        ("GET", [repo @ .., "tags", "list"]) => {
            let name = name(repo)?;
            let index = hub.index()?;
            let tags = index.get(&name).ok_or_else(|| refused(404, "NAME_UNKNOWN", format!("{name} não existe no seu Hub")))?.tags.keys().cloned().collect();
            page(c, r, &format!("/v2/{name}/tags/list"), tags, |tags| json!({"name": name, "tags": tags}))
        }
        ("GET", [repo @ .., "referrers", subject]) => referrers(hub, r, c, &name(repo)?, &digest(subject)?),
        ("GET" | "HEAD", [repo @ .., "manifests", reference]) => manifest(hub, r, c, &name(repo)?, reference),
        ("PUT", [repo @ .., "manifests", reference]) => {
            let name = name(repo)?;
            let mut bytes = Vec::new();
            c.take(MANIFEST_LIMIT + 1).read_to_end(&mut bytes)?;
            if bytes.len() as u64 > MANIFEST_LIMIT {
                return Err(refused(413, "SIZE_INVALID", "manifesto grande demais"));
            }
            let kind = Some(r.header("content-type").to_string()).filter(|k| !k.is_empty());
            let kind = kind.or_else(|| serde_json::from_slice::<Value>(&bytes).ok()?["mediaType"].as_str().map(String::from));
            let (digest, subject) = hub.put(&name, reference, &kind.unwrap_or_else(|| "application/vnd.oci.image.manifest.v1+json".into()), &bytes, &|part| has(hub, door, &name, part))?;
            note("guardar imagem no Hub", format!("{name}:{reference}"));
            let (digest, place) = (digest.encoded(), format!("/v2/{name}/manifests/{}", digest.encoded()));
            let mut headers = vec![("Location", place.as_str()), ("Docker-Content-Digest", &digest)];
            if !subject.is_empty() {
                headers.push(("OCI-Subject", &subject));
            }
            Ok(c.reply(201, &headers, b"")?)
        }
        ("DELETE", [repo @ .., "manifests", reference]) => {
            let name = name(repo)?;
            hub.remove(&name, Some(reference))?;
            note("apagar imagem do Hub", format!("{name}:{reference}"));
            Ok(c.reply(202, &[], b"")?)
        }
        ("POST", [repo @ .., "blobs", "uploads"]) => begin(hub, door, r, c, &name(repo)?),
        (method, [repo @ .., "blobs", "uploads", id]) => upload(hub, door, r, c, method, &name(repo)?, id),
        ("GET" | "HEAD", [repo @ .., "blobs", wanted]) => {
            let (name, wanted) = (name(repo)?, digest(wanted)?);
            blob(hub, r, c, &wanted, has(hub, door, &name, &wanted))
        }
        _ => Err(refused(405, "UNSUPPORTED", "o Hub não faz isso")),
    }
}

/// Quem pede por este repositório pode usar esta parte? O que o motor já tem
/// só serve para quem está neste computador.
fn has(hub: &Hub, door: Option<&Door>, name: &str, part: &Digest) -> bool {
    match door {
        None => hub.has(part),
        Some(door) => hub.blob(part).is_file() && hub.index().is_ok_and(|index| door.owns(&index, name, part)),
    }
}

/// Uma lista em ordem, em páginas se quem pede quiser.
fn page(c: &mut Conn, r: &Request, path: &str, mut all: Vec<String>, wrap: impl Fn(&[String]) -> Value) -> Result<()> {
    all.sort();
    let last = r.q("last");
    all.retain(|n| last.is_empty() || n.as_str() > last);
    let most: usize = r.q("n").parse().unwrap_or(all.len());
    let more = most > 0 && all.len() > most;
    all.truncate(most);
    let link = format!("<{path}?n={most}&last={}>; rel=\"next\"", all.last().map_or("", String::as_str));
    let mut headers = vec![("Content-Type", "application/json")];
    if more {
        headers.push(("Link", &link));
    }
    Ok(c.reply(200, &headers, wrap(&all).to_string().as_bytes())?)
}

fn manifest(hub: &Hub, r: &Request, c: &mut Conn, name: &str, reference: &str) -> Result<()> {
    let unknown = || refused(404, "MANIFEST_UNKNOWN", format!("{name}:{reference} não existe no seu Hub"));
    let index = hub.index()?;
    let repo = index.get(name).ok_or_else(unknown)?;
    let wanted = if reference.contains(':') { reference } else { &repo.tags.get(reference).ok_or_else(unknown)?.digest };
    let kept = repo.manifests.get(wanted).ok_or_else(unknown)?;
    let bytes = std::fs::read(hub.blob(&digest(wanted)?)).with_context(|| format!("o manifesto de {name} sumiu do disco"))?;
    let size = bytes.len().to_string();
    let headers = [("Content-Type", kept.kind.as_str()), ("Docker-Content-Digest", wanted), ("Content-Length", &size)];
    Ok(if r.method == "HEAD" { c.only_head(&headers)? } else { c.reply(200, &headers, &bytes)? })
}

/// As assinaturas e outros anexos de uma imagem.
fn referrers(hub: &Hub, r: &Request, c: &mut Conn, name: &str, subject: &Digest) -> Result<()> {
    let index = hub.index()?;
    let (subject, wanted) = (subject.encoded(), r.q("artifactType"));
    let mut found = Vec::new();
    for (at, kept) in index.get(name).into_iter().flat_map(|repo| &repo.manifests).filter(|(_, k)| k.subject == subject) {
        let body: Value = serde_json::from_slice(&std::fs::read(hub.blob(&digest(at)?))?)?;
        let kind = body["artifactType"].as_str().or(body["config"]["mediaType"].as_str()).unwrap_or("");
        if wanted.is_empty() || wanted == kind {
            found.push(json!({"mediaType": kept.kind, "digest": at, "size": kept.size, "artifactType": kind, "annotations": body["annotations"]}));
        }
    }
    let body = json!({"schemaVersion": 2, "mediaType": "application/vnd.oci.image.index.v1+json", "manifests": found});
    let mut headers = vec![("Content-Type", "application/vnd.oci.image.index.v1+json")];
    if !wanted.is_empty() {
        headers.push(("OCI-Filters-Applied", "artifactType"));
    }
    Ok(c.reply(200, &headers, body.to_string().as_bytes())?)
}

/// `bytes=10-` ou `bytes=10-19`, dentro do tamanho.
fn range(text: &str, size: u64) -> Option<(u64, u64)> {
    let (from, to) = text.strip_prefix("bytes=")?.split_once('-')?;
    let from: u64 = from.parse().ok()?;
    let to = if to.is_empty() { size.checked_sub(1)? } else { to.parse::<u64>().ok()?.min(size.checked_sub(1)?) };
    (from <= to).then_some((from, to))
}

fn blob(hub: &Hub, r: &Request, c: &mut Conn, wanted: &Digest, here: bool) -> Result<()> {
    if !here {
        return Err(refused(404, "BLOB_UNKNOWN", "essa parte não está no seu Hub"));
    }
    let mut file = File::open(hub.blob(wanted))?;
    let (size, name) = (file.metadata()?.len(), wanted.encoded());
    let common = [("Content-Type", "application/octet-stream"), ("Docker-Content-Digest", name.as_str()), ("Accept-Ranges", "bytes")];
    let asked = r.header("range");
    if r.method == "HEAD" || asked.is_empty() {
        let length = size.to_string();
        c.only_head(&[&common[..], &[("Content-Length", &length)]].concat())?;
        if r.method == "GET" {
            io::copy(&mut file, &mut c.peer()?)?;
        }
        return Ok(());
    }
    let Some((from, to)) = range(asked, size) else {
        return Err(refused(416, "RANGE_INVALID", "pedaço fora do arquivo"));
    };
    let (length, place) = ((to - from + 1).to_string(), format!("bytes {from}-{to}/{size}"));
    c.head(206, &[&common[..], &[("Content-Length", &length), ("Content-Range", &place)]].concat())?;
    file.seek(SeekFrom::Start(from))?;
    io::copy(&mut file.take(to - from + 1), &mut c.peer()?)?;
    Ok(())
}

fn created(c: &mut Conn, name: &str, at: &Digest) -> Result<()> {
    let (digest, place) = (at.encoded(), format!("/v2/{name}/blobs/{}", at.encoded()));
    Ok(c.reply(201, &[("Location", &place), ("Docker-Content-Digest", &digest)], b"")?)
}

/// O que já chegou de um envio, e para onde mandar o resto.
fn progress(c: &mut Conn, status: u16, name: &str, id: &str, size: u64) -> Result<()> {
    let (place, range) = (format!("/v2/{name}/blobs/uploads/{id}"), format!("0-{}", size.saturating_sub(1)));
    Ok(c.reply(status, &[("Location", &place), ("Range", &range), ("Docker-Upload-UUID", id)], b"")?)
}

fn begin(hub: &Hub, door: Option<&Door>, r: &Request, c: &mut Conn, name: &str) -> Result<()> {
    if let Some(mount) = r.some("mount") {
        let mount = digest(&mount)?;
        let from = r.q("from");
        let lent = door.is_some_and(|_| good_name(from) && door::reads(&c.who, from)) && has(hub, door, from, &mount);
        if lent || has(hub, door, name, &mount) {
            keep(door, name, &mount);
            return created(c, name, &mount);
        }
    }
    let id = random_hex(16);
    std::fs::create_dir_all(hub.uploads())?;
    let path = hub.uploads().join(&id);
    let mut file = File::create(&path)?;
    // Tudo num pedido só.
    if let Some(wanted) = r.some("digest") {
        let wanted = digest(&wanted)?;
        receive(c, &mut file, &path)?;
        hub.adopt(&path, &wanted)?;
        keep(door, name, &wanted);
        return created(c, name, &wanted);
    }
    progress(c, 202, name, &id, 0)
}

fn keep(door: Option<&Door>, name: &str, part: &Digest) {
    if let Some(door) = door {
        door.arrived(name, part);
    }
}

/// Recebe o corpo. Se ele parar no meio, o que chegou é jogado fora.
fn receive(c: &mut Conn, file: &mut File, path: &std::path::Path) -> Result<()> {
    let before = file.metadata()?.len();
    io::copy(c, file).map(drop).inspect_err(|_| {
        let _ = file.set_len(before);
        if before == 0 {
            let _ = std::fs::remove_file(path);
        }
    }).context("receber a camada")
}

fn upload(hub: &Hub, door: Option<&Door>, r: &Request, c: &mut Conn, method: &str, name: &str, id: &str) -> Result<()> {
    let unknown = || refused(404, "BLOB_UPLOAD_UNKNOWN", "este envio não existe mais; comece de novo");
    if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(unknown());
    }
    let path = hub.uploads().join(id);
    let mut file = OpenOptions::new().append(true).open(&path).map_err(|_| unknown())?;
    let size = file.metadata()?.len();
    match method {
        "GET" => progress(c, 204, name, id, size),
        "DELETE" => {
            std::fs::remove_file(&path)?;
            Ok(c.reply(204, &[], b"")?)
        }
        "PATCH" => {
            let from = r.header("content-range").split_once('-').map(|(from, _)| from.trim_start_matches("bytes ").to_string());
            if from.is_some_and(|f| f != size.to_string()) {
                return Err(refused(416, "RANGE_INVALID", format!("o próximo pedaço começa em {size}")));
            }
            receive(c, &mut file, &path)?;
            progress(c, 202, name, id, file.metadata()?.len())
        }
        "PUT" => {
            let wanted = digest(r.q("digest"))?;
            receive(c, &mut file, &path)?;
            drop(file);
            hub.adopt(&path, &wanted)?;
            keep(door, name, &wanted);
            created(c, name, &wanted)
        }
        _ => Err(refused(405, "UNSUPPORTED", "o Hub não faz isso")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_stay_inside() {
        assert_eq!((range("bytes=3-", 10), range("bytes=0-99", 10), range("bytes=2-4", 10)), (Some((3, 9)), Some((0, 9)), Some((2, 4))));
        assert_eq!((range("bytes=10-", 10), range("bytes=5-2", 10), range("bytes=0-", 0), range("x", 10)), (None, None, None, None));
    }

    /// Um pedido inteiro, do jeito que chega pela rede.
    fn ask(hub: &Hub, wire: &str) -> String {
        use std::io::Write;
        let (mut client, server) = UnixStream::pair().unwrap();
        client.write_all(wire.as_bytes()).unwrap();
        client.shutdown(std::net::Shutdown::Write).unwrap();
        converse(hub, server, &AtomicBool::new(false));
        let mut answer = String::new();
        client.read_to_string(&mut answer).unwrap();
        answer
    }

    #[test]
    fn speaks_the_registry_language() {
        let root = std::env::temp_dir().join(format!("rd-hub-http-{}", random_hex(6)));
        let hub = Hub::at(&root);
        let get = |path: &str| ask(&hub, &format!("GET {path} HTTP/1.1\r\nHost: localhost:5000\r\n\r\n"));
        let send = |method: &str, path: &str, body: &str| ask(&hub, &format!("{method} {path} HTTP/1.1\r\nHost: localhost:5000\r\nContent-Length: {}\r\n\r\n{body}", body.len()));
        assert!(get("/v2/").starts_with("HTTP/1.1 200"));
        let of = |t: &str| Digest::sha256_bytes(t.as_bytes()).encoded();

        // Em pedaços: começa, manda duas partes e fecha.
        let started = send("POST", "/v2/loja/web/blobs/uploads/", "");
        assert!(started.starts_with("HTTP/1.1 202"), "{started}");
        let place = started.lines().find_map(|l| l.strip_prefix("Location: ")).unwrap().to_string();
        assert!(send("PATCH", &place, "cama").contains("Range: 0-3"));
        assert!(send("PATCH", &place, "da").contains("Range: 0-5"));
        assert!(send("PUT", &format!("{place}?digest={}", of("errado")), "").starts_with("HTTP/1.1 400"));
        assert!(send("PUT", &place, "").starts_with("HTTP/1.1 404"));
        // De uma vez só.
        assert!(send("POST", &format!("/v2/loja/web/blobs/uploads/?digest={}", of("camada")), "camada").starts_with("HTTP/1.1 201"));
        let blob = format!("/v2/loja/web/blobs/{}", of("camada"));
        assert!(get(&blob).ends_with("\r\n\r\ncamada"));
        assert!(ask(&hub, &format!("GET {blob} HTTP/1.1\r\nHost: localhost\r\nRange: bytes=3-\r\n\r\n")).ends_with("\r\n\r\nada"));

        let part = |t: &str| json!({"digest": of(t), "size": t.len()});
        let manifest = json!({"schemaVersion": 2, "mediaType": "teste/m", "config": part("{}"), "layers": [part("camada")]}).to_string();
        assert!(send("PUT", "/v2/loja/web/manifests/1", &manifest).contains("MANIFEST_BLOB_UNKNOWN"));
        send("POST", &format!("/v2/loja/web/blobs/uploads/?digest={}", of("{}")), "{}");
        assert!(send("PUT", "/v2/loja/web/manifests/1", &manifest).starts_with("HTTP/1.1 201"));
        let back = get("/v2/loja/web/manifests/1");
        assert!(back.ends_with(&manifest) && back.contains("Content-Type: teste/m") && back.contains(&of(&manifest)), "{back}");
        send("PUT", "/v2/loja/web/manifests/2", &manifest);
        let first = get("/v2/loja/web/tags/list?n=1");
        assert!(first.ends_with(r#""tags":["1"]}"#) && first.contains("last=1>; rel=\"next\""), "{first}");
        assert!(get("/v2/loja/web/tags/list?n=1&last=1").ends_with(r#""tags":["2"]}"#));
        assert!(get("/v2/_catalog").contains("loja/web"));
        assert!(send("DELETE", "/v2/loja/web/manifests/1", "").starts_with("HTTP/1.1 202"));
        assert!(get("/v2/loja/web/manifests/1").starts_with("HTTP/1.1 404"));

        // Nem uma página do navegador nem um nome que aponta para cá.
        for wire in ["GET /v2/_catalog HTTP/1.1\r\nHost: localhost:5000\r\nOrigin: https://x.com\r\n\r\n", "GET /v2/_catalog HTTP/1.1\r\nHost: x.com:5000\r\n\r\n"] {
            assert!(ask(&hub, wire).starts_with("HTTP/1.1 403"));
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}
