//! Escala automática: mais cópias quando o uso sobe, menos quando desce. As
//! contas são as do Kubernetes, para o mesmo arquivo dar o mesmo resultado.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::kinds;
use super::store::{leaving, list, name, now, number, space, text, uid};
use super::{api, metrics, pods, selector, Cluster};

/// De quanto em quanto tempo olhamos.
const EVERY: Duration = Duration::from_secs(5);
/// Uma diferença menor que esta não muda nada.
const TOLERANCE: f64 = 0.1;

/// O que já foi feito por um destes, para não ir e voltar.
struct Past {
    advice: Vec<(Instant, i64)>,
    /// Quantas cópias entraram (ou saíram, se negativo) em cada mudança.
    moves: Vec<(Instant, i64)>,
}

pub fn run(c: &Arc<Cluster>) {
    let mut past: HashMap<String, Past> = HashMap::new();
    while !c.stopping() {
        let all: Vec<Value> = c.store.list("HorizontalPodAutoscaler", "").into_iter().filter(|h| !leaving(h)).collect();
        past.retain(|id, _| all.iter().any(|h| uid(h) == id));
        if !all.is_empty() {
            let used = metrics::measure_all(c);
            for h in &all {
                one(c, h, &used, &mut past);
            }
        }
        let until = Instant::now() + EVERY;
        while Instant::now() < until && !c.stopping() {
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

type Used = HashMap<(String, String), (u64, u64)>;

fn condition(old: &Value, kind: &str, on: bool, reason: &str, message: &str) -> Value {
    let on = if on { "True" } else { "False" };
    let since = list(old, "/status/conditions").iter().find(|c| c["type"] == kind && c["status"] == on).map_or_else(|| json!(now()), |c| c["lastTransitionTime"].clone());
    json!({"type": kind, "status": on, "reason": reason, "message": message, "lastTransitionTime": since})
}

fn one(c: &Cluster, h: &Value, used: &Used, past: &mut HashMap<String, Past>) {
    let to = &h["spec"]["scaleTargetRef"];
    let mut status = h["status"].clone();
    if !status.is_object() {
        status = json!({"currentReplicas": 0, "desiredReplicas": 0});
    }
    status["observedGeneration"] = h["metadata"]["generation"].clone();
    let write = |status: Value| {
        if h["status"] != status {
            c.store.change("HorizontalPodAutoscaler", space(h), name(h), |o| o["status"] = status);
        }
    };
    let warn = |reason: &str, why: &str| c.event(h, "Warning", reason, why, "horizontal-pod-autoscaler", String::new());
    let target = kinds::of_object(to).filter(|k| k.scalable() && k.namespaced).and_then(|k| Some((k, c.store.get(k.id, space(h), text(to, "/name"))?)));
    let Some((kind, target)) = target else {
        let why = format!("the HPA controller was unable to get the target's current scale: {} \"{}\" not found", text(to, "/kind"), text(to, "/name"));
        status["conditions"] = json!([condition(h, "AbleToScale", false, "FailedGetScale", &why)]);
        warn("FailedGetScale", &why);
        return write(status);
    };
    let scale = api::scale_view(kind, &target);
    let current = number(&scale, "/spec/replicas").unwrap_or(0);
    status["currentReplicas"] = json!(number(&scale, "/status/replicas").unwrap_or(0));
    let able = |reason: &str, why: &str| condition(h, "AbleToScale", true, reason, why);
    if current == 0 {
        status["desiredReplicas"] = json!(0);
        status["conditions"] = json!([able("SucceededGetScale", "the HPA controller was able to get the target's current scale"), condition(h, "ScalingActive", false, "ScalingDisabled", "scaling is disabled since the replica count of the target is zero")]);
        return write(status);
    }
    let mine = |p: &Value| match kind.custom {
        Some(_) => !text(&scale, "/status/selector").is_empty() && selector::labels_match(text(&scale, "/status/selector"), &p["metadata"]["labels"]),
        None => selector::matches(&target["spec"]["selector"], &p["metadata"]["labels"]),
    };
    let all: Vec<Value> = c.store.list("Pod", space(h)).into_iter().filter(|p| mine(p) && !leaving(p) && !matches!(text(p, "/status/phase"), "Succeeded" | "Failed")).collect();
    let (least, most) = (number(h, "/spec/minReplicas").unwrap_or(1), number(h, "/spec/maxReplicas").unwrap_or(1));
    let (mut best, mut seen, mut failed): (Option<(i64, String)>, Vec<Value>, Option<String>) = Default::default();
    for m in list(h, "/spec/metrics") {
        match measure(m, &all, used, current) {
            Ok((wanted, view)) => {
                if best.as_ref().is_none_or(|(b, _)| wanted > *b) {
                    best = Some((wanted, metric_name(m)));
                }
                seen.push(view);
            }
            Err(why) => failed = Some(why),
        }
    }
    status["currentMetrics"] = json!(seen);
    // Sem saber tudo, aumentar pode; diminuir, não.
    let best = best.filter(|(b, _)| failed.is_none() || *b > current);
    let active = match &failed {
        Some(why) => {
            warn("FailedGetResourceMetric", why);
            condition(h, "ScalingActive", false, "FailedGetResourceMetric", &format!("the HPA was unable to compute the replica count: {why}"))
        }
        None => condition(h, "ScalingActive", true, "ValidMetricFound", "the HPA was able to successfully calculate a replica count"),
    };
    let past = past.entry(uid(h).into()).or_insert_with(|| Past { advice: vec![(Instant::now(), current)], moves: Vec::new() });
    let (asked, metric) = best.unwrap_or_else(|| (current, String::new()));
    let steady = settle(h, past, current, asked);
    let mut wanted = steady.clamp(least, most);
    if (least..=most).contains(&current) {
        wanted = pace(h, past, current, wanted, Instant::now());
    }
    let limited = match steady {
        n if n > most => condition(h, "ScalingLimited", true, "TooManyReplicas", "the desired replica count is more than the maximum replica count"),
        n if n < least => condition(h, "ScalingLimited", true, "TooFewReplicas", "the desired replica count is less than the minimum replica count"),
        n if n != wanted => condition(h, "ScalingLimited", true, if wanted > current { "ScaleUpLimit" } else { "ScaleDownLimit" }, "the desired replica count is changing faster than the maximum scale rate"),
        _ => condition(h, "ScalingLimited", false, "DesiredWithinRange", "the desired count is within the acceptable range"),
    };
    let first = if wanted != current {
        // Só se ninguém mudou o número enquanto fazíamos a conta.
        let at = kind.custom.and_then(|k| k.scale.as_ref()).map_or("/spec/replicas", |s| s[0].as_str());
        let mut done = false;
        c.store.change(kind.id, space(h), text(to, "/name"), |o| {
            if number(o, at).unwrap_or(0) == current {
                done = api::put(o, at, json!(wanted));
            }
        });
        if done {
            past.moves.push((Instant::now(), wanted - current));
            status["lastScaleTime"] = json!(now());
            let why = match () {
                () if current > most => "Current number of replicas above Spec.MaxReplicas".into(),
                () if current < least => "Current number of replicas below Spec.MinReplicas".into(),
                () if wanted > current => format!("{metric} above target"),
                () => "All metrics below target".into(),
            };
            c.event(h, "Normal", "SuccessfulRescale", &format!("New size: {wanted}; reason: {why}"), "horizontal-pod-autoscaler", String::new());
        }
        able("SucceededRescale", &format!("the HPA controller was able to update the target scale to {wanted}"))
    } else if steady != asked {
        able("ScaleDownStabilized", "recent recommendations were higher than current one, applying the highest recent recommendation")
    } else {
        able("ReadyForNewScale", "recommended size matches current size")
    };
    status["desiredReplicas"] = json!(wanted);
    status["conditions"] = json!([first, active, limited]);
    write(status);
}

fn source(m: &Value) -> Option<&Value> {
    match text(m, "/type") {
        "Resource" => m.get("resource"),
        "ContainerResource" => m.get("containerResource"),
        _ => None,
    }
}

fn metric_name(m: &Value) -> String {
    let (what, by) = source(m).map_or(("", ""), |s| (text(s, "/name"), text(s, "/target/type")));
    format!("{what} {}", if by == "Utilization" { "resource utilization (percentage of request)" } else { "resource" })
}

/// Quantas cópias esta medida pede, e como ela aparece no estado.
fn measure(m: &Value, all: &[Value], used: &Used, current: i64) -> Result<(i64, Value), String> {
    let Some(s) = source(m) else { return Err(format!("a medida do tipo {} não existe aqui; use Resource ou ContainerResource", text(m, "/type"))) };
    let (what, only, target) = (text(s, "/name"), text(s, "/container"), &s["target"]);
    let by_share = target["type"] == "Utilization";
    // CPU em milésimos, memória em bytes.
    let scale = if what == "cpu" { 1000.0 } else { 1.0 };
    let (mut known, mut waiting, mut lost): (Vec<(f64, f64)>, Vec<f64>, Vec<f64>) = Default::default();
    for p in all {
        let mut asked = 0.0;
        let mut spent = Some(0.0);
        for k in list(p, "/spec/containers").iter().filter(|k| only.is_empty() || name_of(k) == only) {
            let request = k.pointer(&format!("/resources/requests/{what}")).or_else(|| k.pointer(&format!("/resources/limits/{what}"))).and_then(pods::quantity);
            match request {
                Some(n) => asked += n * scale,
                None if by_share => return Err(format!("failed to get {what} utilization: missing request for {what} in container {} of Pod {}", name_of(k), name(p))),
                None => {}
            }
            let one = used.get(&(uid(p).to_string(), name_of(k).to_string())).map(|u| if what == "cpu" { u.0 as f64 } else { u.1 as f64 });
            spent = spent.zip(one).map(|(a, b)| a + b);
        }
        let ready = list(p, "/status/conditions").iter().any(|c| c["type"] == "Ready" && c["status"] == "True");
        match spent {
            // Quem ainda está começando gasta CPU sem ser por causa das visitas.
            _ if !ready && (what == "cpu" || text(p, "/status/phase") == "Pending") => waiting.push(asked),
            Some(spent) => known.push((spent, asked)),
            None => lost.push(asked),
        }
    }
    if known.is_empty() {
        return Err(format!("failed to get {what} utilization: did not receive metrics for targeted pods (pods might be unready)"));
    }
    let (spent, asked) = known.iter().fold((0.0, 0.0), |a, b| (a.0 + b.0, a.1 + b.1));
    let average = spent / known.len() as f64;
    let aim = if by_share { target["averageUtilization"].as_f64().unwrap_or(80.0) / 100.0 } else { pods::quantity(&target["averageValue"]).unwrap_or(0.0) * scale };
    let share = spent / asked.max(f64::MIN_POSITIVE);
    let shown = |n: f64| json!(if what == "cpu" { format!("{}m", n.round() as i64) } else { (n as i64).to_string() });
    let mut view = json!({"name": what, "current": {"averageValue": shown(average)}});
    if by_share {
        view["current"]["averageUtilization"] = json!((share * 100.0) as i64);
    }
    if !only.is_empty() {
        view["container"] = json!(only);
    }
    let field = if only.is_empty() { "resource" } else { "containerResource" };
    let view = json!({"type": m["type"], field: view});
    // Quanto cada pod gasta sobre o que pode gastar, com `n` pods na conta.
    let ratio = |spent: f64, asked: f64, n: usize| if by_share { spent / asked.max(f64::MIN_POSITIVE) / aim } else { spent / n as f64 / aim };
    let close = |r: f64| (r - 1.0).abs() <= TOLERANCE;
    let first = ratio(spent, asked, known.len());
    if lost.is_empty() && (waiting.is_empty() || first <= 1.0) {
        return Ok((if close(first) { current } else { (first * known.len() as f64).ceil() as i64 }, view));
    }
    // Sem a medida de alguns, a conta erra para o lado que não atrapalha.
    let (mut spent, mut asked, mut n) = (spent, asked, known.len());
    for a in &lost {
        spent += match () {
            () if first >= 1.0 => 0.0,
            () if by_share => a * aim.max(1.0),
            () => aim,
        };
        (asked, n) = (asked + a, n + 1);
    }
    if first > 1.0 {
        for a in &waiting {
            (asked, n) = (asked + a, n + 1);
        }
    }
    let second = ratio(spent, asked, n);
    let wanted = (second * n as f64).ceil() as i64;
    let turned = first < 1.0 && second > 1.0 || first > 1.0 && second < 1.0 || second < 1.0 && wanted > current || second > 1.0 && wanted < current;
    Ok((if close(second) || turned { current } else { wanted }, view))
}

fn name_of(container: &Value) -> &str {
    text(container, "/name")
}

/// Segura o sobe e desce: vale o conselho mais cuidadoso dos últimos minutos.
fn settle(h: &Value, past: &mut Past, current: i64, asked: i64) -> i64 {
    let window = |way: &str, usual: i64| Duration::from_secs(number(h, &format!("/spec/behavior/{way}/stabilizationWindowSeconds")).unwrap_or(usual).max(0) as u64);
    let (up, down) = (window("scaleUp", 0), window("scaleDown", 300));
    past.advice.retain(|(t, _)| t.elapsed() < up.max(down));
    let recent = |w: Duration| past.advice.iter().filter(move |(t, _)| t.elapsed() < w).map(|a| a.1).chain([asked]);
    let (low, high) = (recent(up).min().unwrap_or(asked), recent(down).max().unwrap_or(asked));
    past.advice.push((Instant::now(), asked));
    current.max(low).min(high)
}

/// O quanto dá para andar de uma vez só.
fn pace(h: &Value, past: &mut Past, current: i64, wanted: i64, now: Instant) -> i64 {
    past.moves.retain(|(t, _)| now.duration_since(*t) < Duration::from_secs(1800));
    let (up, way) = (wanted > current, if wanted > current { "scaleUp" } else { "scaleDown" });
    let rules = &h["spec"]["behavior"][way];
    let usual = if up { json!([{"type": "Percent", "value": 100, "periodSeconds": 15}, {"type": "Pods", "value": 4, "periodSeconds": 15}]) } else { json!([{"type": "Percent", "value": 100, "periodSeconds": 15}]) };
    let policies = rules["policies"].as_array().filter(|p| !p.is_empty()).or(usual.as_array());
    let limit = |p: &Value| {
        let period = Duration::from_secs(number(p, "/periodSeconds").unwrap_or(15).max(1) as u64);
        let start = current - past.moves.iter().filter(|(t, _)| now.duration_since(*t) < period).map(|m| m.1).sum::<i64>();
        let value = number(p, "/value").unwrap_or(0);
        match (p["type"] == "Percent", up) {
            (true, true) => (start * (100 + value) + 99) / 100,
            (true, false) => start * (100 - value) / 100,
            (false, true) => start + value,
            (false, false) => start - value,
        }
    };
    let limits: Vec<i64> = policies.into_iter().flatten().map(limit).collect();
    let choose = |most: bool| if most { limits.iter().max() } else { limits.iter().min() }.copied().unwrap_or(current);
    match text(rules, "/selectPolicy") {
        "Disabled" => current,
        // Subir mais é o maior número; descer mais é o menor.
        how => {
            let limit = choose((how == "Min") != up);
            if up { wanted.min(limit).max(current) } else { wanted.max(limit).min(current) }
        }
    }
}

pub fn admit(h: &mut Value) -> Result<(), String> {
    let spec = &mut h["spec"];
    for field in ["kind", "name"] {
        if text(&spec["scaleTargetRef"], &format!("/{field}")).is_empty() {
            return Err(format!("spec.scaleTargetRef.{field}: Required value"));
        }
    }
    if spec["minReplicas"].is_null() {
        spec["minReplicas"] = json!(1);
    }
    let (least, most) = (number(spec, "/minReplicas").unwrap_or(0), number(spec, "/maxReplicas").unwrap_or(0));
    if least < 1 {
        return Err(format!("spec.minReplicas: Invalid value: {least}: must be greater than or equal to 1"));
    }
    if most < least {
        return Err(format!("spec.maxReplicas: Invalid value: {most}: must be greater than or equal to `minReplicas`"));
    }
    if list(spec, "/metrics").is_empty() {
        spec["metrics"] = json!([{"type": "Resource", "resource": {"name": "cpu", "target": {"type": "Utilization", "averageUtilization": 80}}}]);
    }
    for (i, m) in list(spec, "/metrics").iter().enumerate() {
        let at = format!("spec.metrics[{i}]");
        let Some(s) = source(m).filter(|s| s.is_object()) else { return Err(format!("{at}.type: Unsupported value: {}: aqui a escala automática usa CPU e memória (Resource ou ContainerResource)", m["type"])) };
        if !matches!(text(s, "/name"), "cpu" | "memory") {
            return Err(format!("{at}.name: Unsupported value: {}: supported values: \"cpu\", \"memory\"", s["name"]));
        }
        let fine = match text(s, "/target/type") {
            "Utilization" => number(s, "/target/averageUtilization").is_some_and(|n| n > 0),
            "AverageValue" => pods::quantity(&s["target"]["averageValue"]).is_some_and(|n| n > 0.0),
            _ => false,
        };
        if !fine {
            return Err(format!("{at}.target: Invalid value: use Utilization com averageUtilization, ou AverageValue com averageValue, maior que zero"));
        }
    }
    for way in ["scaleUp", "scaleDown"] {
        let (rules, at) = (&spec["behavior"][way], format!("spec.behavior.{way}"));
        if number(rules, "/stabilizationWindowSeconds").is_some_and(|n| !(0..=3600).contains(&n)) {
            return Err(format!("{at}.stabilizationWindowSeconds: Invalid value: must be between 0 and 3600"));
        }
        if !matches!(text(rules, "/selectPolicy"), "" | "Max" | "Min" | "Disabled") {
            return Err(format!("{at}.selectPolicy: Unsupported value: {}", rules["selectPolicy"]));
        }
        for p in list(rules, "/policies") {
            if !matches!(text(p, "/type"), "Pods" | "Percent") || number(p, "/value").is_none_or(|n| n < 1) || number(p, "/periodSeconds").is_none_or(|n| !(1..=1800).contains(&n)) {
                return Err(format!("{at}.policies: Invalid value: type Pods ou Percent, value maior que zero e periodSeconds de 1 a 1800"));
            }
        }
    }
    clear(h);
    Ok(())
}

/// Olhar um campo que falta o cria vazio; estes não ficam.
fn clear(v: &mut Value) {
    if let Value::Object(o) = v {
        o.retain(|_, v| !v.is_null());
        o.values_mut().for_each(clear);
        o.retain(|k, v| k != "behavior" || v.as_object().is_none_or(|b| !b.is_empty()));
    }
}

/// `cpu: 12%/50%`, a coluna do `kubectl get hpa`.
pub fn targets(h: &Value) -> String {
    let one = |m: &Value| {
        let s = source(m)?;
        let now = list(h, "/status/currentMetrics").iter().filter_map(source).find(|n| n["name"] == s["name"] && n["container"] == s["container"]);
        let pick = |v: Option<&Value>, field: &str| v.filter(|v| !v.is_null()).map_or("<unknown>".into(), |v| v.as_str().map_or_else(|| format!("{v}{field}"), String::from));
        let (field, sign) = if s["target"]["type"] == "Utilization" { ("averageUtilization", "%") } else { ("averageValue", "") };
        Some(format!("{}: {}/{}", text(s, "/name"), pick(now.map(|n| &n["current"][field]), sign), pick(s["target"].get(field), sign)))
    };
    let all: Vec<String> = list(h, "/spec/metrics").iter().filter_map(one).collect();
    if all.is_empty() { "<none>".into() } else { all.join(", ") }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pod(id: &str, ready: bool) -> Value {
        json!({"metadata": {"name": id, "uid": id}, "spec": {"containers": [{"name": "c", "resources": {"requests": {"cpu": "100m", "memory": "1Mi"}}}]}, "status": {"phase": "Running", "conditions": [{"type": "Ready", "status": if ready { "True" } else { "False" }}]}})
    }

    fn cpu(share: i64) -> Value {
        json!({"type": "Resource", "resource": {"name": "cpu", "target": {"type": "Utilization", "averageUtilization": share}}})
    }

    fn used(all: &[(&str, u64)]) -> Used {
        all.iter().map(|(p, n)| ((p.to_string(), "c".to_string()), (*n, 2 << 20))).collect()
    }

    #[test]
    fn how_many_are_needed() {
        let two = [pod("a", true), pod("b", true)];
        let ask = |pods: &[Value], u: &[(&str, u64)], m: &Value| measure(m, pods, &used(u), pods.len() as i64).map(|r| r.0);
        assert_eq!(ask(&two, &[("a", 100), ("b", 100)], &cpu(50)), Ok(4));
        assert_eq!(ask(&two, &[("a", 52), ("b", 53)], &cpu(50)), Ok(2));
        assert_eq!(ask(&two, &[("a", 5), ("b", 5)], &cpu(50)), Ok(1));
        // Falta a medida de um: conta como cheio para descer e como vazio para subir.
        assert_eq!(ask(&two, &[("a", 5)], &cpu(50)), Ok(2));
        assert_eq!(ask(&two, &[("a", 150)], &cpu(50)), Ok(3));
        // Um que ainda começa não puxa o número para cima.
        assert_eq!(ask(&[pod("a", true), pod("b", false)], &[("a", 90), ("b", 900)], &cpu(50)), Ok(2));
        assert!(ask(&two, &[], &cpu(50)).is_err());
        let memory = json!({"type": "Resource", "resource": {"name": "memory", "target": {"type": "AverageValue", "averageValue": "1Mi"}}});
        assert_eq!(ask(&two, &[("a", 1), ("b", 1)], &memory), Ok(4));
        let mut naked = pod("a", true);
        naked["spec"]["containers"][0]["resources"] = json!({});
        assert!(ask(&[naked], &[("a", 1)], &cpu(50)).unwrap_err().contains("missing request"));
    }

    #[test]
    fn neither_too_fast_nor_back_and_forth() {
        let fresh = || Past { advice: Vec::new(), moves: Vec::new() };
        let (plain, now) = (json!({"spec": {}}), Instant::now());
        assert_eq!((pace(&plain, &mut fresh(), 2, 20, now), pace(&plain, &mut fresh(), 10, 30, now), pace(&plain, &mut fresh(), 10, 1, now)), (6, 20, 1));
        let mut moved = Past { advice: Vec::new(), moves: vec![(now, 4)] };
        assert_eq!(pace(&plain, &mut moved, 6, 20, now), 6);
        let slow = json!({"spec": {"behavior": {"scaleDown": {"policies": [{"type": "Pods", "value": 1, "periodSeconds": 60}]}, "scaleUp": {"selectPolicy": "Disabled"}}}});
        assert_eq!((pace(&slow, &mut fresh(), 5, 1, now), pace(&slow, &mut fresh(), 5, 9, now)), (4, 5));
        // Descer espera cinco minutos; subir, não.
        let mut past = fresh();
        assert_eq!([settle(&plain, &mut past, 2, 8), settle(&plain, &mut past, 8, 1), settle(&plain, &mut past, 8, 9)], [8, 8, 9]);
    }

    #[test]
    fn what_is_accepted() {
        let mut h = json!({"spec": {"scaleTargetRef": {"kind": "Deployment", "name": "a"}, "maxReplicas": 3}});
        assert_eq!(admit(&mut h), Ok(()));
        assert_eq!((&h["spec"]["minReplicas"], targets(&h)), (&json!(1), "cpu: <unknown>/80%".to_string()));
        assert!(h["spec"].get("behavior").is_none());
        for (field, bad) in [("maxReplicas", json!(0)), ("minReplicas", json!(0)), ("metrics", json!([{"type": "External"}])), ("behavior", json!({"scaleUp": {"policies": [{"type": "x", "value": 1, "periodSeconds": 1}]}}))] {
            let mut wrong = h.clone();
            wrong["spec"][field] = bad;
            assert!(admit(&mut wrong).is_err(), "{field}");
        }
    }
}
