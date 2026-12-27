//! Mudar um contêiner que já existe: congelar, trocar nome, limites e redes.

use std::path::Path;

use rd_core::error::{Error, Result};
use rd_core::store::locked;

use super::{valid_restart, ContainerRecord, Status};
use crate::network::Network;
use crate::runtime::{self, BridgeNet};
use crate::util::valid_name;
use crate::Engine;

/// O que mudar em um contêiner. `None` deixa como está.
#[derive(Clone, Debug, Default)]
pub struct Changes {
    pub memory: Option<u64>,
    pub cpus: Option<f64>,
    pub pids_limit: Option<u64>,
    pub restart: Option<String>,
}

impl Engine {
    fn freeze(&self, key: &str, on: bool) -> Result<ContainerRecord> {
        let rec = self.get_container(key)?;
        let (from, to) = if on { (Status::Running, Status::Paused) } else { (Status::Paused, Status::Running) };
        if rec.state.status != from {
            let why = if on { "não está em execução" } else { "não está pausado" };
            return Err(Error::other(format!("o contêiner {} {why}", rec.config.name)));
        }
        let group = rec.state.cgroup.as_ref().ok_or_else(|| Error::other("pausar precisa de root e de cgroups v2"))?;
        runtime::freeze(Path::new(group), on).map_err(|e| Error::other(format!("mudar o contêiner {}: {e}", rec.config.name)))?;
        // Pode ter acabado neste instante: só troca o estado que esperava.
        self.update_record(&rec.config.id, |r| {
            if r.state.status == from {
                r.state.status = to;
            }
        })
    }

    pub fn pause_container(&self, key: &str) -> Result<()> {
        let rec = self.freeze(key, true)?;
        self.container_event(&rec, "pause", &[]);
        Ok(())
    }

    pub fn unpause_container(&self, key: &str) -> Result<()> {
        let rec = self.freeze(key, false)?;
        self.container_event(&rec, "unpause", &[]);
        Ok(())
    }

    pub fn rename_container(&self, key: &str, name: &str) -> Result<()> {
        if !valid_name(name) {
            return Err(Error::other(format!("nome de contêiner inválido: {name} (use letras, números, _ . - e comece por letra ou número)")));
        }
        let id = self.resolve_container(key)?;
        let (old, rec) = locked(&self.containers_lock(), || {
            let list = self.list_containers(true)?;
            if list.iter().any(|c| c.config.name == name) {
                return Err(Error::other(format!("já existe um contêiner chamado {name}")));
            }
            let old = list.into_iter().find(|c| c.config.id == id).map(|c| c.config.name).unwrap_or_default();
            Ok((old, self.update_record(&id, |r| r.config.name = name.into())?))
        })?;
        runtime::refresh_hosts(self, &self.networks_of(&rec));
        self.container_event(&rec, "rename", &[("oldName", old)]);
        Ok(())
    }

    fn networks_of(&self, rec: &ContainerRecord) -> Vec<Network> {
        rec.config.networks().filter_map(|n| self.get_network(n).ok()).collect()
    }

    /// Troca limites e política de reinício, valendo na hora. Devolve avisos.
    pub fn update_container(&self, key: &str, changes: &Changes) -> Result<Vec<String>> {
        if let Some(policy) = changes.restart.as_ref().filter(|r| !valid_restart(r)) {
            return Err(Error::other(format!("política de reinício inválida: {policy} (use no, on-failure[:N], always ou unless-stopped)")));
        }
        let rec = self.get_container(key)?;
        if changes.restart.as_deref().is_some_and(|r| r != "no") && rec.config.auto_remove {
            return Err(Error::other("um contêiner criado com --rm não pode reiniciar sozinho"));
        }
        // Zero tira o limite, como no Docker.
        let rec = self.update_record(&rec.config.id, |r| {
            let c = &mut r.config;
            c.memory = changes.memory.or(c.memory).filter(|m| *m > 0);
            c.cpus = changes.cpus.or(c.cpus).filter(|n| *n > 0.0);
            c.pids_limit = changes.pids_limit.or(c.pids_limit).filter(|n| *n > 0);
            c.restart = changes.restart.clone().unwrap_or_else(|| std::mem::take(&mut c.restart));
        })?;
        let live = rec.state.cgroup.as_ref().filter(|_| rec.state.status.is_active());
        let warnings = live.map(|group| runtime::set_limits(Path::new(group), &rec.config)).unwrap_or_default();
        self.container_event(&rec, "update", &[]);
        Ok(warnings)
    }

    fn ends(net: &Network, ip: &str) -> Option<BridgeNet> {
        let range = net.range()?;
        Some(BridgeNet { ip: ip.parse().ok()?, prefix: range.prefix, gateway: range.gateway() })
    }

    /// Põe o contêiner em mais uma rede, ligado ou não.
    pub fn connect_network(&self, network: &str, key: &str, aliases: &[String]) -> Result<Vec<String>> {
        let network = &self.get_network(network)?.name;
        let rec = self.get_container(key)?;
        let (id, name) = (&rec.config.id, &rec.config.name);
        if rec.config.networks().any(|n| n == network) {
            return Err(Error::other(format!("o contêiner {name} já está na rede {network}")));
        }
        let net = self.usable_network(network)?;
        if !net.is_bridged() || rec.config.network == "host" {
            return Err(Error::other(format!("a rede {} não se mistura com outras", if net.is_bridged() { "host" } else { network })));
        }
        let pid = rec.state.pid.filter(|_| matches!(rec.state.status, Status::Running | Status::Paused));
        let rec = locked(&self.containers_lock(), || {
            let ip = pid.map(|_| self.allocate_ip(&net, id)).transpose()?;
            self.update_record(id, |r| {
                r.config.aliases.extend(aliases.iter().filter(|a| !rec.config.aliases.contains(a)).cloned());
                if r.config.network == "none" {
                    r.config.network = net.name.clone();
                    r.state.ip = ip;
                } else {
                    r.config.extra_networks.push(net.name.clone());
                    r.state.extra_ips.extend(ip.map(|ip| (net.name.clone(), ip)));
                }
            })
        })?;
        let mut warnings = Vec::new();
        if let (Some(pid), Some(ends)) = (pid, rec.address(&net.name).and_then(|ip| Self::ends(&net, ip))) {
            match runtime::plug_live(&net, id, pid, &ends) {
                Ok(w) => warnings = w,
                Err(e) => {
                    let _ = self.leave_network(id, &net.name);
                    return Err(Error::other(format!("ligar {} na rede {network}: {e}", rec.config.name)));
                }
            }
            runtime::refresh_hosts(self, &self.networks_of(&rec));
        }
        self.event("network", "connect", &net.name, [("container".into(), id.clone()), ("name".into(), net.name.clone())].into());
        Ok(warnings)
    }

    /// Tira a rede dos dados do contêiner; outra passa a ser a principal.
    fn leave_network(&self, id: &str, network: &str) -> Result<ContainerRecord> {
        self.update_record(id, |r| {
            r.config.extra_networks.retain(|n| n != network);
            r.state.extra_ips.remove(network);
            if r.config.network == network {
                r.config.network = if r.config.extra_networks.is_empty() { "none".into() } else { r.config.extra_networks.remove(0) };
                r.state.ip = r.state.extra_ips.remove(&r.config.network);
            }
        })
    }

    pub fn disconnect_network(&self, network: &str, key: &str) -> Result<()> {
        let network = &self.get_network(network)?.name;
        let rec = self.get_container(key)?;
        let id = &rec.config.id;
        if !rec.config.networks().any(|n| n == network) {
            return Err(Error::other(format!("o contêiner {} não está na rede {network}", rec.config.name)));
        }
        let net = self.get_network(network)?;
        if !net.is_bridged() {
            return Err(Error::other(format!("um contêiner não sai da rede {network}; crie outro na rede certa")));
        }
        let was_main = rec.config.network == *network;
        let after = self.leave_network(id, network)?;
        if let Some(pid) = rec.state.pid.filter(|_| matches!(rec.state.status, Status::Running | Status::Paused)) {
            let next = was_main.then(|| self.get_network(&after.config.network).ok()).flatten();
            let next = next.and_then(|n| Self::ends(&n, after.state.ip.as_deref()?));
            runtime::unplug_live(&net, id, pid, next.as_ref()).map_err(|e| Error::other(format!("tirar {} da rede {network}: {e}", rec.config.name)))?;
            // Os vizinhos que ficaram deixam de ver o nome dele.
            let mut nets = self.networks_of(&after);
            nets.push(net);
            runtime::refresh_hosts(self, &nets);
        }
        self.event("network", "disconnect", network, [("container".into(), id.clone()), ("name".into(), network.to_string())].into());
        Ok(())
    }

    /// Remove os contêineres parados. Devolve os IDs e o espaço liberado.
    pub fn prune_containers(&self, keep: &dyn Fn(&ContainerRecord) -> bool) -> Result<(Vec<String>, u64)> {
        let (mut gone, mut bytes) = (Vec::new(), 0);
        for c in self.list_containers(true)?.iter().filter(|c| !c.state.status.is_active() && !keep(c)) {
            let size = rd_core::store::Store::dir_size(&self.container_dir(&c.config.id));
            if self.remove_container(&c.config.id, false, false).is_ok() {
                gone.push(c.config.id.clone());
                bytes += size;
            }
        }
        Ok((gone, bytes))
    }
}
