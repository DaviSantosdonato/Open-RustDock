//! O motor: junta o armazenamento, o registro e os contêineres, e responde
//! pelas informações do sistema e pela limpeza.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use rd_core::error::Result;
use rd_core::registry::RegistryClient;
use rd_core::store::Store;
use rd_core::Platform;
use serde::Serialize;
use serde_json::{json, Value};

use crate::container::{ContainerRecord, CreateOptions};
use crate::image::ResolvedImage;
use crate::runtime;
use crate::util::friendly_time;

pub struct Engine {
    pub store: Store,
    pub registry: RegistryClient,
    /// Tamanhos medidos há pouco. O aplicativo pergunta a cada segundo, e
    /// percorrer um volume grande toda vez esquentaria o computador.
    sizes: Mutex<HashMap<PathBuf, (Instant, u64)>>,
    /// Trabalha para alguém do time: não usa as contas guardadas aqui, e o
    /// build não alcança a rede do computador. Vê só o que o `store` enxerga.
    pub guest: bool,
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
        Self::with_store(Store::open_default()?)
    }

    pub fn open_at(root: impl Into<PathBuf>) -> Result<Self> {
        Self::with_store(Store::open(root)?)
    }

    fn with_store(store: Store) -> Result<Self> {
        Ok(Engine { registry: RegistryClient::new(store.clone())?, store, sizes: Mutex::default(), guest: false })
    }

    /// O mesmo motor, a serviço de alguém do time. Só enxerga o que é da
    /// equipe dessa pessoa; vazio é quem não tem equipe.
    pub fn for_guest(&self, team: &str) -> Result<Engine> {
        let store = self.store.only(team);
        Ok(Engine { registry: RegistryClient::with_logins(store.clone(), Default::default())?.careful()?, store, sizes: Mutex::default(), guest: true })
    }

    /// Enxerga o que tem estas etiquetas?
    pub(crate) fn sees(&self, labels: &BTreeMap<String, String>) -> bool {
        self.store.sees(labels.get(crate::TEAM).map_or("", String::as_str))
    }

    /// O que alguém do time cria é da equipe dele, diga ele o que disser.
    pub(crate) fn sign(&self, labels: &mut BTreeMap<String, String>) {
        if let Some(team) = self.store.reach() {
            labels.remove(crate::TEAM);
            if !team.is_empty() {
                labels.insert(crate::TEAM.into(), team.into());
            }
        }
    }

    pub(crate) fn recent_size(&self, path: &Path) -> u64 {
        const GOOD_FOR: Duration = Duration::from_secs(60);
        let mut sizes = self.sizes.lock().unwrap();
        match sizes.get(path) {
            Some((when, size)) if when.elapsed() < GOOD_FOR => *size,
            _ => {
                let size = Store::dir_size(path);
                sizes.insert(path.to_path_buf(), (Instant::now(), size));
                size
            }
        }
    }

    /// Confere usuário e senha com o registro e guarda. Se o registro recusar,
    /// volta o que estava antes.
    pub fn login(&self, registry: &str, user: &str, pass: &str) -> Result<()> {
        let before = self.store.load_auth()?;
        let mut cfg = before.clone();
        cfg.set(registry, user, pass);
        self.store.save_auth(&cfg)?;
        let checked = RegistryClient::new(self.store.clone()).and_then(|c| c.verify_login(registry));
        if checked.is_err() {
            self.store.save_auth(&before)?;
        }
        checked
    }

    /// Um motor igual a este, com um login a mais que não fica guardado.
    pub fn with_login(&self, registry: &str, user: &str, pass: &str) -> Result<Engine> {
        let mut logins = if self.guest { Default::default() } else { self.store.load_auth()? };
        logins.set(registry, user, pass);
        let registry = RegistryClient::with_logins(self.store.clone(), logins)?;
        Ok(Engine { registry: if self.guest { registry.careful()? } else { registry }, store: self.store.clone(), sizes: Mutex::default(), guest: self.guest })
    }

    /// Só confere, sem guardar.
    pub fn check_login(&self, registry: &str, user: &str, pass: &str) -> Result<()> {
        self.with_login(registry, user, pass)?.registry.verify_login(registry)
    }

    pub fn logout(&self, registry: &str) -> Result<bool> {
        let mut cfg = self.store.load_auth()?;
        let removed = cfg.remove(registry);
        self.store.save_auth(&cfg)?;
        Ok(removed)
    }

    pub fn info(&self) -> Result<EngineInfo> {
        let containers = self.list_containers(true)?;
        let host = Platform::host();
        let runtime = if runtime::is_supported() { "motor próprio (namespaces e cgroups v2)" } else { "indisponível fora do Linux" };
        Ok(EngineInfo {
            version: env!("CARGO_PKG_VERSION").to_string(),
            commit: option_env!("RD_COMMIT").unwrap_or("dev").to_string(),
            os: host.os,
            arch: host.architecture,
            kernel: runtime::kernel_release(),
            store: self.store.root().display().to_string(),
            runtime: runtime.into(),
            rootless: !runtime::is_root(),
            cgroup: runtime::cgroup_info().into(),
            containers_running: containers.iter().filter(|c| c.state.status.is_active()).count(),
            containers_total: containers.len(),
            images: self.list_images()?.len(),
            volumes: self.list_volumes()?.len(),
            networks: self.list_networks()?.len(),
        })
    }

    /// Quanto espaço cada coisa ocupa.
    pub fn df(&self) -> Result<SystemDf> {
        let containers = self.list_containers(true)?;
        let mut layers = BTreeMap::new();
        for s in self.list_images()? {
            let manifest = self.store.load_manifest(&s.manifest_digest.parse()?)?;
            layers.insert(s.id.clone(), manifest.layers);
        }
        let owners = |digest: &rd_core::Digest| layers.values().filter(|l| l.iter().any(|x| x.digest == *digest)).count();
        let images = self.list_images()?.into_iter().map(|s| {
            let sum = |many: bool| layers[&s.id].iter().filter(|l| (owners(&l.digest) > 1) == many).map(|l| l.size).sum::<u64>();
            DfImage {
                size: s.size,
                shared: sum(true),
                unique: sum(false) + Store::dir_size(&self.store.rootfs_dir().join(&s.id)),
                containers: containers.iter().filter(|c| c.config.image_id == s.id).count(),
                repository: s.name,
                tag: s.tag,
                id: s.id,
            }
        });
        let images = images.collect();
        let containers = containers.iter().map(|c| DfContainer {
            name: c.config.name.clone(),
            id: c.short_id().to_string(),
            size: Store::dir_size(&self.container_changes(&c.config.id)),
        });
        let volumes = self.list_volumes()?.into_iter().map(|v| DfVolume { name: v.name, size: v.size, in_use: v.in_use });
        Ok(SystemDf { images, containers: containers.collect(), volumes: volumes.collect(), total_bytes: Store::dir_size(self.store.root()) })
    }

    /// Remove o que ninguém usa: contêineres parados e sobras; com
    /// `all_images`, imagens sem contêiner; com `volumes`, volumes sem uso.
    pub fn prune(&self, all_images: bool, volumes: bool) -> Result<PruneReport> {
        let before = Store::dir_size(self.store.root());
        let mut report = PruneReport::default();
        for c in self.list_containers(true)?.iter().filter(|c| !c.state.status.is_active()) {
            report.containers_removed += usize::from(self.remove_container(&c.config.id, false, true).is_ok());
        }
        if all_images {
            let used = self.images_in_use()?;
            let unused: BTreeSet<String> = self.list_images()?.into_iter().map(|s| s.id).filter(|id| !used.contains(id)).collect();
            for id in unused {
                report.images_removed += usize::from(self.remove_image(&id, false).is_ok());
            }
        }
        if volumes {
            for v in self.list_volumes()?.iter().filter(|v| v.in_use == 0) {
                report.volumes_removed += usize::from(self.remove_volume(&v.name, false).is_ok());
            }
        }
        report.blobs_removed = self.store.gc_unused(self.images_in_use()?)?.blobs_removed;
        report.bytes_reclaimed = before.saturating_sub(Store::dir_size(self.store.root()));
        Ok(report)
    }
}

/// O ponto de partida para criar um contêiner; cada pedido muda o que quiser.
pub fn create_options_from_image(image: &str, resolved: &ResolvedImage) -> CreateOptions {
    CreateOptions {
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
        extra_networks: Vec::new(),
        aliases: Vec::new(),
        fixed: BTreeMap::new(),
        extra_hosts: Vec::new(),
        healthcheck: Default::default(),
        labels: BTreeMap::new(),
        memory: None,
        cpus: None,
        pids_limit: None,
        restart: None,
        auto_remove: false,
        stop_signal: None,
        stop_timeout: None,
        platform: None,
        extra: Default::default(),
    }
}

/// O contêiner como o aplicativo recebe.
pub fn state_view(c: &ContainerRecord) -> Value {
    let cfg = &c.config;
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
        // Parou porque alguém mandou: o código de saída não é um erro.
        "stopped": c.state.stop_requested,
        "error": c.state.error,
        "ip": c.state.ip,
        "network": cfg.network,
        "health": c.state.health,
        "project": cfg.labels.get(crate::PROJECT),
        "service": cfg.labels.get(crate::SERVICE),
        "ports": cfg.ports.iter().map(|p| p.short()).collect::<Vec<_>>(),
        "tty": cfg.tty,
        "auto_remove": cfg.auto_remove,
        "warnings": c.state.warnings,
    })
}
