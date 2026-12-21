//! O motor: imagens, credenciais, informações do sistema e limpeza.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use rd_core::error::{Error, Result};
use rd_core::oci::{ImageConfig, ImageManifest};
use rd_core::registry::{ProgressEvent, PulledImage, SearchResult};
use rd_core::reference::Reference;
use rd_core::store::{GcReport, ImageSummary, Store};
use rd_core::registry::RegistryClient;
use rd_core::{Digest, Platform};
use serde::Serialize;
use serde_json::{json, Value};

use crate::container::{ContainerConfig, ContainerRecord};
use crate::runtime;
use crate::util::friendly_time;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PullPolicy {
    Missing,
    Always,
    Never,
}

pub struct Engine {
    pub store: Store,
    pub registry: RegistryClient,
}

/// Imagem resolvida e pronta para criar contêiner ou rodar build.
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

#[derive(Clone, Debug, Serialize)]
pub struct EngineInfo {
    pub version: String,
    pub commit: String,
    pub os: String,
    pub arch: String,
    pub kernel: String,
    pub store: String,
    pub runtime: String,
    pub rootless: bool,
    pub cgroup: String,
    pub containers_running: usize,
    pub containers_total: usize,
    pub images: usize,
    pub volumes: usize,
    pub networks: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct DfImage {
    pub repository: String,
    pub tag: String,
    pub id: String,
    pub size: u64,
    pub shared: u64,
    pub unique: u64,
    pub containers: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct DfContainer {
    pub name: String,
    pub id: String,
    pub size: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct DfVolume {
    pub name: String,
    pub size: u64,
    pub in_use: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct SystemDf {
    pub images: Vec<DfImage>,
    pub containers: Vec<DfContainer>,
    pub volumes: Vec<DfVolume>,
    pub total_bytes: u64,
}

#[derive(Clone, Debug, Serialize, Default)]
pub struct PruneReport {
    pub containers_removed: usize,
    pub images_removed: usize,
    pub volumes_removed: usize,
    pub blobs_removed: usize,
    pub bytes_reclaimed: u64,
}

impl Engine {
    pub fn open() -> Result<Self> {
        let store = Store::open_default()?;
        let registry = RegistryClient::new(store.clone())?;
        Ok(Engine { store, registry })
    }

    pub fn open_at(root: impl Into<PathBuf>) -> Result<Self> {
        let store = Store::open(root)?;
        let registry = RegistryClient::new(store.clone())?;
        Ok(Engine { store, registry })
    }

    // ------------------------------------------------------------------
    // Credenciais e busca
    // ------------------------------------------------------------------

    /// Guarda as credenciais e confere com o registro quando possível.
    pub fn login(&self, registry: &str, user: &str, pass: &str) -> Result<()> {
        let mut cfg = self.store.load_auth()?;
        cfg.set(registry, user, pass);
        self.store.save_auth(&cfg)?;
        // cliente novo para pegar as credenciais recém-gravadas
        let client = RegistryClient::new(self.store.clone())?;
        match client.verify_login(registry) {
            Ok(()) => Ok(()),
            Err(e) => {
                // credenciais inválidas: desfaz para não deixar lixo
                let mut cfg = self.store.load_auth()?;
                cfg.remove(registry);
                let _ = self.store.save_auth(&cfg);
                Err(e)
            }
        }
    }

    pub fn logout(&self, registry: &str) -> Result<bool> {
        let mut cfg = self.store.load_auth()?;
        let removed = cfg.remove(registry);
        self.store.save_auth(&cfg)?;
        Ok(removed)
    }

    pub fn search(&self, query: &str) -> Result<Vec<SearchResult>> {
        self.registry.search(query, 25)
    }

    // ------------------------------------------------------------------
    // Imagens
    // ------------------------------------------------------------------

    /// Baixa uma imagem (sempre consulta o registro; camadas em cache são reaproveitadas).
    pub fn pull(&self, reference: &str, platform: Option<&str>, on_event: &mut dyn FnMut(ProgressEvent)) -> Result<PulledImage> {
        let r = Reference::parse(reference)?;
        let plat = match platform {
            Some(p) => Platform::parse(p)?,
            None => Platform::host(),
        };
        self.registry.pull(&r, &plat, on_event)
    }

    pub fn push(&self, reference: &str, on_event: &mut dyn FnMut(ProgressEvent)) -> Result<Digest> {
        let r = Reference::parse(reference)?;
        self.registry.push(&r, on_event)
    }

    /// Resolve a imagem local (por referência ou prefixo de ID).
    fn find_local_summary(&self, spec: &str) -> Result<ImageSummary> {
        if let Ok(r) = Reference::parse(spec) {
            if let Ok(digest) = self.store.resolve(&r) {
                if let Ok(s) = self.store.summarize(&r, &digest) {
                    return Ok(s);
                }
            }
        }
        // por ID (prefixo de 4+ caracteres)
        let key = spec.strip_prefix("sha256:").unwrap_or(spec).to_ascii_lowercase();
        if key.len() >= 4 && key.chars().all(|c| c.is_ascii_hexdigit()) {
            let matches: Vec<ImageSummary> = self
                .store
                .list_images()?
                .into_iter()
                .filter(|s| s.id.starts_with(&key))
                .collect();
            let ids: BTreeSet<&str> = matches.iter().map(|s| s.id.as_str()).collect();
            if ids.len() == 1 {
                return Ok(matches.into_iter().next().unwrap());
            }
            if ids.len() > 1 {
                return Err(Error::other(format!("ID de imagem ambíguo: {spec}")));
            }
        }
        Err(Error::ImageNotFound(spec.to_string()))
    }

    /// Garante que a imagem está local (baixando conforme a política) e devolve tudo pronto.
    pub fn ensure_image(
        &self,
        spec: &str,
        platform: Option<&str>,
        policy: PullPolicy,
        mut on_event: Option<&mut dyn FnMut(ProgressEvent)>,
    ) -> Result<ResolvedImage> {
        // Caminho rápido: referência local.
        let parsed = Reference::parse(spec);
        let local_ref = match &parsed {
            Ok(r) => self.store.resolve(r).ok().map(|d| (r.clone(), d)),
            Err(_) => None,
        };

        let need_pull = match policy {
            PullPolicy::Always => true,
            PullPolicy::Missing => local_ref.is_none(),
            PullPolicy::Never => false,
        };
        if need_pull {
            let r = parsed.map_err(|_| Error::ImageNotFound(spec.to_string()))?;
            let plat = match platform {
                Some(p) => Platform::parse(p)?,
                None => Platform::host(),
            };
            let mut sink = |_: ProgressEvent| {};
            let cb: &mut dyn FnMut(ProgressEvent) = match on_event.as_mut() {
                Some(f) => &mut **f,
                None => &mut sink,
            };
            self.registry.pull(&r, &plat, cb)?;
        }

        // Resolve referência local (ou por ID, quando permitido).
        let (reference, digest) = if let Ok(r) = Reference::parse(spec) {
            if let Ok(d) = self.store.resolve(&r) {
                (r, d)
            } else if policy == PullPolicy::Never {
                // pode ser um ID de imagem
                let s = self.find_local_summary(spec)?;
                let r = Reference::parse(&format!("{}:{}", s.repository, s.tag))?;
                let d = self.store.resolve(&r)?;
                (r, d)
            } else {
                return Err(Error::TagNotFound(format!("{spec}")));
            }
        } else {
            let s = self.find_local_summary(spec)?;
            let r = Reference::parse(&format!("{}:{}", s.repository, s.tag))?;
            let d = self.store.resolve(&r)?;
            (r, d)
        };

        let (manifest, config) = self.store.load_config_for_manifest(&digest)?;
        let rootfs = self.store.materialize_rootfs(&manifest, &config)?;
        Ok(ResolvedImage {
            reference,
            manifest_digest: digest,
            image_id: manifest.config.digest.hex().to_string(),
            manifest,
            config,
            rootfs,
        })
    }

    pub fn list_images(&self) -> Result<Vec<ImageSummary>> {
        self.store.list_images()
    }

    /// Remove imagem por referência (tag) ou ID. Devolve mensagens do que aconteceu.
    pub fn remove_image(&self, spec: &str, force: bool) -> Result<Vec<String>> {
        let mut messages = Vec::new();
        let containers = self.list_containers(true)?;
        let mut tags_to_remove: Vec<(Reference, Digest)> = Vec::new();
        let mut target_id: Option<String> = None;
        let mut target_manifest: Option<Digest> = None;

        // 1) tenta como referência (tag ou digest)
        if let Ok(r) = Reference::parse(spec) {
            if let Ok(digest) = self.store.resolve(&r) {
                let (manifest, _) = self.store.load_config_for_manifest(&digest)?;
                target_id = Some(manifest.config.digest.hex().to_string());
                target_manifest = Some(digest.clone());
                let all = self.store.all_tags()?;
                if r.tag.is_some() && r.digest.is_none() && !force {
                    tags_to_remove.push((r.clone(), digest));
                } else {
                    for (tref, tdigest) in all {
                        if tdigest == digest || tref.name() == r.name() {
                            let (m, _) = self.store.load_config_for_manifest(&tdigest)?;
                            if m.config.digest.hex().to_string() == target_id.clone().unwrap() {
                                tags_to_remove.push((tref, tdigest));
                            }
                        }
                    }
                }
            }
        }
        // 2) se não achou, tenta por ID (prefixo)
        if target_id.is_none() {
            let key = spec.strip_prefix("sha256:").unwrap_or(spec).to_ascii_lowercase();
            if key.len() >= 4 && key.chars().all(|c| c.is_ascii_hexdigit()) {
                let matches: Vec<ImageSummary> = self.list_images()?.into_iter().filter(|s| s.id.starts_with(&key)).collect();
                let ids: BTreeSet<String> = matches.iter().map(|s| s.id.clone()).collect();
                if ids.len() > 1 {
                    return Err(Error::other(format!("ID de imagem ambíguo: {spec}")));
                }
                if let Some(summary) = matches.first() {
                    target_id = Some(summary.id.clone());
                    for s in &matches {
                        if let Ok(r) = Reference::parse(&format!("{}:{}", s.repository, s.tag)) {
                            if let Ok(d) = self.store.resolve(&r) {
                                tags_to_remove.push((r, d));
                            }
                        }
                    }
                }
            }
        }
        let Some(image_id) = target_id else {
            return Err(Error::ImageNotFound(spec.to_string()));
        };
        let _ = target_manifest;

        // 3) confere se algum contêiner usa a imagem
        let users: Vec<String> = containers
            .iter()
            .filter(|c| c.config.image_id == image_id)
            .map(|c| c.config.name.clone())
            .collect();
        if !users.is_empty() && !force {
            return Err(Error::other(format!(
                "a imagem está em uso pelos contêineres: {} (use -f para remover mesmo assim)",
                users.join(", ")
            )));
        }

        if tags_to_remove.is_empty() && !force {
            return Err(Error::other(format!("nenhuma tag aponta para a imagem {spec}")));
        }
        for (tref, _) in &tags_to_remove {
            let tag = tref.tag.clone().unwrap_or_else(|| "latest".into());
            if self.store.remove_tag(&tref.name(), &tag)? {
                messages.push(format!("tag removida: {}:{}", tref.short_name(), tag));
            }
        }
        // Se sobrou alguma tag apontando para a mesma imagem, avisa.
        let still_tagged = self.list_images()?.iter().any(|s| s.id == image_id);
        if still_tagged && !messages.is_empty() {
            messages.push(format!("a imagem {} ainda tem outras tags (veja `rustdock images`)", &image_id[..12]));
        } else if !still_tagged {
            messages.push(format!("imagem {} removida do catálogo (os blobs são limpos no `rustdock system prune`)", &image_id[..12]));
            // limpa agora o que ficou órfão (barato e mantém o disco em ordem)
            let _ = self.store.gc_unused();
        }
        let _ = target_id;
        Ok(messages)
    }

    pub fn tag_image(&self, src: &str, dst: &str) -> Result<()> {
        let digest = match Reference::parse(src) {
            Ok(r) => match self.store.resolve(&r) {
                Ok(d) => d,
                Err(_) => {
                    let s = self.find_local_summary(src)?;
                    let rr = Reference::parse(&format!("{}:{}", s.repository, s.tag))?;
                    self.store.resolve(&rr)?
                }
            },
            Err(_) => {
                let s = self.find_local_summary(src)?;
                let rr = Reference::parse(&format!("{}:{}", s.repository, s.tag))?;
                self.store.resolve(&rr)?
            }
        };
        let dst_ref = Reference::parse(dst)?;
        if dst_ref.tag.is_none() {
            return Err(Error::other("a referência de destino precisa de uma tag"));
        }
        self.store.set_tag(&dst_ref.name(), dst_ref.tag.as_deref().unwrap_or("latest"), &digest)?;
        Ok(())
    }

    /// Inspeção de imagem no estilo Docker (JSON).
    pub fn inspect_image(&self, spec: &str) -> Result<Value> {
        let summary = self.find_local_summary(spec)?;
        let r = Reference::parse(&format!("{}:{}", summary.repository, summary.tag))?;
        let digest = self.store.resolve(&r)?;
        let (manifest, config) = self.store.load_config_for_manifest(&digest)?;
        let repo_tags: Vec<String> = self
            .list_images()?
            .into_iter()
            .filter(|s| s.id == summary.id)
            .map(|s| format!("{}:{}", s.name, s.tag))
            .collect();
        let created = config.created.clone().or_else(|| config.history.iter().rev().find_map(|h| h.created.clone()));
        let layers: Vec<String> = manifest.layers.iter().map(|l| l.digest.encoded()).collect();
        let diff_ids: Vec<String> = config.rootfs.diff_ids.iter().map(|d| d.encoded()).collect();
        Ok(json!({
            "Id": format!("sha256:{}", summary.id),
            "RepoTags": repo_tags,
            "RepoDigests": [format!("{}@{}", r.name(), digest)],
            "Created": created,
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
            "RootFS": {"Type": config.rootfs.fs_type, "Layers": diff_ids},
            "Layers": layers,
            "History": config.history,
            "ManifestDigest": digest.encoded(),
        }))
    }

    pub fn image_history(&self, spec: &str) -> Result<Vec<HistoryRow>> {
        let summary = self.find_local_summary(spec)?;
        let r = Reference::parse(&format!("{}:{}", summary.repository, summary.tag))?;
        let digest = self.store.resolve(&r)?;
        let (manifest, config) = self.store.load_config_for_manifest(&digest)?;
        let mut layer_sizes: Vec<u64> = manifest.layers.iter().map(|l| l.size).collect();
        layer_sizes.reverse();
        let mut rows = Vec::new();
        for h in config.history.iter().rev() {
            let size = if h.empty_layer { None } else { layer_sizes.pop() };
            rows.push(HistoryRow {
                created: h.created.clone(),
                created_by: h.created_by.clone().unwrap_or_default(),
                comment: h.comment.clone().unwrap_or_default(),
                empty: h.empty_layer,
                size,
            });
        }
        Ok(rows)
    }

    pub fn list_tags(&self, repository: &str) -> Result<Vec<String>> {
        self.registry.list_tags(repository)
    }

    // ------------------------------------------------------------------
    // Sistema
    // ------------------------------------------------------------------

    pub fn info(&self) -> Result<EngineInfo> {
        let containers = self.list_containers(true)?;
        let running = containers.iter().filter(|c| c.state.status == crate::container::Status::Running).count();
        let images = self.list_images()?.len();
        let volumes = self.list_volumes()?.len();
        let networks = self.list_networks()?.len();
        let host = Platform::host();
        Ok(EngineInfo {
            version: env!("CARGO_PKG_VERSION").to_string(),
            commit: option_env!("RD_COMMIT").unwrap_or("dev").to_string(),
            os: host.os,
            arch: host.architecture,
            kernel: runtime::kernel_release(),
            store: self.store.root().display().to_string(),
            runtime: if runtime::is_supported() { "rustdock-linux (namespaces + cgroups v2, motor próprio)".into() } else { "indisponível nesta plataforma para rodar contêineres".into() },
            rootless: !runtime::is_root(),
            cgroup: runtime::cgroup_info(),
            containers_running: running,
            containers_total: containers.len(),
            images,
            volumes,
            networks,
        })
    }

    pub fn df(&self) -> Result<SystemDf> {
        let images = self.list_images()?;
        let containers = self.list_containers(true)?;
        let volumes = self.list_volumes()?;

        // tamanho de cada imagem no store: blobs que só ela usa + rootfs materializado
        let mut blob_users: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut image_blobs: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for s in &images {
            if image_blobs.contains_key(&s.id) {
                continue;
            }
            let r = match Reference::parse(&format!("{}:{}", s.repository, s.tag)) {
                Ok(r) => r,
                Err(_) => continue,
            };
            let Ok(digest) = self.store.resolve(&r) else { continue };
            let Ok((manifest, config)) = self.store.load_config_for_manifest(&digest) else { continue };
            let mut blobs = vec![manifest.config.digest.hex().to_string()];
            for l in &manifest.layers {
                blobs.push(l.digest.hex().to_string());
            }
            let _ = config;
            for b in &blobs {
                blob_users.entry(b.clone()).or_default().insert(s.id.clone());
            }
            image_blobs.insert(s.id.clone(), blobs);
        }
        let mut df_images = Vec::new();
        let mut total = 0u64;
        for s in &images {
            let r = Reference::parse(&format!("{}:{}", s.repository, s.tag))?;
            let digest = self.store.resolve(&r)?;
            let (manifest, _) = self.store.load_config_for_manifest(&digest)?;
            let mut shared = 0u64;
            let mut unique = 0u64;
            for l in &manifest.layers {
                let hex = l.digest.hex().to_string();
                if blob_users.get(&hex).map(|u| u.len() > 1).unwrap_or(false) {
                    shared += l.size;
                } else {
                    unique += l.size;
                }
            }
            let rootfs_size = Store::dir_size(&self.store.rootfs_cache_dir(&manifest.config.digest));
            unique += rootfs_size;
            let used_by = containers.iter().filter(|c| c.config.image_id == s.id).count();
            total += unique;
            df_images.push(DfImage {
                repository: s.name.clone(),
                tag: s.tag.clone(),
                id: s.id.clone(),
                size: s.size,
                shared,
                unique,
                containers: used_by,
            });
        }
        let mut df_containers = Vec::new();
        for c in &containers {
            let size = Store::dir_size(&self.container_dir(&c.config.id).join("rootfs"));
            total += size;
            df_containers.push(DfContainer { name: c.config.name.clone(), id: c.short_id().to_string(), size });
        }
        let mut df_volumes = Vec::new();
        for v in &volumes {
            total += v.size;
            df_volumes.push(DfVolume { name: v.name.clone(), size: v.size, in_use: v.in_use });
        }
        Ok(SystemDf { images: df_images, containers: df_containers, volumes: df_volumes, total_bytes: total })
    }

    /// Limpa contêineres parados, imagens sem uso e (opcionalmente) volumes órfãos.
    pub fn prune(&self, all_images: bool, remove_volumes: bool) -> Result<PruneReport> {
        let before = Store::dir_size(self.store.root());
        let mut report = PruneReport::default();

        // 1) contêineres parados
        for c in self.list_containers(true)? {
            if c.state.status != crate::container::Status::Running {
                if self.remove_container(&c.config.id, true, true).is_ok() {
                    report.containers_removed += 1;
                }
            }
        }

        // 2) imagens
        let containers = self.list_containers(true)?;
        let used_ids: BTreeSet<String> = containers.iter().map(|c| c.config.image_id.clone()).collect();
        let images = self.list_images()?;
        if all_images {
            let mut seen: BTreeSet<String> = BTreeSet::new();
            for s in &images {
                if seen.contains(&s.id) {
                    continue;
                }
                if !used_ids.contains(&s.id) {
                    seen.insert(s.id.clone());
                    let _ = self.remove_image(&s.id, true)?;
                    report.images_removed += 1;
                }
            }
        }

        // 3) volumes
        if remove_volumes {
            for v in self.list_volumes()? {
                if v.in_use == 0 {
                    if self.remove_volume(&v.name, true).is_ok() {
                        report.volumes_removed += 1;
                    }
                }
            }
        }

        // 4) blobs/camadas/rootfs sem uso
        let GcReport { blobs_removed, .. } = self.store.gc_unused()?;
        report.blobs_removed = blobs_removed;

        let after = Store::dir_size(self.store.root());
        report.bytes_reclaimed = before.saturating_sub(after);
        Ok(report)
    }

    /// Cria um contêiner já com a imagem baixada (usado pelo painel e por testes).
    pub fn create_detached(&self, mut opts: crate::container::CreateOptions, pull_policy: PullPolicy) -> Result<ContainerRecord> {
        let resolved = self.ensure_image(&opts.image.clone(), opts.platform.as_deref(), pull_policy, None)?;
        opts.image_ref_display = resolved.reference.display();
        opts.image_id = resolved.image_id.clone();
        opts.image_manifest = resolved.manifest_digest.clone();
        opts.image_config = resolved.config.clone();
        self.create_container(opts)
    }
}

/// Monta as opções de criação a partir do que o usuário pediu (usado pela CLI e pelo painel).
pub fn create_options_from_image(image: &str, resolved: &ResolvedImage) -> crate::container::CreateOptions {
    crate::container::CreateOptions {
        image: image.to_string(),
        image_ref_display: resolved.reference.display(),
        image_id: resolved.image_id.clone(),
        image_manifest: resolved.manifest_digest.clone(),
        image_config: resolved.config.clone(),
        name: None,
        command: Vec::new(),
        entrypoint: None,
        env: Vec::new(),
        env_files: Vec::new(),
        workdir: None,
        user: None,
        hostname: None,
        tty: false,
        open_stdin: false,
        mounts: Vec::new(),
        ports: Vec::new(),
        network: None,
        labels: BTreeMap::new(),
        memory: None,
        cpus: None,
        pids_limit: None,
        restart: None,
        auto_remove: false,
        stop_signal: None,
        stop_timeout: None,
        platform: None,
    }
}

/// Ajuda a UI: rótulo bonito para o estado de um contêiner.
pub fn state_view(c: &ContainerRecord) -> Value {
    let cfg: &ContainerConfig = &c.config;
    json!({
        "id": cfg.id,
        "short_id": c.short_id(),
        "name": cfg.name,
        "image": cfg.image_ref,
        "image_id": cfg.image_id,
        "command": cfg.argv.join(" "),
        "status": c.state.status,
        "status_label": c.state.status.label(),
        "created": cfg.created,
        "created_nice": friendly_time(&cfg.created),
        "started_at": c.state.started_at,
        "finished_at": c.state.finished_at,
        "exit_code": c.state.exit_code,
        "error": c.state.error,
        "ip": c.state.ip,
        "network": cfg.network,
        "ports": cfg.ports.iter().map(|p| p.short()).collect::<Vec<_>>(),
        "tty": cfg.tty,
        "auto_remove": cfg.auto_remove,
        "warnings": c.state.warnings,
    })
}
