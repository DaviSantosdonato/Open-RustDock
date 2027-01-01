//! Os controladores: olham o que a pessoa pediu, comparam com o que existe e
//! dão o próximo passo.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::api::{insert, remove};
use super::crd::{self, CRD};
use super::kinds;
use super::place::{is_over, KEPT_ON};
use super::selector::matches;
use super::store::{leaving, list, name, now, number, space, text, uid};
use super::{place, volumes, Cluster};

const REVISION: &str = "deployment.kubernetes.io/revision";
const HASH: &str = "pod-template-hash";

pub fn run(c: &Arc<Cluster>) {
    let mut version = 0;
    let mut slow = 0u32;
    while !c.stopping() {
        let before = c.store.version();
        namespaces(c);
        orphans(c);
        definitions(c);
        claims(c);
        for d in c.store.list("Deployment", "").iter().filter(|d| !leaving(d)) {
            deployment(c, d);
        }
        for r in c.store.list("ReplicaSet", "").iter().filter(|r| !leaving(r)) {
            replicas(c, r);
        }
        for s in c.store.list("StatefulSet", "").iter().filter(|s| !leaving(s)) {
            stateful(c, s);
        }
        for d in c.store.list("DaemonSet", "").iter().filter(|d| !leaving(d)) {
            daemon(c, d);
        }
        for j in c.store.list("CronJob", "").iter().filter(|j| !leaving(j)) {
            cron(c, j);
        }
        for j in c.store.list("Job", "").iter().filter(|j| !leaving(j)) {
            job(c, j);
        }
        if let Some(nodes) = &c.nodes {
            nodes.watch(c);
        }
        place::schedule(c);
        c.net.sync(c);
        if slow % 10 == 0 {
            tidy(c);
        }
        slow += 1;
        if let Err(e) = c.store.save() {
            eprintln!("kubernetes: {e:#}");
        }
        // Quem mudou algo agora vê o resultado logo; senão, espera novidade.
        version = if c.store.version() == before { before } else { version.max(before) };
        let _ = c.store.since(version, Duration::from_secs(1));
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = c.store.save();
}

fn owned(o: &Value, owner: &Value) -> bool {
    list(o, "/metadata/ownerReferences").iter().any(|w| w["controller"] == true && text(w, "/uid") == uid(owner))
}

fn owner_mark(owner: &Value) -> Value {
    json!([{"apiVersion": owner["apiVersion"], "kind": owner["kind"], "name": name(owner), "uid": uid(owner), "controller": true, "blockOwnerDeletion": true}])
}

fn is_ready(pod: &Value) -> bool {
    !leaving(pod) && list(pod, "/status/conditions").iter().any(|c| c["type"] == "Ready" && c["status"] == "True")
}

fn create(c: &Cluster, owner: &Value, kind: &str, object: Value) -> Option<Value> {
    let shown = name(&object).to_string();
    match insert(c, kinds::of(kind), object, false) {
        Ok(made) => {
            let reason = if kind == "Pod" { "SuccessfulCreate" } else { "Created" };
            c.event(owner, "Normal", reason, &format!("Created {}: {shown}", if kind == "Pod" { "pod" } else { kind }), "controller", String::new());
            Some(made)
        }
        Err(e) => {
            c.event(owner, "Warning", "FailedCreate", &format!("Error creating: {}", e.message()), "controller", String::new());
            None
        }
    }
}

fn delete(c: &Cluster, owner: &Value, kind: &str, o: &Value) {
    if remove(c, kinds::of(kind), space(o), name(o), &json!({})).is_ok() && kind == "Pod" {
        c.event(owner, "Normal", "SuccessfulDelete", &format!("Deleted pod: {}", name(o)), "controller", String::new());
    }
}

/// Um pod a partir do modelo do dono.
fn pod_from(owner: &Value, name: &str, labels: &[(&str, &str)]) -> Value {
    let template = &owner["spec"]["template"];
    let mut pod = json!({"metadata": template["metadata"], "spec": template["spec"]});
    if !pod["metadata"].is_object() {
        pod["metadata"] = json!({});
    }
    pod["metadata"]["name"] = json!(name);
    pod["metadata"]["namespace"] = json!(space(owner));
    pod["metadata"]["ownerReferences"] = owner_mark(owner);
    for (k, v) in labels {
        pod["metadata"]["labels"][*k] = json!(v);
    }
    pod
}

/// Um resumo curto do modelo: muda quando ele muda.
fn digest(template: &Value) -> String {
    const LETTERS: &[u8] = b"bcdfghjklmnpqrstvwxz2456789";
    Sha256::digest(template.to_string()).iter().take(10).map(|b| LETTERS[*b as usize % LETTERS.len()] as char).collect()
}

fn set_status(c: &Cluster, o: &Value, status: Value) {
    if o["status"] != status {
        c.store.change(text(o, "/kind"), space(o), name(o), |o| o["status"] = status);
    }
}

/// Uma condição, com a hora em que mudou de lado.
fn condition(old: &Value, kind: &str, on: bool, reason: &str, message: &str) -> Value {
    let on = if on { "True" } else { "False" };
    let before = list(old, "/status/conditions").iter().find(|c| c["type"] == kind);
    let since = before.filter(|b| b["status"] == on).map_or_else(|| json!(now()), |b| b["lastTransitionTime"].clone());
    let updated = before.filter(|b| b["status"] == on && b["reason"] == reason).map_or_else(|| json!(now()), |b| b["lastUpdateTime"].clone());
    json!({"type": kind, "status": on, "reason": reason, "message": message, "lastTransitionTime": since, "lastUpdateTime": updated})
}

/// `25%` ou um número certo.
fn share(v: &Value, of: i64, up: bool) -> i64 {
    match v.as_str().and_then(|t| t.strip_suffix('%')).and_then(|t| t.parse::<i64>().ok()) {
        Some(percent) if up => (of * percent + 99) / 100,
        Some(percent) => of * percent / 100,
        None => v.as_i64().or_else(|| v.as_str().and_then(|t| t.parse().ok())).unwrap_or(0),
    }
}

fn revision(o: &Value) -> i64 {
    o["metadata"]["annotations"][REVISION].as_str().and_then(|r| r.parse().ok()).unwrap_or(0)
}

fn deployment(c: &Cluster, d: &Value) {
    let spec = &d["spec"];
    let hash = digest(&spec["template"]);
    let mut sets: Vec<Value> = c.store.list("ReplicaSet", space(d)).into_iter().filter(|r| owned(r, d) && !leaving(r)).collect();
    sets.sort_by_key(revision);
    let newest = sets.iter().map(revision).max().unwrap_or(0);
    let wanted = number(spec, "/replicas").unwrap_or(1);
    let paused = spec["paused"] == true;
    let scale = |r: &Value, to: i64| {
        if number(r, "/spec/replicas") != Some(to) {
            c.event(d, "Normal", "ScalingReplicaSet", &format!("Scaled {} replica set {} from {} to {to}", if to > number(r, "/spec/replicas").unwrap_or(0) { "up" } else { "down" }, name(r), number(r, "/spec/replicas").unwrap_or(0)), "deployment-controller", String::new());
            c.store.change("ReplicaSet", space(r), name(r), |r| r["spec"]["replicas"] = json!(to));
        }
    };
    let current = sets.iter().position(|r| r["metadata"]["labels"][HASH] == hash.as_str());
    let now_set = match current {
        Some(at) => {
            let set = sets.remove(at);
            if revision(&set) < newest {
                // Voltou para um modelo antigo: ele passa a ser o mais novo.
                let mark = json!((newest + 1).to_string());
                c.store.change("ReplicaSet", space(&set), name(&set), |r| r["metadata"]["annotations"][REVISION] = mark);
            }
            Some(set)
        }
        None if paused => None,
        None => {
            let mut template = spec["template"].clone();
            template["metadata"]["labels"][HASH] = json!(hash);
            let mut selector = spec["selector"].clone();
            selector["matchLabels"][HASH] = json!(hash);
            let mut notes = json!({REVISION: (newest + 1).to_string()});
            if let Some(cause) = d["metadata"]["annotations"].get("kubernetes.io/change-cause") {
                notes["kubernetes.io/change-cause"] = cause.clone();
            }
            let first = if sets.is_empty() { wanted } else { 0 };
            let set = json!({"metadata": {"name": format!("{}-{hash}", name(d)), "namespace": space(d), "labels": template["metadata"]["labels"], "annotations": notes, "ownerReferences": owner_mark(d)}, "spec": {"replicas": first, "selector": selector, "template": template}});
            let made = create(c, d, "ReplicaSet", set);
            if made.is_some() && first > 0 {
                c.event(d, "Normal", "ScalingReplicaSet", &format!("Scaled up replica set {}-{hash} from 0 to {first}", name(d)), "deployment-controller", String::new());
            }
            made
        }
    };
    let n = |r: &Value, path: &str| number(r, path).unwrap_or(0);
    let available = |r: &Value| n(r, "/status/availableReplicas");
    if let (Some(new), false) = (&now_set, paused) {
        let old_total: i64 = sets.iter().map(|r| n(r, "/spec/replicas")).sum();
        let old_alive: i64 = sets.iter().map(|r| n(r, "/status/replicas")).sum();
        let have = n(new, "/spec/replicas");
        if old_total + old_alive == 0 {
            scale(new, wanted);
        } else if text(spec, "/strategy/type") == "Recreate" {
            sets.iter().for_each(|r| scale(r, 0));
            if old_alive == 0 {
                scale(new, wanted);
            }
        } else {
            let rolling = &spec["strategy"]["rollingUpdate"];
            let (surge, mut missing) = (share(&rolling["maxSurge"], wanted, true), share(&rolling["maxUnavailable"], wanted, false));
            if surge == 0 && missing == 0 {
                missing = 1;
            }
            let room = (wanted + surge - have - old_total).max(0);
            scale(new, (have + room).min(wanted).max(have.min(wanted)));
            // Tira dos antigos só o que não faz falta; os que nem funcionam vão antes.
            let mut spare = available(new) + sets.iter().map(available).sum::<i64>() - (wanted - missing);
            for r in &sets {
                let (size, good) = (n(r, "/spec/replicas"), available(r));
                let broken = (size - good).max(0);
                let go = broken + spare.clamp(0, good);
                if size > 0 && go > 0 {
                    spare -= go - broken;
                    scale(r, (size - go).max(0));
                }
            }
        }
        let keep = number(spec, "/revisionHistoryLimit").unwrap_or(10).max(0) as usize;
        let empty: Vec<&Value> = sets.iter().filter(|r| n(r, "/spec/replicas") == 0 && n(r, "/status/replicas") == 0).collect();
        for r in empty.iter().take(empty.len().saturating_sub(keep)) {
            delete(c, d, "ReplicaSet", r);
        }
    }

    let every = || now_set.iter().chain(&sets);
    let sum = |path: &str| every().map(|r| n(r, path)).sum::<i64>();
    let (total, good) = (sum("/status/replicas"), sum("/status/availableReplicas"));
    let updated = now_set.as_ref().map_or(0, |r| n(r, "/status/replicas"));
    let least = wanted - share(&spec["strategy"]["rollingUpdate"]["maxUnavailable"], wanted, false);
    let done = updated >= wanted && good >= wanted && total == updated;
    let set_name = now_set.as_ref().map(name).unwrap_or("");
    let stuck = !done && {
        let progress = list(d, "/status/conditions").iter().find(|c| c["type"] == "Progressing");
        let moved = n(d, "/status/updatedReplicas") != updated || n(d, "/status/availableReplicas") != good || n(d, "/status/replicas") != total || n(d, "/status/observedGeneration") != n(d, "/metadata/generation");
        !moved && progress.is_some_and(|p| p["status"] == "False" || p["reason"] != "NewReplicaSetAvailable" && seconds_since(text(p, "/lastUpdateTime")) > number(spec, "/progressDeadlineSeconds").unwrap_or(600))
    };
    let (reason, message) = if stuck {
        ("ProgressDeadlineExceeded", format!("ReplicaSet \"{set_name}\" has timed out progressing."))
    } else if done {
        ("NewReplicaSetAvailable", format!("ReplicaSet \"{set_name}\" has successfully progressed."))
    } else {
        ("ReplicaSetUpdated", format!("ReplicaSet \"{set_name}\" is progressing."))
    };
    let mut progressing = condition(d, "Progressing", !stuck, reason, &message);
    if !done && n(d, "/status/availableReplicas") != good {
        progressing["lastUpdateTime"] = json!(now());
    }
    let enough = if good >= least { ("MinimumReplicasAvailable", "Deployment has minimum availability.") } else { ("MinimumReplicasUnavailable", "Deployment does not have minimum availability.") };
    set_status(
        c,
        d,
        json!({
            "observedGeneration": d["metadata"]["generation"], "replicas": total, "updatedReplicas": updated, "readyReplicas": sum("/status/readyReplicas"), "availableReplicas": good, "unavailableReplicas": (wanted - good).max(0),
            "conditions": [condition(d, "Available", good >= least, enough.0, enough.1), progressing],
        }),
    );
    let mark = now_set.as_ref().map_or(0, revision);
    if mark > revision(d) {
        c.store.change("Deployment", space(d), name(d), |d| d["metadata"]["annotations"][REVISION] = json!(mark.to_string()));
    }
}

fn seconds_since(time: &str) -> i64 {
    time.parse::<DateTime<Utc>>().map_or(0, |t| (Utc::now() - t).num_seconds())
}

/// Pronto há tempo bastante para contar com ele.
fn is_available(pod: &Value, least: i64) -> bool {
    is_ready(pod) && (least == 0 || list(pod, "/status/conditions").iter().any(|c| c["type"] == "Ready" && seconds_since(text(c, "/lastTransitionTime")) >= least))
}

fn pods_of(c: &Cluster, owner: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    for pod in c.store.list("Pod", space(owner)) {
        if owned(&pod, owner) {
            out.push(pod);
        } else if !leaving(&pod) && list(&pod, "/metadata/ownerReferences").is_empty() && matches(&owner["spec"]["selector"], &pod["metadata"]["labels"]) {
            // Um pod solto com as etiquetas certas passa a ser deste dono.
            out.extend(c.store.change("Pod", space(&pod), name(&pod), |p| p["metadata"]["ownerReferences"] = owner_mark(owner)));
        }
    }
    out
}

fn replicas(c: &Cluster, r: &Value) {
    let all = pods_of(c, r);
    let mut alive: Vec<Value> = all.iter().filter(|p| !leaving(p) && !is_over(p)).cloned().collect();
    let wanted = number(r, "/spec/replicas").unwrap_or(1);
    // Mudaram as etiquetas do pod: ele não é mais daqui.
    alive.retain(|p| {
        let ours = matches(&r["spec"]["selector"], &p["metadata"]["labels"]);
        if !ours {
            c.store.change("Pod", space(p), name(p), |p| drop(p["metadata"].as_object_mut().and_then(|m| m.remove("ownerReferences"))));
        }
        ours
    });
    let have = alive.len() as i64;
    for _ in have..wanted {
        alive.extend(create(c, r, "Pod", pod_from(r, &format!("{}-{}", name(r), super::suffix()), &[])));
    }
    if have > wanted {
        // Sai primeiro quem ainda não funciona e, entre iguais, o mais novo.
        alive.sort_by_key(|p| (is_ready(p), std::cmp::Reverse(text(p, "/metadata/creationTimestamp").to_string())));
        for p in alive.drain(..(have - wanted) as usize) {
            delete(c, r, "Pod", &p);
        }
    }
    let least = number(r, "/spec/minReadySeconds").unwrap_or(0);
    let count = |f: &dyn Fn(&Value) -> bool| alive.iter().filter(|p| f(p)).count();
    set_status(c, r, json!({"replicas": alive.len(), "fullyLabeledReplicas": alive.len(), "readyReplicas": count(&is_ready), "availableReplicas": count(&|p| is_available(p, least)), "observedGeneration": r["metadata"]["generation"]}));
}

fn stateful(c: &Cluster, s: &Value) {
    let spec = &s["spec"];
    let hash = format!("{}-{}", name(s), digest(&spec["template"]));
    let wanted = number(spec, "/replicas").unwrap_or(1);
    let first = number(spec, "/ordinals/start").unwrap_or(0);
    let together = text(spec, "/podManagementPolicy") == "Parallel";
    let mut pods: BTreeMap<i64, Value> = BTreeMap::new();
    for p in pods_of(c, s) {
        if let Some(n) = name(&p).strip_prefix(&format!("{}-", name(s))).and_then(|n| n.parse().ok()) {
            pods.insert(n, p);
        }
    }
    let mut calm = true;
    for n in first..first + wanted {
        let Some(p) = pods.get(&n) else {
            let title = format!("{}-{n}", name(s));
            let mut pod = pod_from(s, &title, &[("statefulset.kubernetes.io/pod-name", &title), ("apps.kubernetes.io/pod-index", &n.to_string()), ("controller-revision-hash", &hash)]);
            pod["spec"]["hostname"] = json!(title);
            pod["spec"]["subdomain"] = spec["serviceName"].clone();
            for claim in list(spec, "/volumeClaimTemplates") {
                let (volume, full) = (name(claim), format!("{}-{title}", name(claim)));
                if c.store.get("PersistentVolumeClaim", space(s), &full).is_none() {
                    let mut new = claim.clone();
                    new["metadata"]["name"] = json!(full);
                    new["metadata"]["namespace"] = json!(space(s));
                    new["metadata"]["labels"] = spec["selector"]["matchLabels"].clone();
                    create(c, s, "PersistentVolumeClaim", new);
                }
                if !pod["spec"]["volumes"].is_array() {
                    pod["spec"]["volumes"] = json!([]);
                }
                if let Some(all) = pod["spec"]["volumes"].as_array_mut() {
                    all.retain(|v| text(v, "/name") != volume);
                    all.push(json!({"name": volume, "persistentVolumeClaim": {"claimName": full}}));
                }
            }
            create(c, s, "Pod", pod);
            calm = false;
            if together { continue } else { break }
        };
        if is_over(p) && !leaving(p) {
            delete(c, s, "Pod", p);
        }
        if !is_ready(p) {
            calm = false;
            if !together {
                break;
            }
        }
    }
    let current = |p: &Value| p["metadata"]["labels"]["controller-revision-hash"] == hash.as_str();
    // Os que sobram e os do modelo antigo saem um de cada vez, do último para o primeiro.
    let extra = pods.iter().rev().find(|(n, _)| **n >= first + wanted || **n < first);
    let partition = number(spec, "/updateStrategy/rollingUpdate/partition").unwrap_or(0);
    if let Some((_, p)) = extra {
        if !leaving(p) {
            delete(c, s, "Pod", p);
        }
    } else if text(spec, "/updateStrategy/type") != "OnDelete" {
        // Um que não funciona pode ser trocado sem esperar pelos outros.
        let old = pods.iter().rev().filter(|(n, p)| **n >= partition && !current(p)).find(|(_, p)| calm || !is_ready(p));
        if let Some((_, p)) = old.filter(|(_, p)| !leaving(p) && !pods.values().any(leaving)) {
            delete(c, s, "Pod", p);
        }
    }
    let count = |f: &dyn Fn(&Value) -> bool| pods.values().filter(|p| f(p)).count();
    let updated = count(&|p| current(p));
    let before = text(s, "/status/currentRevision");
    let whole = updated as i64 >= wanted && count(&is_ready) as i64 >= wanted;
    set_status(
        c,
        s,
        json!({
            "replicas": pods.len(), "readyReplicas": count(&is_ready), "availableReplicas": count(&is_ready), "updatedReplicas": updated, "currentReplicas": if whole { updated } else { pods.len() - updated },
            "observedGeneration": s["metadata"]["generation"], "updateRevision": hash, "currentRevision": if whole || before.is_empty() { &hash } else { before }, "collisionCount": 0,
        }),
    );
}

fn daemon(c: &Cluster, d: &Value) {
    let hash = digest(&d["spec"]["template"]);
    let wanted: BTreeSet<String> = c.store.list("Node", "").iter().filter(|n| place::wants_daemon(&d["spec"]["template"]["spec"], n)).map(|n| name(n).to_string()).collect();
    let mut pods: Vec<Value> = pods_of(c, d).into_iter().filter(|p| !leaving(p)).collect();
    let current = |p: &Value| p["metadata"]["labels"]["controller-revision-hash"] == hash.as_str();
    let auto = text(d, "/spec/updateStrategy/type") != "OnDelete";
    // Na troca de modelo, um servidor de cada vez, ou quantos a pessoa disse.
    let most = share(&d["spec"]["updateStrategy"]["rollingUpdate"]["maxUnavailable"], wanted.len() as i64, true).max(1);
    let up: HashSet<&str> = pods.iter().filter(|p| is_ready(p)).map(|p| text(p, "/spec/nodeName")).collect();
    let mut room = most - wanted.iter().filter(|n| !up.contains(n.as_str())).count() as i64;
    let mut busy = HashSet::new();
    pods.retain(|p| {
        let mut keep = wanted.contains(text(p, "/spec/nodeName")) && !is_over(p) && busy.insert(text(p, "/spec/nodeName").to_string());
        if keep && auto && !current(p) {
            // Um que não funciona pode ser trocado sem esperar.
            keep = is_ready(p) && room <= 0;
            room -= i64::from(!keep && is_ready(p));
        }
        if !keep {
            delete(c, d, "Pod", p);
        }
        keep
    });
    for node in &wanted {
        if !pods.iter().any(|p| text(p, "/spec/nodeName") == node) {
            let mut pod = pod_from(d, &format!("{}-{}", name(d), super::suffix()), &[("controller-revision-hash", &hash)]);
            pod["spec"]["nodeName"] = json!(node);
            pods.extend(create(c, d, "Pod", pod));
        }
    }
    let count = |f: &dyn Fn(&Value) -> bool| pods.iter().filter(|p| f(p)).count();
    let ready = count(&is_ready);
    set_status(
        c,
        d,
        json!({
            "desiredNumberScheduled": wanted.len(), "currentNumberScheduled": pods.len(), "numberReady": ready, "numberAvailable": ready, "updatedNumberScheduled": count(&|p| current(p)), "numberMisscheduled": 0,
            "numberUnavailable": wanted.len().saturating_sub(ready), "observedGeneration": d["metadata"]["generation"],
        }),
    );
}

fn job(c: &Cluster, j: &Value) {
    let spec = &j["spec"];
    let finished = list(j, "/status/conditions").iter().find(|x| matches!(text(x, "/type"), "Complete" | "Failed") && x["status"] == "True");
    if finished.is_some() {
        if let Some(limit) = number(spec, "/ttlSecondsAfterFinished") {
            let ended = finished.map_or("", |f| text(f, "/lastTransitionTime"));
            if seconds_since(ended) >= limit {
                delete(c, j, "Job", j);
            }
        }
        return;
    }
    let pods = pods_of(c, j);
    let phase = |p: &Value, wanted: &str| text(p, "/status/phase") == wanted;
    let good: Vec<&Value> = pods.iter().filter(|p| phase(p, "Succeeded")).collect();
    let failed = pods.iter().filter(|p| phase(p, "Failed")).count() as i64;
    let again: i64 = pods.iter().flat_map(|p| list(p, "/status/containerStatuses")).map(|s| number(s, "/restartCount").unwrap_or(0)).sum();
    let active: Vec<&Value> = pods.iter().filter(|p| !is_over(p) && !leaving(p)).collect();
    let indexed = text(spec, "/completionMode") == "Indexed";
    let index = |p: &&Value| p["metadata"]["labels"]["batch.kubernetes.io/job-completion-index"].as_str().and_then(|n| n.parse::<i64>().ok());
    let done: HashSet<i64> = good.iter().filter_map(index).collect();
    let successes = if indexed { done.len() } else { good.len() } as i64;
    let started = match text(j, "/status/startTime") {
        "" => now(),
        t => t.into(),
    };
    let limit = number(spec, "/activeDeadlineSeconds");
    let failure = if failed + again > number(spec, "/backoffLimit").unwrap_or(6) {
        Some(("BackoffLimitExceeded", "Job has reached the specified backoff limit"))
    } else if limit.is_some_and(|l| seconds_since(&started) >= l) {
        Some(("DeadlineExceeded", "Job was active longer than specified deadline"))
    } else {
        None
    };
    // Sem número de sucessos pedido, acaba quando um acabou bem e ninguém mais roda.
    let complete = number(spec, "/completions").map_or(successes > 0 && active.is_empty(), |n| successes >= n);
    let mut running = active.len() as i64;
    let mut status = json!({"startTime": started, "succeeded": successes, "failed": failed});
    if complete || failure.is_some() {
        active.iter().for_each(|p| delete(c, j, "Pod", p));
        running = 0;
        let end = match failure.filter(|_| !complete) {
            Some((reason, message)) => condition(j, "Failed", true, reason, message),
            None => {
                status["completionTime"] = json!(now());
                condition(j, "Complete", true, "CompletionsReached", "Reached expected number of succeeded pods")
            }
        };
        c.event(j, if complete { "Normal" } else { "Warning" }, if complete { "Completed" } else { text(&end, "/reason") }, text(&end, "/message"), "job-controller", String::new());
        status["conditions"] = json!([end]);
    } else if spec["suspend"] == true {
        active.iter().for_each(|p| delete(c, j, "Pod", p));
        running = 0;
    } else {
        // Cada falha faz a próxima tentativa esperar mais.
        let last = pods.iter().filter(|p| phase(p, "Failed")).flat_map(|p| list(p, "/status/containerStatuses")).map(|s| text(s, "/state/terminated/finishedAt")).max().unwrap_or("");
        let calm = failed == 0 || seconds_since(last) >= (10i64 << (failed - 1).min(5)).min(360);
        let left = number(spec, "/completions").map_or(i64::from(successes == 0) * number(spec, "/parallelism").unwrap_or(1), |n| n - successes);
        let room = number(spec, "/parallelism").unwrap_or(1).min(left) - running;
        let busy: HashSet<i64> = active.iter().filter_map(index).chain(done).collect();
        let mut free = (0..).filter(|n| !busy.contains(n));
        for _ in 0..if calm { room.max(0) } else { 0 } {
            let n = free.next().unwrap_or(0).to_string();
            let (title, marks) = if indexed { (format!("{}-{n}-{}", name(j), super::suffix()), vec![("batch.kubernetes.io/job-completion-index", n.as_str())]) } else { (format!("{}-{}", name(j), super::suffix()), Vec::new()) };
            let mut pod = pod_from(j, &title, &marks);
            if indexed {
                for spec in pod["spec"]["containers"].as_array_mut().into_iter().flatten() {
                    match spec["env"].as_array_mut() {
                        Some(env) => env.push(json!({"name": "JOB_COMPLETION_INDEX", "value": n})),
                        None => spec["env"] = json!([{"name": "JOB_COMPLETION_INDEX", "value": n}]),
                    }
                }
            }
            running += i64::from(create(c, j, "Pod", pod).is_some());
        }
    }
    status["active"] = json!(running);
    status["ready"] = json!(active.iter().filter(|p| is_ready(p)).count());
    set_status(c, j, status);
}

fn cron(c: &Cluster, j: &Value) {
    let spec = &j["spec"];
    let mut jobs: Vec<Value> = c.store.list("Job", space(j)).into_iter().filter(|o| owned(o, j)).collect();
    jobs.sort_by_key(|o| text(o, "/metadata/creationTimestamp").to_string());
    let has = |o: &Value, kind: &str| list(o, "/status/conditions").iter().any(|c| c["type"] == kind && c["status"] == "True");
    for (kind, field, usual) in [("Complete", "/successfulJobsHistoryLimit", 3), ("Failed", "/failedJobsHistoryLimit", 1)] {
        let old: Vec<&Value> = jobs.iter().filter(|o| has(o, kind)).collect();
        let keep = number(spec, field).unwrap_or(usual).max(0) as usize;
        old.iter().take(old.len().saturating_sub(keep)).for_each(|o| delete(c, j, "Job", o));
    }
    let active: Vec<&Value> = jobs.iter().filter(|o| !has(o, "Complete") && !has(o, "Failed")).collect();
    let mut status = json!({"active": active.iter().map(|o| json!({"kind": "Job", "namespace": space(o), "name": name(o), "uid": uid(o), "apiVersion": "batch/v1"})).collect::<Vec<_>>()});
    for field in ["lastScheduleTime", "lastSuccessfulTime"] {
        if let Some(t) = j["status"].get(field) {
            status[field] = t.clone();
        }
    }
    if let Some(t) = jobs.iter().filter(|o| has(o, "Complete")).map(|o| text(o, "/status/completionTime")).max().filter(|t| !t.is_empty()) {
        status["lastSuccessfulTime"] = json!(t);
    }
    let from = [text(j, "/status/lastScheduleTime"), text(j, "/metadata/creationTimestamp")].into_iter().find_map(|t| t.parse::<DateTime<Utc>>().ok()).unwrap_or_else(Utc::now);
    let due = super::cron::Schedule::parse(text(spec, "/schedule")).ok().and_then(|s| s.last(from, Utc::now())).filter(|_| spec["suspend"] != true);
    let late = |t: DateTime<Utc>| number(spec, "/startingDeadlineSeconds").is_some_and(|l| (Utc::now() - t).num_seconds() > l);
    if let Some(t) = due {
        let policy = text(spec, "/concurrencyPolicy");
        if !(late(t) || policy == "Forbid" && !active.is_empty()) {
            if policy == "Replace" {
                active.iter().for_each(|o| delete(c, j, "Job", o));
            }
            let template = &spec["jobTemplate"];
            let mut new = json!({"metadata": template["metadata"], "spec": template["spec"]});
            if !new["metadata"].is_object() {
                new["metadata"] = json!({});
            }
            new["metadata"]["name"] = json!(format!("{}-{}", name(j), t.timestamp() / 60));
            new["metadata"]["namespace"] = json!(space(j));
            new["metadata"]["ownerReferences"] = owner_mark(j);
            create(c, j, "Job", new);
        }
        status["lastScheduleTime"] = json!(t.format("%Y-%m-%dT%H:%M:%SZ").to_string());
    }
    set_status(c, j, status);
}

/// Um namespace que sai leva tudo o que tem dentro; os outros ganham a conta padrão.
fn namespaces(c: &Cluster) {
    for ns in c.store.list("Namespace", "") {
        let title = name(&ns);
        if !leaving(&ns) {
            if c.store.get("ServiceAccount", title, "default").is_none() {
                let _ = insert(c, kinds::of("ServiceAccount"), json!({"metadata": {"name": "default", "namespace": title}}), false);
            }
            if c.store.get("ConfigMap", title, "kube-root-ca.crt").is_none() {
                let _ = insert(c, kinds::of("ConfigMap"), json!({"metadata": {"name": "kube-root-ca.crt", "namespace": title}, "data": {"ca.crt": c.authority}}), false);
            }
            continue;
        }
        let inside: Vec<Value> = c.store.all().into_iter().filter(|o| space(o) == title).collect();
        for o in inside.iter().filter(|o| !leaving(o)) {
            let _ = kinds::of_object(o).map(|k| remove(c, k, title, name(o), &json!({})));
        }
        if inside.is_empty() {
            c.store.remove("Namespace", "", title);
        }
    }
}

/// O que ficou sem dono sai junto com ele.
fn orphans(c: &Cluster) {
    let all = c.store.all();
    let alive: HashSet<&str> = all.iter().map(uid).collect();
    for o in all.iter().filter(|o| !leaving(o)) {
        let owners = list(o, "/metadata/ownerReferences");
        if !owners.is_empty() && !owners.iter().any(|w| alive.contains(text(w, "/uid"))) {
            let _ = kinds::of_object(o).map(|k| remove(c, k, space(o), name(o), &json!({})));
        }
    }
}

/// Os tipos ensinados: um que sai leva os objetos dele.
fn definitions(c: &Cluster) {
    for d in c.store.list(CRD, "") {
        if !leaving(&d) {
            set_status(c, &d, crd::status(&d));
        } else if crd::empty(c, &d) {
            c.store.change(CRD, "", name(&d), |o| o["metadata"]["finalizers"] = json!([]));
            c.store.learn();
        }
    }
}

/// Cada pedido de espaço vira um volume do motor.
fn claims(c: &Cluster) {
    for claim in c.store.list("PersistentVolumeClaim", "") {
        let volume = match text(&claim, "/spec/volumeName") {
            "" => format!("pvc-{}", uid(&claim)),
            v => v.to_string(),
        };
        if leaving(&claim) {
            let used = c.store.list("Pod", space(&claim)).iter().any(|p| !is_over(p) && list(p, "/spec/volumes").iter().any(|v| text(v, "/persistentVolumeClaim/claimName") == name(&claim)));
            if !used {
                c.store.remove("PersistentVolume", "", &volume);
                let away = claim["metadata"]["annotations"][KEPT_ON].as_str().filter(|n| *n != c.name);
                match (&c.nodes, away) {
                    (Some(nodes), Some(_)) => nodes.drop_volume(&claim, &volume),
                    _ => drop(c.engine.remove_volume(&volume, true)),
                }
                c.store.change("PersistentVolumeClaim", space(&claim), name(&claim), |o| o["metadata"]["finalizers"] = json!([]));
            }
            continue;
        }
        if claim["status"]["phase"] == "Bound" {
            continue;
        }
        // Com vários servidores, o volume nasce onde o pod for rodar.
        let here = c.nodes.is_none().then(|| c.engine.ensure_labeled_volume(Some(&volume), false, volumes::mark(&claim)));
        if let Some(Err(e)) = here {
            c.event(&claim, "Warning", "ProvisioningFailed", &e.to_string(), "rustdock", String::new());
            continue;
        }
        let room = json!({"storage": claim["spec"]["resources"]["requests"]["storage"].as_str().unwrap_or("1Gi")});
        let modes = &claim["spec"]["accessModes"];
        c.store.keep(
            kinds::of("PersistentVolume"),
            json!({
                "metadata": {"name": volume}, "status": {"phase": "Bound"},
                "spec": {
                    "capacity": room, "accessModes": modes, "persistentVolumeReclaimPolicy": "Delete", "storageClassName": claim["spec"]["storageClassName"], "volumeMode": "Filesystem",
                    "claimRef": {"kind": "PersistentVolumeClaim", "namespace": space(&claim), "name": name(&claim), "uid": uid(&claim)}, "hostPath": {"path": c.engine.volume_data_dir(&volume).to_string_lossy()},
                },
            }),
        );
        let status = json!({"phase": "Bound", "accessModes": modes, "capacity": room});
        c.store.change("PersistentVolumeClaim", space(&claim), name(&claim), |o| {
            o["spec"]["volumeName"] = json!(volume);
            o["status"] = status;
        });
    }
}

/// De tempos em tempos: avisos velhos saem e configurações montadas se atualizam.
fn tidy(c: &Cluster) {
    let old = c.store.list("Event", "").into_iter().filter(|e| seconds_since(text(e, "/lastTimestamp")) > 3600);
    old.for_each(|e| drop(c.store.remove("Event", space(&e), name(&e))));
    volumes::refresh_all(c);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shares_round_like_kubernetes() {
        assert_eq!((share(&json!("25%"), 3, true), share(&json!("25%"), 3, false), share(&json!(2), 9, true)), (1, 0, 2));
    }

    #[test]
    fn the_digest_follows_the_template() {
        let (a, b) = (digest(&json!({"a": 1})), digest(&json!({"a": 2})));
        assert!(a != b && a == digest(&json!({"a": 1})) && a.len() == 10);
    }

    #[test]
    fn conditions_keep_their_time() {
        let old = json!({"status": {"conditions": [{"type": "A", "status": "True", "reason": "R", "lastTransitionTime": "t", "lastUpdateTime": "u"}]}});
        assert_eq!(condition(&old, "A", true, "R", "m")["lastTransitionTime"], "t");
        assert_ne!(condition(&old, "A", false, "R", "m")["lastTransitionTime"], "t");
    }
}
