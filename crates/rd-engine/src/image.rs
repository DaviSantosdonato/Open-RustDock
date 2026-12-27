//! Imagens no computador: achar, baixar, dar nome, inspecionar e remover.

use std::collections::BTreeSet;
use std::path::PathBuf;

use rd_core::error::{Error, Result};
use rd_core::oci::{ImageConfig, ImageManifest};
use rd_core::reference::Reference;
use rd_core::registry::{ProgressEvent, PulledImage};
use rd_core::store::ImageSummary;
use rd_core::{Digest, Platform};
use serde::Serialize;
use serde_json::{json, Value};

use crate::Engine;

/// Quando baixar a imagem antes de usar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PullPolicy {
    Missing,
    Always,
    Never,
}

/// Uma imagem pronta para virar contêiner.
#[derive(Clone, Debug)]
pub struct ResolvedImage {
    pub reference: Reference,
    pub manifest_digest: Digest,
    pub image_id: String,
    pub manifest: ImageManifest,
    pub config: ImageConfig,
    pub rootfs: PathBuf,
}

#[derive(Clone, Debug, Serialize)]
pub struct HistoryRow {
    pub created: Option<String>,
    pub created_by: String,
    pub comment: String,
    pub empty: bool,
    pub size: Option<u64>,
}

fn short(id: &str) -> &str {
    id.get(..12).unwrap_or(id)
}

fn wanted(platform: Option<&str>) -> Result<Platform> {
    platform.map_or_else(|| Ok(Platform::host()), Platform::parse)
}

impl Engine {
    pub fn list_images(&self) -> Result<Vec<ImageSummary>> {
        self.store.list_images()
    }

    /// Baixa. O que já estiver no computador é aproveitado.
    pub fn pull(&self, image: &str, platform: Option<&str>, on_event: &mut dyn FnMut(ProgressEvent)) -> Result<PulledImage> {
        self.registry.pull(&Reference::parse(image)?, &wanted(platform)?, on_event)
    }

    pub fn push(&self, image: &str, on_event: &mut dyn FnMut(ProgressEvent)) -> Result<Digest> {
        self.registry.push(&Reference::parse(image)?, on_event)
    }

    /// Imagens cujo ID começa com `key`: todas as etiquetas da mesma imagem.
    fn images_with_id(&self, key: &str) -> Result<Vec<ImageSummary>> {
        let id = key.strip_prefix("sha256:").unwrap_or(key).to_ascii_lowercase();
        if id.len() < 4 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(Vec::new());
        }
        let found: Vec<_> = self.list_images()?.into_iter().filter(|s| s.id.starts_with(&id)).collect();
        if found.iter().any(|s| s.id != found[0].id) {
            return Err(Error::other(format!("mais de uma imagem começa com {key}; escreva mais do ID")));
        }
        Ok(found)
    }

    /// Acha pelo nome ou pelo começo do ID.
    fn find_image(&self, key: &str) -> Result<(Reference, Digest)> {
        if let Ok(reference) = Reference::parse(key) {
            if let Ok(digest) = self.store.resolve(&reference) {
                return Ok((reference, digest));
            }
        }
        let first = self.images_with_id(key)?.into_iter().next().ok_or_else(|| Error::ImageNotFound(key.to_string()))?;
        Ok((Reference::parse(&first.repository)?.with_tag(&first.tag), first.manifest_digest.parse()?))
    }

    /// A imagem pronta para uso, baixando se a política mandar.
    pub fn ensure_image(
        &self,
        key: &str,
        platform: Option<&str>,
        policy: PullPolicy,
        on_event: Option<&mut dyn FnMut(ProgressEvent)>,
    ) -> Result<ResolvedImage> {
        let right_kind = |digest: &Digest| -> Result<bool> {
            let Some(platform) = platform else { return Ok(true) };
            let (_, cfg) = self.store.load_config_for_manifest(digest)?;
            let (os, arch) = (cfg.os.unwrap_or_default(), cfg.architecture.unwrap_or_default());
            Ok(Platform::parse(platform)?.matches(&os, &arch, cfg.variant.as_deref()))
        };
        let local = match policy {
            PullPolicy::Always => None,
            _ => self.find_image(key).ok(),
        };
        let (reference, manifest_digest) = match local {
            Some((r, d)) if right_kind(&d)? => (r, d),
            _ if policy == PullPolicy::Never => return Err(Error::ImageNotFound(key.to_string())),
            _ => {
                self.pull(key, platform, on_event.unwrap_or(&mut |_| {}))?;
                self.find_image(key)?
            }
        };
        let (manifest, config) = self.store.load_config_for_manifest(&manifest_digest)?;
        let rootfs = self.store.materialize_rootfs(&manifest, &config)?;
        Ok(ResolvedImage { image_id: manifest.config.digest.hex().to_string(), reference, manifest_digest, manifest, config, rootfs })
    }

    /// Tira a etiqueta e, se era a última, a imagem. Devolve o que foi feito.
    pub fn remove_image(&self, key: &str, force: bool) -> Result<Vec<String>> {
        let (reference, digest) = self.find_image(key)?;
        let id = self.store.load_manifest(&digest)?.0.config.digest.hex().to_string();
        let tags: Vec<ImageSummary> = self.list_images()?.into_iter().filter(|s| s.id == id).collect();
        // Pelo nome sai só aquela etiqueta; pelo ID ou digest, a imagem toda.
        let by_name = Reference::parse(key).is_ok_and(|r| r == reference && r.digest.is_none());
        let (go, stay): (Vec<_>, Vec<_>) = tags
            .into_iter()
            .partition(|s| !by_name || (s.repository == reference.name() && Some(&s.tag) == reference.tag.as_ref()));

        if stay.is_empty() && !force {
            let users: Vec<String> = self.list_containers(true)?.into_iter().filter(|c| c.config.image_id == id).map(|c| c.config.name).collect();
            if !users.is_empty() {
                return Err(Error::other(format!(
                    "a imagem está em uso por: {} (use -f para remover mesmo assim)",
                    users.join(", ")
                )));
            }
        }
        let mut done = Vec::new();
        for s in &go {
            if self.store.remove_tag(&s.repository, &s.tag)? {
                done.push(format!("etiqueta removida: {}:{}", s.name, s.tag));
            }
        }
        if stay.is_empty() {
            self.store.gc_unused(self.images_in_use()?)?;
            done.push(format!("imagem removida: {}", short(&id)));
        }
        Ok(done)
    }

    /// IDs das imagens que servem de base para algum contêiner.
    pub(crate) fn images_in_use(&self) -> Result<BTreeSet<String>> {
        Ok(self.list_containers(true)?.into_iter().map(|c| c.config.image_id).collect())
    }

    pub fn tag_image(&self, source: &str, target: &str) -> Result<()> {
        let (_, digest) = self.find_image(source)?;
        let target = Reference::parse(target)?;
        match (&target.tag, &target.digest) {
            (Some(tag), None) => self.store.set_tag(&target.name(), tag, &digest),
            _ => Err(Error::other("o nome novo não pode ter @sha256")),
        }
    }

    /// Tudo sobre a imagem, com os mesmos nomes de campo do Docker.
    pub fn inspect_image(&self, key: &str) -> Result<Value> {
        let (reference, digest) = self.find_image(key)?;
        let (manifest, config) = self.store.load_config_for_manifest(&digest)?;
        let summary = self.store.summarize(&reference, &digest)?;
        let same = self.list_images()?.into_iter().filter(|s| s.id == summary.id);
        let tags: Vec<String> = same.map(|s| format!("{}:{}", s.name, s.tag)).collect();
        Ok(json!({
            "Id": format!("sha256:{}", summary.id),
            "RepoTags": tags,
            "RepoDigests": [format!("{}@{digest}", reference.name())],
            "Created": summary.created,
            "Size": summary.size,
            "Architecture": config.architecture,
            "Os": config.os,
            "Variant": config.variant,
            "Author": config.author,
            "Config": config.config,
            "Env": config.env(),
            "Cmd": config.cmd(),
            "Entrypoint": config.entrypoint(),
            "WorkingDir": config.working_dir(),
            "User": config.user(),
            "Labels": config.config.labels.clone().unwrap_or_default(),
            "ExposedPorts": config.config.exposed_ports.clone().unwrap_or_default(),
            "Volumes": config.config.volumes.clone().unwrap_or_default(),
            "RootFS": {"Type": config.rootfs.fs_type, "Layers": config.rootfs.diff_ids},
            "Layers": manifest.layers.iter().map(|l| l.digest.encoded()).collect::<Vec<_>>(),
            "History": config.history,
            "ManifestDigest": digest.encoded(),
        }))
    }

    /// Como a imagem foi feita, do passo mais novo ao mais antigo.
    pub fn image_history(&self, key: &str) -> Result<Vec<HistoryRow>> {
        let (_, digest) = self.find_image(key)?;
        let (manifest, config) = self.store.load_config_for_manifest(&digest)?;
        let mut sizes = manifest.layers.iter().map(|l| l.size);
        let mut rows: Vec<HistoryRow> = config
            .history
            .into_iter()
            .map(|h| HistoryRow {
                size: if h.empty_layer { None } else { sizes.next() },
                created: h.created,
                created_by: h.created_by.unwrap_or_default(),
                comment: h.comment.unwrap_or_default(),
                empty: h.empty_layer,
            })
            .collect();
        rows.reverse();
        Ok(rows)
    }
}
