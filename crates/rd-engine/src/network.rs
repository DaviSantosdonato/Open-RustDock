//! Redes: `bridge` (a padrão, com internet e portas publicadas), `host`, `none`
//! e as criadas pela pessoa, cada uma com a sua faixa de endereços.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::net::Ipv4Addr;
use std::str::FromStr;

use rd_core::error::{Error, Result};
use rd_core::store::{locked, write_atomic};
use serde::{Deserialize, Serialize};

use crate::util::{now_rfc3339, valid_name};
use crate::Engine;

/// Uma faixa de endereços, como `172.30.0.0/16`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Range {
    pub base: Ipv4Addr,
    pub prefix: u8,
}

impl Range {
    fn new(base: Ipv4Addr, prefix: u8) -> Range {
        Range { base, prefix }
    }

    fn mask(prefix: u8) -> u32 {
        u32::MAX.checked_shl(32 - u32::from(prefix)).unwrap_or(0)
    }

    fn contains(self, ip: Ipv4Addr) -> bool {
        (u32::from(ip) ^ u32::from(self.base)) & Self::mask(self.prefix) == 0
    }

    fn overlaps(self, other: Range) -> bool {
        self.contains(other.base) || other.contains(self.base)
    }

    /// O primeiro endereço é do computador.
    pub fn gateway(self) -> Ipv4Addr {
        Ipv4Addr::from(u32::from(self.base) + 1)
    }

    /// Os que sobram para os contêineres.
    fn addresses(self) -> impl Iterator<Item = Ipv4Addr> {
        let base = u32::from(self.base);
        (base + 2..base | !Self::mask(self.prefix)).map(Ipv4Addr::from)
    }
}

impl fmt::Display for Range {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.base, self.prefix)
    }
}

impl FromStr for Range {
    type Err = Error;

    fn from_str(s: &str) -> Result<Range> {
        let bad = || Error::other(format!("faixa de endereços inválida: {s} (exemplo: 172.31.0.0/24)"));
        let (base, prefix) = s.split_once('/').ok_or_else(bad)?;
        let base: Ipv4Addr = base.parse().map_err(|_| bad())?;
        let prefix: u8 = prefix.parse().map_err(|_| bad())?;
        if !(8..=28).contains(&prefix) {
            return Err(Error::other(format!("a faixa {s} precisa estar entre /8 e /28")));
        }
        let start = Ipv4Addr::from(u32::from(base) & Self::mask(prefix));
        if start != base {
            return Err(Error::other(format!("a faixa {s} começa em {start}: use {start}/{prefix}")));
        }
        Ok(Range { base, prefix })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Network {
    pub name: String,
    /// `bridge`, `host`, `none` (as três embutidas) ou `custom`.
    pub kind: String,
    #[serde(default)]
    pub subnet: Option<String>,
    #[serde(default)]
    pub gateway: Option<String>,
    /// Interface no computador (até 15 letras, limite do Linux).
    #[serde(default)]
    pub bridge: Option<String>,
    pub created: String,
    pub builtin: bool,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
}

impl Network {
    fn isolated(name: &str, kind: &str, range: Range, created: String) -> Network {
        let bridge = Some(short_name("rdbr", name));
        let (subnet, gateway) = (Some(range.to_string()), Some(range.gateway().to_string()));
        Network { name: name.into(), kind: kind.into(), subnet, gateway, bridge, created, builtin: kind != "custom", labels: BTreeMap::new() }
    }

    fn builtin() -> [Network; 3] {
        const SINCE: &str = "2026-01-01T00:00:00.000Z";
        let bare = |name: &str| Network { name: name.into(), kind: name.into(), subnet: None, gateway: None, bridge: None, created: SINCE.into(), builtin: true, labels: BTreeMap::new() };
        let range = Range::new(Ipv4Addr::new(172, 30, 0, 0), 16);
        [Network::isolated("bridge", "bridge", range, SINCE.into()), bare("host"), bare("none")]
    }

    /// Outros programas esperam um número comprido, como nos contêineres.
    pub fn id(&self) -> String {
        rd_core::Digest::sha256_bytes(format!("{}\n{}", self.name, self.created).as_bytes()).hex().to_string()
    }

    /// A rede é de outro contêiner: devolve o ID dele.
    pub fn owner(&self) -> Option<&str> {
        self.name.strip_prefix("container:")
    }

    /// Tem rede própria, separada da do computador.
    pub fn is_bridged(&self) -> bool {
        self.kind == "bridge" || self.kind == "custom"
    }

    pub fn range(&self) -> Option<Range> {
        self.subnet.as_ref()?.parse().ok()
    }

    pub fn bridge_name(&self) -> String {
        self.bridge.clone().unwrap_or_else(|| short_name("rdbr", &self.name))
    }
}

fn short_name(prefix: &str, text: &str) -> String {
    let hash = rd_core::Digest::sha256_bytes(text.as_bytes());
    format!("{prefix}{}", &hash.hex()[..10])
}

/// Nome do cabo de um contêiner no computador.
pub fn cable_name(network: &str, container: &str) -> String {
    short_name("rdv", &format!("{network}:{container}"))
}

/// Faixas que o computador já usa, com a interface de cada uma.
fn host_ranges() -> Vec<(String, Range)> {
    parse_routes(&std::fs::read_to_string("/proc/net/route").unwrap_or_default())
}

fn parse_routes(table: &str) -> Vec<(String, Range)> {
    let route = |line: &str| {
        let cols: Vec<&str> = line.split_whitespace().collect();
        let number = |i: usize| u32::from_str_radix(cols.get(i)?, 16).ok();
        let (base, mask) = (Ipv4Addr::from(number(1)?.to_ne_bytes()), number(7)?);
        // A rota padrão cobre tudo e não é uma rede de verdade.
        (mask != 0).then(|| (cols[0].to_string(), Range::new(base, mask.count_ones() as u8)))
    };
    table.lines().skip(1).filter_map(route).collect()
}

/// Uma faixa particular que ninguém usa. Nunca uma da internet: os
/// contêineres deixariam de alcançar os sites que moram nela.
fn free_range(taken: &[Range]) -> Result<Range> {
    let private = (30..=31).map(|n| (172, n)).chain((100..=250).map(|n| (10, n)));
    private
        .map(|(a, b)| Range::new(Ipv4Addr::new(a, b, 0, 0), 16))
        .find(|r| !taken.iter().any(|t| t.overlaps(*r)))
        .ok_or_else(|| Error::other("não sobrou faixa de endereços livre; escolha uma com --subnet"))
}

impl Engine {
    pub fn list_networks(&self) -> Result<Vec<Network>> {
        let saved: Vec<Network> = match std::fs::read(self.store.networks_file()) {
            Ok(bytes) if !bytes.is_empty() => serde_json::from_slice(&bytes).map_err(|e| Error::Corrupt(format!("networks.json: {e}")))?,
            _ => Vec::new(),
        };
        let (mut known, custom): (Vec<_>, Vec<_>) = saved.into_iter().partition(|n| n.builtin);
        let builtin = Network::builtin().map(|b| match known.iter().position(|k| k.name == b.name) {
            Some(i) => known.swap_remove(i),
            None => b,
        });
        Ok(builtin.into_iter().chain(custom).collect())
    }

    pub fn get_network(&self, name: &str) -> Result<Network> {
        if let Some(owner) = name.strip_prefix("container:") {
            let id = self.resolve_container(owner)?;
            let blank = Network { name: format!("container:{id}"), kind: "container".into(), subnet: None, gateway: None, bridge: None, created: String::new(), builtin: true, labels: BTreeMap::new() };
            return Ok(blank);
        }
        let list = self.list_networks()?;
        let by_id = |n: &&Network| name.len() >= 12 && n.id().starts_with(name);
        let found = list.iter().find(|n| n.name == name).or_else(|| list.iter().find(by_id)).cloned();
        found.ok_or_else(|| Error::other(format!("a rede não existe: {name}")))
    }

    fn change_networks<T>(&self, change: impl FnOnce(&mut Vec<Network>) -> Result<T>) -> Result<T> {
        locked(&self.store.root().join("networks.lock"), || {
            let mut list = self.list_networks()?;
            let done = change(&mut list)?;
            write_atomic(&self.store.networks_file(), &serde_json::to_vec_pretty(&list)?)?;
            Ok(done)
        })
    }

    pub fn create_network(&self, name: &str, subnet: Option<&str>) -> Result<Network> {
        self.create_labeled_network(name, subnet, BTreeMap::new())
    }

    pub fn create_labeled_network(&self, name: &str, subnet: Option<&str>, labels: BTreeMap<String, String>) -> Result<Network> {
        if !valid_name(name) {
            return Err(Error::other(format!("nome de rede inválido: {name}")));
        }
        let wanted: Option<Range> = subnet.map(str::parse).transpose()?;
        self.change_networks(|list| {
            if list.iter().any(|n| n.name == name) {
                return Err(Error::other(format!("já existe uma rede chamada {name}")));
            }
            let mut taken: Vec<Range> = list.iter().filter_map(Network::range).collect();
            let range = match wanted {
                Some(r) if taken.iter().any(|t| t.overlaps(r)) => return Err(Error::other(format!("a faixa {r} já é usada por outra rede"))),
                Some(r) => r,
                None => {
                    taken.extend(host_ranges().into_iter().map(|(_, r)| r));
                    free_range(&taken)?
                }
            };
            let net = Network { labels, ..Network::isolated(name, "custom", range, now_rfc3339()) };
            list.push(net.clone());
            self.event("network", "create", &net.name, [("name".to_string(), net.name.clone())].into());
            Ok(net)
        })
    }

    pub fn remove_network(&self, name: &str) -> Result<()> {
        let net = self.get_network(name)?;
        if net.builtin {
            return Err(Error::other(format!("a rede {name} faz parte do RustDock e não pode ser removida")));
        }
        let name = net.name.as_str();
        if self.network_usage()?.contains_key(name) {
            return Err(Error::other(format!("a rede {name} ainda tem contêineres; remova-os antes")));
        }
        self.change_networks(|list| {
            list.retain(|n| n.name != name);
            Ok(())
        })?;
        crate::runtime::remove_bridge(&net.bridge_name());
        self.event("network", "destroy", name, [("name".to_string(), name.to_string())].into());
        Ok(())
    }

    /// Quantos contêineres, ligados ou não, estão em cada rede.
    pub fn network_usage(&self) -> Result<BTreeMap<String, usize>> {
        let mut usage = BTreeMap::new();
        for c in self.list_containers(true)? {
            for network in c.config.networks() {
                *usage.entry(network.clone()).or_insert(0) += 1;
            }
        }
        Ok(usage)
    }

    /// A rede pronta para ligar um contêiner. O endereço do computador muda de
    /// um dia para o outro (o WSL sorteia o dele); se cair em cima da nossa
    /// rede padrão, é ela que muda.
    pub(crate) fn usable_network(&self, name: &str) -> Result<Network> {
        let net = self.get_network(name)?;
        let Some(range) = net.range().filter(|_| net.builtin) else { return Ok(net) };
        let ours = net.bridge_name();
        let host: Vec<Range> = host_ranges().into_iter().filter(|(iface, _)| *iface != ours).map(|(_, r)| r).collect();
        let busy = || self.list_containers(false).is_ok_and(|l| l.iter().any(|c| c.config.networks().any(|n| n == name)));
        if !host.iter().any(|h| h.overlaps(range)) || busy() {
            return Ok(net);
        }
        crate::runtime::remove_bridge(&ours);
        self.change_networks(|list| {
            let others = list.iter().filter(|n| n.name != name).filter_map(Network::range);
            let taken: Vec<Range> = others.chain(host).collect();
            let moved = Network::isolated(name, &net.kind, free_range(&taken)?, net.created.clone());
            if let Some(entry) = list.iter_mut().find(|n| n.name == name) {
                *entry = moved.clone();
            }
            Ok(moved)
        })
    }

    /// O endereço que o contêiner já tinha, se ainda servir, ou o primeiro
    /// livre. Os parados guardam o seu.
    pub(crate) fn allocate_ip(&self, net: &Network, id: &str) -> Result<String> {
        let range = net.range().ok_or_else(|| Error::other(format!("a rede {} não tem endereços", net.name)))?;
        let (mut mine, mut used) = (None, HashSet::new());
        for c in self.list_containers(true)?.iter().filter(|c| c.config.networks().any(|n| *n == net.name)) {
            let ip: Option<Ipv4Addr> = c.address(&net.name).and_then(|ip| ip.parse().ok());
            if c.config.id == id {
                mine = ip.filter(|ip| range.contains(*ip));
            } else {
                used.extend(ip);
            }
        }
        let free = mine.filter(|ip| !used.contains(ip)).or_else(|| range.addresses().find(|ip| !used.contains(ip)));
        free.map(|ip| ip.to_string()).ok_or_else(|| Error::other(format!("não sobrou endereço livre na rede {}", net.name)))
    }
}

/// A placa de rede de quem usa este endereço, sempre a mesma: quem pega o
/// endereço de um contêiner que saiu é achado na hora. É a conta do Docker.
pub(crate) fn mac_of(ip: Ipv4Addr) -> [u8; 6] {
    let [a, b, c, d] = ip.octets();
    [0x02, 0x42, a, b, c, d]
}

/// Do jeito que se escreve; vazio sem endereço.
pub(crate) fn mac_text(ip: &str) -> String {
    let Ok(ip) = ip.parse() else { return String::new() };
    mac_of(ip).map(|b| format!("{b:02x}")).join(":")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn range(s: &str) -> Range {
        s.parse().unwrap()
    }

    #[test]
    fn interface_names_fit_the_kernel_limit() {
        assert!(short_name("rdbr", "bridge").len() < 16);
        assert!(cable_name("bridge", "abc").len() < 16);
        assert_ne!(cable_name("bridge", "abc"), cable_name("outra", "abc"));
    }

    #[test]
    fn network_cards_follow_the_address() {
        assert_eq!(mac_text("172.30.0.2"), "02:42:ac:1e:00:02");
        assert_eq!(mac_text(""), "");
    }

    #[test]
    fn ranges() {
        for bad in ["172.31.0.1/24", "172.31.0.0", "172.31.0.0/31", "x/24", "0.0.0.0/0"] {
            assert!(bad.parse::<Range>().is_err(), "{bad}");
        }
        assert!(range("172.30.0.0/16").overlaps(range("172.30.5.0/24")));
        assert!(range("172.30.5.0/24").overlaps(range("172.30.0.0/16")));
        assert!(!range("172.30.0.0/16").overlaps(range("172.31.0.0/16")));
        let small: Vec<_> = range("10.0.0.0/28").addresses().collect();
        assert_eq!((small.len(), small[0], small[12]), (13, Ipv4Addr::new(10, 0, 0, 2), Ipv4Addr::new(10, 0, 0, 14)));
        assert_eq!(range("10.0.0.0/28").gateway(), Ipv4Addr::new(10, 0, 0, 1));
    }

    #[test]
    fn avoids_what_the_computer_uses() {
        let table = "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\n\
                     eth0\t00000000\t011011AC\t0003\t0\t0\t0\t00000000\t0\t0\t0\n\
                     eth0\t00101EAC\t00000000\t0001\t0\t0\t0\t00F0FFFF\t0\t0\t0\n";
        let routes = parse_routes(table);
        assert_eq!(routes, [("eth0".to_string(), Range::new(Ipv4Addr::new(172, 30, 16, 0), 20))]);
        assert_eq!(free_range(&[]).unwrap(), range("172.30.0.0/16"));
        assert_eq!(free_range(&[routes[0].1]).unwrap(), range("172.31.0.0/16"));
        assert_eq!(free_range(&[routes[0].1, range("172.31.0.0/16")]).unwrap(), range("10.100.0.0/16"));
    }
}
