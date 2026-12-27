//! Redes do RustDock: bridge (padrão, com NAT e portas publicadas), host e none,
//! mais redes personalizadas com sub-rede própria.

use std::net::Ipv4Addr;

use rd_core::error::{Error, Result};
use rd_core::store::write_atomic;
use serde::{Deserialize, Serialize};

use crate::util::now_rfc3339;
use crate::Engine;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Network {
    pub name: String,
    /// `bridge`, `host`, `none` (as três embutidas) ou `custom`.
    pub kind: String,
    #[serde(default)]
    pub subnet: Option<String>,
    #[serde(default)]
    pub gateway: Option<String>,
    /// Nome da interface bridge no host (até 15 caracteres).
    #[serde(default)]
    pub bridge: Option<String>,
    pub created: String,
    pub builtin: bool,
}

impl Network {
    /// Tem bridge própria no host: a rede embutida `bridge` e as criadas pela pessoa.
    pub fn is_bridged(&self) -> bool {
        self.kind == "bridge" || self.kind == "custom"
    }

    pub fn prefix_len(&self) -> Option<u8> {
        self.subnet.as_ref().and_then(|s| s.split('/').nth(1)).and_then(|p| p.parse().ok())
    }

    /// `("172.30.0.0", 16)` a partir de `172.30.0.0/16`.
    pub fn base_and_prefix(&self) -> Option<(Ipv4Addr, u8)> {
        let subnet = self.subnet.as_ref()?;
        let (addr, prefix) = subnet.split_once('/')?;
        let ip: Ipv4Addr = addr.parse().ok()?;
        let prefix: u8 = prefix.parse().ok()?;
        if prefix > 30 || prefix < 8 {
            return None;
        }
        Some((ip, prefix))
    }

    pub fn gateway_ip(&self) -> Option<Ipv4Addr> {
        self.gateway.as_ref().and_then(|g| g.parse().ok())
    }
}

pub fn builtin_networks() -> Vec<Network> {
    vec![
        Network {
            name: "bridge".into(),
            kind: "bridge".into(),
            subnet: Some("172.30.0.0/16".into()),
            gateway: Some("172.30.0.1".into()),
            bridge: Some(bridge_iface_name("bridge")),
            created: "2026-01-01T00:00:00.000Z".into(),
            builtin: true,
        },
        Network {
            name: "host".into(),
            kind: "host".into(),
            subnet: None,
            gateway: None,
            bridge: None,
            created: "2026-01-01T00:00:00.000Z".into(),
            builtin: true,
        },
        Network {
            name: "none".into(),
            kind: "none".into(),
            subnet: None,
            gateway: None,
            bridge: None,
            created: "2026-01-01T00:00:00.000Z".into(),
            builtin: true,
        },
    ]
}

/// Nome de interface bridge com no máximo 15 caracteres (limite do Linux).
pub fn bridge_iface_name(network: &str) -> String {
    let h = rd_core::Digest::sha256_bytes(network.as_bytes());
    format!("rdbr{}", &h.hex()[..10])
}

pub fn veth_iface_names(network: &str, container_id: &str) -> (String, String) {
    // limite de 15 caracteres: rdv + 8 hex (host) / rdv + 8 hex (container)
    let h1 = rd_core::Digest::sha256_bytes(format!("h:{network}:{container_id}").as_bytes());
    let h2 = rd_core::Digest::sha256_bytes(format!("c:{network}:{container_id}").as_bytes());
    (format!("rdv{}", &h1.hex()[..8]), format!("rdv{}", &h2.hex()[..8]))
}

impl Engine {
    pub fn load_networks(&self) -> Result<Vec<Network>> {
        let path = self.store.networks_file();
        let mut list: Vec<Network> = match std::fs::read(&path) {
            Ok(bytes) if !bytes.is_empty() => serde_json::from_slice(&bytes)
                .map_err(|e| Error::Corrupt(format!("networks.json inválido: {e}")))?,
            _ => Vec::new(),
        };
        for b in builtin_networks() {
            if !list.iter().any(|n| n.name == b.name) {
                list.insert(0, b);
            }
        }
        // embutidas sempre primeiro, na ordem bridge, host, none
        list.sort_by_key(|n| match n.name.as_str() {
            "bridge" => 0,
            "host" => 1,
            "none" => 2,
            _ => 3,
        });
        Ok(list)
    }

    fn save_networks(&self, list: &[Network]) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(list)?;
        write_atomic(&self.store.networks_file(), &bytes)
    }

    pub fn get_network(&self, name: &str) -> Result<Network> {
        self.load_networks()?
            .into_iter()
            .find(|n| n.name == name)
            .ok_or_else(|| Error::other(format!("rede não existe: {name}")))
    }

    pub fn list_networks(&self) -> Result<Vec<Network>> {
        self.load_networks()
    }

    pub fn create_network(&self, name: &str, subnet: Option<&str>) -> Result<Network> {
        if !crate::util::valid_name(name) {
            return Err(Error::other(format!("nome de rede inválido: {name}")));
        }
        let mut list = self.load_networks()?;
        if list.iter().any(|n| n.name == name) {
            return Err(Error::other(format!("já existe uma rede chamada {name}")));
        }
        let subnet = match subnet {
            Some(s) => {
                let (base, prefix) = parse_cidr(s)?;
                if prefix > 28 {
                    return Err(Error::other("a sub-rede precisa ser /28 ou maior (ex.: 172.31.0.0/24)"));
                }
                if list.iter().filter_map(|n| n.base_and_prefix()).any(|(b, p)| overlaps(b, p, base, prefix)) {
                    return Err(Error::other(format!("a sub-rede {s} se sobrepõe a uma rede existente")));
                }
                format!("{base}/{prefix}")
            }
            None => {
                let mut chosen = None;
                for third in 31u8..=254 {
                    let cand = Ipv4Addr::new(172, third, 0, 0);
                    if !list.iter().filter_map(|n| n.base_and_prefix()).any(|(b, p)| overlaps(b, p, cand, 16)) {
                        chosen = Some(format!("{cand}/16"));
                        break;
                    }
                }
                chosen.ok_or_else(|| Error::other("acabaram as sub-redes 172.31–172.254; informe --subnet"))?
            }
        };
        let (base, _) = parse_cidr(&subnet)?;
        let gateway = Ipv4Addr::from(u32::from(base) + 1);
        let net = Network {
            name: name.to_string(),
            kind: "custom".into(),
            subnet: Some(subnet),
            gateway: Some(gateway.to_string()),
            bridge: Some(bridge_iface_name(name)),
            created: now_rfc3339(),
            builtin: false,
        };
        list.push(net.clone());
        self.save_networks(&list)?;
        Ok(net)
    }

    pub fn remove_network(&self, name: &str) -> Result<()> {
        let mut list = self.load_networks()?;
        let Some(net) = list.iter().find(|n| n.name == name) else {
            return Err(Error::other(format!("rede não existe: {name}")));
        };
        if net.builtin {
            return Err(Error::other(format!("a rede embutida {name} não pode ser removida")));
        }
        if self.list_containers(true)?.iter().any(|c| c.config.network == name) {
            return Err(Error::other(format!(
                "a rede {name} ainda tem contêineres; remova-os antes"
            )));
        }
        let bridge = net.bridge.clone();
        list.retain(|n| n.name != name);
        self.save_networks(&list)?;
        if let Some(bridge) = bridge {
            crate::runtime::remove_bridge(&bridge);
        }
        Ok(())
    }

    /// Quantos contêineres (incluindo parados) usam cada rede.
    pub fn network_usage(&self) -> Result<std::collections::BTreeMap<String, usize>> {
        let mut map = std::collections::BTreeMap::new();
        for c in self.list_containers(true)? {
            *map.entry(c.config.network.clone()).or_insert(0) += 1;
        }
        Ok(map)
    }

    /// Escolhe um IP livre na rede, olhando os IPs já reservados pelos contêineres.
    pub fn allocate_ip(&self, network: &Network, exclude_id: Option<&str>) -> Result<String> {
        let Some((base, prefix)) = network.base_and_prefix() else {
            return Err(Error::other(format!("a rede {} não tem sub-rede IPv4", network.name)));
        };
        let base_u32 = u32::from(base);
        let size: u64 = 1u64 << (32 - prefix as u32);
        let used: Vec<Ipv4Addr> = self
            .list_containers(true)?
            .into_iter()
            .filter(|c| c.config.network == network.name && Some(c.config.id.as_str()) != exclude_id)
            .filter_map(|c| c.state.ip.as_ref().and_then(|ip| ip.parse::<Ipv4Addr>().ok()))
            .collect();
        // Do .2 até o penúltimo endereço da faixa.
        for offset in 2..(size.saturating_sub(1)).min(65536) {
            let cand = Ipv4Addr::from(base_u32 + offset as u32);
            if !used.contains(&cand) {
                return Ok(cand.to_string());
            }
        }
        Err(Error::other(format!("não há mais IPs livres na rede {}", network.name)))
    }
}

fn parse_cidr(s: &str) -> Result<(Ipv4Addr, u8)> {
    let (addr, prefix) = s.split_once('/').ok_or_else(|| Error::other(format!("sub-rede inválida: {s} (use ex.: 172.31.0.0/24)")))?;
    let ip: Ipv4Addr = addr.parse().map_err(|_| Error::other(format!("sub-rede inválida: {s}")))?;
    let prefix: u8 = prefix.parse().map_err(|_| Error::other(format!("prefixo inválido em {s}")))?;
    if !(8..=30).contains(&prefix) {
        return Err(Error::other(format!("prefixo fora do intervalo 8–30 em {s}")));
    }
    let mask = if prefix == 0 { 0 } else { u32::MAX << (32 - prefix as u32) };
    let base = Ipv4Addr::from(u32::from(ip) & mask);
    if base != ip {
        return Err(Error::other(format!("use o endereço de rede {base}/{prefix} (sem bits de host)")));
    }
    Ok((base, prefix))
}

fn overlaps(a: Ipv4Addr, ap: u8, b: Ipv4Addr, bp: u8) -> bool {
    let mask = if ap < bp { ap } else { bp };
    let m = u32::MAX << (32 - mask as u32);
    (u32::from(a) & m) == (u32::from(b) & m)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iface_names_fit_limit() {
        let b = bridge_iface_name("bridge");
        assert!(b.len() <= 15, "{b}");
        let (h, c) = veth_iface_names("bridge", "abc123");
        assert!(h.len() <= 15 && c.len() <= 15);
        assert_ne!(h, c);
    }

    #[test]
    fn cidr_validation() {
        assert_eq!(parse_cidr("172.31.0.0/24").unwrap(), (Ipv4Addr::new(172, 31, 0, 0), 24));
        assert!(parse_cidr("172.31.0.1/24").is_err());
        assert!(parse_cidr("172.31.0.0").is_err());
        assert!(parse_cidr("172.31.0.0/31").is_err());
        assert!(overlaps(Ipv4Addr::new(172, 30, 0, 0), 16, Ipv4Addr::new(172, 30, 5, 0), 24));
        assert!(!overlaps(Ipv4Addr::new(172, 30, 0, 0), 16, Ipv4Addr::new(172, 31, 0, 0), 16));
    }
}
