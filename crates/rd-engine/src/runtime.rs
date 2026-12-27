//! Runtime de contêineres do RustDock: namespaces Linux, pivot_root, cgroups
//! v2, rede bridge/veth (netlink puro), TTY (pty) e supervisão de processos.
//!
//! Todo o código que toca o kernel fica em `runtime_linux.rs` (Linux). Nas
//! outras plataformas as funções de execução respondem com erro explicativo;
//! o resto da CLI (imagens, registro, volumes, build de Dockerfile que só
//! precisa do runtime para RUN) continua funcionando.

use std::collections::BTreeMap;
use std::path::PathBuf;

use rd_core::error::{Error, Result};
use serde::{Deserialize, Serialize};



/// Remove do host a bridge e o NAT de uma rede apagada.
pub fn remove_bridge(_bridge: &str) {
    #[cfg(target_os = "linux")]
    {
        if let Ok(mut nl) = crate::netlink::Netlink::open() {
            let _ = nl.delete_link(_bridge);
        }
        let _ = crate::nft::remove_table(_bridge);
    }
}

/// Mount já resolvido para o runtime (o volume nomeado já virou caminho no host).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BindMount {
    pub source: PathBuf,
    pub target: String,
    pub read_only: bool,
}

/// Dados passados ao processo `__init` (PID 1 dentro dos namespaces).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InitSpec {
    pub container_id: String,
    pub rootfs: PathBuf,
    pub argv: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub workdir: String,
    pub user: Option<String>,
    pub hostname: String,
    pub tty: bool,
    pub mounts: Vec<BindMount>,
    /// `(ip, prefixo, gateway, interface_do_par)` quando a rede é bridge.
    pub bridge: Option<BridgeNet>,
    /// Arquivos a criar dentro do rootfs antes de rodar (resolv.conf, hosts, hostname).
    pub sys_files: BTreeMap<String, String>,
    /// Tenta desmontar/proteger `/sys` (bind somente leitura do host).
    pub mount_sys: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct BridgeNet {
    pub peer_iface: String,
    pub ip: String,
    pub prefix: u8,
    pub gateway: String,
}

/// Dados para o processo `__exec` (executar comando em contêiner rodando).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExecSpec {
    pub container_id: String,
    pub pid: i32,
    pub rootless: bool,
    pub argv: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub workdir: String,
    pub user: Option<String>,
    pub tty: bool,
}

/// Dados para o processo `__step` (RUN/COPY do build e testes do runtime).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StepSpec {
    pub rootfs: PathBuf,
    pub argv: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub workdir: String,
    pub user: Option<String>,
    pub hostname: String,
    pub tty: bool,
    pub mounts: Vec<BindMount>,
    /// Isola o sistema de arquivos/UTS/IPC (true para RUN de build).
    pub isolate: bool,
}

pub fn is_supported() -> bool {
    cfg!(target_os = "linux")
}

pub fn ensure_supported() -> Result<()> {
    if is_supported() {
        return Ok(());
    }
    Err(Error::other(
        "este comando precisa do runtime Linux do RustDock, que roda contêineres com namespaces do kernel. \
         No Windows, use o WSL 2 (wsl) ou uma máquina Linux; `login`, `pull`, `push`, `images`, `search` e `inspect` funcionam aqui.",
    ))
}

#[cfg(target_os = "linux")]
pub fn is_root() -> bool {
    unsafe { libc::geteuid() == 0 }
}

#[cfg(not(target_os = "linux"))]
pub fn is_root() -> bool {
    false
}

#[cfg(target_os = "linux")]
pub fn pid_alive(pid: i32) -> bool {
    if pid <= 0 {
        return false;
    }
    // zumbi conta como morto
    if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        if let Some(rest) = stat.rsplit_once(')') {
            if rest.1.trim_start().starts_with('Z') {
                return false;
            }
        }
    } else {
        return false;
    }
    unsafe {
        let r = libc::kill(pid, 0);
        if r == 0 {
            return true;
        }
        let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
        err == libc::EPERM
    }
}

#[cfg(not(target_os = "linux"))]
pub fn pid_alive(_pid: i32) -> bool {
    false
}

pub fn kernel_release() -> String {
    #[cfg(target_os = "linux")]
    {
        if let Ok(s) = std::fs::read_to_string("/proc/sys/kernel/osrelease") {
            return s.trim().to_string();
        }
    }
    format!("{} {}", std::env::consts::OS, std::env::consts::ARCH)
}

/// Descreve o estado dos cgroups v2 disponíveis.
pub fn cgroup_info() -> String {
    #[cfg(target_os = "linux")]
    {
        if std::path::Path::new("/sys/fs/cgroup/cgroup.controllers").exists() {
            return "cgroups v2 (limites best-effort por contêiner)".into();
        }
        return "cgroups v2 indisponíveis neste kernel".into();
    }
    #[cfg(not(target_os = "linux"))]
    {
        "indisponível fora do Linux".into()
    }
}

#[cfg(target_os = "linux")]
pub fn kill_pid(pid: i32, sig: i32) -> Result<()> {
    if pid <= 0 {
        return Err(Error::other("pid inválido"));
    }
    let r = unsafe { libc::kill(pid, sig) };
    if r == 0 {
        return Ok(());
    }
    let e = std::io::Error::last_os_error();
    // processo já sumiu não é erro para sinalizar
    if e.raw_os_error() == Some(libc::ESRCH) {
        return Ok(());
    }
    Err(Error::other(format!("não deu para enviar o sinal {sig} ao processo {pid}: {e}")))
}

#[cfg(not(target_os = "linux"))]
pub fn kill_pid(_pid: i32, _sig: i32) -> Result<()> {
    ensure_supported()
}

// ---------------------------------------------------------------------------
// Supervisão e subcomandos (Linux)
// ---------------------------------------------------------------------------

/// Roda um contêiner até parar, aplicando política de reinício. Chamado pelo
/// subcomando oculto `__supervise <id>` (processo destacado ou em primeiro plano).
pub fn supervise(id: &str) -> Result<i32> {
    #[cfg(target_os = "linux")]
    {
        linux::supervise(id)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = id;
        ensure_supported().map(|_| 0)
    }
}

/// Processo `__init`: monta o rootfs nos namespaces já criados e vira PID 1.
pub fn init_main(spec_path: &std::path::Path) -> Result<i32> {
    #[cfg(target_os = "linux")]
    {
        linux::init_process(spec_path)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = spec_path;
        ensure_supported().map(|_| 0)
    }
}

/// Processo `__exec`: entra nos namespaces do contêiner e roda o comando.
pub fn exec_main(spec_path: &std::path::Path) -> Result<i32> {
    #[cfg(target_os = "linux")]
    {
        linux::exec_process(spec_path)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = spec_path;
        ensure_supported().map(|_| 0)
    }
}

/// Processo `__step`: roda o comando de um passo de build já dentro dos
/// namespaces montados pelo `run_step` (lê o `StepSpec` do arquivo).
pub fn step_main(spec_path: &std::path::Path) -> Result<i32> {
    #[cfg(target_os = "linux")]
    {
        linux::step_process(spec_path)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = spec_path;
        ensure_supported().map(|_| 0)
    }
}

/// Roda um passo de build (RUN) dentro do rootfs, isolado. Devolve o código de saída.
pub fn run_step(spec: &StepSpec) -> Result<i32> {
    #[cfg(target_os = "linux")]
    {
        linux::run_step(spec)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = spec;
        ensure_supported().map(|_| 0)
    }
}

#[cfg(target_os = "linux")]
mod linux {
    mod helpers;
    mod init;
    mod supervisor;
    mod exec;
    mod step;

    pub use exec::exec_process;
    pub use init::init_process;
    pub use step::{run_step, step_process};
    pub use supervisor::supervise;
    pub use helpers::*;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_message_explains_wsl() {
        if !is_supported() {
            let msg = ensure_supported().unwrap_err().to_string();
            assert!(msg.contains("WSL"), "{msg}");
        }
    }
}
