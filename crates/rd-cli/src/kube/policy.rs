//! NetworkPolicy: quem pode falar com quem. As regras valem em dois lugares:
//! dentro da rede de cada pod, no firewall do kernel, e aqui, em quem repassa
//! as visitas dos Services, porque ali o pod de origem já não aparece.

use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rd_engine::runtime::{Pass, Wall, Zone};
use serde_json::{json, Value};

use super::store::{list, name, number, space, text, uid};
use super::{pods, probes, selector, Cluster};

pub const TCP: u8 = 6;
pub const UDP: u8 = 17;

/// O que se vê de um pod, ou de quem faz as vezes de um.
#[derive(Clone)]
struct Seen {
    ip: Ipv4Addr,
    ns: String,
    labels: Value,
    /// Para achar uma porta pelo nome.
    spec: Value,
}

/// Os endereços do próprio cluster.
#[derive(Clone)]
pub struct Places {
    pub host: Ipv4Addr,
    /// Os outros servidores do cluster.
    pub others: Vec<Ipv4Addr>,
    pub dns: Ipv4Addr,
    /// De onde vêm, para as regras, as visitas do Ingress.
    pub ingress: Ipv4Addr,
    pub services: Zone,
}

/// As regras de agora, pelo endereço de cada pod.
#[derive(Default)]
pub struct Rules {
    known: HashMap<Ipv4Addr, Wall>,
    /// Pods que ainda vão aparecer com endereço na lista.
    fresh: HashMap<Ipv4Addr, (Instant, Wall)>,
    /// Os outros servidores do cluster.
    servers: Vec<Ipv4Addr>,
}

pub type Shared = Arc<Mutex<Rules>>;

impl Rules {
    fn of(&self, ip: Ipv4Addr) -> Option<&Wall> {
        self.fresh.get(&ip).map(|f| &f.1).or_else(|| self.known.get(&ip))
    }

    /// `from` pode chegar nesta porta de `to`?
    pub fn allow(&self, host: Ipv4Addr, from: Ipv4Addr, to: Ipv4Addr, protocol: u8, port: u16) -> bool {
        // O próprio computador sempre chega nos pods, e um pod nele mesmo.
        let free = |one: Ipv4Addr| one == host || self.servers.contains(&one) || one.is_loopback() || from == to;
        let leaves = free(to) || self.of(from).and_then(|g| g.output.as_ref()).is_none_or(|all| all.iter().any(|p| p.lets(to, protocol, port)));
        let enters = free(from) || self.of(to).and_then(|g| g.input.as_ref()).is_none_or(|all| all.iter().any(|p| p.lets(from, protocol, port)));
        leaves && enters
    }
}

/// Um seletor vazio escolhe todos.
fn picks(selector: &Value, labels: &Value) -> bool {
    selector.as_object().is_some_and(serde_json::Map::is_empty) || selector::matches(selector, labels)
}

pub fn zone(text: &str) -> Option<Zone> {
    let (ip, prefix) = text.split_once('/')?;
    Some(Zone::new(ip.parse().ok()?, prefix.parse().ok().filter(|p| *p <= 32)?))
}

fn seen(pod: &Value, ip: Ipv4Addr) -> Seen {
    Seen { ip, ns: space(pod).into(), labels: pod["metadata"]["labels"].clone(), spec: pod["spec"].clone() }
}

/// Os pods com rede própria que estão de pé.
fn everyone(all: &[Value], at: &Places) -> Vec<Seen> {
    let own = |p: &&Value| p["spec"]["hostNetwork"] != true && !matches!(text(p, "/status/phase"), "Succeeded" | "Failed");
    let mut out: Vec<Seen> = all.iter().filter(own).filter_map(|p| Some(seen(p, text(p, "/status/podIP").parse().ok()?))).collect();
    // O DNS e o Ingress são daqui de dentro, mas as regras falam deles como pods.
    for (ip, labels) in [(at.dns, json!({"k8s-app": "kube-dns"})), (at.ingress, json!({"app.kubernetes.io/name": "ingress"}))] {
        out.push(Seen { ip, ns: "kube-system".into(), labels, spec: Value::Null });
    }
    out
}

/// As portas de uma regra, no pod que recebe. `None`: qualquer uma.
fn ports(rule: &Value, target: Option<&Seen>) -> Vec<(Option<u8>, Option<(u16, u16)>)> {
    let all = list(rule, "/ports");
    if all.is_empty() {
        return vec![(None, None)];
    }
    let one = |p: &Value| {
        let protocol = match text(p, "/protocol") {
            "UDP" => UDP,
            "SCTP" => 132,
            _ => TCP,
        };
        let range = match &p["port"] {
            Value::Null => None,
            Value::Number(n) => {
                let first = n.as_u64()? as u16;
                Some((first, number(p, "/endPort").map_or(first, |n| n as u16)))
            }
            // Um nome que o pod não tem não abre porta nenhuma.
            named => Some(list(&target?.spec, "/containers").iter().find_map(|c| probes::port(c, named)).map(|n| (n, n))?),
        };
        Some((Some(protocol), range))
    };
    all.iter().filter_map(one).collect()
}

/// O que uma regra libera para `own`: entrando, `way` é `from`; saindo, `to`.
fn passes(rule: &Value, way: &str, own: &Seen, all: &[Seen], spaces: &HashMap<String, Value>) -> Vec<Pass> {
    let (peers, entering) = (list(rule, &format!("/{way}")), way == "from");
    let mut out = Vec::new();
    let mut add = |peer: Option<Zone>, except: &[Zone], target: Option<&Seen>| {
        for (protocol, ports) in ports(rule, target) {
            out.push(Pass { peer, except: except.to_vec(), protocol, ports });
        }
    };
    if peers.is_empty() {
        if entering {
            add(None, &[], Some(own));
        } else {
            add(None, &[], None);
            // As portas com nome dependem de cada destino.
            for other in all.iter().filter(|_| list(rule, "/ports").iter().any(|p| p["port"].is_string())) {
                add(Some(Zone::new(other.ip, 32)), &[], Some(other));
            }
        }
    }
    for peer in peers {
        if let Some(block) = peer.get("ipBlock").filter(|b| b.is_object()) {
            let Some(cidr) = zone(text(block, "/cidr")) else { continue };
            let except: Vec<Zone> = list(block, "/except").iter().filter_map(|e| zone(e.as_str()?)).collect();
            add(Some(cidr), &except, entering.then_some(own));
            continue;
        }
        let (space, pod) = (peer.get("namespaceSelector").filter(|s| !s.is_null()), peer.get("podSelector").filter(|s| !s.is_null()));
        for other in all {
            let here = space.map_or(other.ns == own.ns, |s| spaces.get(&other.ns).is_some_and(|labels| picks(s, labels)));
            if here && pod.is_none_or(|s| picks(s, &other.labels)) {
                add(Some(Zone::new(other.ip, 32)), &[], Some(if entering { own } else { other }));
            }
        }
    }
    out
}

fn rules_for(own: &Seen, policies: &[Value], all: &[Seen], spaces: &HashMap<String, Value>) -> Wall {
    let mut guard = Wall::default();
    for p in policies.iter().filter(|p| space(p) == own.ns && picks(&p["spec"]["podSelector"], &own.labels)) {
        for (kind, rules, way, side) in [("Ingress", "/spec/ingress", "from", &mut guard.input), ("Egress", "/spec/egress", "to", &mut guard.output)] {
            if list(p, "/spec/policyTypes").iter().any(|t| t == kind) {
                let open = side.get_or_insert_default();
                for pass in list(p, rules).iter().flat_map(|r| passes(r, way, own, all, spaces)) {
                    if !open.contains(&pass) {
                        open.push(pass);
                    }
                }
            }
        }
    }
    guard
}

/// As regras como ficam no kernel: as visitas pelos Services são conferidas
/// por quem repassa, e chegam com o endereço do computador.
fn inside(guard: &Wall, at: &Places) -> Wall {
    let servers: Vec<Pass> = at.others.iter().chain([&at.host]).map(|ip| Pass::to(Zone::new(*ip, 32))).collect();
    let with = |side: &Option<Vec<Pass>>, more: Vec<Pass>| side.as_ref().map(|all| more.into_iter().chain(all.iter().cloned()).collect());
    let services = Pass { except: vec![Zone::new(at.dns, 32)], ..Pass::to(at.services) };
    Wall { input: with(&guard.input, servers.clone()), output: with(&guard.output, [servers, vec![services]].concat()) }
}

fn spaces(c: &Cluster) -> HashMap<String, Value> {
    c.store.list("Namespace", "").iter().map(|n| (name(n).to_string(), n["metadata"]["labels"].clone())).collect()
}

/// O que já foi posto na rede de cada pod, pelo contêiner que a segura.
#[derive(Default)]
pub struct Applied {
    done: HashMap<String, Wall>,
    /// Ninguém tem regra, e já conferimos isso.
    clean: bool,
}

/// Um pod que acabou de ganhar rede: as regras vêm antes do programa dele.
pub fn protect(c: &Cluster, pod: &Value, ip: Ipv4Addr, pid: i32) -> std::io::Result<()> {
    let policies = c.store.list("NetworkPolicy", space(pod));
    let guard = if policies.is_empty() { Wall::default() } else { rules_for(&seen(pod, ip), &policies, &everyone(&c.store.list("Pod", ""), &c.net.places()), &spaces(c)) };
    if guard != Wall::default() {
        rd_engine::runtime::guard(pid, &inside(&guard, &c.net.places()))?;
    }
    c.net.rules().lock().unwrap().fresh.insert(ip, (Instant::now(), guard));
    Ok(())
}

/// Deixa as regras iguais ao que está pedido agora.
pub fn sync(c: &Cluster, applied: &Mutex<Applied>) {
    let policies = c.store.list("NetworkPolicy", "");
    let mut applied = applied.lock().unwrap();
    if policies.is_empty() && applied.clean {
        let rules = c.net.rules();
        let mut rules = rules.lock().unwrap();
        // Um pod pode ter nascido com regras que já não existem.
        if rules.fresh.values().all(|(_, g)| *g == Wall::default()) {
            (rules.fresh, rules.known) = Default::default();
            return;
        }
    }
    let (at, pods) = (c.net.places(), c.store.list("Pod", ""));
    let (all, spaces) = (everyone(&pods, &at), spaces(c));
    let known: HashMap<Ipv4Addr, Wall> = all.iter().map(|one| (one.ip, rules_for(one, &policies, &all, &spaces))).collect();
    let holders: HashMap<String, (String, i32)> = pods::sandboxes(c).into_iter().filter_map(|r| Some((r.config.labels.get(pods::POD_UID)?.clone(), (r.config.id.clone(), r.state.pid?)))).collect();
    applied.done.retain(|id, _| holders.values().any(|(h, _)| h == id));
    let mut whole = true;
    for p in &pods {
        let (Some((id, pid)), Ok(ip)) = (holders.get(uid(p)), text(p, "/status/podIP").parse::<Ipv4Addr>()) else { continue };
        let Some(guard) = known.get(&ip) else { continue };
        let rules = if *guard == Wall::default() { Wall::default() } else { inside(guard, &at) };
        if applied.done.get(id) == Some(&rules) {
            continue;
        }
        match rd_engine::runtime::guard(*pid, &rules) {
            Ok(()) => drop(applied.done.insert(id.clone(), rules)),
            // Sem nada a proteger, um firewall que não responde não faz falta.
            Err(_) if policies.is_empty() && !applied.done.contains_key(id) => {}
            Err(e) => {
                whole = false;
                c.event(p, "Warning", "NetworkPolicyNotApplied", &format!("não deu para aplicar as regras de rede: {e}"), "network-policy", String::new());
            }
        }
    }
    applied.clean = policies.is_empty() && whole;
    let rules = c.net.rules();
    let mut rules = rules.lock().unwrap();
    rules.fresh.retain(|ip, (since, _)| !known.contains_key(ip) && since.elapsed() < Duration::from_secs(60));
    (rules.known, rules.servers) = (known, at.others);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pod(ip: [u8; 4], ns: &str, app: &str) -> Seen {
        Seen { ip: ip.into(), ns: ns.into(), labels: json!({"app": app}), spec: json!({"containers": [{"ports": [{"name": "web", "containerPort": 8080}]}]}) }
    }

    fn rules(policies: &[Value], all: &[Seen]) -> Rules {
        let spaces = [("a", "loja"), ("b", "outra")].map(|(n, t)| (n.to_string(), json!({"time": t}))).into();
        Rules { known: all.iter().map(|o| (o.ip, rules_for(o, policies, all, &spaces))).collect(), ..Rules::default() }
    }

    const HOST: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 1);

    #[test]
    fn who_reaches_whom() {
        let all = [pod([10, 0, 0, 5], "a", "banco"), pod([10, 0, 0, 6], "a", "site"), pod([10, 0, 0, 7], "b", "site"), pod([10, 0, 0, 8], "a", "solto")];
        let [db, site, far, loose] = [0, 1, 2, 3].map(|i| all[i].ip);
        let only_site = json!({"metadata": {"namespace": "a"}, "spec": {"podSelector": {"matchLabels": {"app": "banco"}}, "policyTypes": ["Ingress"], "ingress": [{"from": [{"podSelector": {"matchLabels": {"app": "site"}}}], "ports": [{"port": "web"}]}]}});
        let r = rules(&[only_site], &all);
        assert!(r.allow(HOST, site, db, TCP, 8080) && !r.allow(HOST, site, db, TCP, 22) && !r.allow(HOST, site, db, UDP, 8080));
        // O mesmo nome em outro namespace não conta, e quem não foi escolhido fica livre.
        assert!(!r.allow(HOST, far, db, TCP, 8080) && !r.allow(HOST, loose, db, TCP, 8080) && r.allow(HOST, db, loose, TCP, 1));
        // O computador e o próprio pod sempre chegam.
        assert!(r.allow(HOST, HOST, db, TCP, 1) && r.allow(HOST, db, db, TCP, 1) && !r.allow(HOST, [8, 8, 8, 8].into(), db, TCP, 8080));
    }

    #[test]
    fn leaving_and_namespaces() {
        let all = [pod([10, 0, 0, 5], "a", "x"), pod([10, 0, 0, 7], "b", "y")];
        let closed = json!({"metadata": {"namespace": "a"}, "spec": {"podSelector": {}, "policyTypes": ["Egress", "Ingress"]}});
        let r = rules(std::slice::from_ref(&closed), &all);
        assert!(!r.allow(HOST, all[0].ip, all[1].ip, TCP, 80) && !r.allow(HOST, all[1].ip, all[0].ip, TCP, 80) && !r.allow(HOST, all[0].ip, [1, 1, 1, 1].into(), TCP, 443));
        let open = json!({"metadata": {"namespace": "a"}, "spec": {"podSelector": {}, "policyTypes": ["Egress"], "egress": [{"to": [{"namespaceSelector": {"matchLabels": {"time": "outra"}}}]}, {"to": [{"ipBlock": {"cidr": "1.0.0.0/8", "except": ["1.2.0.0/16"]}}], "ports": [{"port": 400, "endPort": 500}]}]}});
        let r = rules(&[closed, open], &all);
        assert!(r.allow(HOST, all[0].ip, all[1].ip, UDP, 9) && r.allow(HOST, all[0].ip, [1, 1, 1, 1].into(), TCP, 443));
        assert!(!r.allow(HOST, all[0].ip, [1, 2, 1, 1].into(), TCP, 443) && !r.allow(HOST, all[0].ip, [1, 1, 1, 1].into(), TCP, 80));
    }
}
