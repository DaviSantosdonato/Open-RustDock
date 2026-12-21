//! Armazenamento local do RustDock (layout em `~/.rustdock`).
//!
//! ```text
//! ~/.rustdock/
//!   config.json                  credenciais de registro
//!   repositories.json            repositório -> tag -> digest do manifesto
//!   blobs/sha256/<hex>           conteúdo endereçado por digest (manifestos, configs, camadas .tar.gz)
//!   layers/<diff_id>/            camada descompactada (com os marcadores .wh. preservados)
//!   rootfs/<config_hex>/         rootfs unido de uma imagem, pronto para clonar
//!   containers/<id>/             cada contêiner: config.json, state.json, rootfs/, console.log
//!   volumes/<nome>/_data         volumes nomeados
//!   tmp/                         arquivos temporários (mesmo sistema de arquivos = rename atômico)
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};

use fs2::FileExt;
use rand::RngCore;
use serde::{Deserialize, Serialize};

use crate::auth::{default_home, AuthConfig};
use crate::digest::Digest;
use crate::error::{Error, Result};
use crate::oci::{ContainerConfig, ImageConfig, ImageManifest, ManifestOrIndex};
use crate::reference::Reference;

/// Gera um identificador de 64 hex (32 bytes aleatórios).
pub fn random_id() -> String {
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

pub fn random_hex(n_bytes: usize) -> String {
    let mut bytes = vec![0u8; n_bytes];
    rand::thread_rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

#[derive(Clone, Debug)]
pub struct Store {
    root: PathBuf,
}

/// Uma imagem como aparece em `rustdock images` (uma linha por tag).
#[derive(Clone, Debug, Serialize)]
pub struct ImageSummary {
    /// Nome canônico do repositório: `docker.io/library/alpine`.
    pub repository: String,
    /// Nome curto: `alpine`.
    pub name: String,
    pub tag: String,
    pub manifest_digest: String,
    /// ID da imagem (hex do config digest).
    pub id: String,
    pub size: u64,
    pub created: Option<String>,
    pub platform: Option<String>,
    pub layers: usize,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct GcReport {
    pub blobs_removed: usize,
    pub bytes_removed: u64,
    pub layers_removed: usize,
    pub rootfs_removed: usize,
}

impl Store {
    pub fn open_default() -> Result<Self> {
        Store::open(default_home())
    }

    pub fn open(root: impl Into<PathBuf>) -> Result<Self> {
        let root = root.into();
        let store = Store { root };
        for d in [
            store.root.clone(),
            store.blobs_dir(),
            store.layers_dir(),
            store.rootfs_dir(),
            store.containers_dir(),
            store.volumes_dir(),
            store.tmp_dir(),
        ] {
            std::fs::create_dir_all(&d).map_err(|e| Error::io(&d, e))?;
        }
        Ok(store)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn blobs_dir(&self) -> PathBuf {
        self.root.join("blobs").join("sha256")
    }
    pub fn layers_dir(&self) -> PathBuf {
        self.root.join("layers")
    }
    pub fn rootfs_dir(&self) -> PathBuf {
        self.root.join("rootfs")
    }
    pub fn containers_dir(&self) -> PathBuf {
        self.root.join("containers")
    }
    pub fn volumes_dir(&self) -> PathBuf {
        self.root.join("volumes")
    }
    pub fn networks_file(&self) -> PathBuf {
        self.root.join("networks.json")
    }
    pub fn tmp_dir(&self) -> PathBuf {
        self.root.join("tmp")
    }
    pub fn config_path(&self) -> PathBuf {
        self.root.join("config.json")
    }
    pub fn repositories_path(&self) -> PathBuf {
        self.root.join("repositories.json")
    }

    /// Cria um caminho temporário dentro de `tmp/` (mesmo volume, rename atômico).
    pub fn temp_path(&self, hint: &str) -> PathBuf {
        self.tmp_dir().join(format!("{hint}-{}", random_hex(8)))
    }

    // ---------- credenciais ----------

    pub fn load_auth(&self) -> Result<AuthConfig> {
        AuthConfig::load(&self.config_path())
    }

    pub fn save_auth(&self, cfg: &AuthConfig) -> Result<()> {
        cfg.save(&self.config_path())
    }

    // ---------- blobs ----------

    pub fn blob_path(&self, digest: &Digest) -> PathBuf {
        self.blobs_dir().join(digest.hex())
    }

    pub fn has_blob(&self, digest: &Digest) -> bool {
        self.blob_path(digest).is_file()
    }

    pub fn put_blob_bytes(&self, bytes: &[u8]) -> Result<Digest> {
        let digest = Digest::sha256_bytes(bytes);
        let path = self.blob_path(&digest);
        if path.is_file() {
            return Ok(digest);
        }
        write_atomic(&path, bytes)?;
        Ok(digest)
    }

    /// Confere que o blob existe e tem o tamanho esperado.
    pub fn verify_blob(&self, digest: &Digest, size: Option<u64>) -> Result<()> {
        let path = self.blob_path(digest);
        let meta = std::fs::metadata(&path).map_err(|_| Error::Corrupt(format!("blob ausente: {digest}")))?;
        if let Some(want) = size {
            if meta.len() != want {
                return Err(Error::Corrupt(format!(
                    "blob {digest} tem {} bytes, o manifesto diz {want}",
                    meta.len()
                )));
            }
        }
        Ok(())
    }

    pub fn read_blob(&self, digest: &Digest) -> Result<Vec<u8>> {
        let path = self.blob_path(digest);
        let bytes = std::fs::read(&path).map_err(|_| Error::Corrupt(format!("blob ausente: {digest}")))?;
        let actual = Digest::sha256_bytes(&bytes);
        if &actual != digest {
            return Err(Error::DigestMismatch {
                what: "blob local".into(),
                expected: digest.encoded(),
                actual: actual.encoded(),
            });
        }
        Ok(bytes)
    }

    /// Materializa (ou devolve do cache) o rootfs unido de uma imagem a partir
    /// dos blobs de camada já baixados. `rootfs/<config_hex>`.
    pub fn materialize_rootfs(&self, manifest: &ImageManifest, cfg: &ImageConfig) -> Result<PathBuf> {
        let cache = self.rootfs_cache_dir(&manifest.config.digest);
        if cache.is_dir() {
            return Ok(cache);
        }
        if cfg.rootfs.diff_ids.len() != manifest.layers.len() {
            return Err(Error::Corrupt(format!(
                "config diz {} camadas, manifesto lista {}",
                cfg.rootfs.diff_ids.len(),
                manifest.layers.len()
            )));
        }
        let tmp = self.temp_path("rootfs");
        if tmp.exists() {
            let _ = std::fs::remove_dir_all(&tmp);
        }
        std::fs::create_dir_all(&tmp).map_err(|e| Error::io(&tmp, e))?;
        for (layer, diff_id) in manifest.layers.iter().zip(cfg.rootfs.diff_ids.iter()) {
            let blob = self.blob_path(&layer.digest);
            let file = std::fs::File::open(&blob).map_err(|_| {
                let _ = std::fs::remove_dir_all(&tmp);
                Error::Corrupt(format!("camada ausente no store: {}", layer.digest))
            })?;
            if let Err(e) = crate::layer::extract_layer(std::io::BufReader::new(file), &tmp, Some(diff_id)) {
                let _ = std::fs::remove_dir_all(&tmp);
                return Err(e);
            }
        }
        match std::fs::rename(&tmp, &cache) {
            Ok(()) => Ok(cache),
            Err(_) if cache.is_dir() => {
                let _ = std::fs::remove_dir_all(&tmp);
                Ok(cache)
            }
            Err(e) => {
                let _ = std::fs::remove_dir_all(&tmp);
                Err(Error::io(&cache, e))
            }
        }
    }

    // ---------- camadas e rootfs ----------

    pub fn layer_dir(&self, diff_id: &Digest) -> PathBuf {
        self.layers_dir().join(diff_id.hex())
    }

    pub fn has_layer(&self, diff_id: &Digest) -> bool {
        self.layer_dir(diff_id).is_dir()
    }

    pub fn rootfs_cache_dir(&self, config_digest: &Digest) -> PathBuf {
        self.rootfs_dir().join(config_digest.hex())
    }

    // ---------- repositórios (tags) ----------

    pub fn load_repositories(&self) -> Result<BTreeMap<String, BTreeMap<String, Digest>>> {
        let path = self.repositories_path();
        match std::fs::read(&path) {
            Ok(bytes) if !bytes.is_empty() => {
                let map: BTreeMap<String, BTreeMap<String, Digest>> = serde_json::from_slice(&bytes)
                    .map_err(|e| Error::Corrupt(format!("repositories.json inválido: {e}")))?;
                Ok(map)
            }
            Ok(_) => Ok(BTreeMap::new()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(e) => Err(Error::io(&path, e)),
        }
    }

    fn with_lock<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        let lock_path = self.root.join("repositories.lock");
        let lock_file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|e| Error::io(&lock_path, e))?;
        lock_file.lock_exclusive().map_err(|e| Error::io(&lock_path, e))?;
        let result = f();
        let _ = lock_file.unlock();
        result
    }

    fn save_repositories(&self, map: &BTreeMap<String, BTreeMap<String, Digest>>) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(map)?;
        write_atomic(&self.repositories_path(), &bytes)
    }

    pub fn set_tag(&self, repo: &str, tag: &str, digest: &Digest) -> Result<()> {
        self.with_lock(|| {
            let mut map = self.load_repositories()?;
            map.entry(repo.to_string()).or_default().insert(tag.to_string(), digest.clone());
            self.save_repositories(&map)
        })
    }

    /// Remove uma tag. Devolve `true` se ela existia.
    pub fn remove_tag(&self, repo: &str, tag: &str) -> Result<bool> {
        self.with_lock(|| {
            let mut map = self.load_repositories()?;
            let mut removed = false;
            if let Some(tags) = map.get_mut(repo) {
                removed = tags.remove(tag).is_some();
                if tags.is_empty() {
                    map.remove(repo);
                }
            }
            if removed {
                self.save_repositories(&map)?;
            }
            Ok(removed)
        })
    }

    /// Resolve uma referência (tag ou digest) para o digest do manifesto.
    pub fn resolve(&self, reference: &Reference) -> Result<Digest> {
        let repos = self.load_repositories()?;
        let name = reference.name();
        let tags = repos
            .get(&name)
            .ok_or_else(|| Error::ImageNotFound(reference.display()))?;
        if let Some(d) = &reference.digest {
            if tags.values().any(|v| v == d) || self.has_blob(d) {
                return Ok(d.clone());
            }
            return Err(Error::ImageNotFound(format!("{}@{}", reference.display(), d)));
        }
        let tag = reference.tag.as_deref().unwrap_or("latest");
        tags.get(tag)
            .cloned()
            .ok_or_else(|| Error::TagNotFound(format!("{}:{tag}", reference.short_name())))
    }

    /// Todas as tags como `(referência, digest do manifesto)`.
    pub fn all_tags(&self) -> Result<Vec<(Reference, Digest)>> {
        let repos = self.load_repositories()?;
        let mut out = Vec::new();
        for (repo, tags) in repos {
            let (registry, repository) = match repo.split_once('/') {
                Some((a, b)) => (a.to_string(), b.to_string()),
                None => ("docker.io".to_string(), repo.clone()),
            };
            for (tag, digest) in tags {
                out.push((
                    Reference { registry: registry.clone(), repository: repository.clone(), tag: Some(tag), digest: None },
                    digest,
                ));
            }
        }
        Ok(out)
    }

    /// Carrega o manifesto de uma imagem local a partir do digest do manifesto.
    pub fn load_manifest(&self, digest: &Digest) -> Result<(ImageManifest, String)> {
        let bytes = self.read_blob(digest)?;
        let mt = serde_json::from_slice::<serde_json::Value>(&bytes)
            .ok()
            .and_then(|v| v.get("mediaType").and_then(|m| m.as_str()).map(|s| s.to_string()));
        match crate::oci::parse_manifest_or_index(&bytes, mt.as_deref())? {
            ManifestOrIndex::Manifest(m) => Ok((m, digest.encoded())),
            ManifestOrIndex::Index(_) => Err(Error::UnsupportedImageFormat(
                "esperava um manifesto de imagem, veio um índice multi-arquitetura".into(),
            )),
        }
    }

    pub fn load_image_config(&self, config_digest: &Digest) -> Result<ImageConfig> {
        let bytes = self.read_blob(config_digest)?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    /// Lê a configuração de uma imagem a partir do digest do manifesto.
    pub fn load_config_for_manifest(&self, manifest_digest: &Digest) -> Result<(ImageManifest, ImageConfig)> {
        let (manifest, _) = self.load_manifest(manifest_digest)?;
        let cfg = self.load_image_config(&manifest.config.digest)?;
        Ok((manifest, cfg))
    }

    pub fn list_images(&self) -> Result<Vec<ImageSummary>> {
        let mut out = Vec::new();
        for (reference, digest) in self.all_tags()? {
            let summary = match self.summarize(&reference, &digest) {
                Ok(s) => s,
                Err(_) => continue,
            };
            out.push(summary);
        }
        out.sort_by(|a, b| a.name.cmp(&b.name).then(a.tag.cmp(&b.tag)));
        Ok(out)
    }

    pub fn summarize(&self, reference: &Reference, manifest_digest: &Digest) -> Result<ImageSummary> {
        let (manifest, cfg) = self.load_config_for_manifest(manifest_digest)?;
        let size = manifest.config.size + manifest.layers.iter().map(|l| l.size).sum::<u64>();
        let platform = match (&cfg.os, &cfg.architecture) {
            (Some(os), Some(arch)) => Some(format!("{os}/{arch}")),
            _ => None,
        };
        Ok(ImageSummary {
            repository: reference.name(),
            name: reference.short_name(),
            tag: reference.tag.clone().unwrap_or_else(|| "<none>".into()),
            manifest_digest: manifest_digest.encoded(),
            id: manifest.config.digest.hex().to_string(),
            size,
            created: cfg.created.clone().or_else(|| cfg.history.iter().rev().find_map(|h| h.created.clone())),
            platform,
            layers: manifest.layers.len(),
        })
    }

    /// Resumo de uma imagem por ID (config digest), com todas as suas tags.
    pub fn images_by_id(&self, id_hex: &str) -> Result<Vec<ImageSummary>> {
        let id = id_hex.strip_prefix("sha256:").unwrap_or(id_hex);
        Ok(self
            .list_images()?
            .into_iter()
            .filter(|s| s.id == id)
            .collect())
    }

    // ---------- limpeza (system prune) ----------

    /// Remove blobs, camadas e rootfs que nenhuma tag usa mais.
    pub fn gc_unused(&self) -> Result<GcReport> {
        let mut report = GcReport::default();
        let repos = self.load_repositories()?;

        let mut keep_blobs: BTreeSet<String> = BTreeSet::new();
        let mut keep_layers: BTreeSet<String> = BTreeSet::new();
        let mut keep_rootfs: BTreeSet<String> = BTreeSet::new();

        for tags in repos.values() {
            for manifest_digest in tags.values() {
                keep_blobs.insert(manifest_digest.hex().to_string());
                if let Ok((manifest, _)) = self.load_config_for_manifest(manifest_digest) {
                    keep_blobs.insert(manifest.config.digest.hex().to_string());
                    if let Ok(cfg) = self.load_image_config(&manifest.config.digest) {
                        for d in &cfg.rootfs.diff_ids {
                            keep_layers.insert(d.hex().to_string());
                        }
                    }
                    for layer in &manifest.layers {
                        keep_blobs.insert(layer.digest.hex().to_string());
                    }
                    keep_rootfs.insert(manifest.config.digest.hex().to_string());
                }
            }
        }

        // Camadas referenciadas por containers em construção não são apagadas:
        // contêineres já criados têm rootfs próprio e não dependem destes blobs.
        if let Ok(entries) = std::fs::read_dir(self.blobs_dir()) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if !keep_blobs.contains(&name) && entry.path().is_file() {
                    let len = entry.metadata().map(|m| m.len()).unwrap_or(0);
                    if std::fs::remove_file(entry.path()).is_ok() {
                        report.blobs_removed += 1;
                        report.bytes_removed += len;
                    }
                }
            }
        }
        if let Ok(entries) = std::fs::read_dir(self.layers_dir()) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if !keep_layers.contains(&name) && entry.path().is_dir() {
                    if std::fs::remove_dir_all(entry.path()).is_ok() {
                        report.layers_removed += 1;
                    }
                }
            }
        }
        if let Ok(entries) = std::fs::read_dir(self.rootfs_dir()) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if !keep_rootfs.contains(&name) && entry.path().is_dir() {
                    if std::fs::remove_dir_all(entry.path()).is_ok() {
                        report.rootfs_removed += 1;
                    }
                }
            }
        }
        Ok(report)
    }

    /// Tamanho em bytes de um diretório (ou arquivo), sem seguir links simbólicos.
    pub fn dir_size(path: &Path) -> u64 {
        let Ok(meta) = std::fs::symlink_metadata(path) else { return 0 };
        if meta.is_file() {
            return meta.len();
        }
        if !meta.is_dir() {
            return 0;
        }
        let mut total = 0;
        if let Ok(entries) = std::fs::read_dir(path) {
            for e in entries.flatten() {
                total += Store::dir_size(&e.path());
            }
        }
        total
    }

    pub fn disk_usage(&self) -> DiskUsage {
        DiskUsage {
            images_bytes: Store::dir_size(&self.root.join("blobs")) + Store::dir_size(&self.rootfs_dir()) + Store::dir_size(&self.layers_dir()),
            containers_bytes: Store::dir_size(&self.containers_dir()),
            volumes_bytes: Store::dir_size(&self.volumes_dir()),
            blobs_bytes: Store::dir_size(&self.root.join("blobs")),
            layers_bytes: Store::dir_size(&self.layers_dir()),
            rootfs_cache_bytes: Store::dir_size(&self.rootfs_dir()),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct DiskUsage {
    pub images_bytes: u64,
    pub containers_bytes: u64,
    pub volumes_bytes: u64,
    pub blobs_bytes: u64,
    pub layers_bytes: u64,
    pub rootfs_cache_bytes: u64,
}

/// Escreve um arquivo de forma atômica (temporário + rename).
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| Error::io(parent, e))?;
    }
    let tmp = path.with_file_name(format!(
        ".{}.tmp-{}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("file"),
        random_hex(4)
    ));
    {
        let mut f = std::fs::File::create(&tmp).map_err(|e| Error::io(&tmp, e))?;
        f.write_all(bytes).map_err(|e| Error::io(&tmp, e))?;
        f.sync_all().ok();
    }
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        Error::io(path, e)
    })
}

/// Configuração mínima para criar uma imagem local (usada pelo build e testes).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LocalImageSpec {
    pub config: ImageConfig,
    #[serde(default)]
    pub container: ContainerConfig,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_store(name: &str) -> (Store, PathBuf) {
        let dir = std::env::temp_dir().join(format!("rd-store-{name}-{}", random_hex(4)));
        let store = Store::open(&dir).unwrap();
        (store, dir)
    }

    #[test]
    fn stores_and_verifies_blobs() {
        let (store, dir) = tmp_store("blobs");
        let d = store.put_blob_bytes(b"ola mundo").unwrap();
        assert!(store.has_blob(&d));
        assert_eq!(store.read_blob(&d).unwrap(), b"ola mundo");
        store.verify_blob(&d, Some(9)).unwrap();
        assert!(store.verify_blob(&d, Some(10)).is_err());
        // corrompe de propósito
        std::fs::write(store.blob_path(&d), b"outra coisa").unwrap();
        assert!(store.read_blob(&d).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tags_roundtrip() {
        let (store, dir) = tmp_store("tags");
        let d = store.put_blob_bytes(b"manifest").unwrap();
        store.set_tag("docker.io/library/x", "latest", &d).unwrap();
        let r = Reference::parse("x").unwrap();
        assert_eq!(store.resolve(&r).unwrap(), d);
        assert_eq!(store.all_tags().unwrap().len(), 1);
        assert!(store.remove_tag("docker.io/library/x", "latest").unwrap());
        assert!(!store.remove_tag("docker.io/library/x", "latest").unwrap());
        assert!(store.resolve(&r).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
