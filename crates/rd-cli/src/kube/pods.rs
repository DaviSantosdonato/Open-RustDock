//! Quem faz os pods existirem: cada um tem uma linha de execução que liga os
//! contêineres dele, confere se estão bem, religa os que caem e conta o que vê.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rd_engine::{ContainerRecord, PullPolicy, Status};
use serde_json::{json, Value};

use super::probes::{self, Probes};
use super::store::{leaving, list, name, number, space, text, uid};
use super::volumes::{self, Trouble};
use super::{Cluster, KUBE};

pub const CONTAINER: &str = "io.kubernetes.container.name";
const POD_NAME: &str = "io.kubernetes.pod.name";
const POD_SPACE: &str = "io.kubernetes.pod.namespace";
pub const POD_UID: &str = "io.kubernetes.pod.uid";
const ATTEMPT: &str = "io.kubernetes.container.restartCount";
/// O contêiner que só segura a rede do pod.
const SANDBOX: &str = "POD";
const LONGEST: Duration = Duration::from_secs(300);

/// Garantido, com folga ou o que sobrar.
pub fn quality(pod: &Value) -> &'static str {
    let all = || ["containers", "initContainers"].into_iter().flat_map(|f| list(pod, &format!("/spec/{f}")));
    let has = |c: &Value, what: &str, of: &str| c["resources"][what].get(of).is_some();
    if !all().any(|c| ["limits", "requests"].iter().any(|w| ["cpu", "memory"].iter().any(|o| has(c, w, o)))) {
        return "BestEffort";
    }
    let exact = |c: &Value| ["cpu", "memory"].iter().all(|o| has(c, "limits", o) && c["resources"]["requests"].get(o).is_none_or(|r| *r == c["resources"]["limits"][o]));
    if all().all(exact) { "Guaranteed" } else { "Burstable" }
}

/// `500m`, `128Mi`, `1.5`, `2e3`: o número por trás.
pub fn quantity(v: &Value) -> Option<f64> {
    let text = v.as_str().map_or_else(|| v.to_string(), String::from);
    let at = text.find(|c: char| c.is_ascii_alphabetic() && c != 'e').unwrap_or(text.len());
    let scale = match &text[at..] {
        "" => 1.0,
        "n" => 1e-9,
        "u" => 1e-6,
        "m" => 1e-3,
        "k" => 1e3,
        "M" => 1e6,
        "G" => 1e9,
        "T" => 1e12,
        "P" => 1e15,
        "Ki" => 1024.0,
        "Mi" => 1_048_576.0,
        "Gi" => 1_073_741_824.0,
        "Ti" => 1_099_511_627_776.0,
        _ => return None,
    };
    text[..at].parse::<f64>().ok().map(|n| n * scale)
}

/// Quem segura a rede de cada pod que está de pé.
pub fn sandboxes(c: &Cluster) -> Vec<ContainerRecord> {
    let mut all = containers(c, "");
    all.retain(|r| r.config.labels.get(CONTAINER).is_some_and(|n| n == SANDBOX) && r.state.status.is_active());
    all
}

/// Os contêineres deste cluster, prontos ou não.
pub fn containers(c: &Cluster, uid: &str) -> Vec<ContainerRecord> {
    let mut found = c.engine.list_containers(true).unwrap_or_default();
    found.retain(|r| r.config.labels.get(KUBE).is_some() && (uid.is_empty() || r.config.labels.get(POD_UID).is_some_and(|u| u == uid)));
    found.sort_by_key(attempt);
    found
}

fn attempt(r: &ContainerRecord) -> u32 {
    r.config.labels.get(ATTEMPT).and_then(|n| n.parse().ok()).unwrap_or(0)
}

/// O contêiner de agora, ou o que caiu antes dele.
pub fn container_of(c: &Cluster, pod: &Value, name: &str, previous: bool) -> Option<ContainerRecord> {
    containers(c, uid(pod)).into_iter().filter(|r| r.config.labels.get(CONTAINER).is_some_and(|n| n == name)).rev().nth(usize::from(previous))
}

/// Abre uma linha de execução para cada pod que aparece.
pub fn run(cluster: &Arc<Cluster>) {
    let mut seen: HashSet<String> = HashSet::new();
    // O que sobrou de pods apagados enquanto estávamos desligados.
    let alive: HashSet<String> = cluster.store.list("Pod", "").iter().filter(|p| cluster.has(p)).map(|p| uid(p).to_string()).collect();
    for r in containers(cluster, "") {
        if r.config.labels.get(POD_UID).is_some_and(|u| !alive.contains(u)) {
            let _ = cluster.engine.remove_container(&r.config.id, true, true);
        }
    }
    let mut version = 0;
    while !cluster.stopping() {
        for pod in cluster.store.list("Pod", "") {
            if cluster.has(&pod) && seen.insert(uid(&pod).to_string()) {
                let c = cluster.clone();
                std::thread::spawn(move || Worker::new(&c, &pod).run());
            }
        }
        let _ = cluster.store.since(version.max(cluster.store.version()), Duration::from_secs(1));
        version = cluster.store.version();
    }
}

#[derive(Default)]
struct Run {
    record: Option<ContainerRecord>,
    attempt: u32,
    /// Por que ainda não roda: motivo e explicação.
    waiting: Option<(&'static str, String)>,
    retry: Option<Instant>,
    /// Quantas vezes seguidas deu errado.
    fails: u32,
    last: Value,
    probes: Probes,
    /// Já descontamos esta queda.
    counted: bool,
}

impl Run {
    fn is_running(&self) -> bool {
        self.record.as_ref().is_some_and(|r| r.state.status.is_active())
    }

    /// O código de saída de quem acabou.
    fn ended(&self) -> Option<i32> {
        self.record.as_ref().filter(|r| r.state.status == Status::Exited).map(|r| r.state.exit_code.unwrap_or(137))
    }

    fn trouble(&mut self, reason: &'static str, why: String, first: u64) {
        self.waiting = Some((reason, why));
        self.fails += 1;
        self.retry = Some(Instant::now() + wait_after(self.fails, first));
    }

    fn may_try(&self) -> bool {
        self.retry.is_none_or(|t| Instant::now() >= t)
    }
}

/// Cada erro seguido dobra a espera.
fn wait_after(fails: u32, first: u64) -> Duration {
    Duration::from_secs(first << fails.saturating_sub(1).min(8)).min(LONGEST)
}

fn ended_view(r: &ContainerRecord) -> Value {
    let code = r.state.exit_code.unwrap_or(137);
    let reason = if r.state.oom_killed { "OOMKilled" } else if code == 0 { "Completed" } else { "Error" };
    json!({"exitCode": code, "reason": reason, "startedAt": seconds(&r.state.started_at), "finishedAt": seconds(&r.state.finished_at), "containerID": format!("rustdock://{}", r.config.id)})
}

fn seconds(time: &Option<String>) -> Value {
    let time = time.as_deref().and_then(|t| t.parse::<chrono::DateTime<chrono::Utc>>().ok());
    time.map_or(Value::Null, |t| json!(t.format("%Y-%m-%dT%H:%M:%SZ").to_string()))
}

struct Worker<'a> {
    c: &'a Cluster,
    uid: String,
    ns: String,
    name: String,
    sandbox: Option<ContainerRecord>,
    runs: BTreeMap<String, Run>,
    finished: bool,
}

impl<'a> Worker<'a> {
    fn new(c: &'a Cluster, pod: &Value) -> Worker<'a> {
        Worker { c, uid: uid(pod).into(), ns: space(pod).into(), name: name(pod).into(), sandbox: None, runs: BTreeMap::new(), finished: matches!(text(pod, "/status/phase"), "Succeeded" | "Failed") }
    }

    fn run(mut self) {
        // De antes de o motor ser religado.
        for r in containers(self.c, &self.uid) {
            let Some(name) = r.config.labels.get(CONTAINER).cloned() else { continue };
            if name == SANDBOX {
                self.sandbox = Some(r);
                continue;
            }
            let run = self.runs.entry(name).or_default();
            if let Some(old) = run.record.take() {
                run.last = json!({"terminated": ended_view(&old)});
            }
            (run.attempt, run.record) = (attempt(&r), Some(r));
        }
        while !self.c.stopping() {
            let Some(pod) = self.c.store.get("Pod", &self.ns, &self.name).filter(|p| uid(p) == self.uid) else {
                self.clean();
                return;
            };
            if leaving(&pod) {
                self.leave(&pod);
                return;
            }
            if !self.finished {
                let status = self.tick(&pod);
                self.finished = matches!(text(&status, "/phase"), "Succeeded" | "Failed");
                self.c.store.change("Pod", &self.ns, &self.name, |p| {
                    if uid(p) == self.uid {
                        p["status"] = status;
                    }
                });
                if self.finished {
                    // Os contêineres ficam, por causa dos registros; a rede não.
                    if let Some(s) = self.sandbox.take() {
                        let _ = self.c.engine.remove_container(&s.config.id, true, true);
                    }
                }
            }
            // Acorda antes se mexerem neste pod.
            let until = Instant::now() + Duration::from_millis(if self.finished { 2000 } else { 500 });
            while Instant::now() < until && !self.c.stopping() {
                let seen = self.c.store.version();
                let changes = self.c.store.since(seen, until.saturating_duration_since(Instant::now())).unwrap_or_default();
                if changes.iter().any(|x| uid(&x.object) == self.uid) {
                    break;
                }
            }
        }
    }

    fn event(&self, pod: &Value, kind: &str, reason: &str, container: &str, message: &str) {
        self.c.event(pod, kind, reason, message, "kubelet", if container.is_empty() { String::new() } else { format!("spec.containers{{{container}}}") });
    }

    fn labels(&self, container: &str, attempt: u32) -> Value {
        json!({KUBE: self.c.config.network(), CONTAINER: container, POD_NAME: self.name, POD_SPACE: self.ns, POD_UID: self.uid, ATTEMPT: attempt.to_string()})
    }

    fn container_name(&self, container: &str, attempt: u32) -> String {
        format!("k8s_{container}_{}_{}_{}_{attempt}", self.name, self.ns, &self.uid[..8])
    }

    /// Nomes: primeiro os do cluster, depois os da internet.
    fn names(&self, pod: &Value) -> Value {
        let (spec, mut host) = (&pod["spec"], json!({}));
        let policy = text(spec, "/dnsPolicy");
        if policy == "ClusterFirstWithHostNet" || policy == "ClusterFirst" && spec["hostNetwork"] != true {
            let zone = super::ZONE;
            host = json!({"Dns": [self.c.net.dns().to_string()], "DnsSearch": [format!("{}.svc.{zone}", self.ns), format!("svc.{zone}"), zone], "DnsOptions": ["ndots:5"]});
        }
        for (theirs, ours) in [("nameservers", "Dns"), ("searches", "DnsSearch")] {
            for item in list(spec, &format!("/dnsConfig/{theirs}")) {
                match host[ours].as_array_mut() {
                    Some(all) => all.push(item.clone()),
                    None => host[ours] = json!([item]),
                }
            }
        }
        for o in list(spec, "/dnsConfig/options") {
            let shown = match text(o, "/value") {
                "" => text(o, "/name").to_string(),
                value => format!("{}:{value}", text(o, "/name")),
            };
            match host["DnsOptions"].as_array_mut() {
                Some(all) => all.push(json!(shown)),
                None => host["DnsOptions"] = json!([shown]),
            }
        }
        host["ExtraHosts"] = json!(list(pod, "/spec/hostAliases").iter().flat_map(|a| list(a, "/hostnames").iter().map(move |h| format!("{}:{}", h.as_str().unwrap_or(""), text(a, "/ip")))).collect::<Vec<_>>());
        host
    }

    fn hostname(&self, pod: &Value) -> String {
        let own = text(pod, "/spec/hostname");
        let mut name = if own.is_empty() { self.name.clone() } else { own.into() };
        name.truncate(63);
        name.trim_end_matches(['-', '.']).into()
    }

    /// O contêiner que segura a rede. Se ele caiu, o pod inteiro recomeça.
    fn hold_network(&mut self, pod: &Value) -> Result<(), String> {
        if pod["spec"]["hostNetwork"] == true {
            return Ok(());
        }
        if let Some(old) = self.sandbox.take() {
            if let Ok(now) = self.c.engine.get_container(&old.config.id) {
                if now.state.status.is_active() {
                    self.sandbox = Some(now);
                    return Ok(());
                }
            }
            for run in self.runs.values().filter(|r| r.is_running()) {
                let _ = self.c.engine.kill_container(&run.record.as_ref().map(|r| r.config.id.clone()).unwrap_or_default(), None);
            }
            let _ = self.c.engine.remove_container(&old.config.id, true, true);
            self.event(pod, "Normal", "SandboxChanged", "", "Pod sandbox changed, it will be killed and re-created.");
        }
        let sysctls: serde_json::Map<String, Value> = list(pod, "/spec/securityContext/sysctls").iter().map(|s| (text(s, "/name").into(), s["value"].clone())).collect();
        let mut host = self.names(pod);
        host["NetworkMode"] = json!(self.c.config.network());
        host["Sysctls"] = json!(sysctls);
        let body = json!({"Image": super::PAUSE, "Hostname": self.hostname(pod), "Labels": self.labels(SANDBOX, 0), "HostConfig": host});
        let made = self.c.launch(&self.container_name(SANDBOX, 0), &body).map_err(|e| e.1)?;
        let safe = match (made.state.ip.as_deref().and_then(|ip| ip.parse().ok()), made.state.pid) {
            (Some(ip), Some(pid)) => super::policy::protect(self.c, pod, ip, pid),
            _ => Err(std::io::Error::other("o pod ficou sem endereço")),
        };
        if let Err(e) = safe {
            let _ = self.c.engine.remove_container(&made.config.id, true, true);
            return Err(format!("as regras de rede não foram aplicadas: {e}"));
        }
        self.sandbox = Some(made);
        Ok(())
    }

    fn address(&self, pod: &Value) -> String {
        if pod["spec"]["hostNetwork"] == true { self.c.net.host().to_string() } else { self.sandbox.as_ref().and_then(|s| s.state.ip.clone()).unwrap_or_default() }
    }

    /// Uma olhada em tudo. Devolve o estado do pod.
    fn tick(&mut self, pod: &Value) -> Value {
        let spec = &pod["spec"];
        for run in self.runs.values_mut() {
            if let Some(r) = &run.record {
                run.record = self.c.engine.get_container(&r.config.id).ok();
            }
        }
        if !self.c.stopping() {
            match self.hold_network(pod) {
                Err(e) => self.event(pod, "Warning", "FailedCreatePodSandBox", "", &format!("Failed to create pod sandbox: {e}")),
                Ok(()) => self.move_on(pod),
            }
        }
        let restart = text(spec, "/restartPolicy");
        let states = |field: &str| -> Vec<Value> { list(spec, field).iter().map(|c| self.container_view(c, field == "/initContainers")).collect() };
        let (inits, mains) = (states("/initContainers"), states("/containers"));
        let initialized = list(spec, "/initContainers").iter().all(|c| self.passed(c));
        let init_failed = restart == "Never" && list(spec, "/initContainers").iter().any(|c| !keeps(c) && self.runs.get(text(c, "/name")).and_then(Run::ended).is_some_and(|code| code != 0));
        let runs = || list(spec, "/containers").iter().map(|c| self.runs.get(text(c, "/name")));
        let over = |r: Option<&Run>| r.and_then(Run::ended).is_some_and(|code| restart == "Never" || restart == "OnFailure" && code == 0);
        let phase = if init_failed {
            "Failed"
        } else if initialized && runs().all(over) {
            if runs().all(|r| r.and_then(Run::ended) == Some(0)) { "Succeeded" } else { "Failed" }
        } else if initialized && runs().any(|r| r.is_some_and(|r| r.is_running() || r.attempt > 0 || r.ended().is_some())) {
            "Running"
        } else {
            "Pending"
        };
        let ready = initialized && phase == "Running" && mains.iter().all(|c| c["ready"] == true) && inits.iter().zip(list(spec, "/initContainers")).all(|(s, c)| !keeps(c) || s["ready"] == true);
        let done = phase == "Succeeded";
        let condition = |kind: &str, on: bool, reason: &str| {
            let on = if on { "True" } else { "False" };
            let old = list(pod, "/status/conditions").iter().find(|c| c["type"] == kind && c["status"] == on);
            let mut view = json!({"type": kind, "status": on, "lastProbeTime": null, "lastTransitionTime": old.map_or_else(|| json!(super::store::now()), |o| o["lastTransitionTime"].clone())});
            if on == "False" {
                view["reason"] = json!(if done { "PodCompleted" } else { reason });
            }
            view
        };
        let ip = match self.address(pod) {
            ip if ip.is_empty() => text(pod, "/status/podIP").to_string(),
            ip => ip,
        };
        let mut status = json!({
            "phase": phase, "hostIP": self.c.net.host().to_string(), "qosClass": quality(pod), "containerStatuses": mains,
            "startTime": pod["status"].get("startTime").cloned().unwrap_or_else(|| json!(super::store::now())),
            "conditions": [
                condition("PodReadyToStartContainers", self.sandbox.is_some() || spec["hostNetwork"] == true, "NotReady"), condition("Initialized", initialized, "ContainersNotInitialized"),
                condition("Ready", ready, "ContainersNotReady"), condition("ContainersReady", ready, "ContainersNotReady"), condition("PodScheduled", true, ""),
            ],
        });
        if !ip.is_empty() {
            status["podIP"] = json!(ip);
            status["podIPs"] = json!([{"ip": ip}]);
        }
        if !inits.is_empty() {
            status["initContainerStatuses"] = json!(inits);
        }
        status
    }

    /// Este contêiner de preparo já deixa os próximos seguirem?
    fn passed(&self, spec: &Value) -> bool {
        let run = self.runs.get(text(spec, "/name"));
        if keeps(spec) { run.is_some_and(|r| r.is_running() && r.probes.started(spec)) } else { run.and_then(Run::ended) == Some(0) }
    }

    fn move_on(&mut self, pod: &Value) {
        let restart = text(&pod["spec"], "/restartPolicy").to_string();
        for spec in list(pod, "/spec/initContainers") {
            let policy = if keeps(spec) { "Always" } else if restart == "Never" { "Never" } else { "OnFailure" };
            self.step(pod, spec, policy);
            if !self.passed(spec) {
                return;
            }
        }
        for spec in list(pod, "/spec/containers") {
            self.step(pod, spec, &restart);
        }
    }

    /// Leva um contêiner para onde ele deveria estar.
    fn step(&mut self, pod: &Value, spec: &Value, restart: &str) {
        let name = text(spec, "/name").to_string();
        let mut run = self.runs.remove(&name).unwrap_or_default();
        self.advance(pod, spec, restart, &name, &mut run);
        self.runs.insert(name, run);
    }

    fn advance(&self, pod: &Value, spec: &Value, restart: &str, name: &str, run: &mut Run) {
        let engine = &self.c.engine;
        if let (true, Some(r)) = (run.is_running(), &run.record) {
            let id = r.config.id.clone();
            // Trocaram a imagem de um pod que já roda.
            if r.config.labels.get("openworld.rustdock.kube.image").is_some_and(|i| i != text(spec, "/image")) {
                self.event(pod, "Normal", "Killing", name, &format!("Container {name} definition changed, will be restarted"));
                let _ = engine.stop_container(&id, Some(10));
                return;
            }
            // Rodou bem por um bom tempo: a próxima queda é a primeira de novo.
            if r.state.started_at.as_deref().and_then(|t| t.parse::<chrono::DateTime<chrono::Utc>>().ok()).is_some_and(|t| (chrono::Utc::now() - t).num_seconds() > 600) {
                run.fails = 0;
            }
            let at = probes::Target { engine, id: &id, ip: self.address(pod), spec };
            for (kind, why) in run.probes.look(&at) {
                self.event(pod, "Warning", "Unhealthy", name, &format!("{kind} probe failed: {why}"));
            }
            if run.probes.must_restart {
                self.event(pod, "Normal", "Killing", name, &format!("Container {name} failed liveness probe, will be restarted"));
                let _ = engine.stop_container(&id, number(pod, "/spec/terminationGracePeriodSeconds").map(|n| n.max(0) as u64));
                run.record = engine.get_container(&id).ok();
            }
            return;
        }
        if let Some(code) = run.ended() {
            if !std::mem::replace(&mut run.counted, true) {
                // A primeira volta é na hora; as outras esperam cada vez mais.
                run.retry = (run.fails > 0).then(|| Instant::now() + wait_after(run.fails, 10));
                run.fails += 1;
            }
            if restart == "Never" || restart == "OnFailure" && code == 0 {
                return;
            }
            if !run.may_try() {
                if run.waiting.is_none() {
                    let wait = run.retry.map_or(0, |t| t.saturating_duration_since(Instant::now()).as_secs() + 1);
                    let message = format!("back-off {wait}s restarting failed container={name} pod={}_{}({})", self.name, self.ns, self.uid);
                    self.event(pod, "Warning", "BackOff", name, &format!("Back-off restarting failed container {name} in pod {}_{}({})", self.name, self.ns, self.uid));
                    run.waiting = Some(("CrashLoopBackOff", message));
                }
                return;
            }
        } else if !run.may_try() {
            return;
        }
        let next = if run.record.is_some() { run.attempt + 1 } else { run.attempt };
        match self.start(pod, spec, name, next) {
            Ok(made) => {
                if let Some(old) = run.record.take() {
                    run.last = json!({"terminated": ended_view(&old)});
                    // O de antes fica, para o `logs --previous`.
                    for r in containers(self.c, &self.uid).iter().filter(|r| r.config.labels.get(CONTAINER).is_some_and(|n| n == name) && attempt(r) + 1 < next) {
                        let _ = engine.remove_container(&r.config.id, true, true);
                    }
                }
                (run.waiting, run.retry, run.counted, run.attempt) = (None, None, false, next);
                run.probes = Probes::new(spec);
                run.record = engine.get_container(&made.config.id).ok();
            }
            Err(Trouble(reason, why)) => {
                let first = if reason == "ContainerCreating" { 1 } else { 10 };
                let shown = match reason {
                    "ErrImagePull" if run.fails > 0 => "ImagePullBackOff",
                    other => other,
                };
                let event = match reason {
                    "ErrImagePull" => "Failed",
                    "ContainerCreating" => "FailedMount",
                    _ => "Failed",
                };
                self.event(pod, "Warning", event, name, &why);
                run.trouble(shown, why, first);
                if reason == "ContainerCreating" {
                    run.fails = 0;
                }
            }
        }
    }

    fn start(&self, pod: &Value, spec: &Value, name: &str, attempt: u32) -> Result<ContainerRecord, Trouble> {
        let engine = &self.c.engine;
        let image = text(spec, "/image");
        let mounts = volumes::mounts(self.c, pod, spec)?;
        let env = volumes::environment(self.c, pod, spec, &self.address(pod))?;
        let have = engine.ensure_image(image, None, PullPolicy::Never, None).is_ok();
        let policy = text(spec, "/imagePullPolicy");
        if policy == "Never" && !have {
            return Err(Trouble("ErrImageNeverPull", format!("Container image \"{image}\" is not present with pull policy of Never")));
        }
        if policy == "Always" || !have {
            self.event(pod, "Normal", "Pulling", name, &format!("Pulling image \"{image}\""));
            let started = Instant::now();
            match engine.pull(image, None, &mut |_| {}) {
                Ok(_) => self.event(pod, "Normal", "Pulled", name, &format!("Successfully pulled image \"{image}\" in {:.1}s", started.elapsed().as_secs_f32())),
                // Uma imagem feita aqui não existe em nenhum registro: vale a daqui.
                Err(_) if have => self.event(pod, "Normal", "Pulled", name, &format!("Container image \"{image}\" already present on machine")),
                Err(e) => return Err(Trouble("ErrImagePull", format!("Failed to pull image \"{image}\": {e}"))),
            }
        } else {
            self.event(pod, "Normal", "Pulled", name, &format!("Container image \"{image}\" already present on machine"));
        }

        let (own, all) = (&spec["securityContext"], &pod["spec"]["securityContext"]);
        let either = |field: &str| own.get(field).or_else(|| all.get(field)).filter(|v| !v.is_null());
        // Dividindo a rede, os nomes vêm de quem a segura.
        let mut host = if self.sandbox.is_some() { json!({}) } else { self.names(pod) };
        host["NetworkMode"] = json!(self.sandbox.as_ref().map_or_else(|| "host".into(), |s| format!("container:{}", s.config.id)));
        host["Mounts"] = json!(mounts);
        host["Privileged"] = json!(own["privileged"] == true);
        host["ReadonlyRootfs"] = json!(own["readOnlyRootFilesystem"] == true);
        host["CapAdd"] = own["capabilities"]["add"].clone();
        host["CapDrop"] = own["capabilities"]["drop"].clone();
        let mut options = Vec::new();
        if own["allowPrivilegeEscalation"] == false {
            options.push("no-new-privileges");
        }
        if either("seccompProfile").is_some_and(|p| p["type"] == "Unconfined") {
            options.push("seccomp=unconfined");
        }
        host["SecurityOpt"] = json!(options);
        host["GroupAdd"] = json!(list(all, "/supplementalGroups").iter().chain(all.get("fsGroup")).map(Value::to_string).collect::<Vec<_>>());
        let limits = &spec["resources"]["limits"];
        host["Memory"] = json!(quantity(&limits["memory"]).map_or(0, |n| n as u64));
        host["NanoCpus"] = json!(quantity(&limits["cpu"]).map_or(0, |n| (n * 1e9) as u64));
        host["CpuShares"] = json!(quantity(&spec["resources"]["requests"]["cpu"]).map_or(0, |n| ((n * 1024.0) as u64).max(2)));
        if let Some(s) = &self.sandbox {
            host["IpcMode"] = json!(format!("container:{}", s.config.id));
            if pod["spec"]["shareProcessNamespace"] == true {
                host["PidMode"] = json!(format!("container:{}", s.config.id));
            }
        }
        if pod["spec"]["hostPID"] == true {
            host["PidMode"] = json!("host");
        }
        if either("runAsNonRoot").is_some_and(|v| *v == true) && either("runAsUser").is_none_or(|u| *u == 0) {
            let user = engine.ensure_image(image, None, PullPolicy::Never, None).ok().and_then(|i| i.config.user()).unwrap_or_default();
            if user.is_empty() || user == "0" || user.starts_with("0:") || user == "root" || either("runAsUser").is_some() {
                return Err(Trouble("CreateContainerConfigError", "container has runAsNonRoot and image will run as root".into()));
            }
        }
        let user = either("runAsUser").map(|u| either("runAsGroup").map_or_else(|| u.to_string(), |g| format!("{u}:{g}")));
        let expand = |field: &str| -> Vec<String> { list(spec, field).iter().map(|t| volumes::expand(t.as_str().unwrap_or(""), &env)).collect() };
        let mut labels = self.labels(name, attempt);
        labels["openworld.rustdock.kube.image"] = json!(image);
        let body = json!({
            "Image": image, "Entrypoint": expand("/command"), "Cmd": expand("/args"), "Env": env.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>(), "WorkingDir": text(spec, "/workingDir"), "User": user,
            "Hostname": self.hostname(pod), "Tty": spec["tty"] == true, "OpenStdin": spec["stdin"] == true, "StdinOnce": spec["stdinOnce"] == true, "Labels": labels, "Healthcheck": {"Test": ["NONE"]}, "HostConfig": host,
        });
        let full = self.container_name(name, attempt);
        // De uma tentativa que parou no meio.
        let _ = engine.remove_container(&full, true, true);
        let made = self.c.launch(&full, &body)?;
        self.event(pod, "Normal", "Created", name, &format!("Created container: {name}"));
        self.event(pod, "Normal", "Started", name, &format!("Started container {name}"));
        let hook = &spec["lifecycle"]["postStart"];
        if hook.is_object() {
            let at = probes::Target { engine, id: &made.config.id, ip: self.address(pod), spec };
            if let Err(e) = probes::act(&at, hook, Duration::from_secs(60)) {
                self.event(pod, "Warning", "FailedPostStartHook", name, &format!("PostStartHook failed: {e}"));
                let _ = engine.stop_container(&made.config.id, Some(1));
            }
        }
        Ok(made)
    }

    fn container_view(&self, spec: &Value, init: bool) -> Value {
        let (name, image) = (text(spec, "/name"), text(spec, "/image"));
        let mut view = json!({"name": name, "image": image, "imageID": "", "ready": false, "started": false, "restartCount": 0, "lastState": {}, "state": {"waiting": {"reason": "ContainerCreating"}}});
        let Some(run) = self.runs.get(name) else {
            if init {
                view["state"]["waiting"]["reason"] = json!("PodInitializing");
            }
            return view;
        };
        view["restartCount"] = json!(run.attempt);
        if !run.last.is_null() {
            view["lastState"] = run.last.clone();
        }
        if let Some(r) = &run.record {
            view["containerID"] = json!(format!("rustdock://{}", r.config.id));
            view["imageID"] = json!(format!("sha256:{}", r.config.image_id));
            if r.state.status.is_active() {
                view["state"] = json!({"running": {"startedAt": seconds(&r.state.started_at)}});
                view["started"] = json!(run.probes.started(spec));
                view["ready"] = json!(run.probes.ready(spec));
            } else if r.state.status == Status::Exited {
                view["state"] = json!({"terminated": ended_view(r)});
                view["ready"] = json!(init && r.state.exit_code == Some(0));
            }
        }
        if let Some((reason, message)) = &run.waiting {
            if let Some(ended) = view["state"].get("terminated").cloned() {
                view["lastState"] = json!({"terminated": ended});
            }
            view["state"] = json!({"waiting": {"reason": reason, "message": message}});
        }
        view
    }

    /// Sai com educação: avisa, espera o prazo e só então força.
    fn leave(&mut self, pod: &Value) {
        let grace = number(pod, "/metadata/deletionGracePeriodSeconds").unwrap_or(30).max(0) as u64;
        let address = self.address(pod);
        std::thread::scope(|scope| {
            for spec in list(pod, "/spec/containers").iter().chain(list(pod, "/spec/initContainers")) {
                let Some(r) = self.runs.get(text(spec, "/name")).and_then(|r| r.record.as_ref()) else { continue };
                let (engine, address) = (&self.c.engine, address.clone());
                self.event(pod, "Normal", "Killing", text(spec, "/name"), &format!("Stopping container {}", text(spec, "/name")));
                scope.spawn(move || {
                    let started = Instant::now();
                    let hook = &spec["lifecycle"]["preStop"];
                    if hook.is_object() && grace > 0 {
                        let _ = probes::act(&probes::Target { engine, id: &r.config.id, ip: address, spec }, hook, Duration::from_secs(grace));
                    }
                    let _ = engine.stop_container(&r.config.id, Some(grace.saturating_sub(started.elapsed().as_secs())));
                });
            }
        });
        self.clean();
        if self.c.store.get("Pod", &self.ns, &self.name).is_some_and(|p| uid(&p) == self.uid) {
            self.c.store.remove("Pod", &self.ns, &self.name);
        }
    }

    fn clean(&mut self) {
        for r in containers(self.c, &self.uid) {
            let _ = self.c.engine.remove_container(&r.config.id, true, true);
        }
        for dir in [self.c.pod_dir(&self.uid), self.c.secret_dir(&self.uid)] {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// Um contêiner de preparo que fica ligado ao lado dos outros.
fn keeps(spec: &Value) -> bool {
    spec["restartPolicy"] == "Always"
}

/// O computador, como o cluster o vê.
pub fn node(c: &Cluster) -> Value {
    let cpus = std::thread::available_parallelism().map_or(1, |n| n.get());
    let memory = format!("{}Ki", rd_engine::container::stats::total_memory() / 1024);
    let room = json!({"cpu": cpus.to_string(), "memory": memory, "pods": "110", "ephemeral-storage": "0"});
    let range = c.net.own().to_string();
    let address = c.nodes.as_ref().and_then(|_| super::join::own_address()).unwrap_or(c.net.host().into());
    let arch = if std::env::consts::ARCH == "aarch64" { "arm64" } else { "amd64" };
    let ok = |kind: &str, on: &str, reason: &str, message: &str| json!({"type": kind, "status": on, "reason": reason, "message": message, "lastHeartbeatTime": c.since, "lastTransitionTime": c.since});
    json!({
        "metadata": {"name": c.name, "labels": {"kubernetes.io/hostname": c.name, "kubernetes.io/os": "linux", "kubernetes.io/arch": arch, "node-role.kubernetes.io/control-plane": ""}},
        "spec": {"podCIDR": range, "podCIDRs": [range]},
        "status": {
            "capacity": room, "allocatable": room, "addresses": [{"type": "InternalIP", "address": address.to_string()}, {"type": "Hostname", "address": c.name}],
            "conditions": [
                ok("MemoryPressure", "False", "KubeletHasSufficientMemory", "kubelet has sufficient memory available"), ok("DiskPressure", "False", "KubeletHasNoDiskPressure", "kubelet has no disk pressure"),
                ok("PIDPressure", "False", "KubeletHasSufficientPID", "kubelet has sufficient PID available"), ok("Ready", "True", "KubeletReady", "kubelet is posting ready status"),
            ],
            "nodeInfo": {
                "machineID": "", "systemUUID": "", "bootID": "", "operatingSystem": "linux", "architecture": arch, "osImage": "Open RustDock", "kernelVersion": rd_engine::runtime::kernel_release(),
                "containerRuntimeVersion": format!("rustdock://{}", env!("CARGO_PKG_VERSION")), "kubeletVersion": super::VERSION, "kubeProxyVersion": super::VERSION,
            },
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantities() {
        assert_eq!([json!("500m"), json!("128Mi"), json!(2), json!("1.5"), json!("1k")].map(|v| quantity(&v).unwrap()), [0.5, 134_217_728.0, 2.0, 1.5, 1000.0]);
        assert_eq!((quantity(&json!("x")), quantity(&Value::Null)), (None, None));
    }

    #[test]
    fn waits_double_until_five_minutes() {
        assert_eq!([1, 2, 5, 6, 50].map(|n| wait_after(n, 10).as_secs()), [10, 20, 160, 300, 300]);
    }

    #[test]
    fn qualities() {
        let pod = |r: Value| json!({"spec": {"containers": [{"resources": r}]}});
        assert_eq!(quality(&pod(json!({}))), "BestEffort");
        assert_eq!(quality(&pod(json!({"requests": {"cpu": "1"}}))), "Burstable");
        assert_eq!(quality(&pod(json!({"limits": {"cpu": "1", "memory": "1Gi"}}))), "Guaranteed");
    }
}
