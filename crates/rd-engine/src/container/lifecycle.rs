//! Ligar, parar, esperar e remover.

use std::fs;
use std::io::Read;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use fs2::FileExt;
use rd_core::error::{Error, Result};
use rd_core::store::locked;

use super::create::Env;
use super::{ContainerRecord, Extra, Status};
use crate::runtime::{self, ExecSpec, Program};
use crate::util::{clean_container_path, parse_signal};
use crate::Engine;

const SIGKILL: i32 = 9;
const SIGTERM: i32 = 15;

/// Um programa a mais em um contêiner que já roda. O que faltar é igual ao dele.
#[derive(Clone, Debug, Default)]
pub struct ExecOptions {
    pub argv: Vec<String>,
    /// `CHAVE=valor`, por cima das do contêiner.
    pub env: Vec<String>,
    pub env_files: Vec<std::path::PathBuf>,
    pub workdir: Option<String>,
    pub user: Option<String>,
    pub tty: bool,
    pub privileged: bool,
}

impl Engine {
    /// Zera o que sobrou da vez passada e garante um endereço na rede. Chamado
    /// por quem já cuida do contêiner (`own_container`).
    pub(crate) fn prepare_start(&self, id: &str) -> Result<ContainerRecord> {
        let config = self.read_record(id)?.config;
        let network = self.usable_network(&config.network)?;
        let extras = config.extra_networks.iter().map(|n| self.usable_network(n)).collect::<Result<Vec<_>>>()?;
        locked(&self.containers_lock(), || {
            let (mut extra_ips, mut ips6) = <(BTreeMap<_, _>, BTreeMap<_, _>)>::default();
            for net in std::iter::once(&network).filter(|n| n.is_bridged()).chain(&extras) {
                let fixed = config.fixed.get(&net.name).cloned().unwrap_or_default();
                let (v4, v6) = self.allocate(net, id, &fixed)?;
                extra_ips.insert(net.name.clone(), v4);
                ips6.extend(v6.map(|ip| (net.name.clone(), ip)));
            }
            let ip = extra_ips.remove(&network.name);
            self.update_record(id, |r| {
                r.state = super::ContainerState { ip, extra_ips, ips6, rootless: !runtime::is_root(), ..Default::default() };
            })
        })
    }

    /// Liga em segundo plano. Volta quando o programa começou.
    pub fn start_container(&self, key: &str) -> Result<String> {
        runtime::ensure_supported()?;
        let rec = self.get_container(key)?;
        if !rec.state.status.is_active() {
            if let Err(e) = runtime::start_detached(self, &rec.config.id) {
                // Um `--rm` que nem começou também não fica.
                if rec.config.auto_remove {
                    let _ = self.delete_container(&rec, true);
                }
                return Err(e);
            }
        }
        Ok(rec.config.id)
    }

    /// Liga preso a este terminal e devolve o código de saída.
    pub fn run_foreground(&self, key: &str) -> Result<i32> {
        runtime::ensure_supported()?;
        runtime::supervise(self, &self.resolve_container(key)?, true)
    }

    fn signal(&self, id: &str, signal: i32) -> Result<()> {
        match self.read_record(id).ok().and_then(|r| r.state.pid) {
            Some(pid) if self.has_owner(id) => runtime::signal(pid, signal),
            _ => Ok(()),
        }
    }

    fn wait_stopped(&self, id: &str, limit: Duration) -> bool {
        let until = Instant::now() + limit;
        while self.has_owner(id) {
            if Instant::now() >= until {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        true
    }

    fn force_stop(&self, rec: &ContainerRecord) -> Result<()> {
        let id = &rec.config.id;
        // Com `--rm` ele pode sumir a qualquer momento, e isso já é parar.
        let _ = self.update_record(id, |r| r.state.stop_requested = true);
        self.signal(id, SIGKILL)?;
        if self.wait_stopped(id, Duration::from_secs(10)) {
            return Ok(());
        }
        Err(Error::other(format!("o contêiner {} não parou nem à força", rec.config.name)))
    }

    /// Pede para parar, espera e só depois força.
    pub fn stop_container(&self, key: &str, timeout: Option<u64>) -> Result<()> {
        let rec = self.get_container(key)?;
        if !rec.state.status.is_active() {
            return Ok(());
        }
        let id = &rec.config.id;
        self.update_record(id, |r| r.state.stop_requested = true)?;
        if rec.state.status == Status::Paused {
            // Congelado, o programa não receberia o pedido de parar.
            let _ = self.unpause_container(id);
        }
        self.signal(id, parse_signal(&rec.config.stop_signal).unwrap_or(SIGTERM))?;
        if self.wait_stopped(id, Duration::from_secs(timeout.unwrap_or(rec.config.stop_timeout))) {
            self.container_event(&rec, "stop", &[]);
            return Ok(());
        }
        self.force_stop(&rec)?;
        self.container_event(&rec, "stop", &[]);
        Ok(())
    }

    /// Manda um sinal ao programa do contêiner (SIGKILL se não disserem qual).
    pub fn kill_container(&self, key: &str, signal: Option<&str>) -> Result<()> {
        let signal = match signal {
            Some(s) => parse_signal(s).ok_or_else(|| Error::other(format!("sinal desconhecido: {s}")))?,
            None => SIGKILL,
        };
        let rec = self.get_container(key)?;
        if !rec.state.status.is_active() {
            return Err(Error::other(format!("o contêiner {} não está em execução", rec.config.name)));
        }
        self.container_event(&rec, "kill", &[("signal", signal.to_string())]);
        if signal == SIGKILL {
            return self.force_stop(&rec);
        }
        if parse_signal(&rec.config.stop_signal) == Some(signal) {
            self.update_record(&rec.config.id, |r| r.state.stop_requested = true)?;
        }
        self.signal(&rec.config.id, signal)
    }

    pub fn restart_container(&self, key: &str, timeout: Option<u64>) -> Result<String> {
        let id = self.resolve_container(key)?;
        self.stop_container(&id, timeout)?;
        let id = self.start_container(&id)?;
        self.container_event(&self.read_record(&id)?, "restart", &[]);
        Ok(id)
    }

    /// Religa, uma vez a cada vez que o computador liga, o que tem `--restart`,
    /// e tira o que era `--rm` e foi interrompido.
    pub fn start_after_boot(&self) -> Vec<(String, Result<()>)> {
        let Ok(mut list) = self.list_containers(true) else { return Vec::new() };
        if !runtime::first_time_since_boot(self.store.root()) {
            return Vec::new();
        }
        // Quem divide a rede ou os processos com outro espera por ele.
        list.sort_by_key(|c| (c.config.networks().any(|n| n.starts_with("container:")) || Extra::shares_with(&c.config.extra.pid_mode).is_some() || Extra::shares_with(&c.config.extra.ipc_mode).is_some(), c.config.created.clone()));
        let mut done = Vec::new();
        for c in list.iter().filter(|c| !c.state.status.is_active()) {
            if c.config.auto_remove && c.state.started_at.is_some() {
                let _ = self.delete_container(c, true);
            } else if c.returns_after_boot() {
                done.push((c.config.name.clone(), self.start_container(&c.config.id).map(drop)));
            }
        }
        done
    }

    /// Remove e devolve o nome. Com `volumes`, leva junto os volumes sem nome.
    pub fn remove_container(&self, key: &str, force: bool, volumes: bool) -> Result<String> {
        let rec = match self.get_container(key) {
            Err(Error::Corrupt(_)) if force => return self.remove_damaged(&self.resolve_container(key)?),
            other => other?,
        };
        if rec.state.status.is_active() {
            if !force {
                return Err(Error::other(format!("o contêiner {} está em execução; pare antes ou use -f", rec.config.name)));
            }
            self.force_stop(&rec)?;
        }
        self.delete_container(&rec, volumes)?;
        Ok(rec.config.name)
    }

    /// Sem o cadastro não se sabe dos volumes: eles ficam.
    fn remove_damaged(&self, id: &str) -> Result<String> {
        runtime::clear(id);
        if !self.wait_stopped(id, Duration::from_secs(10)) {
            return Err(Error::other(format!("o contêiner {id} ainda está em execução")));
        }
        let (home, gone) = (self.container_dir(id), self.store.temp_path("removed"));
        fs::rename(&home, &gone).map_err(|e| Error::io(&home, e))?;
        fs::remove_dir_all(&gone).map_err(|e| Error::io(&gone, e))?;
        Ok(id.into())
    }

    pub(crate) fn delete_container(&self, rec: &ContainerRecord, volumes: bool) -> Result<()> {
        // Sai da lista de uma vez; apagar os arquivos pode demorar.
        let home = self.container_dir(&rec.config.id);
        let gone = self.store.temp_path("removed");
        match fs::rename(&home, &gone) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            other => other.map_err(|e| Error::io(&home, e))?,
        }
        runtime::clear(&rec.config.id);
        self.container_event(rec, "destroy", &[]);
        if volumes {
            for m in rec.config.mounts.iter().filter(|m| m.kind == "volume") {
                if self.get_volume(&m.source).is_ok_and(|v| v.anonymous) {
                    // Outro contêiner pode estar usando: aí ele fica.
                    let _ = self.remove_volume(&m.source, false);
                }
            }
        }
        fs::remove_dir_all(&gone).map_err(|e| Error::io(&gone, e))
    }

    /// Espera acabar e devolve o código de saída.
    pub fn wait_container(&self, key: &str) -> Result<i32> {
        let rec = self.get_container(key)?;
        if rec.state.status == Status::Created {
            return Err(Error::other(format!("o contêiner {} ainda não foi iniciado", rec.config.name)));
        }
        if let (true, Some(mut owner)) = (rec.state.status.is_active(), self.open_owner(&rec.config.id)) {
            FileExt::lock_shared(&owner).map_err(|e| Error::other(format!("esperar o contêiner: {e}")))?;
            // O supervisor deixa o código aqui: vale até se ele já foi removido.
            let mut code = String::new();
            if owner.read_to_string(&mut code).is_ok() {
                if let Ok(code) = code.parse() {
                    return Ok(code);
                }
            }
        }
        Ok(self.get_container(&rec.config.id)?.state.exit_code.unwrap_or(1))
    }

    /// Roda mais um programa em um contêiner ligado.
    pub fn exec_container(&self, key: &str, options: ExecOptions) -> Result<i32> {
        let ExecOptions { argv, env, env_files, workdir, user, tty, privileged } = options;
        runtime::ensure_supported()?;
        let ContainerRecord { config, state } = self.get_container(key)?;
        let Some(pid) = state.pid.filter(|_| state.status == Status::Running) else {
            let why = if state.status == Status::Paused { "está pausado; solte com unpause" } else { "não está em execução" };
            return Err(Error::other(format!("o contêiner {} {why}", config.name)));
        };
        let workdir = match workdir {
            Some(w) => clean_container_path(&w).ok_or_else(|| Error::other(format!("a pasta de trabalho precisa começar com /: {w}")))?,
            None => config.workdir,
        };
        let mut all = Env::default();
        all.set_all(config.env);
        env_files.iter().try_for_each(|f| all.read_file(f))?;
        all.set_all(env);
        let mut extra = config.extra;
        extra.privileged |= privileged;
        let guard = runtime::Guard::new(&extra)?;
        let program = Program { argv, env: all.into_map(), workdir, user: user.or(config.user), tty, guard };
        runtime::enter(self, &ExecSpec { pid, rootless: state.rootless, cgroup: state.cgroup.map(Into::into), program })
    }
}
