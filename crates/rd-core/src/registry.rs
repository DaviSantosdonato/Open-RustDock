//! Cliente de registro OCI/Docker (pull, push, busca e login), em Rust puro.
//!
//! Fala oDistribution Spec v2: `GET /v2/`, manifesto (com negociação de
//! índice multi-arquitetura), blobs por digest, upload em bloco único e
//! autenticação Bearer (token) ou Basic. Sem docker, sem libs externas.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine;
use reqwest::blocking::{Client, RequestBuilder, Response};
use reqwest::header::{HeaderMap, ACCEPT, AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE, LOCATION, USER_AGENT, WWW_AUTHENTICATE, RETRY_AFTER};
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use crate::auth::AuthConfig;
use crate::digest::Digest;
use crate::error::{Error, Result};
use crate::oci::{
    parse_manifest_or_index, ImageConfig, ImageManifest, ManifestOrIndex, ACCEPT_MANIFESTS,
    MEDIA_TYPE_OCI_MANIFEST,
};
use crate::platform::Platform;
use crate::reference::Reference;
use crate::store::Store;

const USER_AGENT_VALUE: &str = concat!("rustdock/", env!("CARGO_PKG_VERSION"), " (+https://github.com/OpenWorld-lab/Open-RustDock)");

/// Eventos de progresso do pull/push.
#[derive(Clone, Debug)]
pub enum ProgressEvent {
    Resolving { reference: String },
    LayerStart { index: usize, total: usize, digest: String, size: u64, cached: bool },
    LayerProgress { index: usize, total: usize, downloaded: u64, size: u64 },
    LayerDone { index: usize, total: usize, digest: String },
    Extracting { done: usize, total: usize },
    Uploading { digest: String, size: u64, index: usize, total: usize },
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

#[derive(Clone, Debug, serde::Serialize)]
pub struct SearchResult {
    pub name: String,
    pub description: String,
    pub stars: u64,
    pub pulls: u64,
    pub official: bool,
}

#[derive(Clone, Debug)]
struct CachedToken {
    token: String,
    expires_at: Instant,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Challenge {
    Bearer { realm: String, service: Option<String>, scope: Option<String> },
    Basic,
}

/// Cliente de registro. Guarda tokens em memória e credenciais do `config.json`.
pub struct RegistryClient {
    store: Store,
    http: Client,
    creds: AuthConfig,
    tokens: Mutex<HashMap<String, CachedToken>>,
    insecure_registries: Vec<String>,
}

impl RegistryClient {
    pub fn new(store: Store) -> Result<Self> {
        let creds = store.load_auth().unwrap_or_default();
        let http = Client::builder()
            .user_agent(USER_AGENT_VALUE)
            .connect_timeout(Duration::from_secs(20))
            .build()
            .map_err(|e| Error::other(format!("não deu para iniciar o cliente HTTP: {e}")))?;
        let insecure = std::env::var("RUSTDOCK_INSECURE_REGISTRIES")
            .unwrap_or_default()
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        Ok(RegistryClient { store, http, creds, tokens: Mutex::new(HashMap::new()), insecure_registries: insecure })
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    fn scheme_for(&self, r: &Reference) -> &'static str {
        if r.is_local_registry() || self.insecure_registries.iter().any(|h| h == &r.registry) {
            "http"
        } else {
            "https"
        }
    }

    fn base_url(&self, r: &Reference) -> String {
        format!("{}://{}", self.scheme_for(r), r.api_host())
    }

    fn creds_for(&self, host: &str) -> Option<(String, String)> {
        self.creds.get(host)
    }

    fn header_req(&self, rb: RequestBuilder, token: Option<&str>) -> RequestBuilder {
        let rb = rb.header(USER_AGENT, USER_AGENT_VALUE);
        match token {
            Some(t) => rb.header(AUTHORIZATION, format!("Bearer {t}")),
            None => rb,
        }
    }

    /// Envia uma requisição tratando 401 (Bearer/Basic) e devolvendo a resposta final.
    /// `build` é chamado de novo a cada tentativa (para permitir corpo recriado).
    fn send_authed<F>(&self, r: &Reference, scope: &str, build: F) -> Result<Response>
    where
        F: Fn(&Client) -> RequestBuilder,
    {
        let cache_key = format!("{}|{}", r.api_host(), scope);
        let cached = self
            .tokens
            .lock()
            .unwrap()
            .get(&cache_key)
            .filter(|t| t.expires_at > Instant::now())
            .map(|t| t.token.clone());

        let rb = build(&self.http);
        let resp = self
            .header_req(rb, cached.as_deref())
            .send()
            .map_err(|e| Error::Network { host: r.api_host().to_string(), source: e })?;

        if resp.status().as_u16() != 401 {
            return Ok(resp);
        }

        // 401: lê o desafio e tenta de novo com Bearer ou Basic.
        let challenge = parse_www_authenticate(resp.headers());
        match challenge {
            Some(Challenge::Bearer { realm, service, scope: ch_scope }) => {
                drop(resp);
                let want_scope = if !scope.is_empty() { scope.to_string() } else { ch_scope.clone().unwrap_or_default() };
                let creds = self.creds_for(&r.registry);
                let token = self.fetch_token(&realm, service.as_deref(), &want_scope, creds)?;
                {
                    let mut map = self.tokens.lock().unwrap();
                    map.insert(cache_key, CachedToken { token: token.clone(), expires_at: Instant::now() + Duration::from_secs(240) });
                }
                let rb = build(&self.http);
                let resp = self
                    .header_req(rb, Some(&token))
                    .send()
                    .map_err(|e| Error::Network { host: r.api_host().to_string(), source: e })?;
                if resp.status().as_u16() == 401 || resp.status().as_u16() == 403 {
                    return Err(self.auth_error(resp, r));
                }
                Ok(resp)
            }
            Some(Challenge::Basic) => {
                let Some((user, pass)) = self.creds_for(&r.registry) else {
                    return Err(Error::RegistryAuth {
                        status: 401,
                        what: r.name(),
                        hint: format!("entre com `rustdock login {}` (o registro pede usuário e senha)", r.registry),
                    });
                };
                let basic = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"));
                let rb = build(&self.http);
                let resp = self
                    .header_req(rb, None)
                    .header(AUTHORIZATION, format!("Basic {basic}"))
                    .send()
                    .map_err(|e| Error::Network { host: r.api_host().to_string(), source: e })?;
                if resp.status().as_u16() == 401 || resp.status().as_u16() == 403 {
                    return Err(self.auth_error(resp, r));
                }
                Ok(resp)
            }
            None => Err(self.auth_error(resp, r)),
        }
    }

    fn auth_error(&self, resp: Response, r: &Reference) -> Error {
        let status = resp.status().as_u16();
        let hint = if self.creds_for(&r.registry).is_some() {
            "as credenciais guardadas foram recusadas; rode `rustdock login` de novo".to_string()
        } else {
            format!("faça `rustdock login {}` e tente de novo", r.registry)
        };
        Error::RegistryAuth { status, what: r.name(), hint }
    }

    fn fetch_token(
        &self,
        realm: &str,
        service: Option<&str>,
        scope: &str,
        creds: Option<(String, String)>,
    ) -> Result<String> {
        let mut query: Vec<(&str, &str)> = Vec::new();
        if let Some(s) = service {
            query.push(("service", s));
        }
        if !scope.is_empty() {
            query.push(("scope", scope));
        }
        if let Some((ref user, _)) = creds {
            query.push(("account", user.as_str()));
        }
        let mut rb = self.http.get(realm).query(&query).timeout(Duration::from_secs(45));
        if let Some((user, pass)) = &creds {
            let basic = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"));
            rb = rb.header(AUTHORIZATION, format!("Basic {basic}"));
        }
        let resp = rb.send().map_err(|e| Error::Network { host: realm.to_string(), source: e })?;
        let status = resp.status();
        let text = resp.text().unwrap_or_default();
        if status.as_u16() == 401 || status.as_u16() == 403 {
            let host = realm.split('/').nth(2).unwrap_or(realm);
            let hint = if creds.is_some() {
                "usuário ou senha recusados pelo registro; rode `rustdock login` de novo".to_string()
            } else {
                format!("entre com `rustdock login {host}`")
            };
            return Err(Error::RegistryAuth { status: status.as_u16(), what: host.to_string(), hint });
        }
        if !status.is_success() {
            return Err(Error::Registry(format!("o serviço de autenticação respondeu {status}: {}", short_text(&text))));
        }
        let value: Value = serde_json::from_str(&text)
            .map_err(|_| Error::Registry("resposta do serviço de autenticação não é JSON".into()))?;
        value
            .get("token")
            .or_else(|| value.get("access_token"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .ok_or_else(|| Error::Registry("o registro não devolveu token de acesso".into()))
    }

    fn check_response(r: &Reference, resp: Response, what: &str) -> Result<Response> {
        let status = resp.status();
        if status.is_success() {
            return Ok(resp);
        }
        let code = status.as_u16();
        let retry_after = resp
            .headers()
            .get(RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string());
        let body = resp.text().unwrap_or_default();
        let server_msg = extract_registry_message(&body);
        let desc = if server_msg.is_empty() { short_text(&body) } else { server_msg };
        match code {
            429 => Err(Error::Registry(format!(
                "limite de requisições do registro atingido (HTTP 429) em {what}.{} {}",
                if r.registry == "docker.io" { " Entre com `rustdock login` para usar o limite da sua conta." } else { "" },
                retry_after.map(|s| format!(" Tente de novo em {s}s.")).unwrap_or_default()
            ))),
            404 => Err(Error::Registry(format!("não encontrado no registro ({what}): {desc}"))),
            401 | 403 => Err(Error::RegistryAuth {
                status: code,
                what: what.to_string(),
                hint: if desc.is_empty() { "sem permissão neste repositório".into() } else { desc },
            }),
            _ => Err(Error::Registry(format!("o registro respondeu HTTP {code} em {what}: {desc}"))),
        }
    }

    /// Busca um manifesto (negociando índice multi-arquitetura). Devolve
    /// `(digest do manifesto da imagem, bytes, manifesto)`.
    fn fetch_image_manifest(&self, r: &Reference, platform: &Platform) -> Result<(Digest, Vec<u8>, ImageManifest)> {
        let url = format!("{}/v2/{}/manifests/{}", self.base_url(r), r.repository, r.reference_or_tag());
        let scope = format!("repository:{}:pull", r.repository);
        let url2 = url.clone();
        let resp = self.send_authed(r, &scope, move |c| c.get(&url2).header(ACCEPT, ACCEPT_MANIFESTS).timeout(Duration::from_secs(60)))?;
        let resp = Self::check_response(r, resp, &format!("manifesto de {}", r.display()))?;
        let content_type = resp.headers().get(CONTENT_TYPE).and_then(|v| v.to_str().ok()).map(|s| s.to_string());
        let bytes = resp.bytes().map_err(|e| Error::Network { host: r.api_host().to_string(), source: e })?.to_vec();
        let computed = Digest::sha256_bytes(&bytes);
        if let Some(want) = &r.digest {
            if want != &computed {
                return Err(Error::DigestMismatch {
                    what: format!("manifesto de {}", r.display()),
                    expected: want.encoded(),
                    actual: computed.encoded(),
                });
            }
        }
        match parse_manifest_or_index(&bytes, content_type.as_deref())? {
            ManifestOrIndex::Manifest(manifest) => {
                // Se pedimos por tag e o registro devolveu um manifesto direto, o digest é o do corpo.
                Ok((computed, bytes, manifest))
            }
            ManifestOrIndex::Index(index) => {
                let chosen = index
                    .manifests
                    .iter()
                    .filter(|d| {
                        // ignora artefatos que não são imagens de contêiner
                        let mt = &d.media_type;
                        if mt.contains("artifact") || mt.contains("signature") || mt.contains("attestation") {
                            return false;
                        }
                        match &d.platform {
                            Some(p) => p.matches(&platform.os, &platform.architecture, platform.variant.as_deref()),
                            None => false,
                        }
                    })
                    .next()
                    .ok_or_else(|| {
                        let mut available: Vec<String> = index
                            .manifests
                            .iter()
                            .filter_map(|d| d.platform.as_ref().map(|p| p.to_string()))
                            .filter(|p| !p.contains("unknown"))
                            .collect();
                        available.sort();
                        available.dedup();
                        Error::Registry(format!(
                            "{} não tem a plataforma {platform} (tem: {})",
                            r.display(),
                            if available.is_empty() { "nenhuma conhecida".into() } else { available.join(", ") }
                        ))
                    })?;
                let child_ref = Reference {
                    registry: r.registry.clone(),
                    repository: r.repository.clone(),
                    tag: None,
                    digest: Some(chosen.digest.clone()),
                };
                let url = format!("{}/v2/{}/manifests/{}", self.base_url(&child_ref), child_ref.repository, chosen.digest.encoded());
                let scope = format!("repository:{}:pull", r.repository);
                let url2 = url.clone();
                let resp = self.send_authed(&child_ref, &scope, move |c| c.get(&url2).header(ACCEPT, ACCEPT_MANIFESTS).timeout(Duration::from_secs(60)))?;
                let resp = Self::check_response(&child_ref, resp, &format!("manifesto {} de {}", chosen.digest, r.display()))?;
                let ct = resp.headers().get(CONTENT_TYPE).and_then(|v| v.to_str().ok()).map(|s| s.to_string());
                let child_bytes = resp.bytes().map_err(|e| Error::Network { host: r.api_host().to_string(), source: e })?.to_vec();
                let child_digest = Digest::sha256_bytes(&child_bytes);
                if child_digest != chosen.digest {
                    return Err(Error::DigestMismatch {
                        what: format!("manifesto da plataforma em {}", r.display()),
                        expected: chosen.digest.encoded(),
                        actual: child_digest.encoded(),
                    });
                }
                if chosen.size > 0 && child_bytes.len() as u64 != chosen.size {
                    return Err(Error::Corrupt(format!(
                        "tamanho do manifesto de {} não confere com o índice",
                        r.display()
                    )));
                }
                let manifest = match parse_manifest_or_index(&child_bytes, ct.as_deref())? {
                    ManifestOrIndex::Manifest(m) => m,
                    ManifestOrIndex::Index(_) => {
                        return Err(Error::UnsupportedImageFormat(
                            "índice dentro de índice não é suportado".into(),
                        ))
                    }
                };
                Ok((child_digest, child_bytes, manifest))
            }
        }
    }

    /// Baixa um blob do registro (com progresso e conferência de digest).
    fn download_blob(
        &self,
        r: &Reference,
        digest: &Digest,
        size: u64,
        scope: &str,
        on_progress: &mut dyn FnMut(u64, u64),
    ) -> Result<PathBuf> {
        let dest = self.store.blob_path(digest);
        if dest.is_file() {
            if let Ok(meta) = std::fs::metadata(&dest) {
                if size == 0 || meta.len() == size {
                    return Ok(dest);
                }
            }
            // blob local com tamanho errado: baixa de novo
            let _ = std::fs::remove_file(&dest);
        }
        let url = format!("{}/v2/{}/blobs/{}", self.base_url(r), r.repository, digest.encoded());
        let mut last_err: Option<Error> = None;
        for attempt in 0..3 {
            let tmp = self.store.temp_path("blob");
            let result = (|| -> Result<PathBuf> {
                let url = url.clone();
                let resp = self.send_authed(r, scope, move |c| c.get(&url))?;
                let mut resp = Self::check_response(r, resp, &format!("camada {}", short_digest(digest)))?;
                let total = resp
                    .headers()
                    .get(CONTENT_LENGTH)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(size);
                let mut file = File::create(&tmp).map_err(|e| Error::io(&tmp, e))?;
                let mut hasher = Sha256::new();
                let mut buf = vec![0u8; 256 * 1024];
                let mut done: u64 = 0;
                let mut last_report = Instant::now() - Duration::from_secs(1);
                loop {
                    let n = resp.read(&mut buf).map_err(|e| Error::Registry(format!("erro de rede lendo a camada de {}: {e}", r.api_host())))?;
                    if n == 0 {
                        break;
                    }
                    file.write_all(&buf[..n]).map_err(|e| Error::io(&tmp, e))?;
                    hasher.update(&buf[..n]);
                    done += n as u64;
                    if last_report.elapsed() > Duration::from_millis(120) {
                        on_progress(done, total.max(size).max(done));
                        last_report = Instant::now();
                    }
                }
                file.sync_all().ok();
                drop(file);
                on_progress(done, total.max(size).max(done));
                let actual = Digest::from_hex(&hex::encode(hasher.finalize())).expect("sha256");
                if &actual != digest {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(Error::DigestMismatch {
                        what: format!("camada {} de {}", short_digest(digest), r.display()),
                        expected: digest.encoded(),
                        actual: actual.encoded(),
                    });
                }
                if size > 0 && done != size {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(Error::Corrupt(format!(
                        "camada {} veio com {done} bytes, o manifesto diz {size}",
                        short_digest(digest)
                    )));
                }
                std::fs::rename(&tmp, &dest).map_err(|e| Error::io(&dest, e))?;
                Ok(dest.clone())
            })();
            match result {
                Ok(p) => return Ok(p),
                Err(e) => {
                    let _ = std::fs::remove_file(&tmp);
                    let retriable = matches!(e, Error::Network { .. }) || matches!(&e, Error::Registry(m) if m.contains("HTTP 5"));
                    last_err = Some(e);
                    if !retriable || attempt == 2 {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(800 * (attempt + 1) as u64));
                }
            }
        }
        Err(last_err.unwrap_or_else(|| Error::Registry(format!("falha ao baixar {}", short_digest(digest)))))
    }

    /// Baixa uma imagem (manifesto, config, camadas), verifica tudo e monta o rootfs.
    pub fn pull(
        &self,
        r: &Reference,
        platform: &Platform,
        on_event: &mut dyn FnMut(ProgressEvent),
    ) -> Result<PulledImage> {
        on_event(ProgressEvent::Resolving { reference: r.display() });
        let (manifest_digest, manifest_bytes, manifest) = self.fetch_image_manifest(r, platform)?;
        self.store.put_blob_bytes(&manifest_bytes)?;

        // Config
        let cfg_digest = manifest.config.digest.clone();
        let cfg_blob = self.store.blob_path(&cfg_digest);
        let cfg_bytes = if cfg_blob.is_file() && self.store.verify_blob(&cfg_digest, Some(manifest.config.size)).is_ok() {
            self.store.read_blob(&cfg_digest)?
        } else {
            let url = format!("{}/v2/{}/blobs/{}", self.base_url(r), r.repository, cfg_digest.encoded());
            let scope = format!("repository:{}:pull", r.repository);
            let resp = self.send_authed(r, &scope, move |c| c.get(&url).timeout(Duration::from_secs(120)))?;
            let resp = Self::check_response(r, resp, &format!("configuração de {}", r.display()))?;
            let bytes = resp.bytes().map_err(|e| Error::Network { host: r.api_host().to_string(), source: e })?.to_vec();
            let actual = Digest::sha256_bytes(&bytes);
            if actual != cfg_digest {
                return Err(Error::DigestMismatch {
                    what: format!("configuração de {}", r.display()),
                    expected: cfg_digest.encoded(),
                    actual: actual.encoded(),
                });
            }
            self.store.put_blob_bytes(&bytes)?;
            bytes
        };
        let config: ImageConfig = serde_json::from_slice(&cfg_bytes)?;
        if config.rootfs.diff_ids.len() != manifest.layers.len() {
            return Err(Error::Corrupt(format!(
                "{}: config lista {} camadas, manifesto lista {}",
                r.display(),
                config.rootfs.diff_ids.len(),
                manifest.layers.len()
            )));
        }

        // Camadas: baixa as que faltam; depois materializa o rootfs.
        let scope = format!("repository:{}:pull", r.repository);
        let total_layers = manifest.layers.len();
        let mut layers_downloaded = 0usize;
        for (i, layer) in manifest.layers.iter().enumerate() {
            let cached = self.store.has_blob(&layer.digest)
                && std::fs::metadata(self.store.blob_path(&layer.digest)).map(|m| m.len() == layer.size).unwrap_or(false);
            on_event(ProgressEvent::LayerStart {
                index: i,
                total: total_layers,
                digest: short_digest(&layer.digest),
                size: layer.size,
                cached,
            });
            if !cached {
                let mut progress = |done: u64, total: u64| {
                    on_event(ProgressEvent::LayerProgress { index: i, total: total_layers, downloaded: done, size: total });
                };
                self.download_blob(r, &layer.digest, layer.size, &scope, &mut progress)?;
                layers_downloaded += 1;
            }
            on_event(ProgressEvent::LayerDone { index: i, total: total_layers, digest: short_digest(&layer.digest) });
        }

        // Rootfs unido (se ainda não está no cache)
        let cache_dir = self.store.rootfs_cache_dir(&cfg_digest);
        if !cache_dir.is_dir() {
            let tmp = self.store.temp_path("rootfs");
            if tmp.exists() {
                let _ = std::fs::remove_dir_all(&tmp);
            }
            std::fs::create_dir_all(&tmp).map_err(|e| Error::io(&tmp, e))?;
            for (i, (layer, diff_id)) in manifest.layers.iter().zip(config.rootfs.diff_ids.iter()).enumerate() {
                on_event(ProgressEvent::Extracting { done: i, total: total_layers });
                let blob = self.store.blob_path(&layer.digest);
                let file = File::open(&blob).map_err(|e| Error::io(&blob, e))?;
                if let Err(e) = crate::layer::extract_layer(std::io::BufReader::new(file), &tmp, Some(diff_id)) {
                    let _ = std::fs::remove_dir_all(&tmp);
                    return Err(e);
                }
            }
            on_event(ProgressEvent::Extracting { done: total_layers, total: total_layers });
            match std::fs::rename(&tmp, &cache_dir) {
                Ok(()) => {}
                Err(_) if cache_dir.is_dir() => {
                    let _ = std::fs::remove_dir_all(&tmp);
                }
                Err(e) => {
                    let _ = std::fs::remove_dir_all(&tmp);
                    return Err(Error::io(&cache_dir, e));
                }
            }
        }

        // Registra a tag
        if let Some(tag) = &r.tag {
            self.store.set_tag(&r.name(), tag, &manifest_digest)?;
        }

        on_event(ProgressEvent::Done);
        Ok(PulledImage {
            reference: r.clone(),
            manifest_digest,
            config_digest: cfg_digest,
            manifest,
            config,
            layers_downloaded,
        })
    }

    /// Envia uma imagem local para o registro (camadas, config e manifesto).
    pub fn push(&self, r: &Reference, on_event: &mut dyn FnMut(ProgressEvent)) -> Result<Digest> {
        let manifest_digest = self.store.resolve(r)?;
        let (manifest, _) = self.store.load_manifest(&manifest_digest)?;
        let manifest_bytes = self.store.read_blob(&manifest_digest)?;
        let scope = format!("repository:{}:pull,push", r.repository);

        // lista de blobs a enviar: config primeiro, depois camadas
        let mut blobs: Vec<(Digest, u64, &'static str)> = Vec::new();
        blobs.push((manifest.config.digest.clone(), manifest.config.size, "config"));
        for l in &manifest.layers {
            blobs.push((l.digest.clone(), l.size, "camada"));
        }
        let total = blobs.len();
        for (i, (digest, size, what)) in blobs.iter().enumerate() {
            let exists = self.blob_exists(r, digest, &scope)?;
            if exists {
                continue;
            }
            on_event(ProgressEvent::Uploading { digest: short_digest(digest), size: *size, index: i + 1, total });
            self.upload_blob(r, digest, *size, &scope, *what)?;
        }

        // Manifesto
        let media_type = manifest.media_type.clone().unwrap_or_else(|| MEDIA_TYPE_OCI_MANIFEST.to_string());
        let url = format!("{}/v2/{}/manifests/{}", self.base_url(r), r.repository, r.reference_or_tag());
        let scope2 = scope.clone();
        let bytes_clone = manifest_bytes.clone();
        let mt_clone = media_type.clone();
        let resp = self.send_authed(r, &scope2, move |c| {
            c.put(&url)
                .header(CONTENT_TYPE, &mt_clone)
                .body(bytes_clone.clone())
                .timeout(Duration::from_secs(120))
        })?;
        let resp = Self::check_response(r, resp, &format!("envio do manifesto de {}", r.display()))?;
        let _ = resp;
        if let Some(tag) = &r.tag {
            self.store.set_tag(&r.name(), tag, &manifest_digest)?;
        }
        on_event(ProgressEvent::Done);
        Ok(manifest_digest)
    }

    fn blob_exists(&self, r: &Reference, digest: &Digest, scope: &str) -> Result<bool> {
        let url = format!("{}/v2/{}/blobs/{}", self.base_url(r), r.repository, digest.encoded());
        let scope_owned = scope.to_string();
        let resp = self.send_authed(r, &scope_owned, move |c| c.head(&url).timeout(Duration::from_secs(60)))?;
        let status = resp.status().as_u16();
        if status == 200 {
            return Ok(true);
        }
        if status == 404 {
            return Ok(false);
        }
        if status == 401 || status == 403 {
            return Err(Error::RegistryAuth { status, what: format!("blob {}", short_digest(digest)), hint: "sem permissão de envio neste repositório".into() });
        }
        Ok(false)
    }

    fn upload_blob(&self, r: &Reference, digest: &Digest, size: u64, scope: &str, what: &str) -> Result<()> {
        let source = self.store.blob_path(digest);
        let _ = source;
        // confere o blob local antes de enviar
        let bytes = self.store.read_blob(digest)?;
        if let Some(size) = if size > 0 { Some(size) } else { None } {
            if bytes.len() as u64 != size {
                return Err(Error::Corrupt(format!("blob local {what} {} tem tamanho errado", short_digest(digest))));
            }
        }

        let start_url = format!("{}/v2/{}/blobs/uploads/", self.base_url(r), r.repository);
        let scope_owned = scope.to_string();
        let resp = self.send_authed(r, &scope_owned, move |c| c.post(&start_url).header(CONTENT_LENGTH, "0").timeout(Duration::from_secs(60)))?;
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            return Self::check_response(r, resp, &format!("início do envio de {what}")).map(|_| ());
        }
        let location = resp
            .headers()
            .get(LOCATION)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string())
            .ok_or_else(|| Error::Registry("o registro não informou para onde enviar o blob (Location)".into()))?;
        let base = self.base_url(r);
        let mut upload_url = if location.starts_with("http://") || location.starts_with("https://") {
            location
        } else if location.starts_with('/') {
            format!("{base}{location}")
        } else {
            format!("{base}/{location}")
        };
        upload_url.push_str(if upload_url.contains('?') { "&digest=" } else { "?digest=" });
        upload_url.push_str(&digest.encoded());

        let scope_owned2 = scope.to_string();
        let upload_url2 = upload_url.clone();
        let data = bytes;
        let resp = self.send_authed(r, &scope_owned2, move |c| {
            c.put(&upload_url2)
                .header(CONTENT_TYPE, "application/octet-stream")
                .header(CONTENT_LENGTH, data.len().to_string())
                .body(data.clone())
                .timeout(Duration::from_secs(1800))
        })?;
        let status = resp.status();
        if !status.is_success() {
            return Self::check_response(r, resp, &format!("envio de {what} {}", short_digest(digest))).map(|_| ());
        }
        Ok(())
    }

    /// Confere se as credenciais guardadas para `registry` funcionam (GET /v2/).
    pub fn verify_login(&self, registry: &str) -> Result<()> {
        let r = Reference { registry: registry.to_string(), repository: "library/hello-world".into(), tag: Some("latest".into()), digest: None };
        // usa o desafio do /v2/ para obter um token com as credenciais
        let url = format!("{}/v2/", self.base_url(&r));
        let resp = self.http.get(&url).header(USER_AGENT, USER_AGENT_VALUE).timeout(Duration::from_secs(30)).send()
            .map_err(|e| Error::Network { host: r.api_host().to_string(), source: e })?;
        if resp.status().is_success() {
            return Ok(());
        }
        let challenge = parse_www_authenticate(resp.headers());
        match challenge {
            Some(Challenge::Bearer { realm, service, scope }) => {
                let creds = self.creds_for(&r.registry);
                self.fetch_token(&realm, service.as_deref(), scope.as_deref().unwrap_or(""), creds).map(|_| ())
            }
            Some(Challenge::Basic) => {
                let Some((user, pass)) = self.creds_for(&r.registry) else {
                    return Err(Error::RegistryAuth { status: 401, what: registry.to_string(), hint: "credenciais não encontradas".into() });
                };
                let basic = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"));
                let resp = self.http.get(&url).header(USER_AGENT, USER_AGENT_VALUE).header(AUTHORIZATION, format!("Basic {basic}")).send()
                    .map_err(|e| Error::Network { host: r.api_host().to_string(), source: e })?;
                if resp.status().is_success() { Ok(()) } else { Err(Error::RegistryAuth { status: resp.status().as_u16(), what: registry.to_string(), hint: "usuário ou senha recusados".into() }) }
            }
            None => Ok(()),
        }
    }

    /// Busca imagens no Docker Hub.
    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<SearchResult>> {
        let url = format!("https://hub.docker.com/v2/search/repositories/?query={}&page_size={limit}", urlencode(query));
        let resp = self.http.get(&url).header(USER_AGENT, USER_AGENT_VALUE).timeout(Duration::from_secs(30)).send()
            .map_err(|e| Error::Network { host: "hub.docker.com".into(), source: e })?;
        if !resp.status().is_success() {
            return Err(Error::Registry(format!("a busca no Docker Hub respondeu HTTP {}", resp.status().as_u16())));
        }
        let value: Value = resp.json().map_err(|e| Error::Registry(format!("resposta da busca inválida: {e}")))?;
        let mut out = Vec::new();
        for item in value.get("results").and_then(|v| v.as_array()).cloned().unwrap_or_default() {
            let name = item.get("repo_name").and_then(|v| v.as_str()).unwrap_or("").to_string();
            if name.is_empty() {
                continue;
            }
            out.push(SearchResult {
                name,
                description: item.get("short_description").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                stars: item.get("star_count").and_then(|v| v.as_u64()).unwrap_or(0),
                pulls: item.get("pull_count").and_then(|v| v.as_u64()).unwrap_or(0),
                official: item.get("is_official").and_then(|v| v.as_bool()).unwrap_or(false) || item.get("publisher").and_then(|v| v.get("name")).and_then(|v| v.as_str()) == Some("Docker"),
            });
        }
        Ok(out)
    }

    /// Informações de um repositório (para `inspect` remoto? não usado ainda).
    pub fn list_tags(&self, repository: &str) -> Result<Vec<String>> {
        let r = Reference::parse(&format!("{repository}:latest")).or_else(|_| {
            Ok::<Reference, Error>(Reference { registry: "docker.io".into(), repository: repository.to_string(), tag: Some("latest".into()), digest: None })
        })?;
        let url = format!("{}/v2/{}/tags/list?n=100", self.base_url(&r), r.repository);
        let scope = format!("repository:{}:pull", r.repository);
        let resp = self.send_authed(&r, &scope, move |c| c.get(&url).timeout(Duration::from_secs(60)))?;
        let resp = Self::check_response(&r, resp, "lista de tags")?;
        let value: Value = resp.json().map_err(|e| Error::Registry(format!("resposta inválida: {e}")))?;
        Ok(value
            .get("tags")
            .and_then(|t| t.as_array())
            .map(|a| a.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect())
            .unwrap_or_default())
    }
}

fn short_digest(d: &Digest) -> String {
    let h = d.hex();
    h[..h.len().min(12)].to_string()
}

fn short_text(s: &str) -> String {
    let t = s.trim().replace(['\n', '\r'], " ");
    if t.chars().count() > 160 {
        format!("{}…", t.chars().take(160).collect::<String>())
    } else {
        t
    }
}

/// Extrai a mensagem de erro padrão do registro: `{"errors":[{"message":"..."}]}`.
fn extract_registry_message(body: &str) -> String {
    if let Ok(v) = serde_json::from_str::<Value>(body) {
        if let Some(errs) = v.get("errors").and_then(|e| e.as_array()) {
            let msgs: Vec<String> = errs
                .iter()
                .filter_map(|e| e.get("message").and_then(|m| m.as_str()).map(|s| s.to_string()))
                .collect();
            if !msgs.is_empty() {
                return short_text(&msgs.join("; "));
            }
        }
    }
    String::new()
}

/// Lê `WWW-Authenticate` e devolve o desafio.
fn parse_www_authenticate(headers: &HeaderMap) -> Option<Challenge> {
    let raw = headers.get(WWW_AUTHENTICATE)?.to_str().ok()?;
    let trimmed = raw.trim();
    if trimmed.len() >= 5 && trimmed[..5].eq_ignore_ascii_case("basic") {
        return Some(Challenge::Basic);
    }
    let rest = if trimmed.len() >= 6 && trimmed[..6].eq_ignore_ascii_case("bearer") {
        &trimmed[6..]
    } else {
        return None;
    };
    let mut params: HashMap<String, String> = HashMap::new();
    // divide por vírgulas fora de aspas
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut parts = Vec::new();
    for ch in rest.chars() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                cur.push(ch);
            }
            ',' if !in_quotes => {
                parts.push(std::mem::take(&mut cur));
            }
            _ => cur.push(ch),
        }
    }
    parts.push(cur);
    for part in parts {
        if let Some((k, v)) = part.split_once('=') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().trim_matches('"').to_string();
            params.insert(key, val);
        }
    }
    let realm = params.remove("realm")?;
    Some(Challenge::Bearer {
        realm,
        service: params.remove("service"),
        scope: params.remove("scope"),
    })
}

fn urlencode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Timestamp atual em RFC 3339 (para configs de build).
pub fn now_rfc3339() -> String {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    let dt = chrono::DateTime::from_timestamp(now.as_secs() as i64, 0).unwrap_or_default();
    dt.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bearer_challenge() {
        let mut h = HeaderMap::new();
        h.insert(
            WWW_AUTHENTICATE,
            "Bearer realm=\"https://auth.docker.io/token\",service=\"registry.docker.io\",scope=\"repository:library/alpine:pull\"".parse().unwrap(),
        );
        match parse_www_authenticate(&h) {
            Some(Challenge::Bearer { realm, service, scope }) => {
                assert_eq!(realm, "https://auth.docker.io/token");
                assert_eq!(service.as_deref(), Some("registry.docker.io"));
                assert_eq!(scope.as_deref(), Some("repository:library/alpine:pull"));
            }
            _ => panic!("esperava Bearer"),
        }
    }

    #[test]
    fn parses_basic_challenge() {
        let mut h = HeaderMap::new();
        h.insert(WWW_AUTHENTICATE, "Basic realm=\"Registry\"".parse().unwrap());
        assert_eq!(parse_www_authenticate(&h), Some(Challenge::Basic));
    }

    #[test]
    fn extracts_registry_errors() {
        let body = r#"{"errors":[{"code":"UNAUTHORIZED","message":"authentication required","detail":null}]}"#;
        assert_eq!(extract_registry_message(body), "authentication required");
        assert_eq!(extract_registry_message("texto puro"), "");
    }

    #[test]
    fn short_digest_is_12_chars() {
        let d = Digest::sha256_bytes(b"x");
        assert_eq!(short_digest(&d).len(), 12);
    }
}
