//! Limites de memória, CPU e processos (cgroups v2).

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::sys::is_root;
use crate::container::ContainerConfig;

const BASE: &str = "/sys/fs/cgroup";
const CONTROLLERS: [&str; 4] = ["+cpu", "+memory", "+pids", "+io"];

pub struct Cgroup(PathBuf);

impl Cgroup {
    /// Cria o grupo e aplica os limites. O que não der vira aviso: o
    /// contêiner roda, mas a pessoa fica sabendo que o limite não vale.
    pub fn create(cfg: &ContainerConfig, warnings: &mut Vec<String>) -> Option<Cgroup> {
        let limits = cfg.memory.is_some() || cfg.cpus.is_some() || cfg.pids_limit.is_some();
        match Self::try_create(&cfg.id) {
            Ok(group) => {
                group.limit(cfg, warnings);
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

    fn limit(&self, cfg: &ContainerConfig, warnings: &mut Vec<String>) {
        let cpu = cfg.cpus.map(|c| format!("{} 100000", (c * 100_000.0).round().max(1000.0) as u64));
        let wanted = [
            ("memory.max", "memória", cfg.memory.map(|m| m.to_string())),
            ("cpu.max", "CPU", cpu),
            ("pids.max", "processos", cfg.pids_limit.map(|p| p.to_string())),
        ];
        for (file, what, value) in wanted {
            let Some(value) = value else { continue };
            if let Err(e) = fs::write(self.0.join(file), value) {
                warnings.push(format!("o limite de {what} não vale aqui: {e}"));
            }
        }
        if cfg.memory.is_some() {
            // Sem isto o excesso iria para o disco em vez de parar no limite.
            let _ = fs::write(self.0.join("memory.swap.max"), "0");
        }
    }

    pub fn add(&self, pid: i32) -> std::io::Result<()> {
        fs::write(self.0.join("cgroup.procs"), pid.to_string())
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    fn empty(&self) {
        let _ = fs::write(self.0.join("cgroup.kill"), "1");
        for _ in 0..50 {
            if !self.0.exists() || fs::remove_dir(&self.0).is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// Quando o contêiner acaba, nenhum processo dele continua.
impl Drop for Cgroup {
    fn drop(&mut self) {
        self.empty();
    }
}
