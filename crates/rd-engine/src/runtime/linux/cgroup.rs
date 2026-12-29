//! Limites de memória, CPU e processos (cgroups v2).

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::devices;
use super::sys::is_root;
use crate::container::ContainerConfig;

const BASE: &str = "/sys/fs/cgroup";
const CONTROLLERS: [&str; 5] = ["+cpu", "+memory", "+pids", "+io", "+cpuset"];

const MKNOD: u32 = 27;

pub struct Cgroup(PathBuf);

/// Tira o que sobrou de um contêiner cujo cuidador morreu à força, inclusive
/// programas dele que ainda estejam rodando.
pub fn clear(id: &str) {
    let group = Cgroup(Path::new(BASE).join("rustdock").join(id));
    if group.0.is_dir() {
        group.empty();
    }
}

impl Cgroup {
    /// Cria o grupo e aplica os limites. O que não der vira aviso: o
    /// contêiner roda, mas a pessoa fica sabendo que o limite não vale.
    pub fn create(cfg: &ContainerConfig, warnings: &mut Vec<String>) -> Option<Cgroup> {
        let x = &cfg.extra;
        let limits = cfg.memory.is_some() || cfg.cpus.is_some() || cfg.pids_limit.is_some() || x.cpuset.is_some() || x.cpu_shares.is_some() || x.memory_reservation.is_some();
        match Self::try_create(&cfg.id) {
            Ok(group) => {
                group.limit(cfg, warnings);
                if !x.privileged {
                    if let Err(e) = devices::restrict(&group.0, &x.devices) {
                        // Sem o poder de criar dispositivos o filtro é só um reforço.
                        if !x.devices.is_empty() || x.caps().is_ok_and(|c| c.contains(&MKNOD)) {
                            warnings.push(format!("este kernel não filtra dispositivos ({e}); o contêiner pode alcançar outros"));
                        }
                    }
                }
                Some(group)
            }
            Err(reason) => {
                if limits {
                    let hint = if is_root() { "" } else { " (precisa de root)" };
                    warnings.push(format!("os limites de memória, CPU e processos não valem aqui: {reason}{hint}"));
                }
                None
            }
        }
    }

    fn try_create(id: &str) -> std::io::Result<Cgroup> {
        let parent = Path::new(BASE).join("rustdock");
        fs::create_dir_all(&parent)?;
        for dir in [Path::new(BASE), &parent] {
            // Um por vez: um controlador ausente não pode derrubar os outros.
            for controller in CONTROLLERS {
                let _ = fs::write(dir.join("cgroup.subtree_control"), controller);
            }
        }
        // Sobra de um desligamento forçado.
        let group = Cgroup(parent.join(id));
        group.empty();
        fs::create_dir(&group.0)?;
        Ok(group)
    }

    pub fn limit(&self, cfg: &ContainerConfig, warnings: &mut Vec<String>) {
        let cpu = cfg.cpus.map(|c| format!("{} 100000", (c * 100_000.0).round().max(1000.0) as u64));
        let x = &cfg.extra;
        // O Docker vai de 2 a 262144; o kernel novo, de 1 a 10000.
        let weight = x.cpu_shares.filter(|s| *s > 0).map(|s| (1 + s.saturating_sub(2) * 9999 / 262_142).to_string());
        let wanted = [
            ("cpuset.cpus", "CPUs escolhidas", x.cpuset.clone().filter(|s| !s.is_empty())),
            ("cpu.weight", "peso de CPU", weight),
            ("memory.low", "memória reservada", x.memory_reservation.map(|m| m.to_string())),
            ("memory.max", "memória", cfg.memory.map(|m| m.to_string())),
            ("cpu.max", "CPU", cpu),
            ("pids.max", "processos", cfg.pids_limit.map(|p| (p + 1).to_string())),
        ];
        for (file, what, value) in wanted {
            let Some(value) = value else { continue };
            if let Err(e) = fs::write(self.0.join(file), value) {
                warnings.push(format!("o limite de {what} não vale aqui: {e}"));
            }
        }
        if let Some(memory) = cfg.memory {
            // Sem isto o excesso iria para o disco em vez de parar no limite.
            let swap = match x.memory_swap {
                Some(-1) => "max".into(),
                Some(total) => (total.max(0) as u64).saturating_sub(memory).to_string(),
                None => "0".into(),
            };
            let _ = fs::write(self.0.join("memory.swap.max"), swap);
        }
    }

    pub fn add(&self, pid: i32) -> std::io::Result<()> {
        fs::write(self.0.join("cgroup.procs"), pid.to_string())
    }

    /// O kernel já matou alguém daqui por falta de memória?
    pub fn ran_out_of_memory(&self) -> bool {
        let events = fs::read_to_string(self.0.join("memory.events")).unwrap_or_default();
        events.lines().any(|l| l.strip_prefix("oom_kill ").is_some_and(|n| n != "0"))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    fn empty(&self) {
        let _ = fs::write(self.0.join("cgroup.kill"), "1");
        // Com o computador cheio, o kernel demora a soltar a memória dos que saíram.
        for _ in 0..400 {
            if !self.0.exists() || remove_tree(&self.0) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// De dentro para fora: o contêiner pode ter criado grupos dentro do dele, e o
/// kernel só apaga os vazios. Os arquivos somem junto.
fn remove_tree(dir: &Path) -> bool {
    let inside = fs::read_dir(dir).into_iter().flatten().flatten();
    for one in inside.filter(|e| e.file_type().is_ok_and(|t| t.is_dir())) {
        remove_tree(&one.path());
    }
    fs::remove_dir(dir).is_ok()
}

/// Muda os limites de um contêiner que já roda. Devolve o que não valeu.
pub fn set_limits(group: &Path, cfg: &ContainerConfig) -> Vec<String> {
    let group = std::mem::ManuallyDrop::new(Cgroup(group.to_path_buf()));
    let mut warnings = Vec::new();
    // Tirar um limite também é mudar.
    for (file, unset) in [("memory.max", cfg.memory.is_none()), ("memory.swap.max", cfg.memory.is_none()), ("cpu.max", cfg.cpus.is_none()), ("pids.max", cfg.pids_limit.is_none())] {
        if unset {
            let _ = fs::write(group.0.join(file), "max");
        }
    }
    group.limit(cfg, &mut warnings);
    warnings
}

/// Congela ou solta todos os processos do grupo e espera acontecer.
pub fn freeze(group: &Path, on: bool) -> std::io::Result<()> {
    fs::write(group.join("cgroup.freeze"), if on { "1" } else { "0" })?;
    let wanted = format!("frozen {}", u8::from(on));
    for _ in 0..500 {
        if fs::read_to_string(group.join("cgroup.events"))?.lines().any(|l| l == wanted) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "o kernel não respondeu a tempo"))
}

/// Quando o contêiner acaba, nenhum processo dele continua.
impl Drop for Cgroup {
    fn drop(&mut self) {
        self.empty();
    }
}
