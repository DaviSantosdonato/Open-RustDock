//! As colunas do `kubectl get`, que o servidor é quem monta.

use chrono::{DateTime, Utc};
use serde_json::{json, Value};

use super::kinds::Kind;
use super::store::{leaving, list, name, number, text};

/// `5s`, `3m20s`, `2h`, `4d`, como o `kubectl`.
pub fn age(since: &str) -> String {
    since.parse::<DateTime<Utc>>().map_or_else(|_| "<unknown>".into(), |t| span((Utc::now() - t).num_seconds()))
}

fn span(seconds: i64) -> String {
    let s = seconds.max(0);
    let two = |a: i64, x: &str, b: i64, y: &str| if b == 0 { format!("{a}{x}") } else { format!("{a}{x}{b}{y}") };
    match s {
        0..120 => format!("{s}s"),
        120..600 => two(s / 60, "m", s % 60, "s"),
        600..10_800 => format!("{}m", s / 60),
        10_800..28_800 => two(s / 3600, "h", s % 3600 / 60, "m"),
        28_800..172_800 => format!("{}h", s / 3600),
        172_800..691_200 => two(s / 86_400, "d", s % 86_400 / 3600, "h"),
        _ => format!("{}d", s / 86_400),
    }
}

fn or<'a>(value: &'a str, other: &'a str) -> &'a str {
    if value.is_empty() { other } else { value }
}

fn count(v: &Value, path: &str) -> i64 {
    number(v, path).unwrap_or(0)
}

/// O que está acontecendo com um pod, em uma palavra.
pub fn pod_status(pod: &Value) -> String {
    if leaving(pod) {
        return "Terminating".into();
    }
    let inits = list(pod, "/status/initContainerStatuses");
    for (i, c) in inits.iter().enumerate() {
        let (waiting, ended) = (text(c, "/state/waiting/reason"), number(c, "/state/terminated/exitCode"));
        if ended == Some(0) || c["started"] == true {
            continue;
        }
        return match ended {
            Some(code) => format!("Init:{}", or(text(c, "/state/terminated/reason"), &format!("ExitCode:{code}"))),
            None if !waiting.is_empty() && waiting != "PodInitializing" => format!("Init:{waiting}"),
            None => format!("Init:{i}/{}", inits.len()),
        };
    }
    let mut status = or(text(pod, "/status/reason"), or(text(pod, "/status/phase"), "Pending")).to_string();
    let mut running = false;
    for c in list(pod, "/status/containerStatuses").iter().rev() {
        let (waiting, ended) = (text(c, "/state/waiting/reason"), text(c, "/state/terminated/reason"));
        if !waiting.is_empty() {
            status = waiting.into();
        } else if !ended.is_empty() {
            status = ended.into();
        }
        running |= c["state"]["running"].is_object() && c["ready"] == true;
    }
    if status == "Completed" && running { "Running".into() } else { status }
}

fn ports(service: &Value) -> String {
    let one = |p: &Value| {
        let node = number(p, "/nodePort").map(|n| format!(":{n}")).unwrap_or_default();
        format!("{}{node}/{}", count(p, "/port"), or(text(p, "/protocol"), "TCP"))
    };
    let all: Vec<String> = list(service, "/spec/ports").iter().map(one).collect();
    if all.is_empty() { "<none>".into() } else { all.join(",") }
}

fn pairs(v: &Value) -> String {
    let v = v.get("matchLabels").unwrap_or(v);
    let all: Vec<String> = v.as_object().into_iter().flatten().map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or(""))).collect();
    if all.is_empty() { "<none>".into() } else { all.join(",") }
}

fn images(o: &Value) -> [String; 2] {
    let each = |field: &str| list(o, "/spec/template/spec/containers").iter().map(|c| text(c, field).to_string()).collect::<Vec<_>>().join(",");
    [each("/name"), each("/image")]
}

fn joined(items: impl Iterator<Item = String>) -> String {
    let all: Vec<String> = items.collect();
    if all.is_empty() { "<none>".into() } else { all.join(",") }
}

/// Nome da coluna; as com `+` só aparecem no `-o wide`.
fn columns(kind: &Kind) -> &'static [&'static str] {
    match kind.kind {
        "Pod" => &["Name", "Ready", "Status", "Restarts", "Age", "+IP", "+Node", "+Nominated Node", "+Readiness Gates"],
        "Service" => &["Name", "Type", "Cluster-IP", "External-IP", "Port(s)", "Age", "+Selector"],
        "Deployment" => &["Name", "Ready", "Up-to-date", "Available", "Age", "+Containers", "+Images", "+Selector"],
        "ReplicaSet" => &["Name", "Desired", "Current", "Ready", "Age", "+Containers", "+Images", "+Selector"],
        "StatefulSet" => &["Name", "Ready", "Age", "+Containers", "+Images"],
        "DaemonSet" => &["Name", "Desired", "Current", "Ready", "Up-to-date", "Available", "Node Selector", "Age", "+Containers", "+Images", "+Selector"],
        "Job" => &["Name", "Status", "Completions", "Duration", "Age", "+Containers", "+Images", "+Selector"],
        "CronJob" => &["Name", "Schedule", "Timezone", "Suspend", "Active", "Last Schedule", "Age"],
        "ConfigMap" => &["Name", "Data", "Age"],
        "Secret" => &["Name", "Type", "Data", "Age"],
        "Namespace" => &["Name", "Status", "Age"],
        "Node" => &["Name", "Status", "Roles", "Age", "Version", "+Internal-IP", "+External-IP", "+OS-Image", "+Kernel-Version", "+Container-Runtime"],
        "Event" => &["Last Seen", "Type", "Reason", "Object", "+Subobject", "+Source", "Message", "+First Seen", "+Count", "+Name"],
        "Endpoints" => &["Name", "Endpoints", "Age"],
        "PersistentVolumeClaim" => &["Name", "Status", "Volume", "Capacity", "Access Modes", "StorageClass", "Age"],
        "Ingress" => &["Name", "Class", "Hosts", "Address", "Ports", "Age"],
        "IngressClass" => &["Name", "Controller", "Parameters", "Age"],
        "NetworkPolicy" => &["Name", "Pod-Selector", "Age"],
        "HorizontalPodAutoscaler" => &["Name", "Reference", "Targets", "MinPods", "MaxPods", "Replicas", "Age"],
        "CustomResourceDefinition" => &["Name", "Created At"],
        "StorageClass" => &["Name", "Provisioner", "ReclaimPolicy", "VolumeBindingMode", "AllowVolumeExpansion", "Age"],
        "EndpointSlice" => &["Name", "AddressType", "Ports", "Endpoints", "Age"],
        _ => &["Name", "Age"],
    }
}

fn cells(kind: &Kind, o: &Value) -> Vec<Value> {
    let (n, old) = (json!(name(o)), json!(age(text(o, "/metadata/creationTimestamp"))));
    let of = |a: i64, b: i64| json!(format!("{a}/{b}"));
    let data = |field: &str| o[field].as_object().map_or(0, serde_json::Map::len);
    let [containers, pictures] = images(o);
    let wanted = count(o, "/spec/replicas");
    match kind.kind {
        "Pod" => {
            let all = list(o, "/spec/containers").len() as i64;
            let states = list(o, "/status/containerStatuses");
            let ready = states.iter().filter(|c| c["ready"] == true).count() as i64;
            let again = states.iter().map(|c| count(c, "/restartCount")).sum::<i64>();
            let last = states.iter().map(|c| text(c, "/lastState/terminated/finishedAt")).max().unwrap_or("");
            let again = if again > 0 && !last.is_empty() { format!("{again} ({} ago)", age(last)) } else { again.to_string() };
            vec![n, of(ready, all), json!(pod_status(o)), json!(again), old, json!(or(text(o, "/status/podIP"), "<none>")), json!(or(text(o, "/spec/nodeName"), "<none>")), json!("<none>"), json!("<none>")]
        }
        "Service" => {
            let outside = match text(o, "/spec/type") {
                "ExternalName" => text(o, "/spec/externalName"),
                "LoadBalancer" => or(text(o, "/status/loadBalancer/ingress/0/hostname"), "<pending>"),
                _ => "<none>",
            };
            vec![n, o["spec"]["type"].clone(), json!(or(text(o, "/spec/clusterIP"), "<none>")), json!(outside), json!(ports(o)), old, json!(pairs(&o["spec"]["selector"]))]
        }
        "Deployment" => vec![n, of(count(o, "/status/readyReplicas"), wanted), json!(count(o, "/status/updatedReplicas")), json!(count(o, "/status/availableReplicas")), old, json!(containers), json!(pictures), json!(pairs(&o["spec"]["selector"]))],
        "ReplicaSet" => vec![n, json!(wanted), json!(count(o, "/status/replicas")), json!(count(o, "/status/readyReplicas")), old, json!(containers), json!(pictures), json!(pairs(&o["spec"]["selector"]))],
        "StatefulSet" => vec![n, of(count(o, "/status/readyReplicas"), wanted), old, json!(containers), json!(pictures)],
        "DaemonSet" => {
            let s = |f: &str| json!(count(o, &format!("/status/{f}")));
            let selector = pairs(&o["spec"]["template"]["spec"]["nodeSelector"]);
            vec![n, s("desiredNumberScheduled"), s("currentNumberScheduled"), s("numberReady"), s("updatedNumberScheduled"), s("numberAvailable"), json!(selector), old, json!(containers), json!(pictures), json!(pairs(&o["spec"]["selector"]))]
        }
        "Job" => {
            let done = list(o, "/status/conditions").iter().find(|c| c["status"] == "True").map_or("Running", |c| text(c, "/type"));
            let (from, to) = (text(o, "/status/startTime"), text(o, "/status/completionTime"));
            let took = match (from.parse::<DateTime<Utc>>(), to.parse::<DateTime<Utc>>()) {
                (Ok(a), Ok(b)) => span((b - a).num_seconds()),
                (Ok(_), _) => age(from),
                _ => String::new(),
            };
            vec![n, json!(if o["spec"]["suspend"] == true { "Suspended" } else { done }), of(count(o, "/status/succeeded"), number(o, "/spec/completions").unwrap_or(1)), json!(took), old, json!(containers), json!(pictures), json!(pairs(&o["spec"]["selector"]))]
        }
        "CronJob" => {
            let last = text(o, "/status/lastScheduleTime");
            vec![n, o["spec"]["schedule"].clone(), json!("<none>"), json!(if o["spec"]["suspend"] == true { "True" } else { "False" }), json!(list(o, "/status/active").len()), json!(if last.is_empty() { "<none>".into() } else { age(last) }), old]
        }
        "ConfigMap" => vec![n, json!(data("data") + data("binaryData")), old],
        "Secret" => vec![n, o["type"].clone(), json!(data("data")), old],
        "Namespace" => vec![n, json!(or(text(o, "/status/phase"), "Active")), old],
        "Node" => {
            let ready = if list(o, "/status/conditions").iter().any(|c| c["type"] == "Ready" && c["status"] == "True") { "Ready" } else { "NotReady" };
            let info = |f: &str| o["status"]["nodeInfo"][f].clone();
            vec![n, json!(ready), json!(if o["metadata"]["labels"].get("node-role.kubernetes.io/control-plane").is_some() { "control-plane" } else { "<none>" }), old, info("kubeletVersion"), json!(text(o, "/status/addresses/0/address")), json!("<none>"), info("osImage"), info("kernelVersion"), info("containerRuntimeVersion")]
        }
        "Event" => {
            let who = &o["involvedObject"];
            let object = format!("{}/{}", text(who, "/kind").to_ascii_lowercase(), text(who, "/name"));
            vec![json!(age(text(o, "/lastTimestamp"))), o["type"].clone(), o["reason"].clone(), json!(object), json!(text(who, "/fieldPath")), json!(text(o, "/source/component")), o["message"].clone(), json!(age(text(o, "/firstTimestamp"))), json!(count(o, "/count")), n]
        }
        "Endpoints" => {
            let all = list(o, "/subsets").iter().flat_map(|s| list(s, "/addresses").iter().flat_map(move |a| list(s, "/ports").iter().map(move |p| format!("{}:{}", text(a, "/ip"), count(p, "/port")))));
            vec![n, json!(joined(all)), old]
        }
        "PersistentVolumeClaim" => {
            let modes = joined(list(o, "/spec/accessModes").iter().map(|m| m.as_str().unwrap_or("").chars().filter(char::is_ascii_uppercase).collect()));
            vec![n, json!(or(text(o, "/status/phase"), "Pending")), json!(text(o, "/spec/volumeName")), json!(text(o, "/status/capacity/storage")), json!(modes), o["spec"]["storageClassName"].clone(), old]
        }
        "Ingress" => {
            let hosts = joined(list(o, "/spec/rules").iter().map(|r| or(text(r, "/host"), "*").to_string()));
            vec![n, json!(or(text(o, "/spec/ingressClassName"), "<none>")), json!(if hosts == "<none>" { "*".into() } else { hosts }), json!(text(o, "/status/loadBalancer/ingress/0/hostname")), json!(if list(o, "/spec/tls").is_empty() { "80" } else { "80, 443" }), old]
        }
        "IngressClass" => vec![n, o["spec"]["controller"].clone(), json!(or(text(o, "/spec/parameters/name"), "<none>")), old],
        "NetworkPolicy" => vec![n, json!(pairs(&o["spec"]["podSelector"])), old],
        "HorizontalPodAutoscaler" => {
            let to = format!("{}/{}", text(o, "/spec/scaleTargetRef/kind"), text(o, "/spec/scaleTargetRef/name"));
            vec![n, json!(to), json!(super::hpa::targets(o)), json!(number(o, "/spec/minReplicas").unwrap_or(1)), json!(count(o, "/spec/maxReplicas")), json!(count(o, "/status/currentReplicas")), old]
        }
        "CustomResourceDefinition" => vec![n, o["metadata"]["creationTimestamp"].clone()],
        "StorageClass" => vec![n, o["provisioner"].clone(), o["reclaimPolicy"].clone(), o["volumeBindingMode"].clone(), json!(o["allowVolumeExpansion"] == true), old],
        "EndpointSlice" => {
            let ports = joined(list(o, "/ports").iter().map(|p| count(p, "/port").to_string()));
            let ends = joined(list(o, "/endpoints").iter().map(|e| text(e, "/addresses/0").to_string()));
            vec![n, o["addressType"].clone(), json!(ports), json!(ends), old]
        }
        _ => vec![n, old],
    }
}

pub fn table(kind: &Kind, objects: &[Value], include: &str, version: &str) -> Value {
    let custom = |c: &super::crd::Custom| {
        let one = |c: &Value| json!({"name": c["name"], "type": c["type"], "format": text(c, "/format"), "description": text(c, "/description"), "priority": count(c, "/priority")});
        let mut all = vec![json!({"name": "Name", "type": "string", "format": "name", "description": "", "priority": 0})];
        all.extend(c.columns.iter().map(one));
        if c.columns.is_empty() {
            all.push(json!({"name": "Age", "type": "string", "format": "", "description": "", "priority": 0}));
        }
        all
    };
    let usual = columns(kind)
        .iter()
        .map(|c| {
            let (name, priority) = c.strip_prefix('+').map_or((*c, 0), |c| (c, 1));
            json!({"name": name, "type": "string", "format": if name == "Name" { "name" } else { "" }, "description": "", "priority": priority})
        });
    let columns: Vec<Value> = kind.custom.map_or_else(|| usual.collect(), custom);
    let rows: Vec<Value> = objects
        .iter()
        .map(|o| {
            let object = match include {
                "None" => Value::Null,
                "Object" => o.clone(),
                _ => json!({"kind": "PartialObjectMetadata", "apiVersion": "meta.k8s.io/v1", "metadata": o["metadata"]}),
            };
            json!({"cells": kind.custom.map_or_else(|| cells(kind, o), |c| super::crd::cells(c, o)), "object": object})
        })
        .collect();
    json!({"kind": "Table", "apiVersion": "meta.k8s.io/v1", "metadata": {"resourceVersion": version}, "columnDefinitions": columns, "rows": rows})
}

#[cfg(test)]
mod tests {
    use super::super::kinds::KINDS;
    use super::*;

    #[test]
    fn ages() {
        assert_eq!([5, 200, 600, 7200, 11_100, 90_000, 180_000, 864_000].map(span), ["5s", "3m20s", "10m", "120m", "3h5m", "25h", "2d2h", "10d"]);
    }

    #[test]
    fn every_kind_fills_its_columns() {
        for k in &KINDS {
            assert_eq!(cells(k, &json!({"metadata": {"name": "x"}})).len(), columns(k).len(), "{}", k.kind);
        }
    }

    #[test]
    fn what_a_pod_is_doing() {
        assert_eq!(pod_status(&json!({"status": {"phase": "Running", "containerStatuses": [{"state": {"waiting": {"reason": "CrashLoopBackOff"}}}]}})), "CrashLoopBackOff");
        assert_eq!(pod_status(&json!({"status": {"phase": "Pending", "initContainerStatuses": [{"state": {"running": {}}}, {}]}})), "Init:0/2");
        assert_eq!(pod_status(&json!({"status": {"phase": "Succeeded", "containerStatuses": [{"state": {"terminated": {"reason": "Completed", "exitCode": 0}}}]}})), "Completed");
    }
}
