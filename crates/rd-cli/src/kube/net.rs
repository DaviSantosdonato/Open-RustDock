//! A rede do cluster. Os endereços dos Services moram em um contêiner só
//! deles, o roteador: assim uma porta 80 de um Service não briga com a 80 do
//! computador. Quem atende em cada endereço é este programa, que repassa para
//! um dos pods.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, UdpSocket};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use rd_engine::network::{NewNetwork, Pool, SPAN};
use rd_engine::runtime::{answer_for, in_net, route_through, Relay};
use serde_json::{json, Value};

use super::dns::{self, Names};
use super::store::{leaving, list, name, space, text, uid, Store};
use super::ingress::{self, Front};
use super::policy::{self, Applied, Places, Shared, TCP, UDP};
use super::{kinds, probes, Cluster, KUBE, PAUSE, ZONE};

const ROUTER: &str = "router";

/// Uma faixa `10.96.0.0/16`.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Block {
    base: u32,
    pub prefix: u8,
}

impl Block {
    pub fn parse(text: &str) -> Result<Block> {
        let wrong = || anyhow!("faixa de endereços inválida: {text} (use algo como 10.244.0.0/16)");
        let (ip, prefix) = text.split_once('/').ok_or_else(wrong)?;
        let (ip, prefix) = (ip.parse::<Ipv4Addr>().map_err(|_| wrong())?, prefix.parse::<u8>().map_err(|_| wrong())?);
        // Menor que isso não cabe um cluster; maior passaria por cima do resto.
        if !(8..=24).contains(&prefix) || !ip.is_private() {
            return Err(wrong());
        }
        Ok(Block { base: u32::from(ip) & (u32::MAX << (32 - prefix)), prefix })
    }

    pub fn nth(self, n: u32) -> Ipv4Addr {
        (self.base + n).into()
    }

    fn size(self) -> u32 {
        1 << (32 - self.prefix)
    }

    fn has(self, ip: Ipv4Addr) -> bool {
        (1..self.size() - 1).contains(&u32::from(ip).wrapping_sub(self.base))
    }

    /// O pedaço de um servidor: uma faixa /24.
    pub fn piece(self, index: u8) -> Block {
        Block { base: self.base + (u32::from(index) << 8), prefix: 24 }
    }

    /// O número do último pedaço que cabe.
    pub fn pieces(self) -> u8 {
        ((self.size() >> 8).saturating_sub(1)).min(254) as u8
    }

    /// De qual servidor é este endereço.
    pub fn piece_of(self, ip: Ipv4Addr) -> Option<u8> {
        let at = u32::from(ip).checked_sub(self.base).filter(|n| *n < self.size())? >> 8;
        u8::try_from(at).ok().filter(|i| *i <= self.pieces())
    }

    pub fn overlaps(self, other: Block) -> bool {
        self.base < other.base + other.size() && other.base < self.base + self.size()
    }
}

impl std::fmt::Display for Block {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}/{}", Ipv4Addr::from(self.base), self.prefix)
    }
}

/// Onde bater: dentro do roteador ou no computador.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct Place {
    /// No roteador do cluster; senão, no computador.
    inside: bool,
    ip: Ipv4Addr,
    port: u16,
    udp: bool,
}

impl Place {
    fn here(ip: Ipv4Addr, port: u16, udp: bool) -> Place {
        Place { inside: false, ip, port, udp }
    }
}

struct Door {
    targets: Arc<Mutex<Targets>>,
    _relay: Relay,
}

#[derive(Default, Clone)]
struct Targets {
    all: Vec<SocketAddr>,
    /// O mesmo cliente vai sempre para o mesmo pod.
    sticky: bool,
}

#[derive(Default)]
struct State {
    /// O contêiner que segura os endereços, e o processo dele.
    router: Option<(String, i32)>,
    doors: HashMap<Place, Door>,
    /// Portas que não abriram: só avisa uma vez.
    refused: HashSet<Place>,
}

/// O que já tem dono. Um recém-dado vale mesmo antes de aparecer na lista.
#[derive(Default)]
struct Taken {
    ips: HashMap<Ipv4Addr, Instant>,
    ports: HashMap<u16, Instant>,
}

pub struct Net {
    pods: Block,
    /// O pedaço deste servidor; sozinho, é a faixa toda.
    own: Block,
    /// Os outros servidores, vistos pelos pods.
    others: Mutex<Vec<Ipv4Addr>>,
    services: Block,
    state: Mutex<State>,
    taken: Mutex<Taken>,
    names: Arc<Mutex<Names>>,
    rules: Shared,
    applied: Mutex<Applied>,
    front: Mutex<Option<Front>>,
}

fn node_ports(s: &Value) -> impl Iterator<Item = u16> + '_ {
    list(s, "/spec/ports").iter().filter_map(|p| p["nodePort"].as_u64()).map(|n| n as u16)
}

impl Net {
    pub fn new(pods: &str, services: &str) -> Result<Net> {
        let pods = Block::parse(pods)?;
        Ok(Net { pods, own: pods, others: Mutex::default(), services: Block::parse(services)?, state: Mutex::default(), taken: Mutex::default(), names: Arc::default(), rules: Arc::default(), applied: Mutex::default(), front: Mutex::default() })
    }

    /// A mesma rede, dividida entre vários servidores.
    pub fn only(self, index: u8) -> Net {
        Net { own: self.pods.piece(index), ..self }
    }

    /// Quem são os outros servidores.
    pub fn meet(&self, indexes: impl Iterator<Item = u8>) {
        *self.others.lock().unwrap() = indexes.map(|i| self.pods.piece(i).nth(1)).filter(|ip| *ip != self.host()).collect();
    }

    /// A faixa de onde saem os endereços dos pods daqui.
    pub fn own(&self) -> Block {
        self.own
    }

    /// O computador, visto pelos pods.
    pub fn host(&self) -> Ipv4Addr {
        self.own.nth(1)
    }

    /// O próprio cluster, visto pelos pods.
    pub fn api(&self) -> Ipv4Addr {
        self.services.nth(1)
    }

    /// Um Service com endereço de outra faixa.
    pub fn lost(&self, s: &Value) -> bool {
        text(s, "/spec/clusterIP").parse().is_ok_and(|ip| !self.services.has(ip))
    }

    pub fn dns(&self) -> Ipv4Addr {
        self.services.nth(10)
    }

    /// O endereço que só existe nas regras de rede, para falar do Ingress.
    fn entrance(&self) -> Ipv4Addr {
        self.services.nth(11)
    }

    pub fn places(&self) -> Places {
        Places { host: self.host(), others: self.others.lock().unwrap().clone(), dns: self.dns(), ingress: self.entrance(), services: rd_engine::runtime::Zone::new(self.services.nth(0), self.services.prefix) }
    }

    pub fn rules(&self) -> Shared {
        self.rules.clone()
    }

    /// Endereço e portas de um Service novo.
    pub fn assign(&self, store: &Store, s: &mut Value) -> std::result::Result<(), String> {
        self.remember(&store.list("Service", ""));
        self.assign_again(s, &Value::Null)
    }

    fn remember(&self, services: &[Value]) {
        let mut taken = self.taken.lock().unwrap();
        let fresh = |t: &Instant| t.elapsed() < Duration::from_secs(10);
        let ips: HashSet<Ipv4Addr> = services.iter().filter_map(|s| text(s, "/spec/clusterIP").parse().ok()).collect();
        let ports: HashSet<u16> = services.iter().flat_map(node_ports).collect();
        taken.ips.retain(|ip, t| ips.contains(ip) || fresh(t));
        taken.ports.retain(|p, t| ports.contains(p) || fresh(t));
        for ip in ips {
            taken.ips.entry(ip).or_insert_with(Instant::now);
        }
        for port in ports {
            taken.ports.entry(port).or_insert_with(Instant::now);
        }
    }

    /// Completa o que falta, sem mexer no que o Service já tinha.
    pub fn assign_again(&self, s: &mut Value, old: &Value) -> std::result::Result<(), String> {
        let mut taken = self.taken.lock().unwrap();
        let kind = text(s, "/spec/type").to_string();
        let own: HashSet<u16> = node_ports(old).collect();
        if kind == "ExternalName" {
            for field in ["clusterIP", "clusterIPs"] {
                s["spec"].as_object_mut().map(|o| o.remove(field));
            }
            return Ok(());
        }
        let (wanted, before) = (text(s, "/spec/clusterIP").to_string(), text(old, "/spec/clusterIP"));
        let ip = match wanted.as_str() {
            "None" => wanted,
            "" => {
                let start = u32::from_str_radix(&rd_core::store::random_hex(4), 16).unwrap_or(0);
                // Os primeiros ficam para o próprio cluster.
                let room = self.services.size() - 17;
                let free = (0..room).map(|n| self.services.nth(16 + (start.wrapping_add(n)) % room)).find(|ip| !taken.ips.contains_key(ip));
                free.ok_or("spec.clusterIP: não sobrou endereço para o Service")?.to_string()
            }
            same if same == before => wanted,
            other => {
                let ip: Ipv4Addr = other.parse().map_err(|_| format!("spec.clusterIP: Invalid value: \"{other}\": must be a valid IP address"))?;
                if !self.services.has(ip) || ip == self.dns() || ip == self.entrance() {
                    return Err(format!("spec.clusterIPs: Invalid value: [\"{other}\"]: failed to allocate IP {other}: the provided network does not match the current range"));
                }
                if taken.ips.contains_key(&ip) {
                    return Err(format!("spec.clusterIPs: Invalid value: [\"{other}\"]: failed to allocate IP {other}: provided IP is already allocated"));
                }
                wanted
            }
        };
        if let Ok(ip) = ip.parse() {
            taken.ips.insert(ip, Instant::now());
        }
        s["spec"]["clusterIP"] = json!(ip);
        s["spec"]["clusterIPs"] = json!([ip]);
        s["spec"]["ipFamilies"] = json!(["IPv4"]);
        s["spec"]["ipFamilyPolicy"] = json!("SingleStack");
        if !matches!(kind.as_str(), "NodePort" | "LoadBalancer") {
            return Ok(());
        }
        let mut mine: HashSet<u16> = HashSet::new();
        for (i, p) in s["spec"]["ports"].as_array_mut().into_iter().flatten().enumerate() {
            let port = match p["nodePort"].as_u64() {
                Some(n) => {
                    let n = n as u16;
                    if !own.contains(&n) && taken.ports.contains_key(&n) || !mine.insert(n) {
                        return Err(format!("spec.ports[{i}].nodePort: Invalid value: {n}: provided port is already allocated"));
                    }
                    n
                }
                None => {
                    // A de antes, se for a mesma porta; senão, uma sorteada.
                    let kept = list(old, "/spec/ports").iter().find(|o| o["port"] == p["port"] && o["protocol"] == p["protocol"]).and_then(|o| o["nodePort"].as_u64()).map(|n| n as u16);
                    let start = u32::from_str_radix(&rd_core::store::random_hex(2), 16).unwrap_or(0);
                    let free = kept.or_else(|| (0..2768).map(|n| 30000 + ((start + n) % 2768) as u16).find(|n| !taken.ports.contains_key(n) && !mine.contains(n)));
                    let n = free.ok_or_else(|| format!("spec.ports[{i}].nodePort: não sobrou porta livre"))?;
                    mine.insert(n);
                    n
                }
            };
            taken.ports.insert(port, Instant::now());
            p["nodePort"] = json!(port);
        }
        Ok(())
    }

    /// Cria a rede e o roteador, se ainda não existem.
    pub fn prepare(&self, c: &Cluster) -> Result<()> {
        let title = c.config.network();
        let mut state = self.state.lock().unwrap();
        if let Some((id, pid)) = &state.router {
            if c.engine.get_container(id).is_ok_and(|r| r.state.status.is_active() && r.state.pid == Some(*pid)) {
                return Ok(());
            }
        }
        // Um roteador novo não tem nenhuma das portas de antes.
        *state = State::default();
        // Um pedaço da faixa precisa saber qual é a faixa toda.
        let span = (self.own != self.pods).then(|| self.pods.to_string());
        let old = c.engine.get_network(&title).ok();
        if old.as_ref().is_some_and(|n| n.labels.get(SPAN) != span.as_ref() || span.is_some() && n.range().is_none_or(|r| r.to_string() != self.own.to_string())) {
            // O cluster mudou de forma com o motor parado.
            super::sweep(&c.engine, &[]).context("refazer a rede do cluster")?;
        }
        let net = match c.engine.get_network(&title) {
            Ok(net) => net,
            Err(_) => {
                let labels = [(KUBE.to_string(), "1".to_string())].into_iter().chain(span.map(|s| (SPAN.to_string(), s))).collect();
                let pools = vec![Pool { subnet: Some(self.own.to_string()), gateway: Some(self.host().to_string()), pool: None, reserved: BTreeMap::new() }];
                c.engine.create_network(&title, NewNetwork { pools, ipv6: false, internal: false, labels, ..NewNetwork::default() }).with_context(|| format!("criar a rede {title}"))?
            }
        };
        let full = format!("k8s_{ROUTER}_{title}");
        let kept = c.engine.get_container(&full).ok().filter(|r| r.state.status.is_active() && r.state.pid.is_some());
        let router = match kept {
            Some(r) => r,
            None => {
                let _ = c.engine.remove_container(&full, true, true);
                let body = json!({
                    "Image": PAUSE, "Hostname": ROUTER, "Labels": {KUBE: title}, "HostConfig": {"NetworkMode": title},
                    "NetworkingConfig": {"EndpointsConfig": {title.as_str(): {"IPAMConfig": {"IPv4Address": self.own.nth(2).to_string()}}}},
                });
                c.launch(&full, &body).map_err(|e| anyhow!("ligar o roteador do cluster: {}", e.1))?
            }
        };
        let pid = router.state.pid.ok_or_else(|| anyhow!("o roteador do cluster parou"))?;
        route_through(&net, (IpAddr::V4(self.services.nth(0)), self.services.prefix), self.own.nth(2)).context("criar o caminho até os Services")?;
        let ip = self.dns();
        answer_for(pid, ip)?;
        let (udp, tcp) = in_net(pid, || Ok((UdpSocket::bind((ip, 53))?, TcpListener::bind((ip, 53))?))).context("abrir o DNS do cluster")?;
        dns::serve(udp, tcp, self.names.clone(), &c.stop);
        state.router = Some((router.config.id, pid));
        Ok(())
    }

    /// O que só a cabeça do cluster faz: dizer quem atende por cada Service.
    /// Portas e nomes são de cada servidor.
    fn direct(&self, c: &Cluster) {
        let services = c.store.list("Service", "");
        let pods: Vec<Value> = c.store.list("Pod", "").into_iter().filter(|p| !text(p, "/status/podIP").is_empty() && !matches!(text(p, "/status/phase"), "Succeeded" | "Failed")).collect();
        self.remember(&services);
        for s in services.iter().filter(|s| !leaving(s) && text(s, "/spec/type") != "ExternalName") {
            if s["spec"]["selector"].as_object().is_some_and(|o| !o.is_empty()) {
                self.write_ends(c, s, &pods);
            }
            let status = if text(s, "/spec/type") == "LoadBalancer" { json!({"loadBalancer": {"ingress": [{"hostname": "localhost"}]}}) } else { json!({"loadBalancer": {}}) };
            if s["status"] != status {
                c.store.change("Service", space(s), name(s), |s| s["status"] = status);
            }
        }
        ingress::promise(c);
    }

    /// Deixa portas, nomes e a lista de quem atende iguais ao que existe agora.
    pub fn sync(&self, c: &Cluster) {
        if c.throne.is_some() {
            return self.direct(c);
        }
        if let Err(e) = self.prepare(c) {
            c.complain(&format!("rede do cluster: {e:#}"));
            return;
        }
        policy::sync(c, &self.applied);
        let services = c.store.list("Service", "");
        let mut served = ingress::Served::new();
        let pods: Vec<Value> = c.store.list("Pod", "").into_iter().filter(|p| !text(p, "/status/podIP").is_empty() && !matches!(text(p, "/status/phase"), "Succeeded" | "Failed")).collect();
        self.remember(&services);
        let (mut wanted, mut names): (BTreeMap<Place, (Targets, &Value)>, Names) = Default::default();
        for s in services.iter().filter(|s| !leaving(s)) {
            let title = format!("{}.{}.svc.{ZONE}", name(s), space(s));
            if text(s, "/spec/type") == "ExternalName" {
                names.aliases.insert(title, text(s, "/spec/externalName").trim_end_matches('.').to_ascii_lowercase());
                continue;
            }
            let ends = if c.link.is_none() && s["spec"]["selector"].as_object().is_some_and(|o| !o.is_empty()) { self.write_ends(c, s, &pods) } else { c.store.get("Endpoints", space(s), name(s)).unwrap_or_default() };
            let addresses = || list(&ends, "/subsets").iter().flat_map(|e| list(e, "/addresses"));
            let cluster: Option<Ipv4Addr> = text(s, "/spec/clusterIP").parse().ok();
            for a in addresses() {
                if let (Ok(ip), host) = (text(a, "/ip").parse::<Ipv4Addr>(), text(a, "/hostname")) {
                    if !host.is_empty() {
                        names.hosts.entry(format!("{host}.{title}")).or_default().push(ip);
                    }
                    if cluster.is_none() {
                        names.hosts.entry(title.clone()).or_default().push(ip);
                    }
                }
            }
            // Sem ninguém pronto, o nome existe do mesmo jeito.
            names.hosts.entry(title.clone()).or_default().extend(cluster);
            for p in list(s, "/spec/ports") {
                let Some(port) = p["port"].as_u64().map(|n| n as u16) else { continue };
                let (title_of_port, protocol) = (text(p, "/name"), text(p, "/protocol").to_ascii_lowercase());
                if !title_of_port.is_empty() {
                    names.ports.insert(format!("_{title_of_port}._{protocol}.{title}"), (port, title.clone()));
                }
                let to = |e: &Value| {
                    let port = list(e, "/ports").iter().find(|x| text(x, "/name") == title_of_port).or_else(|| list(e, "/ports").first())?["port"].as_u64()? as u16;
                    Some(list(e, "/addresses").iter().filter_map(move |a| Some(SocketAddr::new(text(a, "/ip").parse().ok()?, port))).collect::<Vec<_>>())
                };
                let targets = Targets { all: list(&ends, "/subsets").iter().filter_map(to).flatten().collect(), sticky: text(s, "/spec/sessionAffinity") == "ClientIP" };
                let udp = protocol == "udp";
                if !udp {
                    served.entry((space(s).into(), name(s).into())).or_default().push((port, title_of_port.into(), targets.all.clone()));
                }
                let Some(ip) = cluster else { continue };
                wanted.insert(Place { inside: true, ip, port, udp }, (targets.clone(), s));
                let mut open = |ip, port| drop(wanted.insert(Place::here(ip, port, udp), (targets.clone(), s)));
                if let Some(n) = p["nodePort"].as_u64() {
                    open(Ipv4Addr::UNSPECIFIED, n as u16);
                }
                if text(s, "/spec/type") == "LoadBalancer" {
                    open(Ipv4Addr::UNSPECIFIED, port);
                }
            }
        }
        // `hostPort`: uma porta do computador que leva a um pod só.
        for p in pods.iter().filter(|p| c.has(p) && p["spec"]["hostNetwork"] != true && !leaving(p)) {
            let Ok(ip) = text(p, "/status/podIP").parse::<IpAddr>() else { continue };
            for port in list(p, "/spec/containers").iter().flat_map(|c| list(c, "/ports")) {
                let (Some(out), Some(into)) = (port["hostPort"].as_u64().filter(|n| *n > 0), port["containerPort"].as_u64()) else { continue };
                let at = text(port, "/hostIP").parse().unwrap_or(Ipv4Addr::UNSPECIFIED);
                let targets = Targets { all: vec![SocketAddr::new(ip, into as u16)], sticky: false };
                wanted.entry(Place::here(at, out as u16, port["protocol"] == "UDP")).or_insert((targets, p));
            }
        }
        *self.names.lock().unwrap() = names;
        let refused = self.open_doors(c, &wanted);
        if c.link.is_some() {
            // O resto é trabalho do gerente. Os sites atendem em todos os que
            // podem vir a mandar.
            if c.head.is_some() {
                ingress::sync(c, &mut self.front.lock().unwrap(), &served);
            }
            return;
        }
        for s in services.iter().filter(|s| !leaving(s)) {
            let balanced = text(s, "/spec/type") == "LoadBalancer" && !list(s, "/spec/ports").iter().any(|p| refused.contains(&Place::here(Ipv4Addr::UNSPECIFIED, p["port"].as_u64().unwrap_or(0) as u16, p["protocol"] == "UDP")));
            let status = if balanced { json!({"loadBalancer": {"ingress": [{"hostname": "localhost"}]}}) } else { json!({"loadBalancer": {}}) };
            if s["status"] != status {
                c.store.change("Service", space(s), name(s), |s| s["status"] = status);
            }
        }
        ingress::sync(c, &mut self.front.lock().unwrap(), &served);
    }

    fn open_doors(&self, c: &Cluster, wanted: &BTreeMap<Place, (Targets, &Value)>) -> HashSet<Place> {
        let mut state = self.state.lock().unwrap();
        state.doors.retain(|p, _| wanted.contains_key(p));
        state.refused.retain(|p| wanted.contains_key(p));
        let Some((_, pid)) = state.router.clone() else { return HashSet::new() };
        for (place, (targets, s)) in wanted {
            if let Some(door) = state.doors.get(place) {
                *door.targets.lock().unwrap() = targets.clone();
                continue;
            }
            let shared = Arc::new(Mutex::new(targets.clone()));
            match open(place, pid, shared.clone(), self.host(), self.rules()) {
                Ok(relay) => {
                    state.refused.remove(place);
                    state.doors.insert(place.clone(), Door { targets: shared, _relay: relay });
                }
                Err(e) => {
                    if state.refused.insert(place.clone()) {
                        c.event(s, "Warning", "PortNotOpened", &format!("não deu para abrir a porta {}: {e}", place.port), "service-controller", String::new());
                    }
                }
            }
        }
        state.refused.clone()
    }

    /// Quem atende por um Service agora, escrito onde o `kubectl` procura.
    fn write_ends(&self, c: &Cluster, s: &Value, pods: &[Value]) -> Value {
        let anyway = s["spec"]["publishNotReadyAddresses"] == true;
        // Pods com a mesma porta de nome diferente ficam em grupos separados.
        let mut groups: BTreeMap<String, (Value, Vec<Value>, Vec<Value>)> = BTreeMap::new();
        for p in pods.iter().filter(|p| space(p) == space(s) && super::selector::matches(&s["spec"]["selector"], &p["metadata"]["labels"]) && (!leaving(p) || anyway)) {
            let find = |wanted: &Value| list(p, "/spec/containers").iter().find_map(|c| probes::port(c, wanted));
            let ports: Vec<Value> = list(s, "/spec/ports").iter().filter_map(|x| {
                let mut port = json!({"port": find(&x["targetPort"])?, "protocol": x["protocol"]});
                if let Some(name) = x.get("name") {
                    port["name"] = name.clone();
                }
                Some(port)
            }).collect();
            let ready = anyway || list(p, "/status/conditions").iter().any(|c| c["type"] == "Ready" && c["status"] == "True");
            let mut address = json!({"ip": p["status"]["podIP"], "nodeName": p["spec"]["nodeName"], "targetRef": {"kind": "Pod", "namespace": space(p), "name": name(p), "uid": uid(p)}});
            if !text(p, "/spec/hostname").is_empty() && text(p, "/spec/subdomain") == name(s) {
                address["hostname"] = p["spec"]["hostname"].clone();
            }
            let group = groups.entry(json!(ports).to_string()).or_insert_with(|| (json!(ports), Vec::new(), Vec::new()));
            if ready { group.1.push(address) } else { group.2.push(address) }
        }
        let owner = json!([{"apiVersion": "v1", "kind": "Service", "name": name(s), "uid": uid(s), "controller": true, "blockOwnerDeletion": true}]);
        let subsets: Vec<Value> = groups.values().map(|(ports, ready, waiting)| {
            let mut one = json!({"ports": ports});
            for (field, all) in [("addresses", ready), ("notReadyAddresses", waiting)] {
                if !all.is_empty() {
                    one[field] = json!(all);
                }
            }
            one
        }).collect();
        let object = json!({"metadata": {"name": name(s), "namespace": space(s), "labels": s["metadata"]["labels"], "ownerReferences": owner}, "subsets": subsets});
        c.store.keep(kinds::of("Endpoints"), object.clone());
        let mut slices = 0;
        for (i, (ports, ready, waiting)) in groups.values().enumerate() {
            let end = |a: &Value, ok: bool| {
                let mut e = json!({"addresses": [a["ip"]], "conditions": {"ready": ok, "serving": ok, "terminating": false}, "nodeName": a["nodeName"], "targetRef": a["targetRef"]});
                if let Some(h) = a.get("hostname") {
                    e["hostname"] = h.clone();
                }
                e
            };
            let ends: Vec<Value> = ready.iter().map(|a| end(a, true)).chain(waiting.iter().map(|a| end(a, false))).collect();
            let labels = json!({"kubernetes.io/service-name": name(s), "endpointslice.kubernetes.io/managed-by": "rustdock"});
            c.store.keep(kinds::of("EndpointSlice"), json!({"metadata": {"name": format!("{}-{i}", name(s)), "namespace": space(s), "labels": labels, "ownerReferences": owner}, "addressType": "IPv4", "ports": ports, "endpoints": ends}));
            slices = i + 1;
        }
        for old in c.store.list("EndpointSlice", space(s)).iter().filter(|o| list(o, "/metadata/ownerReferences").iter().any(|w| text(w, "/uid") == uid(s))) {
            if name(old).rsplit('-').next().and_then(|n| n.parse::<usize>().ok()).is_some_and(|n| n >= slices) {
                c.store.remove("EndpointSlice", space(old), name(old));
            }
        }
        object
    }

    pub fn close(&self) {
        *self.state.lock().unwrap() = State::default();
        *self.front.lock().unwrap() = None;
    }
}

fn open(place: &Place, pid: i32, targets: Arc<Mutex<Targets>>, host: Ipv4Addr, rules: Shared) -> std::io::Result<Relay> {
    let protocol = if place.udp { UDP } else { TCP };
    let turn = AtomicUsize::new(0);
    let choose = move |client: SocketAddr| {
        let mut t = targets.lock().unwrap().clone();
        // O pod de destino só vê o computador: quem confere a visita é aqui.
        if let IpAddr::V4(from) = client.ip() {
            let rules = rules.lock().unwrap();
            t.all.retain(|to| matches!(to, SocketAddr::V4(to) if rules.allow(host, from, *to.ip(), protocol, to.port())));
        }
        let n = match client.ip() {
            IpAddr::V4(ip) if t.sticky => u32::from(ip) as usize,
            _ => turn.fetch_add(1, Ordering::Relaxed),
        };
        t.all.get(n % t.all.len().max(1)).copied()
    };
    let at = (place.ip, place.port);
    if place.inside {
        answer_for(pid, place.ip)?;
        return if place.udp { Relay::udp(in_net(pid, || UdpSocket::bind(at))?, choose) } else { Relay::tcp(in_net(pid, || TcpListener::bind(at))?, choose) };
    }
    if place.udp { Relay::udp(UdpSocket::bind(at)?, choose) } else { Relay::tcp(TcpListener::bind(at)?, choose) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks() {
        let b = Block::parse("10.96.3.4/16").unwrap();
        assert_eq!((b.nth(10).to_string(), b.has(b.nth(0)), b.has(b.nth(5))), ("10.96.0.10".into(), false, true));
        assert!(["10.0.0.0", "8.8.8.0/24", "10.0.0.0/30", "x/16"].iter().all(|t| Block::parse(t).is_err()));
        assert!(b.overlaps(Block::parse("10.96.200.0/24").unwrap()) && !b.overlaps(Block::parse("10.97.0.0/16").unwrap()));
    }

    #[test]
    fn a_piece_for_each_server() {
        let b = Block::parse("10.244.0.0/16").unwrap();
        assert_eq!((b.piece(3).to_string(), b.pieces(), b.piece_of(b.piece(3).nth(9))), ("10.244.3.0/24".into(), 254, Some(3)));
        assert_eq!((b.piece_of([10, 243, 0, 1].into()), b.piece_of([10, 245, 0, 1].into()), Block::parse("10.1.0.0/24").unwrap().pieces()), (None, None, 0));
        assert_eq!(Net::new("10.244.0.0/16", "10.96.0.0/16").unwrap().only(2).host().to_string(), "10.244.2.1");
    }

    #[test]
    fn addresses_are_kept_and_never_repeated() {
        let net = Net::new("10.244.0.0/16", "10.96.0.0/16").unwrap();
        let new = |ip: &str, node: Option<u16>| json!({"spec": {"type": "NodePort", "clusterIP": ip, "ports": [{"port": 80, "protocol": "TCP", "nodePort": node}]}});
        let mut a = new("", None);
        net.assign_again(&mut a, &Value::Null).unwrap();
        let (ip, port) = (text(&a, "/spec/clusterIP").to_string(), a["spec"]["ports"][0]["nodePort"].as_u64().unwrap() as u16);
        assert!(net.assign_again(&mut new(&ip, None), &Value::Null).unwrap_err().contains("already allocated"));
        assert!(net.assign_again(&mut new("", Some(port)), &Value::Null).unwrap_err().contains("already allocated"));
        assert!(net.assign_again(&mut new("10.1.1.1", None), &Value::Null).is_err());
        // Aplicar de novo sem dizer a porta não troca a que já tinha.
        let mut again = new(&ip, None);
        net.assign_again(&mut again, &a).unwrap();
        assert_eq!(again["spec"]["ports"][0]["nodePort"], port);
    }
}
