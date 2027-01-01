//! Redes: `bridge` (a padrão, com internet e portas publicadas), `host`, `none`
//! e as criadas pela pessoa, cada uma com a sua faixa de endereços.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::str::FromStr;

use rd_core::error::{Error, Result};
use rd_core::store::{locked, write_atomic};
use serde::{Deserialize, Serialize};

use crate::container::ContainerRecord;
use crate::runtime::{BridgeNet, End};
use crate::util::{now_rfc3339, valid_name};
use crate::Engine;

/// Uma faixa de endereços, como `172.30.0.0/16` ou `fd00:1::/64`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Range {
    pub base: IpAddr,
    pub prefix: u8,
}

fn number(ip: IpAddr) -> u128 {
    match ip {
        IpAddr::V4(ip) => u32::from(ip).into(),
        IpAddr::V6(ip) => ip.into(),
    }
}

impl Range {
    fn new(base: Ipv4Addr, prefix: u8) -> Range {
        Range { base: base.into(), prefix }
    }

    /// Quantos bits sobram para os endereços.
    fn free_bits(self) -> u32 {
        (if self.base.is_ipv4() { 32 } else { 128 }) - u32::from(self.prefix)
    }

    fn contains(self, ip: IpAddr) -> bool {
        let differ = number(ip) ^ number(self.base);
        ip.is_ipv4() == self.base.is_ipv4() && differ.checked_shr(self.free_bits()).unwrap_or(0) == 0
    }

    fn overlaps(self, other: Range) -> bool {
        self.contains(other.base) || other.contains(self.base)
    }

    fn at(self, position: u128) -> IpAddr {
        let n = number(self.base) + position;
        if self.base.is_ipv4() { Ipv4Addr::from(n as u32).into() } else { Ipv6Addr::from(n).into() }
    }

    fn last(self) -> IpAddr {
        self.at(1u128.checked_shl(self.free_bits()).unwrap_or(0).wrapping_sub(1))
    }

    /// O primeiro endereço é do computador, a não ser que peçam outro.
    fn gateway(self) -> IpAddr {
        self.at(1)
    }

    fn addresses(self) -> impl Iterator<Item = IpAddr> {
        (0..1u128 << self.free_bits().min(127)).map(move |n| self.at(n))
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
        let bad = || Error::other(format!("faixa de endereços inválida: {s} (exemplos: 172.31.0.0/24 e fd00:1::/64)"));
        let (base, prefix) = s.split_once('/').ok_or_else(bad)?;
        let base: IpAddr = base.parse().map_err(|_| bad())?;
        let prefix: u8 = prefix.parse().map_err(|_| bad())?;
        let (min, max) = if base.is_ipv4() { (8, 32) } else { (16, 128) };
        if !(min..=max).contains(&prefix) {
            return Err(Error::other(format!("a faixa {s} precisa estar entre /{min} e /{max}")));
        }
        let range = Range { base, prefix };
        let below = number(base) & (1u128.checked_shl(range.free_bits()).unwrap_or(0).wrapping_sub(1));
        if below != 0 {
            let start = number(base) - below;
            let start = if base.is_ipv4() { IpAddr::from(Ipv4Addr::from(start as u32)) } else { Ipv6Addr::from(start).into() };
            return Err(Error::other(format!("a faixa {s} começa em {start}: use {start}/{prefix}")));
        }
        Ok(range)
    }
}

/// Os endereços de uma rede, em IPv4 ou em IPv6.
#[derive(Clone, Debug, PartialEq)]
pub struct Lane {
    pub range: Range,
    pub gateway: IpAddr,
    /// Os sorteados saem só daqui.
    pub pool: Option<Range>,
    /// Estes são de outros aparelhos.
    pub reserved: BTreeMap<String, String>,
}

impl Lane {
    fn usable(&self, ip: IpAddr) -> bool {
        let r = self.range;
        let special = ip == r.base || ip == self.gateway || (ip.is_ipv4() && ip == r.last());
        r.contains(ip) && !special && !self.reserved.values().any(|v| v.parse() == Ok(ip))
    }

    fn free(&self, used: &HashSet<IpAddr>) -> Option<IpAddr> {
        self.pool.unwrap_or(self.range).addresses().find(|ip| self.usable(*ip) && !used.contains(ip))
    }

    fn read(p: &Pool) -> Option<Lane> {
        let range: Range = p.subnet.as_ref()?.parse().ok()?;
        let gateway = p.gateway.as_ref().and_then(|g| g.parse().ok()).unwrap_or_else(|| range.gateway());
        Some(Lane { range, gateway, pool: p.pool.as_ref().and_then(|r| r.parse().ok()), reserved: p.reserved.clone() })
    }
}

/// A parte dos endereços em um pedido de rede; o que faltar é escolhido.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Pool {
    pub subnet: Option<String>,
    pub gateway: Option<String>,
    pub pool: Option<String>,
    pub reserved: BTreeMap<String, String>,
}

impl Pool {
    fn is_v6(&self) -> bool {
        self.subnet.as_ref().or(self.gateway.as_ref()).is_some_and(|s| s.contains(':'))
    }

    /// Confere tudo e completa com `free` quando não disseram a faixa.
    fn settle(mut self, free: impl FnOnce() -> Result<Range>) -> Result<Pool> {
        let range = match &self.subnet {
            Some(text) => text.parse()?,
            None if self.gateway.is_some() || self.pool.is_some() => return Err(Error::other("diga também a faixa da rede, com --subnet")),
            None => free()?,
        };
        // O começo, o computador, um contêiner e, em IPv4, o fim.
        if range.free_bits() < 2 {
            return Err(Error::other(format!("a faixa {range} é pequena demais")));
        }
        let inside = |what: &str, ip: &str| match ip.parse::<IpAddr>() {
            Ok(ip) if range.contains(ip) && ip != range.base => Ok(ip),
            _ => Err(Error::other(format!("{what} {ip} não é um endereço da faixa {range}"))),
        };
        let gateway = self.gateway.as_ref().map(|g| inside("o gateway", g)).transpose()?.unwrap_or_else(|| range.gateway());
        if let Some(pool) = &self.pool {
            let pool: Range = pool.parse()?;
            if !range.contains(pool.base) || pool.prefix < range.prefix {
                return Err(Error::other(format!("a faixa {pool} não cabe em {range}")));
            }
        }
        for ip in self.reserved.values() {
            inside("o endereço reservado", ip)?;
        }
        (self.subnet, self.gateway) = (Some(range.to_string()), Some(gateway.to_string()));
        Ok(self)
    }
}

/// O pedido de uma rede nova.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NewNetwork {
    /// No máximo uma em IPv4 e uma em IPv6.
    pub pools: Vec<Pool>,
    pub ipv6: bool,
    pub internal: bool,
    pub labels: BTreeMap<String, String>,
    /// As `--opt` do Docker; ver `sort_options`.
    pub options: BTreeMap<String, String>,
}

/// Ver `Network::span`.
pub const SPAN: &str = "openworld.rustdock.kube.span";

const MODE_V4: &str = "com.docker.network.bridge.gateway_mode_ipv4";
const MODE_V6: &str = "com.docker.network.bridge.gateway_mode_ipv6";
const INHIBIT_V4: &str = "com.docker.network.bridge.inhibit_ipv4";

/// Separa as opções que valem aqui dos nomes das que ainda não funcionam. As
/// que só repetem o normal somem.
pub fn sort_options(options: BTreeMap<String, String>) -> (BTreeMap<String, String>, Vec<String>) {
    let (mut works, mut ignored) = (BTreeMap::new(), Vec::new());
    for (name, value) in options {
        let normal = match name.as_str() {
            MODE_V4 | MODE_V6 => matches!(value.as_str(), "" | "nat"),
            INHIBIT_V4 => value == "false",
            "com.docker.network.bridge.enable_icc" | "com.docker.network.bridge.enable_ip_masquerade" => value == "true",
            _ => false,
        };
        match (name.as_str(), value.as_str()) {
            _ if normal => {}
            (MODE_V4 | MODE_V6, "isolated") | (INHIBIT_V4, "true") => drop(works.insert(name, value)),
            _ => ignored.push(format!("{name}={value}")),
        }
    }
    (works, ignored)
}

/// O que a pessoa escolheu para um contêiner em uma rede.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Fixed {
    pub ip: Option<Ipv4Addr>,
    pub ip6: Option<Ipv6Addr>,
    /// Endereço físico da placa.
    pub mac: Option<String>,
}

impl Fixed {
    pub fn is_empty(&self) -> bool {
        *self == Fixed::default()
    }

    /// Cada parte como texto; vazia é o mesmo que não pedir.
    pub fn read(ip: Option<&str>, ip6: Option<&str>, mac: Option<&str>) -> Result<Fixed> {
        fn one<T: FromStr>(text: Option<&str>, what: &str) -> Result<Option<T>> {
            text.filter(|t| !t.is_empty()).map(|t| t.parse().map_err(|_| Error::other(format!("{what} inválido: {t}")))).transpose()
        }
        let mac = mac.filter(|m| !m.is_empty()).map(|m| m.replace('-', ":").to_lowercase());
        if let Some(mac) = mac.as_ref().filter(|m| parse_mac(m).is_none()) {
            return Err(Error::other(format!("endereço físico inválido: {mac} (exemplo: 02:42:ac:1e:00:05)")));
        }
        Ok(Fixed { ip: one(ip, "endereço IPv4")?, ip6: one(ip6, "endereço IPv6")?, mac })
    }

    fn address(&self, v6: bool) -> Option<IpAddr> {
        if v6 { self.ip6.map(IpAddr::from) } else { self.ip.map(IpAddr::from) }
    }
}

/// Seis pares, e de uma placa só (o primeiro número é par).
fn parse_mac(text: &str) -> Option<[u8; 6]> {
    let parts: Vec<u8> = text.split(':').map(|p| u8::from_str_radix(p, 16).ok().filter(|_| p.len() == 2)).collect::<Option<_>>()?;
    parts.try_into().ok().filter(|m: &[u8; 6]| m[0] & 1 == 0 && *m != [0; 6])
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
    /// Ver `Lane::pool` e `Lane::reserved`.
    #[serde(default)]
    pub pool: Option<String>,
    #[serde(default)]
    pub reserved: BTreeMap<String, String>,
    #[serde(default)]
    pub v6: Option<Pool>,
    /// Sem saída para a internet nem para as outras redes.
    #[serde(default)]
    pub internal: bool,
    /// Interface no computador (até 15 letras, limite do Linux).
    #[serde(default)]
    pub bridge: Option<String>,
    pub created: String,
    pub builtin: bool,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    /// Só as que valem aqui.
    #[serde(default)]
    pub options: BTreeMap<String, String>,
}

impl Network {
    fn blank(name: &str, kind: &str, created: &str) -> Network {
        let kind = kind.to_string();
        let (subnet, gateway, pool, reserved, v6, internal, bridge, labels, options) = Default::default();
        Network { name: name.into(), builtin: kind != "custom", kind, subnet, gateway, pool, reserved, v6, internal, bridge, created: created.into(), labels, options }
    }

    fn isolated(name: &str, kind: &str, range: Range, created: &str) -> Network {
        let (subnet, gateway) = (Some(range.to_string()), Some(range.gateway().to_string()));
        Network { subnet, gateway, bridge: Some(short_name("rdbr", name)), ..Network::blank(name, kind, created) }
    }

    fn builtin() -> [Network; 3] {
        const SINCE: &str = "2026-01-01T00:00:00.000Z";
        let range = Range::new(Ipv4Addr::new(172, 30, 0, 0), 16);
        [Network::isolated("bridge", "bridge", range, SINCE), Network::blank("host", "host", SINCE), Network::blank("none", "none", SINCE)]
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

    /// Fechada também para o computador: os contêineres só veem uns aos outros.
    pub fn is_sealed(&self, v6: bool) -> bool {
        self.options.get(if v6 { MODE_V6 } else { MODE_V4 }).is_some_and(|m| m == "isolated")
    }

    /// O computador tem endereço nesta rede?
    pub fn has_gateway(&self, v6: bool) -> bool {
        !self.is_sealed(v6) && (v6 || !self.options.contains_key(INHIBIT_V4))
    }

    pub fn range(&self) -> Option<Range> {
        self.subnet.as_ref()?.parse().ok()
    }

    /// A parte em IPv4 e, se houver, a em IPv6.
    pub fn pools(&self) -> Vec<Pool> {
        let v4 = Pool { subnet: self.subnet.clone(), gateway: self.gateway.clone(), pool: self.pool.clone(), reserved: self.reserved.clone() };
        [v4].into_iter().chain(self.v6.clone()).filter(|p| p.subnet.is_some()).collect()
    }

    pub fn lanes(&self) -> Vec<Lane> {
        self.pools().iter().filter_map(Lane::read).collect()
    }

    /// A ponta desta rede dentro do contêiner.
    pub(crate) fn ends(&self, c: &ContainerRecord) -> Option<BridgeNet> {
        let addresses = [c.address(&self.name), c.address6(&self.name)];
        let ends: Vec<End> = self
            .lanes()
            .iter()
            .filter_map(|lane| {
                let ip = addresses.iter().flatten().filter_map(|a| a.parse().ok()).find(|ip| lane.range.contains(*ip))?;
                Some(End { ip, prefix: lane.range.prefix, gateway: (!self.internal && self.has_gateway(ip.is_ipv6())).then_some(lane.gateway) })
            })
            .collect();
        (!ends.is_empty()).then(|| Some(BridgeNet { mac: parse_mac(&c.mac(&self.name))?, ends }))?
    }

    /// Dá para prometer estes endereços?
    pub fn check(&self, fixed: &Fixed) -> Result<()> {
        if fixed.is_empty() {
            return Ok(());
        }
        if self.kind != "custom" {
            return Err(Error::other(format!("endereço fixo só funciona em uma rede criada por você, e não na {}", self.name)));
        }
        let lanes = self.lanes();
        for ip in [fixed.address(false), fixed.address(true)].into_iter().flatten() {
            if !lanes.iter().any(|l| l.usable(ip)) {
                let ranges: Vec<String> = lanes.iter().map(|l| l.range.to_string()).collect();
                return Err(Error::other(format!("o endereço {ip} não serve na rede {}, que é {}", self.name, ranges.join(" e "))));
            }
        }
        Ok(())
    }

    /// A faixa inteira de que esta rede é um pedaço, quando os outros pedaços
    /// estão em outros servidores.
    pub fn span(&self) -> Option<Range> {
        self.labels.get(SPAN)?.parse().ok()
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

/// A placa deste computador que já usa esta faixa, ou parte dela.
pub fn range_in_use(base: Ipv4Addr, prefix: u8) -> Option<(String, String)> {
    let wanted = Range::new(base, prefix);
    host_ranges().into_iter().find(|(_, r)| r.overlaps(wanted)).map(|(card, r)| (card, r.to_string()))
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

/// Uma faixa particular em IPv6, sorteada pelo nome e pela hora.
fn random_v6(seed: &str) -> Range {
    let hash = rd_core::Digest::sha256_bytes(seed.as_bytes());
    let start = u128::from_str_radix(&hash.hex()[..10], 16).unwrap_or(1);
    Range { base: Ipv6Addr::from((0xfd << 120) | (start << 80)).into(), prefix: 64 }
}

/// A rede de um passo de build. Some com ele; a trava diz que está em uso.
pub(crate) struct StepNet {
    pub net: Network,
    pub ends: BridgeNet,
    _lock: std::fs::File,
}

impl Drop for StepNet {
    fn drop(&mut self) {
        crate::runtime::remove_bridge(&self.net.bridge_name());
    }
}

/// Uma faixa particular que ninguém usa. Nunca uma da internet: os
/// contêineres deixariam de alcançar os sites que moram nela.
fn free_range(taken: &[Range]) -> Result<Range> {
    let private = (30..=31).map(|n| (172, n)).chain((100..=250).map(|n| (10, n)));
    // Depois de 153 redes grandes, mais mil pequenas.
    let small = (251..=254).flat_map(|b| (0..=255).map(move |c| Range::new(Ipv4Addr::new(10, b, c, 0), 24)));
    private
        .map(|(a, b)| Range::new(Ipv4Addr::new(a, b, 0, 0), 16))
        .chain(small)
        .find(|r| !taken.iter().any(|t| t.overlaps(*r)))
        .ok_or_else(|| Error::other("não sobrou faixa de endereços livre; escolha uma com --subnet"))
}

impl Engine {
    pub fn list_networks(&self) -> Result<Vec<Network>> {
        let mut list = self.every_network()?;
        list.retain(|n| self.sees(&n.labels) || n.builtin && n.name != "bridge");
        Ok(list)
    }

    /// As de todas as equipes, para quem cuida das faixas de endereços.
    fn every_network(&self) -> Result<Vec<Network>> {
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
            return Ok(Network::blank(&format!("container:{id}"), "container", ""));
        }
        if name == "bridge" && !self.store.team().is_empty() {
            return self.team_network();
        }
        let list = self.list_networks()?;
        let by_id = |n: &&Network| name.len() >= 12 && n.id().starts_with(name);
        let found = list.iter().find(|n| n.name == name).or_else(|| list.iter().find(by_id)).cloned();
        found.ok_or_else(|| Error::other(format!("a rede não existe: {name}")))
    }

    /// Uma rede de que algum contêiner já faz parte, seja de quem for.
    pub(crate) fn known_network(&self, name: &str) -> Result<Network> {
        if let Some(owner) = name.strip_prefix("container:") {
            return Ok(Network::blank(&format!("container:{owner}"), "container", ""));
        }
        self.every_network()?.into_iter().find(|n| n.name == name).ok_or_else(|| Error::other(format!("a rede não existe: {name}")))
    }

    /// A `bridge` de uma equipe, feita na primeira vez. Na de todos, uma
    /// equipe alcançaria os contêineres da outra.
    fn team_network(&self) -> Result<Network> {
        let name = format!("equipe-{}", self.store.team());
        let ours = || self.every_network().ok()?.into_iter().find(|n| n.name == name && self.sees(&n.labels));
        ours().map_or_else(|| self.create_network(&name, NewNetwork::default()).or_else(|e| ours().ok_or(e)), Ok)
    }

    pub(crate) fn network_event(&self, action: &str, net: &Network, more: &[(&str, &str)]) {
        let team = net.labels.get(crate::TEAM).map(|t| (crate::TEAM, t.as_str()));
        let all = [("name", net.name.as_str())].into_iter().chain(team).chain(more.iter().copied());
        self.event("network", action, &net.name, all.map(|(k, v)| (k.to_string(), v.to_string())).collect());
    }

    fn change_networks<T>(&self, change: impl FnOnce(&mut Vec<Network>) -> Result<T>) -> Result<T> {
        locked(&self.store.root().join("networks.lock"), || {
            let mut list = self.every_network()?;
            let done = change(&mut list)?;
            write_atomic(&self.store.networks_file(), &serde_json::to_vec_pretty(&list)?)?;
            Ok(done)
        })
    }

    pub fn create_network(&self, name: &str, wanted: NewNetwork) -> Result<Network> {
        if !valid_name(name) {
            return Err(Error::other(format!("nome de rede inválido: {name}")));
        }
        let (mut v6, mut v4): (Vec<Pool>, Vec<Pool>) = wanted.pools.into_iter().partition(Pool::is_v6);
        if v4.len() > 1 || v6.len() > 1 {
            return Err(Error::other("uma rede tem no máximo uma faixa em IPv4 e uma em IPv6"));
        }
        let (options, _) = sort_options(wanted.options);
        if !wanted.internal && options.values().any(|v| v == "isolated") {
            return Err(Error::other("o gateway isolado só funciona em rede interna; use também --internal"));
        }
        self.change_networks(|list| {
            if let Some(same) = list.iter().find(|n| n.name == name) {
                let text = if self.sees(&same.labels) { format!("já existe uma rede chamada {name}") } else { format!("o nome {name} já existe fora da sua equipe; escolha outro para a rede") };
                return Err(Error::other(text));
            }
            if self.store.reach().is_some_and(|t| name.starts_with("equipe-") && name != format!("equipe-{t}")) {
                return Err(Error::other("redes que começam com equipe- são feitas pelo motor; escolha outro nome"));
            }
            let mut labels = wanted.labels;
            self.sign(&mut labels);
            let created = now_rfc3339();
            let taken: Vec<Range> = list.iter().flat_map(Network::lanes).map(|l| l.range).collect();
            let v4 = v4.pop().unwrap_or_default().settle(|| {
                let host = host_ranges().into_iter().map(|(_, r)| r);
                free_range(&taken.iter().copied().chain(host).collect::<Vec<_>>())
            })?;
            let v6 = v6.pop().or_else(|| wanted.ipv6.then(Pool::default)).map(|p| p.settle(|| Ok(random_v6(&format!("{name}{created}"))))).transpose()?;
            let net = Network {
                bridge: Some(short_name("rdbr", name)),
                subnet: v4.subnet,
                gateway: v4.gateway,
                pool: v4.pool,
                reserved: v4.reserved,
                v6,
                internal: wanted.internal,
                labels,
                options,
                ..Network::blank(name, "custom", &created)
            };
            if let Some(lane) = net.lanes().iter().find(|l| taken.iter().any(|t| t.overlaps(l.range))) {
                return Err(Error::other(format!("a faixa {} já é usada por outra rede", lane.range)));
            }
            list.push(net.clone());
            self.network_event("create", &net, &[]);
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
        self.network_event("destroy", &net, &[]);
        Ok(())
    }

    /// Uma rede só para um passo, com saída para a internet. São sempre as
    /// mesmas 256: a que sobrou de um build derrubado volta a ser usada.
    pub(crate) fn step_net(&self) -> Result<StepNet> {
        let dir = self.store.root().join("passos");
        std::fs::create_dir_all(&dir).map_err(|e| Error::io(&dir, e))?;
        locked(&self.store.root().join("networks.lock"), || {
            let (known, host) = (self.every_network()?, host_ranges());
            for n in 0..=255u8 {
                let range = Range::new(Ipv4Addr::new(10, 255, n, 0), 24);
                let net = Network::isolated(&format!("passo:{}:{n}", self.store.root().display()), "custom", range, &now_rfc3339());
                let ours = net.bridge_name();
                if known.iter().flat_map(Network::lanes).any(|l| l.range.overlaps(range)) || host.iter().any(|(card, r)| *card != ours && r.overlaps(range)) {
                    continue;
                }
                let path = dir.join(n.to_string());
                let lock = std::fs::File::options().create(true).write(true).truncate(false).open(&path).map_err(|e| Error::io(&path, e))?;
                if fs2::FileExt::try_lock_exclusive(&lock).is_err() {
                    continue;
                }
                crate::runtime::raise_bridge(&net).map_err(|e| Error::other(format!("fazer a rede do build: {e}")))?;
                let ip = Ipv4Addr::new(10, 255, n, 2);
                let ends = BridgeNet { mac: mac_of(ip), ends: vec![End { ip: ip.into(), prefix: 24, gateway: Some(range.gateway()) }] };
                return Ok(StepNet { net, ends, _lock: lock });
            }
            Err(Error::other("há builds demais ao mesmo tempo; tente de novo daqui a pouco"))
        })
    }

    /// Quantos contêineres, ligados ou não, estão em cada rede.
    pub fn network_usage(&self) -> Result<BTreeMap<String, usize>> {
        let mut usage = BTreeMap::new();
        for c in self.every_container(true)? {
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
        let net = self.known_network(name)?;
        let Some(range) = net.range().filter(|_| net.builtin) else { return Ok(net) };
        let ours = net.bridge_name();
        let host: Vec<Range> = host_ranges().into_iter().filter(|(iface, _)| *iface != ours).map(|(_, r)| r).collect();
        let busy = || self.every_container(false).is_ok_and(|l| l.iter().any(|c| c.config.networks().any(|n| n == name)));
        if !host.iter().any(|h| h.overlaps(range)) || busy() {
            return Ok(net);
        }
        crate::runtime::remove_bridge(&ours);
        self.change_networks(|list| {
            let others = list.iter().filter(|n| n.name != name).filter_map(Network::range);
            let taken: Vec<Range> = others.chain(host).collect();
            let moved = Network::isolated(name, &net.kind, free_range(&taken)?, &net.created);
            if let Some(entry) = list.iter_mut().find(|n| n.name == name) {
                *entry = moved.clone();
            }
            Ok(moved)
        })
    }

    /// Em IPv4 e, se a rede tiver, em IPv6: o endereço pedido, o que o
    /// contêiner já tinha, se ainda servir, ou o primeiro livre. Os parados
    /// guardam o seu, mas quem pediu um fixo passa na frente.
    pub(crate) fn allocate(&self, net: &Network, id: &str, fixed: &Fixed) -> Result<(String, Option<String>)> {
        let all = self.every_container(true)?;
        let (mine, others): (Vec<_>, Vec<_>) = all.iter().filter(|c| c.config.id == id || c.config.networks().any(|n| *n == net.name)).partition(|c| c.config.id == id);
        let read = |c: &ContainerRecord, v6: bool| -> Option<IpAddr> { if v6 { c.address6(&net.name) } else { c.address(&net.name) }?.parse().ok() };
        let mut out = Vec::new();
        for lane in net.lanes() {
            let v6 = lane.range.base.is_ipv6();
            if let Some(ip) = fixed.address(v6) {
                if let Some(c) = others.iter().find(|c| read(c, v6) == Some(ip) && (c.state.status.is_active() || self.has_owner(&c.config.id))) {
                    return Err(Error::other(format!("o endereço {ip} já está com o contêiner {}", c.config.name)));
                }
                out.push(ip.to_string());
                continue;
            }
            let promised = |c: &&ContainerRecord| c.config.fixed.get(&net.name).and_then(|f| f.address(v6));
            let used: HashSet<IpAddr> = others.iter().flat_map(|c| [read(c, v6), promised(c)]).flatten().collect();
            let kept = mine.first().and_then(|c| read(c, v6)).filter(|ip| lane.usable(*ip) && !used.contains(ip));
            let ip = kept.or_else(|| lane.free(&used)).ok_or_else(|| Error::other(format!("não sobrou endereço livre na rede {}", net.name)))?;
            out.push(ip.to_string());
        }
        let mut out = out.into_iter();
        Ok((out.next().ok_or_else(|| Error::other(format!("a rede {} não tem endereços", net.name)))?, out.next()))
    }
}

/// A placa de rede de quem usa este endereço, sempre a mesma: quem pega o
/// endereço de um contêiner que saiu é achado na hora. É a conta do Docker.
fn mac_of(ip: Ipv4Addr) -> [u8; 6] {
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
    fn options_are_honest() {
        let options = |list: &[(&str, &str)]| list.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<BTreeMap<_, _>>();
        let (works, ignored) = sort_options(options(&[(MODE_V4, "isolated"), (INHIBIT_V4, "true"), (MODE_V6, "routed"), ("com.docker.network.bridge.enable_icc", "true"), ("x", "1")]));
        assert_eq!(works, options(&[(MODE_V4, "isolated"), (INHIBIT_V4, "true")]));
        assert_eq!(ignored, [format!("{MODE_V6}=routed"), "x=1".to_string()]);
        let net = Network { options: works, ..Network::blank("a", "custom", "") };
        assert!(net.is_sealed(false) && !net.has_gateway(false) && !net.is_sealed(true) && net.has_gateway(true));
    }

    #[test]
    fn network_cards_follow_the_address() {
        assert_eq!(mac_text("172.30.0.2"), "02:42:ac:1e:00:02");
        assert_eq!(mac_text(""), "");
    }

    #[test]
    fn ranges() {
        for bad in ["172.31.0.1/24", "172.31.0.0", "172.31.0.0/33", "fd00::1/64", "fd00::/129", "x/24", "0.0.0.0/0"] {
            assert!(bad.parse::<Range>().is_err(), "{bad}");
        }
        assert!(range("172.30.0.0/16").overlaps(range("172.30.5.0/24")));
        assert!(range("172.30.5.0/24").overlaps(range("172.30.0.0/16")));
        assert!(!range("172.30.0.0/16").overlaps(range("172.31.0.0/16")));
        assert!(!range("0.0.0.0/8").overlaps(range("::/16")));
        assert_eq!(range("10.0.0.0/28").gateway(), IpAddr::from([10, 0, 0, 1]));
        assert_eq!(range("fd00:1::/64").last().to_string(), "fd00:1::ffff:ffff:ffff:ffff");
        assert!(random_v6("a").to_string().starts_with("fd") && random_v6("a") != random_v6("b"));
    }

    #[test]
    fn addresses_skip_what_has_an_owner() {
        let lane = |p: Pool| Lane::read(&p.settle(|| Ok(range("10.0.0.0/29"))).unwrap()).unwrap();
        let all = |lane: &Lane| {
            let mut used = HashSet::new();
            while let Some(ip) = lane.free(&used) {
                used.insert(ip);
            }
            let mut all: Vec<_> = used.into_iter().collect();
            all.sort();
            all.iter().map(ToString::to_string).collect::<Vec<_>>().join(" ")
        };
        assert_eq!(all(&lane(Pool::default())), "10.0.0.2 10.0.0.3 10.0.0.4 10.0.0.5 10.0.0.6");
        let wanted = |subnet: &str, gateway: &str, pool: &str| Pool { subnet: Some(subnet.into()), gateway: Some(gateway.into()), pool: Some(pool.into()), ..Pool::default() };
        let mut small = wanted("10.0.0.0/24", "10.0.0.9", "10.0.0.8/29");
        small.reserved.insert("roteador".into(), "10.0.0.10".into());
        assert_eq!(all(&lane(small)), "10.0.0.8 10.0.0.11 10.0.0.12 10.0.0.13 10.0.0.14 10.0.0.15");
        assert_eq!(all(&lane(wanted("fd00::/64", "fd00::1", "fd00::/126"))), "fd00::2 fd00::3");
        for bad in [wanted("10.0.0.0/24", "10.0.1.1", "10.0.0.0/25"), wanted("10.0.0.0/24", "10.0.0.1", "10.0.0.0/16"), wanted("10.0.0.0/31", "10.0.0.1", "10.0.0.0/31")] {
            assert!(bad.clone().settle(|| unreachable!()).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn fixed_addresses_are_checked() {
        let net = Network { kind: "custom".into(), ..Network::isolated("a", "custom", range("10.0.0.0/24"), "") };
        let fixed = |ip: &str| Fixed::read(Some(ip), None, None).unwrap();
        assert!(net.check(&fixed("10.0.0.7")).is_ok() && net.check(&Fixed::default()).is_ok());
        for bad in ["10.0.0.0", "10.0.0.1", "10.0.0.255", "10.0.1.5"] {
            assert!(net.check(&fixed(bad)).is_err(), "{bad}");
        }
        assert!(net.check(&Fixed::read(None, Some("fd00::5"), None).unwrap()).is_err());
        assert!(Network::builtin()[0].check(&fixed("172.30.0.7")).is_err());
        assert_eq!(Fixed::read(None, None, Some("02-42-AC-1E-00-05")).unwrap().mac.as_deref(), Some("02:42:ac:1e:00:05"));
        assert!(Fixed::read(Some("10.0.0"), None, None).is_err() && Fixed::read(None, None, Some("01:00:00:00:00:01")).is_err());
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
        assert_eq!(free_range(&[range("172.16.0.0/12"), range("10.0.0.0/9"), range("10.128.0.0/10"), range("10.192.0.0/11"), range("10.224.0.0/12"), range("10.240.0.0/13"), range("10.248.0.0/15"), range("10.250.0.0/16")]).unwrap(), range("10.251.0.0/24"));
    }
}
