//! Em qual servidor cada pod roda: primeiro saem os que não servem, depois
//! ganha o que tem menos cópias do mesmo programa e menos peso.

use std::collections::{BTreeMap, HashMap};

use serde_json::{json, Value};

use super::pods::quantity;
use super::store::{leaving, list, name, number, space, text};
use super::{selector, Cluster};

/// O servidor em que os dados de um pedido de espaço moram.
pub const KEPT_ON: &str = "volume.kubernetes.io/selected-node";
/// O que um pod de DaemonSet tolera sem precisar dizer.
const DAEMON: [&str; 5] = ["node.kubernetes.io/not-ready", "node.kubernetes.io/unreachable", "node.kubernetes.io/unschedulable", "node.kubernetes.io/disk-pressure", "node.kubernetes.io/memory-pressure"];

pub fn is_ready(node: &Value) -> bool {
    list(node, "/status/conditions").iter().any(|c| c["type"] == "Ready" && c["status"] == "True")
}

pub fn is_over(pod: &Value) -> bool {
    matches!(text(pod, "/status/phase"), "Succeeded" | "Failed")
}

fn tolerates(spec: &Value, key: &str, value: &str, effect: &str) -> bool {
    list(spec, "/tolerations").iter().any(|t| {
        let (k, e, exists) = (text(t, "/key"), text(t, "/effect"), text(t, "/operator") == "Exists");
        (k == key || k.is_empty() && exists) && (e.is_empty() || e == effect) && (exists || text(t, "/value") == value)
    })
}

/// Um termo de `nodeAffinity`: todas as condições valem.
fn term(t: &Value, node: &Value) -> bool {
    let holds = |e: &Value, have: Option<&str>| {
        let values = || list(e, "/values").iter().filter_map(Value::as_str);
        let beside = |more: bool| {
            let (a, b) = (have.and_then(|h| h.parse::<i64>().ok()), values().next().and_then(|v| v.parse::<i64>().ok()));
            a.zip(b).is_some_and(|(a, b)| if more { a > b } else { a < b })
        };
        match text(e, "/operator") {
            "In" => have.is_some_and(|h| values().any(|v| v == h)),
            "NotIn" => !have.is_some_and(|h| values().any(|v| v == h)),
            "Exists" => have.is_some(),
            "DoesNotExist" => have.is_none(),
            "Gt" => beside(true),
            "Lt" => beside(false),
            _ => false,
        }
    };
    let (labels, fields) = (list(t, "/matchExpressions"), list(t, "/matchFields"));
    !(labels.is_empty() && fields.is_empty()) && labels.iter().all(|e| holds(e, node["metadata"]["labels"][text(e, "/key")].as_str())) && fields.iter().all(|e| text(e, "/key") == "metadata.name" && holds(e, Some(name(node))))
}

/// O que o pod exige das etiquetas do servidor.
fn chosen(spec: &Value, node: &Value) -> bool {
    let simple = spec["nodeSelector"].as_object().is_none_or(|s| s.iter().all(|(k, v)| node["metadata"]["labels"][k] == *v));
    let needed = &spec["affinity"]["nodeAffinity"]["requiredDuringSchedulingIgnoredDuringExecution"];
    simple && (!needed.is_object() || list(needed, "/nodeSelectorTerms").iter().any(|t| term(t, node)))
}

/// A marca que afasta este pod daqui, se houver.
fn taint<'a>(spec: &Value, node: &'a Value, daemon: bool) -> Option<&'a str> {
    list(node, "/spec/taints").iter().find(|t| {
        let (key, effect) = (text(t, "/key"), text(t, "/effect"));
        matches!(effect, "NoSchedule" | "NoExecute") && !tolerates(spec, key, text(t, "/value"), effect) && !(daemon && DAEMON.contains(&key))
    }).map(|t| text(t, "/key"))
}

/// Um DaemonSet quer uma cópia aqui?
pub fn wants_daemon(spec: &Value, node: &Value) -> bool {
    chosen(spec, node) && taint(spec, node, true).is_none()
}

/// Quanto o pod reserva: processador e memória.
fn asks(spec: &Value) -> (f64, f64) {
    let one = |c: &Value, what: &str| quantity(&c["resources"]["requests"][what]).or_else(|| quantity(&c["resources"]["limits"][what])).unwrap_or(0.0);
    let sum = |what: &str| list(spec, "/containers").iter().map(|c| one(c, what)).sum::<f64>();
    let first = |what: &str| list(spec, "/initContainers").iter().map(|c| one(c, what)).fold(0.0, f64::max);
    (sum("cpu").max(first("cpu")), sum("memory").max(first("memory")))
}

fn host_ports(spec: &Value) -> Vec<(u64, String)> {
    let outside = spec["hostNetwork"] == true;
    let port = |p: &Value| p["hostPort"].as_u64().or_else(|| p["containerPort"].as_u64().filter(|_| outside)).filter(|n| *n > 0);
    list(spec, "/containers").iter().flat_map(|c| list(c, "/ports")).filter_map(|p| Some((port(p)?, text(p, "/protocol").to_string()))).collect()
}

/// Os vizinhos que uma regra de `podAffinity` escolhe.
fn neighbor(rule: &Value, own: &Value, other: &Value) -> bool {
    let spaces = list(rule, "/namespaces");
    let here = if spaces.is_empty() { space(other) == space(own) } else { spaces.iter().any(|s| s == space(other)) };
    here && rule["labelSelector"].is_object() && selector::matches(&rule["labelSelector"], &other["metadata"]["labels"])
}

/// O que se sabe de cada servidor na hora de escolher.
pub struct Board<'a> {
    nodes: &'a [Value],
    on: HashMap<&'a str, Vec<&'a Value>>,
}

impl<'a> Board<'a> {
    pub fn new(nodes: &'a [Value], pods: &'a [Value]) -> Board<'a> {
        let mut on: HashMap<&str, Vec<&Value>> = HashMap::new();
        for p in pods.iter().filter(|p| !is_over(p) && !text(p, "/spec/nodeName").is_empty()) {
            on.entry(text(p, "/spec/nodeName")).or_default().push(p);
        }
        Board { nodes, on }
    }

    fn here(&self, node: &Value) -> &[&'a Value] {
        self.on.get(name(node)).map_or(&[], Vec::as_slice)
    }

    /// Os pods de todos os servidores com o mesmo valor desta etiqueta.
    fn zone(&self, key: &str, node: &Value) -> Vec<&'a Value> {
        let value = &node["metadata"]["labels"][key];
        self.nodes.iter().filter(|n| !value.is_null() && n["metadata"]["labels"][key] == *value).flat_map(|n| self.here(n)).copied().collect()
    }

    /// Por que este pod não pode ficar neste servidor.
    fn refuses(&self, pod: &Value, node: &Value, pins: &[String]) -> Option<String> {
        let spec = &pod["spec"];
        if !is_ready(node) {
            return Some("node(s) were not ready".into());
        }
        if node["spec"]["unschedulable"] == true && !tolerates(spec, DAEMON[2], "", "NoSchedule") {
            return Some("node(s) were unschedulable".into());
        }
        if pins.iter().any(|p| p != name(node)) {
            return Some("node(s) had volume node affinity conflict".into());
        }
        if !chosen(spec, node) {
            return Some("node(s) didn't match Pod's node affinity/selector".into());
        }
        if let Some(key) = taint(spec, node, false) {
            return Some(format!("node(s) had untolerated taint {{{key}}}"));
        }
        let here = self.here(node);
        if here.len() as f64 >= quantity(&node["status"]["allocatable"]["pods"]).unwrap_or(110.0) {
            return Some("Too many pods".into());
        }
        let used = here.iter().map(|p| asks(&p["spec"])).fold((0.0, 0.0), |a, b| (a.0 + b.0, a.1 + b.1));
        let want = asks(spec);
        for (what, used, want) in [("cpu", used.0, want.0), ("memory", used.1, want.1)] {
            if want > 0.0 && quantity(&node["status"]["allocatable"][what]).is_some_and(|room| used + want > room) {
                return Some(format!("Insufficient {what}"));
            }
        }
        let ports = host_ports(spec);
        if !ports.is_empty() && here.iter().any(|p| host_ports(&p["spec"]).iter().any(|o| ports.contains(o))) {
            return Some("node(s) didn't have free ports for the requested pod ports".into());
        }
        const NEEDED: &str = "requiredDuringSchedulingIgnoredDuringExecution";
        let apart = list(&spec["affinity"]["podAntiAffinity"], &format!("/{NEEDED}"));
        // Quem já está aqui também pode não querer companhia.
        let unwelcome = |other: &&Value| list(&other["spec"]["affinity"]["podAntiAffinity"], &format!("/{NEEDED}")).iter().any(|r| neighbor(r, other, pod));
        if apart.iter().any(|r| self.zone(text(r, "/topologyKey"), node).iter().any(|o| neighbor(r, pod, o))) || here.iter().any(unwelcome) {
            return Some("node(s) didn't match pod anti-affinity rules".into());
        }
        for r in list(&spec["affinity"]["podAffinity"], &format!("/{NEEDED}")) {
            let near = self.zone(text(r, "/topologyKey"), node).iter().any(|o| neighbor(r, pod, o));
            // O primeiro de um grupo que quer ficar junto pode começar em qualquer lugar.
            let first = neighbor(r, pod, pod) && !self.on.values().flatten().any(|o| neighbor(r, pod, o));
            if !near && !first {
                return Some("node(s) didn't match pod affinity rules".into());
            }
        }
        for s in list(spec, "/topologySpreadConstraints").iter().filter(|s| text(s, "/whenUnsatisfiable") != "ScheduleAnyway") {
            let key = text(s, "/topologyKey");
            let count = |n: &Value| self.zone(key, n).iter().filter(|o| space(o) == space(pod) && !leaving(o) && selector::matches(&s["labelSelector"], &o["metadata"]["labels"])).count() as i64;
            let least = self.nodes.iter().filter(|n| is_ready(n) && chosen(spec, n) && !n["metadata"]["labels"][key].is_null()).map(count).min().unwrap_or(0);
            if node["metadata"]["labels"][key].is_null() || count(node) + 1 - least > number(s, "/maxSkew").unwrap_or(1) {
                return Some("node(s) didn't match pod topology spread constraints".into());
            }
        }
        None
    }

    /// O melhor servidor, ou a frase que explica por que nenhum serve.
    pub fn pick(&self, pod: &Value, pins: &[String]) -> Result<&'a str, String> {
        let mut why: BTreeMap<String, usize> = BTreeMap::new();
        let mut best: Option<((usize, u64, usize, &str), &'a str)> = None;
        let owner = text(pod, "/metadata/ownerReferences/0/uid");
        for node in self.nodes {
            if let Some(reason) = self.refuses(pod, node, pins) {
                *why.entry(reason).or_default() += 1;
                continue;
            }
            let here = self.here(node);
            let twins = here.iter().filter(|p| !owner.is_empty() && !leaving(p) && text(p, "/metadata/ownerReferences/0/uid") == owner).count();
            let used = here.iter().map(|p| asks(&p["spec"])).fold((0.0, 0.0), |a, b| (a.0 + b.0, a.1 + b.1));
            let share = |used: f64, what: &str| used / quantity(&node["status"]["allocatable"][what]).filter(|r| *r > 0.0).unwrap_or(1.0);
            let weight = (share(used.0, "cpu").max(share(used.1, "memory")) * 1000.0) as u64;
            let score = (twins, weight, here.len(), name(node));
            if best.as_ref().is_none_or(|(b, _)| score < *b) {
                best = Some((score, name(node)));
            }
        }
        best.map(|(_, n)| n).ok_or_else(|| {
            let each: Vec<String> = why.iter().map(|(reason, n)| format!("{n} {reason}")).collect();
            format!("0/{} nodes are available: {}.", self.nodes.len(), each.join(", "))
        })
    }
}

/// Os pedidos de espaço de um pod.
fn claims(c: &Cluster, pod: &Value) -> Vec<Value> {
    list(pod, "/spec/volumes").iter().filter_map(|v| c.store.get("PersistentVolumeClaim", space(pod), v["persistentVolumeClaim"]["claimName"].as_str()?)).collect()
}

/// Onde moram os dados de um pedido de espaço, se já moram em algum lugar.
fn home(c: &Cluster, claim: &Value) -> Option<String> {
    let chosen = claim["metadata"]["annotations"][KEPT_ON].as_str().map(String::from);
    // De quando o cluster era só este computador.
    chosen.or_else(|| c.engine.get_volume(text(claim, "/spec/volumeName")).ok().map(|_| c.name.clone()))
}

/// Dá um servidor a cada pod que ainda não tem.
pub fn schedule(c: &Cluster) {
    // Quem está saindo sem nunca ter tido servidor não tem quem o leve embora.
    let servers: Vec<String> = c.store.list("Node", "").iter().map(|n| name(n).to_string()).collect();
    for p in c.store.list("Pod", "").iter().filter(|p| leaving(p) && !servers.iter().any(|s| s == text(p, "/spec/nodeName"))) {
        c.store.remove("Pod", space(p), name(p));
    }
    let waiting: Vec<Value> = c.store.list("Pod", "").into_iter().filter(|p| text(p, "/spec/nodeName").is_empty() && !leaving(p)).collect();
    for p in waiting {
        // De novo a cada um: o anterior já ocupa lugar.
        let (nodes, pods) = (c.store.list("Node", ""), c.store.list("Pod", ""));
        let claims = claims(c, &p);
        let pins: Vec<String> = claims.iter().filter_map(|o| home(c, o)).collect();
        match Board::new(&nodes, &pods).pick(&p, &pins) {
            Ok(node) => {
                for o in claims.iter().filter(|_| c.nodes.is_some()) {
                    c.store.change("PersistentVolumeClaim", space(o), name(o), |o| o["metadata"]["annotations"][KEPT_ON] = json!(node));
                }
                c.store.change("Pod", space(&p), name(&p), |p| p["spec"]["nodeName"] = json!(node));
                c.event(&p, "Normal", "Scheduled", &format!("Successfully assigned {}/{} to {node}", space(&p), name(&p)), "default-scheduler", String::new());
            }
            Err(why) => {
                if text(&p, "/status/conditions/0/message") != why {
                    let now = super::store::now();
                    let condition = json!({"type": "PodScheduled", "status": "False", "reason": "Unschedulable", "message": why, "lastProbeTime": null, "lastTransitionTime": now});
                    c.store.change("Pod", space(&p), name(&p), |p| p["status"]["conditions"] = json!([condition]));
                    c.event(&p, "Warning", "FailedScheduling", &why, "default-scheduler", String::new());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(name: &str, more: Value) -> Value {
        let mut n = json!({"metadata": {"name": name, "labels": {"kubernetes.io/hostname": name, "disco": if name == "b" { "ssd" } else { "hd" }}}, "spec": {}, "status": {"allocatable": {"cpu": "2", "memory": "1Gi", "pods": "110"}, "conditions": [{"type": "Ready", "status": "True"}]}});
        for (k, v) in more.as_object().unwrap() {
            n["spec"][k] = v.clone();
        }
        n
    }

    fn pod(title: &str, on: &str, spec: Value) -> Value {
        let mut p = json!({"metadata": {"name": title, "uid": title, "namespace": "n", "labels": {"app": "x"}, "ownerReferences": [{"uid": "dono"}]}, "spec": spec});
        p["spec"]["nodeName"] = json!(on);
        p
    }

    fn pick(nodes: &[Value], pods: &[Value], spec: Value) -> Result<String, String> {
        Board::new(nodes, pods).pick(&pod("novo", "", spec), &[]).map(String::from)
    }

    #[test]
    fn copies_spread() {
        let nodes = [node("a", json!({})), node("b", json!({}))];
        assert_eq!(pick(&nodes, &[], json!({})).unwrap(), "a");
        assert_eq!(pick(&nodes, &[pod("1", "a", json!({}))], json!({})).unwrap(), "b");
        assert_eq!(Board::new(&nodes, &[]).pick(&pod("p", "", json!({})), &["b".into()]).unwrap(), "b");
    }

    #[test]
    fn what_keeps_a_pod_away() {
        let closed = [node("a", json!({"unschedulable": true})), node("b", json!({"taints": [{"key": "so", "value": "banco", "effect": "NoSchedule"}]}))];
        assert_eq!(pick(&closed, &[], json!({})).unwrap_err(), "0/2 nodes are available: 1 node(s) had untolerated taint {so}, 1 node(s) were unschedulable.");
        assert_eq!(pick(&closed, &[], json!({"tolerations": [{"key": "so", "value": "banco"}]})).unwrap(), "b");
        assert!(pick(&closed, &[], json!({"tolerations": [{"key": "so", "value": "outro"}]})).is_err());
        let open = [node("a", json!({})), node("b", json!({}))];
        assert_eq!(pick(&open, &[], json!({"nodeSelector": {"disco": "ssd"}})).unwrap(), "b");
        let needs = |e: Value| json!({"affinity": {"nodeAffinity": {"requiredDuringSchedulingIgnoredDuringExecution": {"nodeSelectorTerms": [{"matchExpressions": [e]}]}}}});
        assert_eq!(pick(&open, &[], needs(json!({"key": "disco", "operator": "NotIn", "values": ["hd"]}))).unwrap(), "b");
        assert!(pick(&open, &[], needs(json!({"key": "gpu", "operator": "Exists"}))).is_err());
    }

    #[test]
    fn room_ports_and_company() {
        let nodes = [node("a", json!({})), node("b", json!({}))];
        let big = json!({"containers": [{"resources": {"requests": {"cpu": "1500m"}}, "ports": [{"hostPort": 80, "protocol": "TCP"}]}]});
        let full = [pod("1", "a", big.clone())];
        assert_eq!(pick(&nodes, &full, big.clone()).unwrap(), "b");
        assert!(pick(&nodes[..1], &full, big).unwrap_err().contains("Insufficient cpu"));
        assert!(pick(&nodes[..1], &full, json!({"containers": [{"ports": [{"hostPort": 80, "protocol": "TCP"}]}]})).unwrap_err().contains("free ports"));
        let alone = json!({"affinity": {"podAntiAffinity": {"requiredDuringSchedulingIgnoredDuringExecution": [{"topologyKey": "kubernetes.io/hostname", "labelSelector": {"matchLabels": {"app": "x"}}}]}}});
        assert!(pick(&nodes[..1], &[pod("1", "a", json!({}))], alone.clone()).is_err() && pick(&nodes[..1], &[pod("1", "a", alone)], json!({})).is_err());
        let even = json!({"topologySpreadConstraints": [{"maxSkew": 1, "topologyKey": "kubernetes.io/hostname", "whenUnsatisfiable": "DoNotSchedule", "labelSelector": {"matchLabels": {"app": "x"}}}]});
        assert_eq!(pick(&nodes, &[pod("1", "a", json!({}))], even).unwrap(), "b");
    }

    #[test]
    fn daemons_go_almost_everywhere() {
        let spec = json!({});
        assert!(wants_daemon(&spec, &node("a", json!({"unschedulable": true, "taints": [{"key": "node.kubernetes.io/unschedulable", "effect": "NoSchedule"}]}))));
        assert!(!wants_daemon(&spec, &node("a", json!({"taints": [{"key": "so", "effect": "NoSchedule"}]}))));
    }
}
