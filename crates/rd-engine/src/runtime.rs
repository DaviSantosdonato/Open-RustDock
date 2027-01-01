//! O que roda um contêiner. A parte que fala com o kernel fica em
//! `runtime/linux`; nos outros sistemas as mesmas funções explicam que falta
//! um Linux, e o resto do programa (imagens, registro, volumes) funciona.

use std::collections::BTreeMap;
use std::path::PathBuf;

use rd_core::error::{Error, Result};
use serde::{Deserialize, Serialize};

use crate::container::{Extra, Ulimit};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(not(target_os = "linux"))]
#[path = "runtime/unsupported.rs"]
mod linux;

pub use linux::{enter, exec_main, first_time_since_boot, init_main, is_root, overlay_works, remove_bridge, run_step, signal, start_detached, supervise, with_files, View};
#[cfg(target_os = "linux")]
pub use crate::nft::{Pass, Wall, Zone};
pub(crate) use linux::{clear, freeze, plug_live, refresh_hosts, raise_bridge, resolvers, set_limits, unplug_live};
#[cfg(target_os = "linux")]
pub use linux::{answer_for, attach, attach_here, call_attendant, default_socket, guard, in_net, open_tunnel, route_through, wait_attach, Relay};

/// Pasta ou arquivo do host que aparece dentro do contêiner.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BindMount {
    pub source: PathBuf,
    pub target: String,
    pub read_only: bool,
    /// Pasta na memória: `source` traz as opções dela.
    #[serde(default)]
    pub in_memory: bool,
}

/// De onde vêm os arquivos do contêiner.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Rootfs {
    /// Uma pasta comum, só deste contêiner.
    Folder(PathBuf),
    /// A imagem embaixo, intocada, e só as mudanças em `upper`.
    Overlay { lower: PathBuf, upper: PathBuf, work: PathBuf, merged: PathBuf },
}

/// Ponta da rede que fica dentro do contêiner.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BridgeNet {
    /// Endereço físico da placa.
    pub mac: [u8; 6],
    /// Em IPv4 e, se a rede tiver, em IPv6.
    pub ends: Vec<End>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct End {
    pub ip: std::net::IpAddr,
    pub prefix: u8,
    /// Por onde se chega à internet; uma rede interna não tem.
    pub gateway: Option<std::net::IpAddr>,
}

/// O programa a rodar, igual para `run`, `exec` e os passos do build.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Program {
    pub argv: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub workdir: String,
    pub user: Option<String>,
    pub tty: bool,
    #[serde(default)]
    pub guard: Guard,
}

/// O que o programa pode fazer.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Guard {
    /// Os números dos poderes do root que ficam.
    pub caps: Vec<u32>,
    pub no_new_privileges: bool,
    /// Como em `Extra::seccomp`.
    pub seccomp: Option<String>,
    pub groups: Vec<String>,
    pub ulimits: Vec<Ulimit>,
}

impl Guard {
    pub fn new(extra: &Extra) -> Result<Guard> {
        Ok(Guard {
            caps: extra.caps()?,
            no_new_privileges: extra.no_new_privileges,
            seccomp: if extra.privileged { Some("unconfined".into()) } else { extra.seccomp.clone() },
            groups: extra.group_add.clone(),
            ulimits: extra.ulimits.clone(),
        })
    }
}

/// Tudo o que o processo `__init` precisa para montar o contêiner.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InitSpec {
    pub rootfs: Rootfs,
    pub hostname: String,
    pub mounts: Vec<BindMount>,
    /// Uma por rede, a principal primeiro.
    pub bridges: Vec<BridgeNet>,
    pub program: Program,
    #[serde(default)]
    pub extra: Extra,
    /// Processo de quem ele divide os processos, a memória ou a rede.
    #[serde(default)]
    pub share_pid: Option<i32>,
    #[serde(default)]
    pub share_ipc: Option<i32>,
    #[serde(default)]
    pub share_net: Option<i32>,
    /// Cada segredo, na ordem de `extra.secrets`, em hexadecimal.
    #[serde(default)]
    pub secrets: Vec<String>,
}

/// Rodar mais um programa em um contêiner que já está ligado.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExecSpec {
    pub pid: i32,
    pub rootless: bool,
    pub cgroup: Option<PathBuf>,
    pub program: Program,
}

/// Um `RUN` do Dockerfile.
#[derive(Clone, Debug)]
pub struct StepSpec {
    pub rootfs: PathBuf,
    pub mounts: Vec<BindMount>,
    pub program: Program,
    pub network: StepNetwork,
}

#[derive(Clone, Debug)]
pub enum StepNetwork {
    /// A do computador.
    Host,
    None,
    /// Só dele, com saída para a internet.
    Own(Box<crate::network::Network>, BridgeNet),
}

/// Quem acompanha um passo de perto.
pub struct Listen<'a> {
    /// Recebe o que o comando escreve.
    pub say: &'a mut dyn FnMut(&[u8]),
    /// Olhado o tempo todo: quando vira `true` o comando para.
    pub stopped: &'a dyn Fn() -> bool,
}

pub fn is_supported() -> bool {
    cfg!(target_os = "linux")
}

pub fn ensure_supported() -> Result<()> {
    if is_supported() {
        return Ok(());
    }
    Err(Error::other(
        "contêineres precisam de um Linux. No Windows, abra o aplicativo Open RustDock, que cuida disso sozinho, \
         ou use o rustdock dentro do WSL 2",
    ))
}

pub fn kernel_release() -> String {
    match std::fs::read_to_string("/proc/sys/kernel/osrelease") {
        Ok(s) => s.trim().to_string(),
        Err(_) => format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
    }
}

pub fn cgroup_info() -> &'static str {
    match (is_supported(), std::path::Path::new("/sys/fs/cgroup/cgroup.controllers").exists()) {
        (true, true) => "cgroups v2",
        (true, false) => "sem cgroups v2: limites de memória e CPU não funcionam neste kernel",
        (false, _) => "indisponível fora do Linux",
    }
}
