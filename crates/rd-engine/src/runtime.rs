//! O que roda um contêiner. A parte que fala com o kernel fica em
//! `runtime/linux`; nos outros sistemas as mesmas funções explicam que falta
//! um Linux, e o resto do programa (imagens, registro, volumes) funciona.

use std::collections::BTreeMap;
use std::path::PathBuf;

use rd_core::error::{Error, Result};
use serde::{Deserialize, Serialize};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(not(target_os = "linux"))]
#[path = "runtime/unsupported.rs"]
mod linux;

pub use linux::{enter, exec_main, init_main, is_root, overlay_works, remove_bridge, run_step, signal, start_detached, supervise};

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
    pub ip: std::net::Ipv4Addr,
    pub prefix: u8,
    pub gateway: std::net::Ipv4Addr,
}

/// O programa a rodar, igual para `run`, `exec` e os passos do build.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Program {
    pub argv: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub workdir: String,
    pub user: Option<String>,
    pub tty: bool,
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
