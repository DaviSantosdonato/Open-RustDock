//! Contêineres: o que se guarda sobre cada um. O que se faz com eles fica em
//! `create` (criar), `records` (ler e gravar), `lifecycle` (ligar, parar,
//! remover) e `logs`.

use std::collections::BTreeMap;
use std::path::PathBuf;

use rd_core::oci::ImageConfig;
use rd_core::Digest;
use serde::{Deserialize, Serialize};

use crate::network::{mac_text, Fixed};

pub mod attach;
mod control;
mod create;
mod files;
mod health;
mod lifecycle;
mod logs;
pub mod powers;
mod records;
pub mod stats;

pub use control::Changes;
pub use files::{add_text, pack, tar_to, unpack, CommitOptions, FileStat};
pub use tar::Builder;
pub use health::{Health, Healthcheck, HealthOptions};
pub use lifecycle::ExecOptions;
pub use logs::{LogOptions, LogPiece};
#[cfg(target_os = "linux")]
pub(crate) use logs::write_piece;
pub(crate) use logs::Tail;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Created,
    Running,
    /// Congelado: continua na memória, sem gastar CPU.
    Paused,
    /// Caiu e vai ser ligado de novo pela política de reinício.
    Restarting,
    Exited,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Status::Created => "criado",
            Status::Running => "em execução",
            Status::Paused => "pausado",
            Status::Restarting => "reiniciando",
            Status::Exited => "parado",
        }
    }

    pub fn is_active(self) -> bool {
        matches!(self, Status::Running | Status::Paused | Status::Restarting)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MountSpec {
    /// `bind` (pasta/arquivo do host), `volume` (volume do RustDock) ou `tmpfs`
    /// (na memória, some quando o contêiner para).
    pub kind: String,
    /// Caminho absoluto no host, nome do volume ou opções do `tmpfs`.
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
    /// Com colchetes em IPv6, para a porta poder vir depois.
    pub fn shown_ip(&self) -> String {
        if self.host_ip.contains(':') { format!("[{}]", self.host_ip) } else { self.host_ip.clone() }
    }

    pub fn short(&self) -> String {
        let ip = if self.host_ip == "0.0.0.0" || self.host_ip == "::" { String::new() } else { format!("{}:", self.shown_ip()) };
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
    /// Outras redes, além da principal.
    #[serde(default)]
    pub extra_networks: Vec<String>,
    /// Outros nomes pelos quais os vizinhos de rede o encontram.
    #[serde(default)]
    pub aliases: Vec<String>,
    /// Endereços escolhidos pela pessoa, em cada rede.
    #[serde(default)]
    pub fixed: BTreeMap<String, Fixed>,
    /// Nomes fixos para este contêiner, como `servidor:10.0.0.5`.
    #[serde(default)]
    pub extra_hosts: Vec<String>,
    #[serde(default)]
    pub healthcheck: Option<Healthcheck>,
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
    #[serde(default)]
    pub extra: Extra,
}

/// Opções menos comuns, todas desligadas por padrão. As mesmas no pedido de
/// criação e no contêiner pronto.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Extra {
    /// Quantas palavras de `argv` são do entrypoint; o resto é o comando.
    pub entrypoint_len: usize,
    /// A entrada fecha quando quem mandava sair.
    pub stdin_once: bool,
    /// Todos os poderes e dispositivos do computador.
    pub privileged: bool,
    /// Poderes do root a mais e a menos, com os nomes do Linux, ou `ALL`.
    pub cap_add: Vec<String>,
    pub cap_drop: Vec<String>,
    /// Os arquivos da imagem ficam só para leitura.
    pub read_only: bool,
    pub no_new_privileges: bool,
    /// `None` é o filtro padrão, `unconfined` é nenhum e o resto é o texto de
    /// um perfil no formato do Docker.
    pub seccomp: Option<String>,
    pub devices: Vec<Device>,
    pub dns: Vec<String>,
    pub dns_search: Vec<String>,
    pub dns_options: Vec<String>,
    pub ulimits: Vec<Ulimit>,
    pub sysctls: BTreeMap<String, String>,
    pub shm_size: Option<u64>,
    /// Um processo 1 pequeno, que recolhe os processos que ficarem órfãos.
    pub init: bool,
    pub group_add: Vec<String>,
    pub oom_score_adj: Option<i32>,
    /// `host` ou `container:<id>`.
    pub pid_mode: Option<String>,
    pub ipc_mode: Option<String>,
    pub cpuset: Option<String>,
    pub cpu_shares: Option<u64>,
    /// Memória mais swap; -1 é sem limite de swap.
    pub memory_swap: Option<i64>,
    pub memory_reservation: Option<u64>,
    /// De que tamanho o registro começa outro arquivo, e quantos ficam.
    pub log_size: Option<u64>,
    pub log_files: Option<u32>,
    pub secrets: Vec<crate::secret::SecretUse>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Device {
    pub host: String,
    pub container: String,
    /// Alguma mistura de `r`, `w` e `m`.
    pub access: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Ulimit {
    pub name: String,
    /// -1 é sem limite.
    pub soft: i64,
    pub hard: i64,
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
    /// O endereço em cada rede extra.
    #[serde(default)]
    pub extra_ips: BTreeMap<String, String>,
    /// O endereço IPv6 em cada rede que tem.
    #[serde(default)]
    pub ips6: BTreeMap<String, String>,
    /// Só para quem tem verificação de saúde, e enquanto roda.
    #[serde(default)]
    pub health: Option<Health>,
    #[serde(default)]
    pub cgroup: Option<String>,
    #[serde(default)]
    pub rootless: bool,
    #[serde(default)]
    pub restart_count: u32,
    /// O Linux matou por falta de memória.
    #[serde(default)]
    pub oom_killed: bool,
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
            extra_ips: BTreeMap::new(),
            ips6: BTreeMap::new(),
            health: None,
            cgroup: None,
            rootless: false,
            restart_count: 0,
            oom_killed: false,
            warnings: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ContainerRecord {
    pub config: ContainerConfig,
    pub state: ContainerState,
}

impl ContainerConfig {
    /// Todas as redes, a principal primeiro.
    pub fn networks(&self) -> impl Iterator<Item = &String> {
        std::iter::once(&self.network).chain(&self.extra_networks)
    }

    /// A política de reinício manda ligar de novo?
    pub fn should_restart(&self, code: i32, state: &ContainerState) -> bool {
        if state.stop_requested {
            return false;
        }
        match self.restart.split_once(':') {
            Some((_, max)) => code != 0 && max.parse().is_ok_and(|max: u32| state.restart_count < max),
            None if self.restart == "on-failure" => code != 0,
            None => matches!(self.restart.as_str(), "always" | "unless-stopped"),
        }
    }
}

/// Políticas aceitas: `no`, `always`, `unless-stopped`, `on-failure[:N]`.
pub fn valid_restart(policy: &str) -> bool {
    match policy.split_once(':') {
        Some((kind, max)) => kind == "on-failure" && max.parse::<u32>().is_ok(),
        None => matches!(policy, "no" | "always" | "unless-stopped" | "on-failure"),
    }
}

impl ContainerRecord {
    /// Deve voltar quando o computador liga? Como no Docker: `always` volta até
    /// se a pessoa parou; os outros, só se não foi ela.
    pub fn returns_after_boot(&self) -> bool {
        let ContainerRecord { config, state } = self;
        // Sem código de saída, o que parou o contêiner foi o desligamento.
        let code = state.exit_code.unwrap_or(1);
        state.started_at.is_some() && (config.restart == "always" || config.should_restart(code, state))
    }

    pub fn entrypoint(&self) -> &[String] {
        &self.config.argv[..self.config.extra.entrypoint_len.min(self.config.argv.len())]
    }

    pub fn command(&self) -> &[String] {
        &self.config.argv[self.config.extra.entrypoint_len.min(self.config.argv.len())..]
    }

    /// O endereço nesta rede.
    pub fn address(&self, network: &str) -> Option<&str> {
        if self.config.network == network { self.state.ip.as_deref() } else { self.state.extra_ips.get(network).map(String::as_str) }
    }

    pub fn address6(&self, network: &str) -> Option<&str> {
        self.state.ips6.get(network).map(String::as_str)
    }

    /// O endereço físico da placa nesta rede; vazio se ainda não tiver.
    pub fn mac(&self, network: &str) -> String {
        let chosen = self.config.fixed.get(network).and_then(|f| f.mac.clone());
        chosen.unwrap_or_else(|| mac_text(self.address(network).unwrap_or("")))
    }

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
    pub extra_networks: Vec<String>,
    pub aliases: Vec<String>,
    pub fixed: BTreeMap<String, Fixed>,
    pub extra_hosts: Vec<String>,
    /// O que mudar na verificação de saúde da imagem.
    pub healthcheck: HealthOptions,
    pub labels: BTreeMap<String, String>,
    pub memory: Option<u64>,
    pub cpus: Option<f64>,
    pub pids_limit: Option<u64>,
    pub restart: Option<String>,
    pub auto_remove: bool,
    pub stop_signal: Option<String>,
    pub stop_timeout: Option<u64>,
    pub platform: Option<String>,
    pub extra: Extra,
}

/// Código de saída de um processo: se morreu por sinal, 128+sinal (como o shell).
pub fn exit_code_of(status: std::process::ExitStatus) -> i32 {
    #[cfg(unix)]
    if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(&status) {
        return 128 + signal;
    }
    status.code().unwrap_or(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> ContainerConfig {
        let base = serde_json::json!({"id": "a", "name": "a", "image_ref": "a", "image_id": "a", "image_manifest": "a", "created": "",
            "argv": ["a"], "env": [], "workdir": "/", "hostname": "a", "network": "bridge"});
        serde_json::from_value(base).unwrap()
    }

    #[test]
    fn who_returns_after_boot() {
        let mut c = ContainerRecord { config: config(), state: ContainerState::default() };
        let mut check = |policy: &str, stopped: bool, code: Option<i32>, started: bool| {
            c.config.restart = policy.into();
            (c.state.stop_requested, c.state.exit_code, c.state.started_at) = (stopped, code, started.then(String::new));
            c.returns_after_boot()
        };
        assert!(check("always", true, Some(0), true) && !check("always", false, None, false));
        assert!(check("unless-stopped", false, Some(0), true) && !check("unless-stopped", true, Some(0), true));
        assert!(check("on-failure", false, None, true) && !check("on-failure", false, Some(0), true));
        assert!(!check("no", false, None, true));
    }

    #[test]
    fn restart_policies() {
        let mut cfg = config();
        let mut state = ContainerState { restart_count: 2, ..Default::default() };
        let mut again = |policy: &str, code: i32, state: &ContainerState| {
            assert!(valid_restart(policy));
            cfg.restart = policy.into();
            cfg.should_restart(code, state)
        };
        assert!(!again("no", 1, &state));
        assert!(again("always", 0, &state) && again("unless-stopped", 0, &state));
        assert!(again("on-failure", 1, &state) && !again("on-failure", 0, &state));
        assert!(again("on-failure:3", 1, &state) && !again("on-failure:2", 1, &state));
        state.stop_requested = true;
        assert!(!again("always", 1, &state));
        assert!(!valid_restart("on-failure:") && !valid_restart("sempre") && !valid_restart("always:2"));
    }
}
