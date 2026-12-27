//! Contêineres: modelo, criação, ciclo de vida, logs e exec.

use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use fs2::FileExt;
use rd_core::error::{Error, Result};
use rd_core::oci::ImageConfig;
use rd_core::reference::Reference;
use rd_core::store::random_hex;
use rd_core::Digest;
use serde::{Deserialize, Serialize};

use crate::runtime::{self, ExecSpec};
use crate::util::{clean_container_path, now_rfc3339, parse_env_arg, valid_name};
use crate::Engine;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Created,
    Running,
    Exited,
}

impl Status {
    pub fn label(&self) -> &'static str {
        match self {
            Status::Created => "criado",
            Status::Running => "em execução",
            Status::Exited => "parado",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MountSpec {
    /// `bind` (pasta/arquivo do host) ou `volume` (volume nomeado do RustDock).
    pub kind: String,
    /// Caminho absoluto no host (bind) ou nome do volume.
    pub source: String,
    /// Caminho absoluto dentro do contêiner.
    pub target: String,
    #[serde(default)]
    pub read_only: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PortSpec {
    #[serde(default = "default_host_ip")]
    pub host_ip: String,
    pub host_port: u16,
    pub container_port: u16,
    #[serde(default = "default_proto")]
    pub protocol: String,
}

fn default_host_ip() -> String {
    "0.0.0.0".into()
}
fn default_proto() -> String {
    "tcp".into()
}

impl PortSpec {
    pub fn short(&self) -> String {
        let ip = if self.host_ip == "0.0.0.0" || self.host_ip == "::" { String::new() } else { format!("{}:", self.host_ip) };
        format!("{ip}{}->{}/{}", self.host_port, self.container_port, self.protocol)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ContainerConfig {
    pub id: String,
    pub name: String,
    /// Referência amigável usada ao criar (ex.: `alpine:3.20`).
    pub image_ref: String,
    /// ID da imagem (config digest hex).
    pub image_id: String,
    /// Digest do manifesto.
    pub image_manifest: String,
    pub created: String,
    /// Comando final já resolvido (entrypoint + cmd).
    pub argv: Vec<String>,
    pub env: Vec<String>,
    pub workdir: String,
    #[serde(default)]
    pub user: Option<String>,
    pub hostname: String,
    #[serde(default)]
    pub tty: bool,
    #[serde(default)]
    pub open_stdin: bool,
    #[serde(default)]
    pub mounts: Vec<MountSpec>,
    #[serde(default)]
    pub ports: Vec<PortSpec>,
    pub network: String,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    #[serde(default)]
    pub memory: Option<u64>,
    #[serde(default)]
    pub cpus: Option<f64>,
    #[serde(default)]
    pub pids_limit: Option<u64>,
    #[serde(default = "default_restart")]
    pub restart: String,
    #[serde(default)]
    pub auto_remove: bool,
    #[serde(default = "default_stop_signal")]
    pub stop_signal: String,
    #[serde(default = "default_stop_timeout")]
    pub stop_timeout: u64,
    #[serde(default)]
    pub platform: Option<String>,
}

fn default_restart() -> String {
    "no".into()
}
fn default_stop_signal() -> String {
    "SIGTERM".into()
}
fn default_stop_timeout() -> u64 {
    10
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ContainerState {
    /// A pessoa mandou parar: a política de reinício não religa o contêiner.
    #[serde(default)]
    pub stop_requested: bool,
    pub status: Status,
    #[serde(default)]
    pub pid: Option<i32>,
    #[serde(default)]
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub started_at: Option<String>,
    #[serde(default)]
    pub finished_at: Option<String>,
    #[serde(default)]
    pub ip: Option<String>,
    #[serde(default)]
    pub cgroup: Option<String>,
    #[serde(default)]
    pub rootless: bool,
    #[serde(default)]
    pub restart_count: u32,
    #[serde(default)]
    pub warnings: Vec<String>,
}

impl Default for ContainerState {
    fn default() -> Self {
        ContainerState {
            status: Status::Created,
            stop_requested: false,
            pid: None,
            exit_code: None,
            error: None,
            started_at: None,
            finished_at: None,
            ip: None,
            cgroup: None,
            rootless: false,
            restart_count: 0,
            warnings: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ContainerRecord {
    pub config: ContainerConfig,
    pub state: ContainerState,
}

impl ContainerRecord {
    pub fn short_id(&self) -> &str {
        &self.config.id[..self.config.id.len().min(12)]
    }
}

/// Opções de criação (a CLI converte as flags para cá).
#[derive(Clone, Debug)]
pub struct CreateOptions {
    pub image: String,
    pub image_ref_display: String,
    pub image_id: String,
    pub image_manifest: Digest,
    pub image_config: ImageConfig,
    pub name: Option<String>,
    /// Argumentos depois da imagem (sobrescrevem o CMD).
    pub command: Vec<String>,
    /// `--entrypoint` (sobrescreve o ENTRYPOINT; vazio = sem entrypoint).
    pub entrypoint: Option<Vec<String>>,
    pub env: Vec<String>,
    pub env_files: Vec<PathBuf>,
    pub workdir: Option<String>,
    pub user: Option<String>,
    pub hostname: Option<String>,
    pub tty: bool,
    pub open_stdin: bool,
    pub mounts: Vec<MountSpec>,
    pub ports: Vec<PortSpec>,
    pub network: Option<String>,
    pub labels: BTreeMap<String, String>,
    pub memory: Option<u64>,
    pub cpus: Option<f64>,
    pub pids_limit: Option<u64>,
    pub restart: Option<String>,
    pub auto_remove: bool,
    pub stop_signal: Option<String>,
    pub stop_timeout: Option<u64>,
    pub platform: Option<String>,
}

const ADJECTIVES: &[&str] = &[
    "calmo", "veloz", "sereno", "firme", "claro", "leve", "bravo", "nobre", "fiel", "vivo",
    "astro", "nuvem", "brisa", "farol", "lume", "norte", "eco", "prisma", "cedro", "cais",
    "porto", "ferro", "cobre", "linho", "verso", "cristal", "solar", "lunar", "boreal", "aurora",
];

const HEROES: &[&str] = &[
    "turing", "curie", "lovelace", "hopper", "ritchie", "torvalds", "margulis", "knuth",
    "dijkstra", "lamport", "berners", "cerf", "kahn", "codd", "backus", "mccarthy",
    "santosdumont", "maua", "nise", "barbosa", "sagan", "cousteau", "darwin", "galileu",
    "newton", "euler", "gauss", "noether", "tesla", "faraday",
];

impl Engine {
    pub fn container_dir(&self, id: &str) -> PathBuf {
        self.store.containers_dir().join(id)
    }

    pub fn container_rootfs(&self, id: &str) -> PathBuf {
        self.container_dir(id).join("rootfs")
    }

    pub fn container_log_path(&self, id: &str) -> PathBuf {
        self.container_dir(id).join("console.log")
    }

    fn containers_lock_path(&self) -> PathBuf {
        self.store.root().join("containers.lock")
    }

    fn with_containers_lock<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        let path = self.containers_lock_path();
        let file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&path)
            .map_err(|e| Error::io(&path, e))?;
        file.lock_exclusive().map_err(|e| Error::io(&path, e))?;
        let res = f();
        let _ = file.unlock();
        res
    }

    pub fn read_record(&self, id: &str) -> Result<ContainerRecord> {
        let path = self.container_dir(id).join("config.json");
        let bytes = std::fs::read(&path).map_err(|_| Error::other(format!("contêiner não encontrado: {}", &id[..id.len().min(12)])))?;
        let rec: ContainerRecord = serde_json::from_slice(&bytes)
            .map_err(|e| Error::Corrupt(format!("config do contêiner {id} inválido: {e}")))?;
        Ok(rec)
    }

    pub fn save_record(&self, rec: &ContainerRecord) -> Result<()> {
        let path = self.container_dir(&rec.config.id).join("config.json");
        let bytes = serde_json::to_vec_pretty(rec)?;
        rd_core::store::write_atomic(&path, &bytes)
    }

    /// Descobre o ID do contêiner por ID completo, prefixo ou nome.
    pub fn resolve_container(&self, key: &str) -> Result<String> {
        let dir = self.store.containers_dir();
        let mut ids: Vec<String> = Vec::new();
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for e in rd.flatten() {
                if e.path().join("config.json").is_file() {
                    if let Some(name) = e.file_name().to_str() {
                        ids.push(name.to_string());
                    }
                }
            }
        }
        if ids.iter().any(|i| i == key) {
            return Ok(key.to_string());
        }
        // nome exato
        for id in &ids {
            if let Ok(rec) = self.read_record(id) {
                if rec.config.name == key {
                    return Ok(id.clone());
                }
            }
        }
        // prefixo de ID (mínimo 2 caracteres para evitar ambiguidade boba)
        if key.len() >= 2 {
            let matches: Vec<&String> = ids.iter().filter(|i| i.starts_with(key)).collect();
            if matches.len() == 1 {
                return Ok(matches[0].clone());
            }
            if matches.len() > 1 {
                return Err(Error::other(format!("ID ambíguo: {key} combina com {} contêineres", matches.len())));
            }
        }
        Err(Error::other(format!("contêiner não encontrado: {key}")))
    }

    /// Lista contêineres; `all=false` mostra só os que estão rodando.
    pub fn list_containers(&self, all: bool) -> Result<Vec<ContainerRecord>> {
        let mut out = Vec::new();
        let dir = self.store.containers_dir();
        let Ok(rd) = std::fs::read_dir(&dir) else { return Ok(out) };
        for e in rd.flatten() {
            let cfg_path = e.path().join("config.json");
            if !cfg_path.is_file() {
                continue;
            }
            let Ok(bytes) = std::fs::read(&cfg_path) else { continue };
            let Ok(mut rec) = serde_json::from_slice::<ContainerRecord>(&bytes) else { continue };
            self.reconcile(&mut rec);
            if all || rec.state.status == Status::Running {
                out.push(rec);
            }
        }
        out.sort_by(|a, b| b.config.created.cmp(&a.config.created).then_with(|| a.config.name.cmp(&b.config.name)));
        Ok(out)
    }

    /// Se o estado diz "em execução" mas o processo sumiu, corrige para "parado".
    fn reconcile(&self, rec: &mut ContainerRecord) {
        if !runtime::is_supported() {
            return;
        }
        if rec.state.status == Status::Running {
            let alive = rec.state.pid.map(runtime::pid_alive).unwrap_or(false);
            if !alive {
                // confirma lendo de novo (o supervisor pode ter acabado de gravar)
                if let Ok(fresh) = self.read_record(&rec.config.id) {
                    if fresh.state.status == Status::Running && fresh.state.pid == rec.state.pid {
                        rec.state.status = Status::Exited;
                        rec.state.pid = None;
                        rec.state.finished_at = Some(now_rfc3339());
                        let _ = self.save_record(rec);
                    } else {
                        *rec = fresh;
                    }
                }
            }
        }
    }

    pub fn get_container(&self, key: &str) -> Result<ContainerRecord> {
        let id = self.resolve_container(key)?;
        let mut rec = self.read_record(&id)?;
        self.reconcile(&mut rec);
        Ok(rec)
    }

    fn new_container_id(&self) -> String {
        loop {
            let id = rd_core::store::random_id();
            if !self.container_dir(&id).exists() {
                return id;
            }
        }
    }

    fn generate_name(&self) -> String {
        for _ in 0..50 {
            let a = ADJECTIVES[rand::random::<usize>() % ADJECTIVES.len()];
            let h = HEROES[rand::random::<usize>() % HEROES.len()];
            let name = format!("{a}_{h}");
            if !self.container_dir_name_in_use(&name) {
                return name;
            }
        }
        format!("rustdock_{}", &random_hex(4))
    }

    fn container_dir_name_in_use(&self, name: &str) -> bool {
        self.list_containers(true).map(|list| list.iter().any(|c| c.config.name == name)).unwrap_or(false)
    }

    /// Cria o contêiner (sem iniciar). A imagem precisa estar local.
    pub fn create_container(&self, opts: CreateOptions) -> Result<ContainerRecord> {
        let img = &opts.image_config;

        // Comando final: entrypoint + cmd da imagem, com os ajustes da linha de comando.
        let entrypoint = match &opts.entrypoint {
            Some(e) => e.clone(),
            None => img.entrypoint(),
        };
        let cmd = if !opts.command.is_empty() {
            opts.command.clone()
        } else if opts.entrypoint.is_some() && !opts.command.is_empty() {
            opts.command.clone()
        } else {
            img.cmd()
        };
        let mut argv = entrypoint;
        argv.extend(cmd);
        if argv.is_empty() {
            return Err(Error::other(
                "a imagem não define CMD nem ENTRYPOINT; informe um comando depois do nome da imagem",
            ));
        }

        // Ambiente
        let mut env_map: BTreeMap<String, String> = BTreeMap::new();
        let mut env_order: Vec<String> = Vec::new();
        fn set_env(k: String, v: String, env_map: &mut BTreeMap<String, String>, order: &mut Vec<String>) {
            if !order.contains(&k) {
                order.push(k.clone());
            }
            env_map.insert(k, v);
        }
        for e in img.env() {
            if let Some((k, v)) = e.split_once('=') {
                set_env(k.to_string(), v.to_string(), &mut env_map, &mut env_order);
            }
        }
        for file in &opts.env_files {
            let text = std::fs::read_to_string(file).map_err(|e| Error::io(file, e))?;
            for line in text.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                let (k, v) = parse_env_arg(line);
                if let Some(v) = v {
                    set_env(k, v, &mut env_map, &mut env_order);
                } else if let Ok(v) = std::env::var(&k) {
                    set_env(k, v, &mut env_map, &mut env_order);
                }
            }
        }
        for e in &opts.env {
            let (k, v) = parse_env_arg(e);
            match v {
                Some(v) => set_env(k, v, &mut env_map, &mut env_order),
                None => {
                    if let Ok(v) = std::env::var(&k) {
                        set_env(k, v, &mut env_map, &mut env_order);
                    }
                }
            }
        }
        if !env_map.contains_key("PATH") {
            set_env("PATH".into(), "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".into(), &mut env_map, &mut env_order);
        }

        // Diretório de trabalho
        let workdir_raw = opts.workdir.clone().unwrap_or_else(|| img.working_dir());
        let workdir = clean_container_path(&workdir_raw)
            .ok_or_else(|| Error::other(format!("workdir precisa ser um caminho absoluto: {workdir_raw}")))?;

        // Rede
        let network_name = opts.network.clone().unwrap_or_else(|| "bridge".to_string());
        let network = self.get_network(&network_name)?;
        let mut warnings = Vec::new();
        if network.kind != "bridge" && !opts.ports.is_empty() {
            warnings.push(format!(
                "-p é ignorado com a rede {} (o contêiner usa a rede do host ou nenhuma)",
                network.name
            ));
        }
        for p in &opts.ports {
            if p.protocol != "tcp" {
                return Err(Error::other(format!(
                    "por enquanto só publicamos portas TCP (-p .../tcp); recebido /{} em {}",
                    p.protocol, p.host_port
                )));
            }
        }

        // Volumes declarados pela imagem (VOLUME) viram volumes anônimos se não houver mount no destino.
        let mut mounts = opts.mounts.clone();
        for declared in img.config.volumes.clone().unwrap_or_default().keys() {
            let Some(clean) = clean_container_path(declared) else { continue };
            if mounts.iter().any(|m| m.target == clean) {
                continue;
            }
            let vol = self.ensure_volume(None, true)?;
            mounts.push(MountSpec { kind: "volume".into(), source: vol.name, target: clean, read_only: false });
        }

        // Política de reinício
        let restart = opts.restart.clone().unwrap_or_else(|| "no".to_string());
        if !matches!(restart.as_str(), "no" | "on-failure" | "always") && !restart.starts_with("on-failure:") {
            return Err(Error::other(format!("política de reinício inválida: {restart} (use no, on-failure[:N] ou always)")));
        }

        let id = self.new_container_id();
        let hostname = opts
            .hostname
            .clone()
            .unwrap_or_else(|| id[..12].to_string());

        let env: Vec<String> = env_order
            .iter()
            .map(|k| format!("{k}={}", env_map.get(k).cloned().unwrap_or_default()))
            .collect();

        let mut labels = img.config.labels.clone().unwrap_or_default();
        for (k, v) in &opts.labels {
            labels.insert(k.clone(), v.clone());
        }

        let config = ContainerConfig {
            id: id.clone(),
            name: String::new(), // preenchido abaixo, dentro do lock
            image_ref: opts.image_ref_display.clone(),
            image_id: opts.image_id.clone(),
            image_manifest: opts.image_manifest.encoded(),
            created: now_rfc3339(),
            argv,
            env,
            workdir,
            user: opts.user.clone().or_else(|| img.user()),
            hostname,
            tty: opts.tty,
            open_stdin: opts.open_stdin,
            mounts,
            ports: opts.ports.clone(),
            network: network_name,
            labels,
            memory: opts.memory,
            cpus: opts.cpus,
            pids_limit: opts.pids_limit,
            restart,
            auto_remove: opts.auto_remove,
            stop_signal: opts.stop_signal.clone().unwrap_or_else(|| img.config.stop_signal.clone().unwrap_or_else(|| "SIGTERM".into())),
            stop_timeout: opts.stop_timeout.unwrap_or(10),
            platform: opts.platform.clone(),
        };

        // Tudo que mexe em nome/pasta de contêiner acontece sob o lock.
        self.with_containers_lock(|| {
            let name = match &opts.name {
                Some(n) => {
                    if !valid_name(n) {
                        return Err(Error::other(format!(
                            "nome de contêiner inválido: {n} (use letras, números, _ . - e comece por letra/número)"
                        )));
                    }
                    if self.container_dir_name_in_use(n) {
                        return Err(Error::other(format!("já existe um contêiner chamado {n}")));
                    }
                    n.clone()
                }
                None => self.generate_name(),
            };
            let mut config = config.clone();
            config.name = name;
            let record = ContainerRecord { config, state: ContainerState { warnings, ..ContainerState::default() } };

            // Rootfs: cópia isolada do rootfs materializado da imagem.
            let cache = self.store.rootfs_cache_dir(&Digest::from_hex(&opts.image_id)?);
            if !cache.is_dir() {
                return Err(Error::other("o rootfs da imagem não está pronto; faça pull de novo"));
            }
            let final_dir = self.container_dir(&id);
            let tmp_dir = self.store.tmp_dir().join(format!("create-{id}"));
            let _ = std::fs::remove_dir_all(&tmp_dir);
            std::fs::create_dir_all(&tmp_dir).map_err(|e| Error::io(&tmp_dir, e))?;
            let copy_result = rd_core::layer::copy_tree(&cache, &tmp_dir.join("rootfs"));
            if let Err(e) = copy_result {
                let _ = std::fs::remove_dir_all(&tmp_dir);
                return Err(e);
            }
            std::fs::write(tmp_dir.join("config.json"), serde_json::to_vec_pretty(&record)?).map_err(|e| Error::io(tmp_dir.join("config.json"), e))?;
            std::fs::write(tmp_dir.join("console.log"), b"").map_err(|e| Error::io(tmp_dir.join("console.log"), e))?;
            if let Err(e) = std::fs::rename(&tmp_dir, &final_dir) {
                let _ = std::fs::remove_dir_all(&tmp_dir);
                return Err(Error::io(&final_dir, e));
            }
            Ok(record)
        })
    }

    fn rustdock_exe() -> Result<PathBuf> {
        if let Some(p) = std::env::var_os("RUSTDOCK_BIN") {
            return Ok(PathBuf::from(p));
        }
        std::env::current_exe().map_err(|e| Error::other(format!("não deu para descobrir o executável do RustDock: {e}")))
    }

    /// Prepara o estado para iniciar (IP, limpeza de campos antigos).
    fn prepare_start(&self, key: &str) -> Result<ContainerRecord> {
        runtime::ensure_supported()?;
        let id = self.resolve_container(key)?;
        let mut rec = self.read_record(&id)?;
        if rec.state.status == Status::Running && rec.state.pid.map(runtime::pid_alive).unwrap_or(false) {
            return Err(Error::other(format!("o contêiner {} já está em execução", rec.config.name)));
        }
        if !self.container_rootfs(&id).is_dir() {
            return Err(Error::other(format!(
                "o rootfs do contêiner {} sumiu ({})",
                rec.config.name,
                self.container_rootfs(&id).display()
            )));
        }
        let net = self.get_network(&rec.config.network)?;
        if net.kind == "bridge" {
            // mantém o IP anterior se ainda for válido para a rede; senão aloca outro
            let valid = rec
                .state
                .ip
                .as_ref()
                .and_then(|ip| ip.parse::<std::net::Ipv4Addr>().ok())
                .zip(net.base_and_prefix())
                .map(|(ip, (base, prefix))| {
                    let mask = if prefix == 0 { 0 } else { u32::MAX << (32 - prefix as u32) };
                    (u32::from(ip) & mask) == u32::from(base) && u32::from(ip) != u32::from(base) && u32::from(ip) != u32::from(base) + 1
                })
                .unwrap_or(false);
            if !valid {
                rec.state.ip = Some(self.allocate_ip(&net, Some(&id))?);
            }
        } else {
            rec.state.ip = None;
        }
        // Sem voltar para "criado", quem espera o início lê o "parado" antigo.
        rec.state.status = Status::Created;
        rec.state.stop_requested = false;
        rec.state.pid = None;
        rec.state.exit_code = None;
        rec.state.error = None;
        rec.state.finished_at = None;
        rec.state.cgroup = None;
        rec.state.rootless = !runtime::is_root();
        self.save_record(&rec)?;
        Ok(rec)
    }

    /// Inicia o contêiner em segundo plano e só retorna quando ele está rodando.
    pub fn start_container(&self, key: &str) -> Result<String> {
        let rec = self.prepare_start(key)?;
        let id = rec.config.id.clone();
        let exe = Self::rustdock_exe()?;
        let mut cmd = Command::new(&exe);
        cmd.arg("__supervise").arg(&id).env("RUSTDOCK_HOME", self.store.root());
        cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        let mut child = cmd.spawn().map_err(|e| Error::other(format!("não deu para iniciar o supervisor: {e}")))?;
        let deadline = Instant::now() + Duration::from_secs(45);
        loop {
            if let Ok(Some(status)) = child.try_wait() {
                // O supervisor terminou antes de avisar "rodando".
                if let Ok(rec2) = self.read_record(&id) {
                    if rec2.state.status == Status::Running {
                        return Ok(id);
                    }
                    let msg = rec2
                        .state
                        .error
                        .clone()
                        .unwrap_or_else(|| format!("o contêiner terminou antes de ficar pronto (código {})", status.code().unwrap_or(-1)));
                    return Err(Error::other(msg));
                }
                return Err(Error::other(format!("o supervisor terminou com código {}", status.code().unwrap_or(-1))));
            }
            if let Ok(rec2) = self.read_record(&id) {
                match rec2.state.status {
                    Status::Running => return Ok(id),
                    Status::Exited => {
                        let _ = child.wait();
                        return Err(Error::other(
                            rec2.state.error.clone().unwrap_or_else(|| "o contêiner terminou antes de ficar pronto".into()),
                        ));
                    }
                    Status::Created => {}
                }
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Error::other("o contêiner não ficou pronto em 45 segundos"));
            }
            std::thread::sleep(Duration::from_millis(40));
        }
    }

    /// Roda em primeiro plano (o terminal fica preso ao contêiner) e devolve o código de saída.
    pub fn run_foreground(&self, key: &str) -> Result<i32> {
        let rec = self.prepare_start(key)?;
        let exe = Self::rustdock_exe()?;
        let mut cmd = Command::new(&exe);
        cmd.arg("__supervise")
            .arg(&rec.config.id)
            .env("RUSTDOCK_HOME", self.store.root())
            .env("RD_ATTACH", "1");
        cmd.stdin(Stdio::inherit()).stdout(Stdio::inherit()).stderr(Stdio::inherit());
        let status = cmd.status().map_err(|e| Error::other(format!("não deu para iniciar o supervisor: {e}")))?;
        Ok(exit_code_of(status))
    }

    /// Para o contêiner: manda o sinal de parada, espera o timeout e depois SIGKILL.
    pub fn stop_container(&self, key: &str, timeout: Option<u64>) -> Result<()> {
        let mut rec = self.get_container(key)?;
        if rec.state.status != Status::Running {
            return Ok(());
        }
        let Some(pid) = rec.state.pid else { return Ok(()) };
        rec.state.stop_requested = true;
        self.save_record(&rec)?;
        let sig = crate::util::parse_signal(&rec.config.stop_signal).unwrap_or(15);
        let _ = runtime::kill_pid(pid, sig);
        let secs = timeout.unwrap_or(rec.config.stop_timeout);
        let deadline = Instant::now() + Duration::from_secs(secs.max(1));
        loop {
            rec = self.read_record(&rec.config.id)?;
            if rec.state.status == Status::Exited {
                return Ok(());
            }
            if Instant::now() > deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(80));
        }
        let _ = runtime::kill_pid(pid, 9);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(r) = self.read_record(&rec.config.id) {
                if r.state.status == Status::Exited {
                    return Ok(());
                }
                // sem supervisor para atualizar o estado: corrige aqui
                if !runtime::pid_alive(pid) {
                    rec.state.status = Status::Exited;
                    rec.state.pid = None;
                    rec.state.finished_at = Some(now_rfc3339());
                    rec.state.exit_code = Some(137);
                    let _ = self.save_record(&rec);
                    return Ok(());
                }
            }
            if Instant::now() > deadline {
                return Err(Error::other(format!("o contêiner {} não parou depois do SIGKILL", rec.config.name)));
            }
            std::thread::sleep(Duration::from_millis(80));
        }
    }

    /// Manda um sinal (padrão SIGKILL) para o processo principal do contêiner.
    pub fn kill_container(&self, key: &str, signal: Option<&str>) -> Result<()> {
        let rec = self.get_container(key)?;
        if rec.state.status != Status::Running {
            return Err(Error::other(format!("o contêiner {} não está em execução", rec.config.name)));
        }
        let sig = match signal {
            Some(s) => crate::util::parse_signal(s).ok_or_else(|| Error::other(format!("sinal desconhecido: {s}")))?,
            None => 9,
        };
        if let Some(pid) = rec.state.pid {
            runtime::kill_pid(pid, sig)?;
        }
        if sig == 9 || sig == 15 {
            // dá um instante para o supervisor gravar o estado
            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline {
                if let Ok(r) = self.read_record(&rec.config.id) {
                    if r.state.status == Status::Exited {
                        return Ok(());
                    }
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        Ok(())
    }

    pub fn restart_container(&self, key: &str, timeout: Option<u64>) -> Result<String> {
        let rec = self.get_container(key)?;
        let id = rec.config.id.clone();
        if rec.state.status == Status::Running {
            self.stop_container(&id, timeout)?;
        }
        self.start_container(&id)
    }

    /// Remove o contêiner (à força mata antes).
    pub fn remove_container(&self, key: &str, force: bool, remove_volumes: bool) -> Result<String> {
        let id = self.resolve_container(key)?;
        let rec = self.read_record(&id)?;
        if rec.state.status == Status::Running {
            if !force {
                return Err(Error::other(format!(
                    "o contêiner {} está em execução; pare antes ou use -f",
                    rec.config.name
                )));
            }
            let deadline = Instant::now() + Duration::from_secs(5);
            if let Some(pid) = rec.state.pid {
                let _ = runtime::kill_pid(pid, 9);
            }
            while Instant::now() < deadline {
                if !runtime::is_supported() || rec.state.pid.map(runtime::pid_alive).unwrap_or(false) == false {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            // espera o supervisor soltar o estado (ou some)
            std::thread::sleep(Duration::from_millis(120));
        }
        self.with_containers_lock(|| {
            let dir = self.container_dir(&id);
            if dir.exists() {
                std::fs::remove_dir_all(&dir).map_err(|e| Error::io(&dir, e))?;
            }
            if remove_volumes {
                for m in &rec.config.mounts {
                    if m.kind == "volume" {
                        if let Ok(meta) = self.get_volume(&m.source) {
                            if meta.anonymous {
                                let _ = self.remove_volume(&m.source, true);
                            }
                        }
                    }
                }
            }
            Ok(rec.config.name.clone())
        })
    }

    /// Remove o contêiner e seus volumes anônimos (usado pelo supervisor com --rm).
    pub fn cleanup_removed_container(&self, id: &str) -> Result<()> {
        let rec = match self.read_record(id) {
            Ok(r) => r,
            Err(_) => return Ok(()),
        };
        let dir = self.container_dir(id);
        if dir.exists() {
            let _ = std::fs::remove_dir_all(&dir);
        }
        for m in &rec.config.mounts {
            if m.kind == "volume" {
                if let Ok(meta) = self.get_volume(&m.source) {
                    if meta.anonymous {
                        let _ = self.remove_volume(&m.source, true);
                    }
                }
            }
        }
        Ok(())
    }

    /// Espera o contêiner terminar e devolve o código de saída.
    pub fn wait_container(&self, key: &str) -> Result<i32> {
        let id = self.resolve_container(key)?;
        loop {
            let rec = self.read_record(&id)?;
            match rec.state.status {
                Status::Exited => return Ok(rec.state.exit_code.unwrap_or(-1)),
                Status::Created => return Err(Error::other(format!("o contêiner {} ainda não foi iniciado", rec.config.name))),
                Status::Running => {
                    let alive = rec.state.pid.map(runtime::pid_alive).unwrap_or(false);
                    if runtime::is_supported() && !alive {
                        std::thread::sleep(Duration::from_millis(200));
                        let again = self.read_record(&id)?;
                        if again.state.status == Status::Exited {
                            return Ok(again.state.exit_code.unwrap_or(-1));
                        }
                    }
                    std::thread::sleep(Duration::from_millis(120));
                }
            }
        }
    }

    /// Lê o log combinado do contêiner (stdout+stderr), com opção de seguir ao vivo.
    pub fn container_logs(
        &self,
        key: &str,
        tail: Option<usize>,
        follow: bool,
        on_line: &mut dyn FnMut(&str),
    ) -> Result<()> {
        let id = self.resolve_container(key)?;
        let path = self.container_log_path(&id);
        let mut file = match std::fs::File::open(&path) {
            Ok(f) => f,
            Err(_) => return Ok(()),
        };
        let mut data = Vec::new();
        file.read_to_end(&mut data).map_err(|e| Error::io(&path, e))?;
        let text = String::from_utf8_lossy(&data).replace("\r\n", "\n");
        let lines: Vec<&str> = text.split('\n').collect();
        // se termina com \n, o último item é vazio e não deve contar como linha
        let lines: Vec<&str> = if text.ends_with('\n') { lines[..lines.len() - 1].to_vec() } else { lines };
        let start = match tail {
            Some(n) => lines.len().saturating_sub(n),
            None => 0,
        };
        for l in &lines[start..] {
            on_line(l);
        }
        let mut partial = String::new();
        if let Some(last) = lines.last() {
            if !text.ends_with('\n') {
                partial = last.to_string();
            }
        }
        if !follow {
            if !partial.is_empty() {
                // já foi impresso como linha acima por split
            }
            return Ok(());
        }
        let mut offset = data.len() as u64;
        // se a última linha não terminou, reenvia o resto como vier
        let mut emitted_partial_len = partial.len();
        loop {
            if let Ok(mut f) = std::fs::File::open(&path) {
                let len = f.metadata().map(|m| m.len()).unwrap_or(0);
                if len > offset {
                    let _ = f.seek(SeekFrom::Start(offset));
                    let mut chunk = Vec::new();
                    let _ = f.read_to_end(&mut chunk);
                    offset = f.stream_position().unwrap_or(offset);
                    let s = String::from_utf8_lossy(&chunk).replace("\r\n", "\n");
                    partial.push_str(&s);
                    while let Some(pos) = partial.find('\n') {
                        let line = partial[..pos].to_string();
                        on_line(&line);
                        partial = partial[pos + 1..].to_string();
                        emitted_partial_len = 0;
                    }
                    let _ = emitted_partial_len;
                }
            }
            let rec_opt = self.read_record(&id).ok();
            let running = rec_opt.as_ref().map(|r| r.state.status == Status::Running).unwrap_or(false);
            if !running {
                // uma última olhada no arquivo depois que parou
                if let Ok(mut f) = std::fs::File::open(&path) {
                    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
                    if len > offset {
                        let _ = f.seek(SeekFrom::Start(offset));
                        let mut chunk = Vec::new();
                        let _ = f.read_to_end(&mut chunk);
                        partial.push_str(&String::from_utf8_lossy(&chunk).replace("\r\n", "\n"));
                        while let Some(pos) = partial.find('\n') {
                            let line = partial[..pos].to_string();
                            on_line(&line);
                            partial = partial[pos + 1..].to_string();
                        }
                    }
                }
                if !partial.is_empty() {
                    on_line(&partial);
                }
                break;
            }
            std::thread::sleep(Duration::from_millis(120));
        }
        Ok(())
    }

    /// Executa um comando dentro de um contêiner em execução.
    pub fn exec_container(&self, key: &str, argv: Vec<String>, env: Vec<String>, workdir: Option<String>, user: Option<String>, tty: bool) -> Result<i32> {
        runtime::ensure_supported()?;
        if argv.is_empty() {
            return Err(Error::other("informe o comando para executar"));
        }
        let rec = self.get_container(key)?;
        if rec.state.status != Status::Running {
            return Err(Error::other(format!("o contêiner {} não está em execução", rec.config.name)));
        }
        let Some(pid) = rec.state.pid else {
            return Err(Error::other("o contêiner não tem processo principal"));
        };
        // ambiente: o do contêiner + ajustes
        let mut env_map: BTreeMap<String, String> = BTreeMap::new();
        for e in &rec.config.env {
            if let Some((k, v)) = e.split_once('=') {
                env_map.insert(k.to_string(), v.to_string());
            }
        }
        for e in &env {
            let (k, v) = parse_env_arg(e);
            match v {
                Some(v) => {
                    env_map.insert(k, v);
                }
                None => {
                    if let Ok(v) = std::env::var(&k) {
                        env_map.insert(k, v);
                    }
                }
            }
        }
        let workdir = match workdir {
            Some(w) => clean_container_path(&w).ok_or_else(|| Error::other(format!("workdir inválido: {w}")))?,
            None => rec.config.workdir.clone(),
        };
        let spec = ExecSpec {
            container_id: rec.config.id.clone(),
            pid,
            rootless: rec.state.rootless,
            argv,
            env: env_map.into_iter().collect(),
            workdir,
            user: user.or_else(|| rec.config.user.clone()),
            tty,
        };
        let tmp = self.store.temp_path("exec");
        std::fs::write(&tmp, serde_json::to_vec(&spec)?).map_err(|e| Error::io(&tmp, e))?;
        let exe = Self::rustdock_exe()?;
        let mut cmd = Command::new(&exe);
        cmd.arg("__exec").arg(&tmp).env("RUSTDOCK_HOME", self.store.root());
        cmd.stdin(Stdio::inherit()).stdout(Stdio::inherit()).stderr(Stdio::inherit());
        let status = cmd.status();
        let _ = std::fs::remove_file(&tmp);
        let status = status.map_err(|e| Error::other(format!("não deu para iniciar o exec: {e}")))?;
        Ok(exit_code_of(status))
    }
}

/// Código de saída de um processo: se morreu por sinal, 128+sinal (como o shell).
pub fn exit_code_of(status: std::process::ExitStatus) -> i32 {
    if let Some(c) = status.code() {
        return c;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(s) = status.signal() {
            return 128 + s;
        }
    }
    1
}

/// Converte a referência de imagem (texto) para o nome canônico do repositório.
pub fn canonical_repo(reference: &str) -> Result<String> {
    Ok(Reference::parse(reference)?.name())
}
