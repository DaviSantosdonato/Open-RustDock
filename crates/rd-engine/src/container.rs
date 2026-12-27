//! Contêineres: o que se guarda sobre cada um. O que se faz com eles fica em
//! `create` (criar), `records` (ler e gravar), `lifecycle` (ligar, parar,
//! remover) e `logs`.

use std::collections::BTreeMap;
use std::path::PathBuf;

use rd_core::oci::ImageConfig;
use rd_core::Digest;
use serde::{Deserialize, Serialize};

mod create;
mod health;
mod lifecycle;
mod logs;
mod records;

pub use health::{Health, Healthcheck, HealthOptions};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Created,
    Running,
    /// Caiu e vai ser ligado de novo pela política de reinício.
    Restarting,
    Exited,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Status::Created => "criado",
            Status::Running => "em execução",
            Status::Restarting => "reiniciando",
            Status::Exited => "parado",
        }
    }

    pub fn is_active(self) -> bool {
        matches!(self, Status::Running | Status::Restarting)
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
    /// Outras redes, além da principal.
    #[serde(default)]
    pub extra_networks: Vec<String>,
    /// Outros nomes pelos quais os vizinhos de rede o encontram.
    #[serde(default)]
    pub aliases: Vec<String>,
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
    /// Só para quem tem verificação de saúde, e enquanto roda.
    #[serde(default)]
    pub health: Option<Health>,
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
            extra_ips: BTreeMap::new(),
            health: None,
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
    /// O endereço nesta rede.
    pub fn address(&self, network: &str) -> Option<&str> {
        if self.config.network == network { self.state.ip.as_deref() } else { self.state.extra_ips.get(network).map(String::as_str) }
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

    #[test]
    fn restart_policies() {
        let base = serde_json::json!({"id": "a", "name": "a", "image_ref": "a", "image_id": "a", "image_manifest": "a", "created": "",
            "argv": ["a"], "env": [], "workdir": "/", "hostname": "a", "network": "bridge"});
        let mut cfg: ContainerConfig = serde_json::from_value(base).unwrap();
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
