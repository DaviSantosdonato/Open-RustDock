//! Conversa com os registros de imagens (Docker Hub, GHCR, GitLab e outros):
//! baixar, enviar, entrar com a conta e procurar.

mod auth;
pub mod hub;
mod outside;
pub mod signature;
mod transfer;
pub mod trust;

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use reqwest::blocking::{Body, Client, RequestBuilder, Response};
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE, LOCATION, RANGE, RETRY_AFTER};
use reqwest::StatusCode;

use crate::auth::AuthConfig;
use crate::digest::{Digest, Hashing};
use crate::error::{Error, Result};
use crate::oci::{parse_manifest_or_index, Descriptor, ImageConfig, ImageManifest, ManifestOrIndex, ACCEPT_MANIFESTS, MEDIA_TYPE_OCI_INDEX};
use crate::platform::Platform;
use crate::reference::Reference;
use crate::store::Store;
use transfer::{in_parallel, Meter, Metered};

/// Manifestos e configurações são pequenos; mais que isso não é um deles.
const DOCUMENT_LIMIT: u64 = 16 * 1024 * 1024;
const ATTEMPTS: u32 = 5;

#[derive(Clone, Debug)]
pub enum ProgressEvent {
    Resolving { reference: String },
    /// Bytes de todas as camadas que faltavam, somados.
    Downloading { done: u64, total: u64 },
    /// Camadas já abertas.
    Extracting { done: usize, total: usize },
    Uploading { done: u64, total: u64 },
    Done,
}

#[derive(Clone, Debug)]
pub struct PulledImage {
    pub reference: Reference,
    pub manifest_digest: Digest,
    pub config_digest: Digest,
    pub manifest: ImageManifest,
    pub config: ImageConfig,
    pub layers_downloaded: usize,
}

pub struct RegistryClient {
    store: Store,
    http: Client,
    /// Os registros com certificado próprio; ver `trust`.
    own: Mutex<HashMap<String, (Vec<u8>, Client)>>,
    /// A serviço de alguém de fora; ver `outside`.
    careful: bool,
    creds: AuthConfig,
    /// Autorizações já dadas, por registro e permissão.
    grants: Mutex<HashMap<(String, String), auth::Grant>>,
    /// Registros sem HTTPS que a pessoa aceitou usar.
    plain: Vec<String>,
    /// Onde o Docker Hub responde às buscas.
    site: String,
}

impl RegistryClient {
    pub fn new(store: Store) -> Result<Self> {
        let creds = store.load_auth()?;
        Self::with_logins(store, creds)
    }

    /// Com estes logins no lugar dos guardados.
    pub fn with_logins(store: Store, creds: AuthConfig) -> Result<Self> {
        let http = client(false, Vec::new())?;
        let plain = std::env::var("RUSTDOCK_INSECURE_REGISTRIES").unwrap_or_default();
        let plain = plain.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
        Ok(RegistryClient { store, http, own: Mutex::default(), careful: false, creds, grants: Mutex::default(), plain, site: hub::SITE.into() })
    }

    /// Não alcança os programas deste computador.
    pub fn careful(self) -> Result<Self> {
        Ok(RegistryClient { http: client(true, Vec::new())?, own: Mutex::default(), careful: true, ..self })
    }

    fn check(&self, url: &str) -> Result<()> {
        if self.careful { outside::check(url) } else { Ok(()) }
    }

    /// Traz um repositório git para `to`, que não existe. Devolve o commit.
    pub fn clone_repo(&self, repo: &crate::git::Repo, token: Option<&str>, to: &std::path::Path) -> Result<String> {
        repo.download(&self.http, &|url| self.check(url), token, to)
    }

    /// Baixa um endereço qualquer da internet (o `ADD` de um link).
    pub fn fetch(&self, url: &str, to: &std::path::Path) -> Result<Digest> {
        self.check(url)?;
        let failed = |e: reqwest::Error| {
            let mut cause: &dyn std::error::Error = &e;
            while let Some(inner) = cause.source() {
                cause = inner;
            }
            Error::other(format!("não deu para baixar {url}: {cause}"))
        };
        let response = self.http.get(url).timeout(Duration::from_secs(3600)).send().and_then(Response::error_for_status).map_err(failed)?;
        let mut body = Hashing::new(response);
        let mut file = File::create(to).map_err(|e| Error::io(to, e))?;
        io::copy(&mut body, &mut file).map_err(|e| Error::other(format!("o download de {url} parou no meio: {e}")))?;
        Ok(body.finish().1)
    }

    fn is_plain(&self, r: &Reference) -> bool {
        r.is_local_registry() || self.plain.contains(&r.registry)
    }

    fn url(&self, r: &Reference, path: &str) -> String {
        let scheme = if self.is_plain(r) { "http" } else { "https" };
        format!("{scheme}://{}/v2/{path}", r.api_host())
    }

    fn repo_url(&self, r: &Reference, path: &str) -> String {
        self.url(r, &format!("{}/{path}", r.repository))
    }

    /// Faz o pedido e, se o registro pedir autorização, consegue e repete.
    /// `build` é chamado a cada tentativa, porque o corpo só serve uma vez.
    fn send(&self, r: &Reference, access: &str, build: impl Fn(&Client) -> Result<RequestBuilder>) -> Result<Response> {
        self.check(&self.url(r, ""))?;
        let scope = format!("repository:{}:{access}", r.repository);
        let key = (r.registry.clone(), scope);
        let http = self.http(&r.registry)?;
        let go = |grant: Option<&str>| {
            let request = build(&http)?;
            let request = if let Some(g) = grant { request.header(AUTHORIZATION, g) } else { request };
            request.send().map_err(|e| network(r, e))
        };
        let known = self.grants.lock().unwrap().get(&key).filter(|g| g.until > Instant::now()).map(|g| g.header.clone());
        let response = go(known.as_deref())?;
        if response.status() != StatusCode::UNAUTHORIZED {
            return Ok(response);
        }
        let Some(challenge) = auth::Challenge::read(response.headers()) else { return Ok(response) };
        let grant = self.authorize(r, &challenge, &key.1)?;
        let response = go(Some(&grant.header));
        self.grants.lock().unwrap().insert(key, grant);
        response
    }

    /// A resposta, se deu certo, ou o motivo em palavras.
    fn expect_ok(&self, r: &Reference, response: Response, what: &str) -> Result<Response> {
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let wait = retry_after(&response).map(|s| format!("; tente de novo em {} s", s.as_secs())).unwrap_or_default();
        let mut body = String::new();
        let _ = response.take(64 * 1024).read_to_string(&mut body);
        let reason = registry_message(&body);
        Err(match status.as_u16() {
            code @ (401 | 403) => Error::RegistryAuth {
                status: code,
                what: r.display(),
                hint: if self.creds.get(&r.registry).is_some() {
                    "sua conta não tem permissão, ou a imagem não existe".into()
                } else {
                    format!("ela não existe ou é privada; se for sua, entre com `rustdock login {}`", r.registry)
                },
            },
            404 => Error::Registry(format!("{} não existe no registro", r.display())),
            429 => {
                let hint = if r.registry == "docker.io" { "; com `rustdock login` o limite é o da sua conta" } else { "" };
                Error::Registry(format!("o registro limitou os downloads por enquanto{wait}{hint}"))
            }
            code => Error::Registry(format!("o registro respondeu {code} em {what}: {reason}")),
        })
    }

    // ---------- baixar ----------

    fn document(&self, r: &Reference, path: &str, what: &str) -> Result<(Vec<u8>, Option<String>)> {
        let url = self.repo_url(r, path);
        let response = self.send(r, "pull", |c| Ok(c.get(&url).header(ACCEPT, ACCEPT_MANIFESTS)))?;
        let response = self.expect_ok(r, response, what)?;
        let kind = response.headers().get(CONTENT_TYPE).and_then(|v| v.to_str().ok()).map(str::to_string);
        let mut bytes = Vec::new();
        response.take(DOCUMENT_LIMIT + 1).read_to_end(&mut bytes).map_err(|e| Error::Registry(format!("a conexão caiu em {what}: {e}")))?;
        if bytes.len() as u64 > DOCUMENT_LIMIT {
            return Err(Error::Registry(format!("{what} grande demais")));
        }
        Ok((bytes, kind))
    }

    /// O manifesto da imagem para a plataforma, passando pela lista de
    /// plataformas quando o registro devolve uma. O primeiro digest é o que
    /// fica com o nome da imagem: o da lista, para caber outra versão depois.
    fn manifest(&self, r: &Reference, platform: &Platform) -> Result<(Digest, ImageManifest)> {
        let mut wanted = r.digest.clone();
        let mut lists: Vec<Vec<u8>> = Vec::new();
        for _ in 0..3 {
            let name = wanted.as_ref().map_or_else(|| r.reference_or_tag(), Digest::encoded);
            let (bytes, kind) = self.document(r, &format!("manifests/{name}"), "manifesto")?;
            let digest = checked(&bytes, wanted.as_ref(), "manifesto")?;
            match parse_manifest_or_index(&bytes, kind.as_deref())? {
                ManifestOrIndex::Manifest(manifest) => {
                    self.store.put_blob_bytes(&bytes)?;
                    let named = match &lists[..] {
                        [list] => self.store.put_blob_bytes(list)?,
                        _ => digest,
                    };
                    return Ok((named, manifest));
                }
                ManifestOrIndex::Index(index) => {
                    let fits = |d: &&Descriptor| {
                        d.platform.as_ref().is_some_and(|p| p.matches(&platform.os, &platform.architecture, platform.variant.as_deref()))
                    };
                    let Some(found) = index.manifests.iter().find(fits) else {
                        let mut others: Vec<_> = index.manifests.iter().filter_map(|d| d.platform.as_ref()).map(|p| p.to_string()).collect();
                        others.retain(|p| !p.contains("unknown"));
                        others.sort();
                        others.dedup();
                        return Err(Error::Registry(format!("{} não tem versão para {platform}; tem para {}", r.display(), others.join(", "))));
                    };
                    wanted = Some(found.digest.clone());
                    lists.push(bytes);
                }
            }
        }
        Err(Error::UnsupportedImageFormat("listas demais dentro de listas".into()))
    }

    /// Baixa o que faltar, confere tudo e deixa a imagem pronta para uso.
    pub fn pull(&self, r: &Reference, platform: &Platform, on_event: &mut dyn FnMut(ProgressEvent)) -> Result<PulledImage> {
        let _in_use = self.store.in_use()?;
        on_event(ProgressEvent::Resolving { reference: r.display() });
        let (manifest_digest, manifest) = self.manifest(r, platform)?;
        self.demand(r, &manifest_digest, platform)?;

        let config_digest = manifest.config.digest.clone();
        let bytes = match self.store.read_blob(&config_digest) {
            Ok(bytes) => bytes,
            Err(_) => {
                let (bytes, _) = self.document(r, &format!("blobs/{config_digest}"), "configuração")?;
                checked(&bytes, Some(&config_digest), "configuração")?;
                self.store.put_blob_bytes(&bytes)?;
                bytes
            }
        };
        let config: ImageConfig = serde_json::from_slice(&bytes)?;

        let mut missing: Vec<&Descriptor> = Vec::new();
        for layer in &manifest.layers {
            let here = std::fs::metadata(self.store.blob_path(&layer.digest)).is_ok_and(|m| m.len() == layer.size);
            if !here && !missing.iter().any(|m| m.digest == layer.digest) {
                missing.push(layer);
            }
        }
        if !missing.is_empty() {
            let total = missing.iter().map(|l| l.size).sum();
            in_parallel(&missing, |layer, meter| self.download(r, layer, meter), &mut |done| {
                on_event(ProgressEvent::Downloading { done: done.min(total), total })
            })?;
        }
        self.store.open_layers(&manifest, &config, &mut |done, total| on_event(ProgressEvent::Extracting { done, total }))?;
        self.store.set_name(r, &manifest_digest)?;
        on_event(ProgressEvent::Done);
        let layers_downloaded = missing.len();
        Ok(PulledImage { reference: r.clone(), manifest_digest, config_digest, manifest, config, layers_downloaded })
    }

    /// Baixa uma camada. Se a conexão cair, continua de onde parou.
    fn download(&self, r: &Reference, layer: &Descriptor, meter: &Meter) -> Result<()> {
        let tmp = self.store.temp_path("camada");
        let result = self.download_to(&tmp, r, layer, meter).and_then(|()| {
            let place = self.store.blob_path(&layer.digest);
            std::fs::rename(&tmp, &place).map_err(|e| Error::io(&place, e))
        });
        if result.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        result
    }

    fn download_to(&self, tmp: &std::path::Path, r: &Reference, layer: &Descriptor, meter: &Meter) -> Result<()> {
        let url = self.repo_url(r, &format!("blobs/{}", layer.digest));
        let disk = |e: io::Error| Error::io(tmp, e);
        let mut file = Hashing::new(File::create(tmp).map_err(disk)?);
        let mut got = 0u64;
        let mut attempt = 0;
        loop {
            attempt += 1;
            let (problem, wait) = match self.send(r, "pull", |c| {
                let request = c.get(&url);
                Ok(if got > 0 { request.header(RANGE, format!("bytes={got}-")) } else { request })
            }) {
                Err(e @ Error::Network { .. }) => (e, None),
                Err(e) => return Err(e),
                Ok(response) => {
                    let status = response.status();
                    if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS {
                        let wait = retry_after(&response);
                        (self.expect_ok(r, response, "camada").map(drop).unwrap_err(), wait)
                    } else {
                        let mut response = self.expect_ok(r, response, "camada")?;
                        if got > 0 && status != StatusCode::PARTIAL_CONTENT {
                            // Este registro não continua do meio: começa de novo.
                            meter.undo(got);
                            got = 0;
                            file = Hashing::new(File::create(tmp).map_err(disk)?);
                        }
                        let before = got;
                        let stopped = copy(&mut response, &mut file, meter, &mut got, layer.size).map_err(disk)?;
                        if got > before {
                            attempt = 1;
                        }
                        let Some(reason) = stopped else { break };
                        (Error::Registry(format!("a conexão com {} caiu: {reason}", r.api_host())), None)
                    }
                }
            };
            if attempt >= ATTEMPTS || meter.stopped() {
                return Err(problem);
            }
            let pause = Duration::from_millis(500 << attempt);
            std::thread::sleep(wait.unwrap_or(pause).min(Duration::from_secs(30)));
        }
        let (file, actual, _) = file.finish();
        file.sync_all().map_err(disk)?;
        if actual != layer.digest {
            return Err(Error::DigestMismatch { what: "camada baixada".into(), expected: layer.digest.encoded(), actual: actual.encoded() });
        }
        Ok(())
    }

    // ---------- enviar ----------

    /// Envia a imagem `from`, que fica no registro com o nome `r`.
    pub fn push(&self, from: &Reference, r: &Reference, on_event: &mut dyn FnMut(ProgressEvent)) -> Result<Digest> {
        let _in_use = self.store.in_use()?;
        on_event(ProgressEvent::Resolving { reference: r.display() });
        let digest = self.store.whole(&self.store.resolve(from)?)?;
        // Uma imagem com várias versões vai inteira, e a lista por último.
        let index = self.store.load_index(&digest)?;
        let versions = index.as_ref().map_or_else(|| vec![digest.clone()], |i| i.manifests.iter().map(|d| d.digest.clone()).collect());
        let manifests = versions.iter().map(|d| self.store.load_manifest(d)).collect::<Result<Vec<_>>>()?;
        let mut parts: Vec<&Descriptor> = Vec::new();
        for part in manifests.iter().flat_map(|m| m.layers.iter().chain([&m.config])) {
            if !parts.iter().any(|p| p.digest == part.digest) {
                parts.push(part);
            }
        }
        let total = parts.iter().map(|p| p.size).sum();
        in_parallel(&parts, |part, meter| self.upload(r, part, meter), &mut |done| {
            on_event(ProgressEvent::Uploading { done: done.min(total), total })
        })?;

        if let Some(index) = &index {
            for (one, manifest) in versions.iter().zip(&manifests) {
                self.put_manifest(r, &one.encoded(), one, manifest.media_type_or_default())?;
            }
            self.put_manifest(r, &r.reference_or_tag(), &digest, index.media_type.as_deref().unwrap_or(MEDIA_TYPE_OCI_INDEX))?;
        } else {
            self.put_manifest(r, &r.reference_or_tag(), &digest, manifests[0].media_type_or_default())?;
        }
        // A assinatura acompanha a imagem para onde ela for.
        let signed = crate::sign::kept(self.store.root(), &digest);
        if !signed.is_empty() {
            self.put_signatures(r, &digest, &signed)?;
        }
        on_event(ProgressEvent::Done);
        Ok(digest)
    }

    fn put_manifest(&self, r: &Reference, name: &str, digest: &Digest, kind: &str) -> Result<()> {
        let url = self.repo_url(r, &format!("manifests/{name}"));
        let bytes = self.store.read_blob(digest)?;
        let response = self.send(r, "pull,push", |c| Ok(c.put(&url).header(CONTENT_TYPE, kind).body(bytes.clone())))?;
        self.expect_ok(r, response, "envio do manifesto").map(drop)
    }

    fn upload(&self, r: &Reference, part: &Descriptor, meter: &Meter) -> Result<()> {
        let url = self.repo_url(r, &format!("blobs/{}", part.digest));
        if self.send(r, "pull,push", |c| Ok(c.head(&url)))?.status().is_success() {
            meter.add(part.size);
            return Ok(());
        }
        let url = self.repo_url(r, "blobs/uploads/");
        let response = self.send(r, "pull,push", |c| Ok(c.post(&url).header(CONTENT_LENGTH, 0)))?;
        let response = self.expect_ok(r, response, "início do envio")?;
        let place = response.headers().get(LOCATION).and_then(|v| v.to_str().ok()).and_then(|l| response.url().join(l).ok());
        let mut place = place.ok_or_else(|| Error::Registry("o registro não disse para onde enviar".into()))?;
        place.query_pairs_mut().append_pair("digest", &part.digest.encoded());
        self.check(place.as_str())?;
        let same_host = place.host_str() == response.url().host_str() && place.scheme() == response.url().scheme();

        let path = self.store.blob_path(&part.digest);
        let sent = Arc::new(AtomicU64::new(0));
        let request = |c: &Client| {
            // Uma tentativa nova recomeça a conta desta parte.
            meter.undo(sent.swap(0, Ordering::Relaxed));
            let file = File::open(&path).map_err(|e| Error::io(&path, e))?;
            let body = Body::sized(Metered { inner: file, meter: meter.clone(), sent: sent.clone() }, part.size);
            // O limite é para o envio inteiro, e uma camada grande demora.
            Ok(c.put(place.clone()).header(CONTENT_TYPE, "application/octet-stream").body(body).timeout(Duration::from_secs(6 * 3600)))
        };
        // Noutro endereço, a autorização deste registro não é da conta dele.
        let response = if same_host { self.send(r, "pull,push", request)? } else { request(&self.http)?.send().map_err(|e| network(r, e))? };
        self.expect_ok(r, response, "envio da camada").map(drop)
    }
}

fn client(careful: bool, trusted: Vec<reqwest::Certificate>) -> Result<Client> {
    let client = trusted.into_iter().fold(Client::builder(), |c, one| c.add_root_certificate(one)).user_agent(concat!("rustdock/", env!("CARGO_PKG_VERSION"))).connect_timeout(Duration::from_secs(20));
    let client = if careful { outside::only(client) } else { client };
    client.build().map_err(|e| Error::other(format!("não deu para preparar a conexão: {e}")))
}

/// Passa a resposta para o arquivo. Devolve o motivo se ela parou antes do fim.
fn copy(from: &mut impl Read, to: &mut impl io::Write, meter: &Meter, got: &mut u64, size: u64) -> io::Result<Option<String>> {
    let mut buf = vec![0u8; 128 * 1024];
    loop {
        if meter.stopped() {
            return Ok(Some("cancelado".into()));
        }
        match from.read(&mut buf) {
            Ok(0) if *got < size => return Ok(Some("veio incompleto".into())),
            Ok(0) => return Ok(None),
            Ok(n) => {
                to.write_all(&buf[..n])?;
                *got += n as u64;
                meter.add(n as u64);
                // Mais do que o combinado: o sha256 não vai bater mesmo.
                if *got > size {
                    return Ok(None);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Ok(Some(e.to_string())),
        }
    }
}

fn checked(bytes: &[u8], wanted: Option<&Digest>, what: &str) -> Result<Digest> {
    let actual = Digest::sha256_bytes(bytes);
    match wanted {
        Some(w) if *w != actual => Err(Error::DigestMismatch { what: what.into(), expected: w.encoded(), actual: actual.encoded() }),
        _ => Ok(actual),
    }
}

fn network(r: &Reference, source: reqwest::Error) -> Error {
    Error::Network { host: r.api_host().to_string(), source }
}

fn retry_after(response: &Response) -> Option<Duration> {
    response.headers().get(RETRY_AFTER)?.to_str().ok()?.trim().parse().ok().map(Duration::from_secs)
}

/// O texto do erro, sem o JSON em volta.
fn registry_message(body: &str) -> String {
    let parsed: Option<serde_json::Value> = serde_json::from_str(body).ok();
    let errors = parsed.as_ref().and_then(|v| v["errors"].as_array());
    let texts: Option<Vec<&str>> = errors.map(|list| list.iter().filter_map(|e| e["message"].as_str()).collect());
    let text = texts.filter(|t| !t.is_empty()).map_or_else(|| body.split_whitespace().collect::<Vec<_>>().join(" "), |t| t.join("; "));
    text.chars().take(200).collect()
}

#[cfg(test)]
mod tests;
