use super::*;
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};

/// Um registro de mentira que pede autorização, derruba o primeiro download de
/// cada camada na metade e guarda o que recebe.
#[derive(Default)]
struct Fake {
    port: u16,
    blobs: BTreeMap<String, Vec<u8>>,
    manifests: BTreeMap<String, Vec<u8>>,
    dropped: Vec<String>,
    log: Vec<String>,
}

fn serve(fake: Arc<Mutex<Fake>>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    fake.lock().unwrap().port = port;
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let fake = fake.clone();
            std::thread::spawn(move || answer(stream, &fake));
        }
    });
    port
}

fn answer(stream: TcpStream, fake: &Mutex<Fake>) {
    let mut input = BufReader::new(stream.try_clone().unwrap());
    let mut out = stream;
    let mut line = String::new();
    input.read_line(&mut line).unwrap();
    let mut parts = line.split_whitespace().map(str::to_string);
    let (Some(method), Some(url)) = (parts.next(), parts.next()) else { return };
    let mut headers = BTreeMap::new();
    loop {
        let mut line = String::new();
        input.read_line(&mut line).unwrap();
        let Some((k, v)) = line.trim().split_once(": ") else { break };
        headers.insert(k.to_ascii_lowercase(), v.to_string());
    }
    let mut body = vec![0; headers.get("content-length").map_or(0, |n| n.parse().unwrap())];
    input.read_exact(&mut body).unwrap();

    let mut f = fake.lock().unwrap();
    let range = headers.get("range").cloned().unwrap_or_default();
    f.log.push(format!("{method} {url} {range}").trim().to_string());
    let name = url.rsplit('/').next().unwrap().to_string();
    let extra;
    let (status, header, data, cut) = if url.starts_with("/token") {
        (200, "", br#"{"token":"abc","expires_in":300}"#.to_vec(), None)
    } else if headers.get("authorization").map(String::as_str) != Some("Bearer abc") {
        extra = format!("WWW-Authenticate: Bearer realm=\"http://127.0.0.1:{}/token\",service=\"a,b\"\r\n", f.port);
        (401, extra.as_str(), vec![], None)
    } else if let Some((_, digest)) = url.split_once("?digest=").filter(|_| method == "PUT") {
        f.blobs.insert(digest.replace("%3A", ":"), body);
        (201, "", vec![], None)
    } else if method == "POST" {
        (202, "Location: /v2/t/x/blobs/uploads/1\r\n", vec![], None)
    } else if method == "PUT" {
        f.manifests.insert(name, body);
        (201, "", vec![], None)
    } else if let Some(data) = f.manifests.get(&name) {
        (200, "Content-Type: application/vnd.oci.image.manifest.v1+json\r\n", data.clone(), None)
    } else if let Some(data) = f.blobs.get(&name).cloned() {
        if let Some(from) = range.strip_prefix("bytes=").and_then(|r| r.strip_suffix('-')).map(|n| n.parse::<usize>().unwrap()) {
            (206, "", data[from..].to_vec(), None)
        } else if data.len() > 1000 && !f.dropped.contains(&name) {
            f.dropped.push(name);
            let half = data.len() / 2;
            (200, "", data, Some(half))
        } else {
            (200, "", data, None)
        }
    } else {
        (404, "", br#"{"errors":[{"message":"nada aqui"}]}"#.to_vec(), None)
    };
    drop(f);
    let _ = write!(out, "HTTP/1.1 {status} X\r\nConnection: close\r\nContent-Length: {}\r\n{header}\r\n", data.len());
    if method != "HEAD" {
        let _ = out.write_all(&data[..cut.unwrap_or(data.len())]);
    }
}

fn client(name: &str) -> RegistryClient {
    let dir = std::env::temp_dir().join(format!("rd-registry-{name}-{}", crate::store::random_hex(6)));
    RegistryClient::new(Store::open(dir).unwrap()).unwrap()
}

/// Uma imagem de uma camada que não compacta, para ter tamanho.
fn make_image(store: &Store, r: &Reference) -> Digest {
    let dir = store.temp_path("pasta");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("ola"), crate::store::random_hex(200_000)).unwrap();
    let out = store.temp_path("camada");
    let made = crate::layer::write_layer(&Default::default(), &crate::layer::Snapshot::take(&dir).unwrap(), &dir, &out).unwrap();
    std::fs::rename(out, store.blob_path(&made.digest)).unwrap();
    let config = format!(r#"{{"os":"linux","rootfs":{{"type":"layers","diff_ids":["{}"]}}}}"#, made.diff_id);
    let config = (store.put_blob_bytes(config.as_bytes()).unwrap(), config.len());
    let manifest = format!(
        r#"{{"schemaVersion":2,"config":{{"mediaType":"c","digest":"{}","size":{}}},"layers":[{{"mediaType":"l","digest":"{}","size":{}}}]}}"#,
        config.0, config.1, made.digest, made.size
    );
    let digest = store.put_blob_bytes(manifest.as_bytes()).unwrap();
    store.set_name(r, &digest).unwrap();
    digest
}

#[test]
fn sends_and_brings_back() {
    let fake = Arc::new(Mutex::new(Fake::default()));
    let port = serve(fake.clone());
    let r = Reference::parse(&format!("127.0.0.1:{port}/t/x:1")).unwrap();
    let from = client("envia");
    let digest = make_image(&from.store, &r);
    let mut last = (0, 0);
    let pushed = from.push(&r, &r, &mut |e| if let ProgressEvent::Uploading { done, total } = e { last = (done, total) }).unwrap();
    assert_eq!(pushed, digest);
    assert!(last.0 == last.1 && last.1 > 100_000, "{last:?}");
    assert_eq!(fake.lock().unwrap().blobs.len(), 2);

    let to = client("baixa");
    let mut last = (0, 0);
    let pulled = to.pull(&r, &Platform::host(), &mut |e| if let ProgressEvent::Downloading { done, total } = e { last = (done, total) }).unwrap();
    assert_eq!((pulled.manifest_digest, pulled.layers_downloaded), (digest.clone(), 1));
    assert!(last.0 == last.1 && last.1 > 100_000, "{last:?}");
    let log = fake.lock().unwrap().log.join("\n");
    assert!(log.contains("bytes="), "deveria continuar do meio:\n{log}");
    assert_eq!(to.store.resolve(&r).unwrap(), digest);
    // De novo: tudo já está aqui.
    assert_eq!(to.pull(&r, &Platform::host(), &mut |_| {}).unwrap().layers_downloaded, 0);

    // Conteúdo trocado no caminho não entra.
    let layer = pulled.manifest.layers[0].digest.clone();
    fake.lock().unwrap().blobs.get_mut(&layer.encoded()).unwrap()[50] ^= 1;
    let other = client("trocada");
    assert!(matches!(other.pull(&r, &Platform::host(), &mut |_| {}), Err(Error::DigestMismatch { .. })));
    assert!(!other.store.has_blob(&layer) && std::fs::read_dir(other.store.tmp_dir()).unwrap().next().is_none());

    let missing = to.pull(&r.with_tag("2"), &Platform::host(), &mut |_| {}).unwrap_err().to_string();
    assert!(missing.contains("não existe"), "{missing}");
    for c in [from, to, other] {
        let _ = std::fs::remove_dir_all(c.store.root());
    }
}

#[test]
fn reads_challenges() {
    use auth::Challenge;
    use reqwest::header::{HeaderMap, WWW_AUTHENTICATE};
    let mut h = HeaderMap::new();
    assert_eq!(Challenge::read(&h), None);
    h.append(WWW_AUTHENTICATE, "Basic realm=\"x\"".parse().unwrap());
    assert_eq!(Challenge::read(&h), Some(Challenge::Basic));
    h.append(WWW_AUTHENTICATE, "Bearer realm=\"https://a/t\",service=\"s\",scope=\"repository:x:pull,push\"".parse().unwrap());
    assert_eq!(Challenge::read(&h), Some(Challenge::Bearer { realm: "https://a/t".into(), service: Some("s".into()) }));
}

#[test]
fn error_text() {
    assert_eq!(registry_message(r#"{"errors":[{"message":"a"},{"message":"b"}]}"#), "a; b");
    assert_eq!(registry_message("<h1>\n ruim</h1>"), "<h1> ruim</h1>");
}

/// Um Docker Hub de mentira: o que é privado só aparece com a autorização.
fn site() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut out in listener.incoming().flatten() {
            let mut input = BufReader::new(out.try_clone().unwrap());
            let (mut line, mut known, mut size) = (String::new(), false, 0);
            input.read_line(&mut line).unwrap();
            loop {
                let mut header = String::new();
                input.read_line(&mut header).unwrap();
                let header = header.trim().to_ascii_lowercase();
                known |= header == "authorization: bearer abc";
                size = header.strip_prefix("content-length: ").map_or(size, |n| n.parse().unwrap());
                if header.is_empty() {
                    break;
                }
            }
            let mut body = vec![0; size];
            input.read_exact(&mut body).unwrap();
            let right = String::from_utf8_lossy(&body).contains(r#""secret":"certa""#);
            let hundred = format!(r#"{{"count":101,"results":[{}]}}"#, vec![r#"{"name":"x","namespace":"library"}"#; 100].join(","));
            let (status, body) = match line.split(' ').nth(1).unwrap() {
                "/auth/token" if right => (200, r#"{"access_token":"abc"}"#),
                "/auth/token" => (401, "{}"),
                "/search/repositories/?query=a+b&page_size=2&page=3" => (200, r#"{"count":9,"results":[{"repo_name":"x/y","short_description":null,"star_count":2,"pull_count":5,"is_official":false}]}"#),
                "/repositories/library/?page_size=100&page=1&ordering=pull_count" => (200, hundred.as_str()),
                "/repositories/library/?page_size=100&page=2&ordering=pull_count" if known => (200, r#"{"count":101,"results":[{"name":"y","namespace":"library"}]}"#),
                "/repositories/library/?page_size=100&page=2&ordering=pull_count" => (403, "{}"),
                "/repositories/eu/segredo/" if known => (200, r##"{"name":"segredo","namespace":"eu","description":null,"full_description":"# oi","is_private":true,"categories":null}"##),
                "/repositories/eu/?page_size=100" if known => (200, r#"{"results":[{"name":"velha","namespace":"eu","last_updated":"2025"},{"name":"nova","namespace":"eu","last_updated":"2026"}]}"#),
                "/repositories/library/x/tags?page_size=100&page=1&name=1" => (200, r#"{"count":1,"results":[{"name":"1","digest":"sha256:a","images":[{"os":"linux","architecture":"amd64","variant":null,"digest":"sha256:b","size":7},{"os":"linux","architecture":"arm64","variant":"v8","digest":"sha256:c","size":7},{"os":"unknown","architecture":"unknown"}]}]}"#),
                _ => (404, r#"{"message":"object not found"}"#),
            };
            let _ = write!(out, "HTTP/1.1 {status} X\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}", body.len());
        }
    });
    address
}

#[test]
fn asks_the_docker_hub() {
    let mut c = client("site");
    c.site = site();
    let found = c.search("a b", 2, 3).unwrap();
    assert_eq!((found.total, found.list[0].name.as_str(), found.list[0].description.as_str()), (9, "x/y", ""));
    let tags = c.tags("x", "1", 500, 0).unwrap().list.remove(0);
    assert_eq!((tags.platforms.join(" "), tags.size, tags.versions), ("linux/amd64 linux/arm64/v8".into(), 7, vec!["sha256:b".to_string(), "sha256:c".into()]));
    for bad in ["ghcr.io/a/b", "a/b/c", "x?y=1", "../auth"] {
        assert!(c.details(bad).is_err(), "{bad}");
    }

    // Sem conta, só as primeiras oficiais, e o total de verdade.
    let official = c.official().unwrap();
    assert_eq!((official.list.len(), official.total, official.list[0].official), (100, 101, true));

    // Sem conta, o privado não existe. Com a senha errada, diz isso.
    assert!(c.mine().unwrap().is_none());
    assert!(c.details("eu/segredo").unwrap_err().to_string().contains("não existe"));
    c.creds.set("docker.io", "Eu", "errada");
    assert!(c.details("eu/segredo").unwrap_err().to_string().contains("entre de novo"));
    c.creds.set("docker.io", "Eu", "certa");
    let details = c.details("eu/segredo").unwrap();
    assert_eq!((details.summary.name.as_str(), details.summary.private, details.about.as_str()), ("eu/segredo", true, "# oi"));
    assert_eq!(c.official().unwrap().list.len(), 101);
    let (user, mine) = c.mine().unwrap().unwrap();
    assert_eq!((user.as_str(), mine[0].name.as_str(), mine.len()), ("Eu", "eu/nova", 2));
    let _ = std::fs::remove_dir_all(c.store.root());
}
