//! O uso de CPU e memória, para o `kubectl top`.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::Duration;

use rd_engine::container::stats::Sample;
use serde_json::{json, Value};

use super::api::{fail, Answer};
use super::pods::{containers, CONTAINER, POD_UID};
use super::store::{list, name, now, space, text, uid};
use super::{selector, Cluster};
use crate::serve::http::Request;

/// A última medida de cada contêiner: a CPU é a diferença entre duas.
#[derive(Default)]
pub struct Meter(Mutex<HashMap<String, Sample>>);

/// CPU, em milésimos de um processador, e memória, em bytes.
pub type Usage = (u64, u64);

pub fn measure(c: &Cluster) -> HashMap<(String, String), Usage> {
    let running: Vec<_> = containers(c, "").into_iter().filter(|r| r.state.status.is_active() && r.config.labels.get(CONTAINER).is_some_and(|n| n != "POD")).collect();
    let mut last = c.meter.0.lock().unwrap();
    last.retain(|id, s| running.iter().any(|r| r.config.id == *id) && (1..120).contains(&s.when.elapsed().as_secs()));
    if running.iter().any(|r| !last.contains_key(&r.config.id)) {
        for r in running.iter().filter(|r| !last.contains_key(&r.config.id)).collect::<Vec<_>>() {
            c.engine.container_stats(&r.config.id).ok().map(|s| last.insert(r.config.id.clone(), s));
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    let mut out = HashMap::new();
    for r in running {
        let (Ok(new), Some(old)) = (c.engine.container_stats(&r.config.id), last.get(&r.config.id)) else { continue };
        let micros = new.when.duration_since(old.when).as_micros().max(1) as u64;
        let cpu = new.cpu_usec.saturating_sub(old.cpu_usec) * 1000 / micros;
        let label = |k: &str| r.config.labels.get(k).cloned().unwrap_or_default();
        out.insert((label(POD_UID), label(CONTAINER)), (cpu, new.memory.saturating_sub(new.memory_cache)));
        last.insert(r.config.id, new);
    }
    out
}

/// O uso daqui e o dos outros servidores.
pub fn measure_all(c: &Cluster) -> HashMap<(String, String), Usage> {
    // Com vários gerentes, até os pods deste computador chegam pelo relato.
    let mut out = if c.throne.is_some() { HashMap::new() } else { measure(c) };
    out.extend(c.nodes.iter().flat_map(|n| n.usage()));
    out
}

fn usage((cpu, memory): Usage) -> Value {
    json!({"cpu": format!("{cpu}m"), "memory": format!("{}Ki", memory / 1024)})
}

pub fn answer(c: &Cluster, path: &[&str], r: &Request) -> Answer<Value> {
    let missing = || fail(404, "NotFound", "não há medidas para isso agora");
    let whole = |kind: &str, items: Vec<Value>| json!({"kind": format!("{kind}List"), "apiVersion": "metrics.k8s.io/v1beta1", "metadata": {}, "items": items});
    let (ns, only) = match path {
        ["nodes", rest @ ..] => {
            let (measured, pods) = (measure_all(c), c.store.list("Pod", ""));
            let on = |node: &str| {
                let here: HashSet<&str> = pods.iter().filter(|p| text(p, "/spec/nodeName") == node).map(uid).collect();
                measured.iter().filter(|((u, _), _)| here.contains(u.as_str())).fold((0, 0), |a, (_, b)| (a.0 + b.0, a.1 + b.1))
            };
            let one = |n: &Value| json!({"kind": "NodeMetrics", "apiVersion": "metrics.k8s.io/v1beta1", "metadata": {"name": name(n), "labels": n["metadata"]["labels"]}, "timestamp": now(), "window": "1s", "usage": usage(on(name(n)))});
            let nodes: Vec<Value> = c.store.list("Node", "").iter().filter(|n| super::place::is_ready(n)).map(one).collect();
            return match rest {
                [] => Ok(whole("NodeMetrics", nodes)),
                [wanted] => nodes.into_iter().find(|n| name(n) == *wanted).ok_or_else(missing),
                _ => Err(missing()),
            };
        }
        ["pods"] => ("", ""),
        ["namespaces", ns, "pods"] => (*ns, ""),
        ["namespaces", ns, "pods", one] => (*ns, *one),
        _ => return Err(missing()),
    };
    let measured = measure_all(c);
    let mut items = Vec::new();
    for p in c.store.list("Pod", ns).iter().filter(|p| (only.is_empty() || name(p) == only) && selector::labels_match(r.q("labelSelector"), &p["metadata"]["labels"])) {
        let of = |s: &Value| Some(json!({"name": s["name"], "usage": usage(*measured.get(&(uid(p).to_string(), text(s, "/name").to_string()))?)}));
        let each: Vec<Value> = list(p, "/spec/containers").iter().filter_map(of).collect();
        if !each.is_empty() {
            items.push(json!({"kind": "PodMetrics", "apiVersion": "metrics.k8s.io/v1beta1", "metadata": {"name": name(p), "namespace": space(p), "labels": p["metadata"]["labels"]}, "timestamp": now(), "window": "1s", "containers": each}));
        }
    }
    if only.is_empty() { Ok(whole("PodMetrics", items)) } else { items.pop().ok_or_else(missing) }
}
