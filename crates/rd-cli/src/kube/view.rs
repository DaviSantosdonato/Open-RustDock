//! O que o aplicativo mostra do cluster.

use rd_engine::{ContainerRecord, Engine};
use serde_json::{json, Value};

use super::pods::{CONTAINER, POD_UID};
use super::store::{list, name, number, space, text, uid};
use super::{folder, tables, Config, State, NODE};

fn images(spec: &Value) -> String {
    list(spec, "/containers").iter().map(|c| text(c, "/image")).collect::<Vec<_>>().join(", ")
}

fn pod(o: &Value, containers: &[ContainerRecord]) -> Value {
    let mine = |r: &&ContainerRecord| r.config.labels.get(POD_UID).is_some_and(|u| u == uid(o)) && r.config.labels.get(CONTAINER).is_some_and(|c| *c == text(&o["spec"], "/containers/0/name"));
    let all = list(o, "/status/containerStatuses");
    let ready = all.iter().filter(|c| c["ready"] == true).count();
    json!({
        "name": name(o), "ns": space(o), "status": tables::pod_status(o), "ready": ready, "wanted": list(o, "/spec/containers").len(),
        "restarts": all.iter().filter_map(|c| c["restartCount"].as_i64()).sum::<i64>(), "created": text(o, "/metadata/creationTimestamp"), "ip": text(o, "/status/podIP"),
        // O primeiro contêiner: é nele que se vê os registros.
        "container": containers.iter().filter(mine).max_by_key(|r| &r.config.created).map(|r| &r.config.id),
    })
}

/// Quantos um objeto quer e quantos já tem.
fn load(kind: &str, o: &Value) -> Value {
    let of = |at: &str| number(o, at).unwrap_or(0);
    let (ready, wanted) = match kind {
        "DaemonSet" => (of("/status/numberReady"), of("/status/desiredNumberScheduled")),
        "Job" => (of("/status/succeeded"), number(o, "/spec/completions").unwrap_or(1)),
        "CronJob" => (list(o, "/status/active").len() as i64, 0),
        _ => (of("/status/readyReplicas"), of("/spec/replicas")),
    };
    let template = o.pointer("/spec/template/spec").or_else(|| o.pointer("/spec/jobTemplate/spec/template/spec")).unwrap_or(&Value::Null);
    json!({"kind": kind, "name": name(o), "ns": space(o), "ready": ready, "wanted": wanted, "images": images(template), "schedule": text(o, "/spec/schedule"), "created": text(o, "/metadata/creationTimestamp")})
}

fn service(o: &Value) -> Value {
    let ports: Vec<Value> = list(o, "/spec/ports").iter().map(|p| json!({"port": p["port"], "node": p["nodePort"], "protocol": p["protocol"]})).collect();
    json!({"name": name(o), "ns": space(o), "type": text(o, "/spec/type"), "ip": text(o, "/spec/clusterIP"), "ports": ports, "created": text(o, "/metadata/creationTimestamp")})
}

pub fn view(engine: &Engine, containers: &[ContainerRecord]) -> Value {
    let (state, config) = (State::read(engine), Config::read(engine));
    let on = config.as_ref().is_some_and(|c| c.on);
    let shown = match state.state.as_str() {
        // Pediram para ligar, mas não há motor atendendo.
        _ if !state.alive() => if on { "waiting" } else { "off" },
        "" => "off",
        s => s,
    };
    let mut out = json!({"state": shown, "error": state.error});
    let Some(config) = config.filter(|_| shown == "on") else { return out };
    let crowned = config.council.is_some();
    let saved: Value = if crowned { json!({"objects": super::command::all_of(engine, &["Pod", "Deployment", "StatefulSet", "DaemonSet", "Job", "CronJob", "Service"])}) } else { std::fs::read(folder(engine).join(if config.join.is_some() { "mirror.json" } else { "objects.json" })).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default() };
    let of = |kind: &'static str| list(&saved, "/objects").iter().filter(move |o| text(o, "/kind") == kind);
    let node = config.join.as_ref().map_or(NODE, |j| &j.name);
    out["address"] = json!(config.join.as_ref().filter(|_| !crowned).map_or_else(|| format!("https://127.0.0.1:{}", config.port), |j| j.server.clone()));
    out["node"] = json!(node);
    out["config"] = json!(std::fs::read_to_string(folder(engine).join("config")).unwrap_or_default());
    out["pods"] = of("Pod").filter(|o| config.join.is_none() || crowned || text(o, "/spec/nodeName") == node).map(|o| pod(o, containers)).collect();
    out["loads"] = ["Deployment", "StatefulSet", "DaemonSet", "Job", "CronJob"].into_iter().flat_map(|k| of(k).map(move |o| load(k, o))).collect();
    out["services"] = of("Service").map(service).collect();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_window_needs() {
        let d = json!({"metadata": {"name": "web", "namespace": "a"}, "spec": {"replicas": 3, "template": {"spec": {"containers": [{"image": "x"}, {"image": "y"}]}}}, "status": {"readyReplicas": 2}});
        let v = load("Deployment", &d);
        assert_eq!((&v["ready"], &v["wanted"], &v["images"]), (&json!(2), &json!(3), &json!("x, y")));
        let c = load("CronJob", &json!({"spec": {"schedule": "* * * * *", "jobTemplate": {"spec": {"template": {"spec": {"containers": [{"image": "z"}]}}}}}}));
        assert_eq!((&c["images"], &c["schedule"]), (&json!("z"), &json!("* * * * *")));
    }
}
