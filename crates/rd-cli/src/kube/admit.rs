//! Antes de guardar: completa o que a pessoa não escreveu e recusa o que não
//! tem como funcionar.

use serde_json::{json, Value};

use super::crd;
use super::kinds::{self, Kind};
use super::selector::matches;
use super::store::{list, text};

pub struct Refused(pub String);

fn no(why: impl Into<String>) -> Result<(), Refused> {
    Err(Refused(why.into()))
}

/// Nomes como o DNS aceita, com pontos nos tipos que deixam.
fn valid_name(name: &str) -> bool {
    let fine = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') && !part.starts_with('-') && !part.ends_with('-');
    name.len() <= 253 && name.split('.').all(fine)
}

fn default(v: &mut Value, field: &str, value: Value) {
    if v[field].is_null() {
        v[field] = value;
    }
}

/// Tira os vazios: os que vieram escritos e os que só apareceram porque olhamos.
fn prune(v: &mut Value) {
    match v {
        Value::Object(o) => {
            o.retain(|_, v| !v.is_null());
            o.values_mut().for_each(prune);
        }
        Value::Array(a) => a.iter_mut().for_each(prune),
        _ => {}
    }
}

fn pod(spec: &mut Value, default_restart: &str, promised: &[Value]) -> Result<(), Refused> {
    if list(spec, "/containers").is_empty() {
        return no("spec.containers: Required value: falta pelo menos um contêiner");
    }
    default(spec, "restartPolicy", json!(default_restart));
    default(spec, "terminationGracePeriodSeconds", json!(30));
    default(spec, "dnsPolicy", json!("ClusterFirst"));
    default(spec, "schedulerName", json!("default-scheduler"));
    default(spec, "securityContext", json!({}));
    let restart = text(spec, "/restartPolicy");
    if !matches!(restart, "Always" | "OnFailure" | "Never") {
        return no(format!("spec.restartPolicy: Unsupported value: \"{restart}\": use Always, OnFailure ou Never"));
    }
    let volumes: Vec<String> = list(spec, "/volumes").iter().map(|v| text(v, "/name").to_string()).collect();
    let mut names: Vec<String> = Vec::new();
    for field in ["initContainers", "containers"] {
        for (i, c) in spec[field].as_array_mut().into_iter().flatten().enumerate() {
            let at = format!("spec.{field}[{i}]");
            let (name, image) = (text(c, "/name").to_string(), text(c, "/image").to_string());
            if !valid_name(&name) || name.contains('.') {
                return no(format!("{at}.name: Invalid value: \"{name}\": use letras minúsculas, números e -"));
            }
            if names.contains(&name) {
                return no(format!("{at}.name: Duplicate value: \"{name}\""));
            }
            names.push(name);
            if image.is_empty() {
                return no(format!("{at}.image: Required value: falta a imagem"));
            }
            if let Some(m) = list(c, "/volumeMounts").iter().find(|m| !volumes.iter().any(|v| v == text(m, "/name")) && !promised.iter().any(|p| text(p, "/metadata/name") == text(m, "/name"))) {
                return no(format!("{at}.volumeMounts: Not found: \"{}\"", text(m, "/name")));
            }
            // Sem etiqueta, ou com `latest`, a imagem pode ter mudado.
            let tag = image.rsplit('/').next().unwrap_or("").split_once(':').map_or("latest", |(_, t)| t);
            default(c, "imagePullPolicy", json!(if tag == "latest" && !image.contains('@') { "Always" } else { "IfNotPresent" }));
            default(c, "terminationMessagePath", json!("/dev/termination-log"));
            default(c, "terminationMessagePolicy", json!("File"));
            default(c, "resources", json!({}));
            c["ports"].as_array_mut().into_iter().flatten().for_each(|p| default(p, "protocol", json!("TCP")));
            for probe in ["livenessProbe", "readinessProbe", "startupProbe"] {
                if c[probe].is_object() {
                    for (field, value) in [("timeoutSeconds", 1), ("periodSeconds", 10), ("successThreshold", 1), ("failureThreshold", 3)] {
                        default(&mut c[probe], field, json!(value));
                    }
                }
            }
        }
    }
    for v in spec["volumes"].as_array_mut().into_iter().flatten() {
        if v.as_object().is_some_and(|v| v.len() == 1) {
            v["emptyDir"] = json!({});
        }
        for kind in ["configMap", "secret", "projected"] {
            if v[kind].is_object() {
                default(&mut v[kind], "defaultMode", json!(0o644));
            }
        }
    }
    prune(spec);
    Ok(())
}

fn template(object: &mut Value, restart: &str) -> Result<(), Refused> {
    let labels = object["spec"]["template"]["metadata"]["labels"].clone();
    let selector = &object["spec"]["selector"];
    if selector.as_object().is_none_or(|s| s.is_empty()) {
        return no("spec.selector: Required value: diga com etiquetas quais pods são deste objeto");
    }
    if !matches(selector, &labels) {
        return no("spec.template.metadata.labels: Invalid value: `selector` does not match template `labels`: as etiquetas do modelo precisam bater com o selector");
    }
    // O StatefulSet cria estes volumes para cada pod.
    let promised = list(object, "/spec/volumeClaimTemplates").to_vec();
    pod(&mut object["spec"]["template"]["spec"], restart, &promised)
}

pub fn admit(kind: &Kind, object: &mut Value, old: Option<&Value>) -> Result<(), Refused> {
    let name = text(object, "/metadata/name").to_string();
    let free = kind.group == "rbac.authorization.k8s.io";
    if !free && !valid_name(&name) {
        return no(format!("metadata.name: Invalid value: \"{name}\": use letras minúsculas, números, - e ."));
    }
    if let Some((k, _)) = object["metadata"]["labels"].as_object().into_iter().flatten().find(|(_, v)| !v.is_string()) {
        return no(format!("metadata.labels.{k}: Invalid value: o valor precisa ser um texto, entre aspas"));
    }
    if let Some(custom) = kind.custom {
        crd::settle(&custom.schema, object);
        return crd::check(&custom.schema, object).map_err(Refused);
    }
    if matches!(kind.kind, "Deployment" | "ReplicaSet" | "StatefulSet") {
        default(&mut object["spec"], "replicas", json!(1));
        if object["spec"]["replicas"].as_u64().is_none() {
            return no("spec.replicas: Invalid value: precisa ser zero ou mais");
        }
    }
    if let Some(old) = old.filter(|_| matches!(kind.kind, "Deployment" | "ReplicaSet" | "StatefulSet" | "DaemonSet")) {
        if old["spec"]["selector"] != object["spec"]["selector"] {
            return no("spec.selector: Invalid value: field is immutable: para trocar o selector, apague e crie de novo");
        }
    }
    match kind.kind {
        "Pod" => {
            if let Some(old) = old {
                let mut same = object.clone();
                for field in ["containers", "initContainers"] {
                    for (c, before) in same["spec"][field].as_array_mut().into_iter().flatten().zip(list(old, &format!("/spec/{field}"))) {
                        c["image"] = before["image"].clone();
                    }
                }
                for field in ["activeDeadlineSeconds", "tolerations", "terminationGracePeriodSeconds"] {
                    match old["spec"].get(field) {
                        Some(before) => same["spec"][field] = before.clone(),
                        None => drop(same["spec"].as_object_mut().and_then(|s| s.remove(field))),
                    }
                }
                prune(&mut same);
                if same["spec"] != old["spec"] {
                    let (new, old) = (&same["spec"], &old["spec"]);
                    let names = new.as_object().into_iter().chain(old.as_object()).flat_map(|o| o.keys());
                    let changed = names.filter(|n| new.get(n) != old.get(n)).min().map_or("", String::as_str);
                    return no(format!("spec: Forbidden: pod updates may not change fields other than `spec.containers[*].image`: em um pod pronto só dá para trocar a imagem, e mudou `spec.{changed}`"));
                }
                return Ok(());
            }
            pod(&mut object["spec"], "Always", &[])?;
            default(&mut object["spec"], "enableServiceLinks", json!(true));
            default(&mut object["spec"], "serviceAccountName", json!("default"));
        }
        "Deployment" => {
            template(object, "Always")?;
            let spec = &mut object["spec"];
            default(spec, "strategy", json!({"type": "RollingUpdate"}));
            default(&mut spec["strategy"], "type", json!("RollingUpdate"));
            if spec["strategy"]["type"] == "RollingUpdate" {
                default(&mut spec["strategy"], "rollingUpdate", json!({}));
                default(&mut spec["strategy"]["rollingUpdate"], "maxSurge", json!("25%"));
                default(&mut spec["strategy"]["rollingUpdate"], "maxUnavailable", json!("25%"));
            } else if let Some(strategy) = spec["strategy"].as_object_mut() {
                strategy.remove("rollingUpdate");
            }
            default(spec, "revisionHistoryLimit", json!(10));
            default(spec, "progressDeadlineSeconds", json!(600));
        }
        "ReplicaSet" => template(object, "Always")?,
        "StatefulSet" => {
            template(object, "Always")?;
            default(&mut object["spec"], "podManagementPolicy", json!("OrderedReady"));
            default(&mut object["spec"], "updateStrategy", json!({"type": "RollingUpdate", "rollingUpdate": {"partition": 0}}));
        }
        "DaemonSet" => {
            template(object, "Always")?;
            default(&mut object["spec"], "updateStrategy", json!({"type": "RollingUpdate", "rollingUpdate": {"maxUnavailable": 1}}));
        }
        "Job" => job(object, old.is_none())?,
        "CronJob" => {
            let schedule = text(object, "/spec/schedule");
            if let Err(e) = super::cron::Schedule::parse(schedule) {
                return no(format!("spec.schedule: Invalid value: \"{schedule}\": {e}"));
            }
            let spec = &mut object["spec"];
            for (field, value) in [("concurrencyPolicy", json!("Allow")), ("suspend", json!(false)), ("successfulJobsHistoryLimit", json!(3)), ("failedJobsHistoryLimit", json!(1))] {
                default(spec, field, value);
            }
            pod(&mut spec["jobTemplate"]["spec"]["template"]["spec"], "Never", &[])?;
        }
        "Service" => service(object)?,
        "Secret" => {
            default(object, "type", json!("Opaque"));
            // `stringData` é só um jeito mais fácil de escrever.
            if let Some(Value::Object(plain)) = object.as_object_mut().and_then(|o| o.remove("stringData")) {
                default(object, "data", json!({}));
                for (k, v) in plain {
                    object["data"][k] = json!(super::base64::encode(v.as_str().unwrap_or("").as_bytes()));
                }
            }
            if let Some((k, _)) = object["data"].as_object().into_iter().flatten().find(|(_, v)| v.as_str().and_then(super::base64::decode).is_none()) {
                return no(format!("data[{k}]: Invalid value: não está em base64; use stringData para escrever o texto direto"));
            }
        }
        "PersistentVolumeClaim" => {
            default(&mut object["spec"], "volumeMode", json!("Filesystem"));
            default(&mut object["spec"], "accessModes", json!(["ReadWriteOnce"]));
            default(&mut object["spec"], "storageClassName", json!("local"));
            if old.is_none() {
                object["metadata"]["finalizers"] = json!(["kubernetes.io/pvc-protection"]);
            }
        }
        "Namespace" => {
            object["metadata"]["labels"]["kubernetes.io/metadata.name"] = json!(name);
            default(object, "status", json!({"phase": "Active"}));
            default(object, "spec", json!({"finalizers": ["kubernetes"]}));
        }
        "Ingress" => ingress(object)?,
        "HorizontalPodAutoscaler" => super::hpa::admit(object).map_err(Refused)?,
        crd::CRD => crd::admit(object, old, |group| kinds::KINDS.iter().any(|k| k.group == group) || group == "metrics.k8s.io").map_err(Refused)?,
        "IngressClass" => {
            if text(object, "/spec/controller").is_empty() {
                return no("spec.controller: Required value: falta dizer quem cuida desta classe");
            }
        }
        "NetworkPolicy" => policy(object)?,
        _ => {}
    }
    Ok(())
}

/// Para onde um Ingress manda: sempre a porta de um Service.
fn backend(at: &str, b: &Value) -> Result<(), Refused> {
    if b["resource"].is_object() {
        return no(format!("{at}.resource: Forbidden: aqui um Ingress só manda para um Service"));
    }
    if text(b, "/service/name").is_empty() {
        return no(format!("{at}.service.name: Required value: falta o nome do Service"));
    }
    let (number, name) = (b.pointer("/service/port/number").filter(|n| !n.is_null() && **n != 0), text(b, "/service/port/name"));
    if number.is_some() != name.is_empty() {
        return no(format!("{at}.service.port: Required value: diga o número ou o nome da porta, um dos dois"));
    }
    if number.is_some_and(|n| n.as_u64().is_none_or(|n| n > 65535)) {
        return no(format!("{at}.service.port.number: Invalid value: must be between 1 and 65535, inclusive"));
    }
    Ok(())
}

fn site(name: &str) -> bool {
    valid_name(name.strip_prefix("*.").unwrap_or(name)) && name.parse::<std::net::IpAddr>().is_err()
}

fn ingress(object: &Value) -> Result<(), Refused> {
    let spec = &object["spec"];
    if list(spec, "/rules").is_empty() && !spec["defaultBackend"].is_object() {
        return no("spec: Invalid value: either `defaultBackend` or `rules` must be specified");
    }
    if spec["defaultBackend"].is_object() {
        backend("spec.defaultBackend", &spec["defaultBackend"])?;
    }
    for (i, r) in list(spec, "/rules").iter().enumerate() {
        let host = text(r, "/host");
        if !host.is_empty() && !site(host) {
            return no(format!("spec.rules[{i}].host: Invalid value: \"{host}\": use um nome como loja.exemplo.com ou *.exemplo.com, sem porta"));
        }
        for (j, p) in list(r, "/http/paths").iter().enumerate() {
            let (at, path, kind) = (format!("spec.rules[{i}].http.paths[{j}]"), text(p, "/path"), text(p, "/pathType"));
            if !matches!(kind, "Exact" | "Prefix" | "ImplementationSpecific") {
                return no(format!("{at}.pathType: Required value: pathType must be specified: Exact, Prefix ou ImplementationSpecific"));
            }
            if !path.starts_with('/') && !(path.is_empty() && kind == "ImplementationSpecific") {
                return no(format!("{at}.path: Invalid value: \"{path}\": must be an absolute path"));
            }
            backend(&format!("{at}.backend"), &p["backend"])?;
        }
    }
    for (i, t) in list(spec, "/tls").iter().enumerate() {
        if let Some(h) = list(t, "/hosts").iter().filter_map(Value::as_str).find(|h| !site(h)) {
            return no(format!("spec.tls[{i}].hosts: Invalid value: \"{h}\""));
        }
    }
    Ok(())
}

/// Uma regra de rede mal escrita não pode ser ignorada: quem a escreveu
/// acharia que está protegido.
fn policy(object: &mut Value) -> Result<(), Refused> {
    use super::policy::zone;
    let spec = &mut object["spec"];
    default(spec, "podSelector", json!({}));
    if list(spec, "/policyTypes").is_empty() {
        spec["policyTypes"] = if list(spec, "/egress").is_empty() { json!(["Ingress"]) } else { json!(["Ingress", "Egress"]) };
    }
    if let Some(t) = list(spec, "/policyTypes").iter().find(|t| *t != "Ingress" && *t != "Egress") {
        return no(format!("spec.policyTypes: Unsupported value: {t}: supported values: \"Egress\", \"Ingress\""));
    }
    selector("spec.podSelector", &spec["podSelector"])?;
    for (side, way) in [("ingress", "from"), ("egress", "to")] {
        for (i, rule) in spec[side].as_array_mut().into_iter().flatten().enumerate() {
            for (j, p) in rule["ports"].as_array_mut().into_iter().flatten().enumerate() {
                let at = format!("spec.{side}[{i}].ports[{j}]");
                default(p, "protocol", json!("TCP"));
                if !matches!(text(p, "/protocol"), "TCP" | "UDP" | "SCTP") {
                    return no(format!("{at}.protocol: Unsupported value: {}", p["protocol"]));
                }
                let (first, last) = (p["port"].as_u64(), p["endPort"].as_u64());
                if p["port"].is_number() && !first.is_some_and(|n| (1..=65535).contains(&n)) {
                    return no(format!("{at}.port: Invalid value: {}: must be between 1 and 65535, inclusive", p["port"]));
                }
                if !p["endPort"].is_null() && !matches!((first, last), (Some(a), Some(b)) if a <= b && b <= 65535) {
                    return no(format!("{at}.endPort: Invalid value: {}: precisa de uma porta com número, e não pode ser menor que ela", p["endPort"]));
                }
            }
            for (j, peer) in list(rule, &format!("/{way}")).iter().enumerate() {
                let at = format!("spec.{side}[{i}].{way}[{j}]");
                let (block, chosen) = (peer["ipBlock"].is_object(), peer["podSelector"].is_object() || peer["namespaceSelector"].is_object());
                if block == chosen {
                    return no(format!("{at}: Required value: diga podSelector e namespaceSelector, ou só ipBlock"));
                }
                for field in ["podSelector", "namespaceSelector"] {
                    selector(&format!("{at}.{field}"), &peer[field])?;
                }
                let all = block.then(|| &peer["ipBlock"]["cidr"]).into_iter().chain(list(peer, "/ipBlock/except"));
                if let Some(bad) = all.into_iter().find(|c| c.as_str().and_then(zone).is_none()) {
                    return no(format!("{at}.ipBlock: Invalid value: {bad}: use uma faixa IPv4, como 10.0.0.0/8 (o cluster não usa IPv6)"));
                }
            }
            if let Some(rule) = rule.as_object_mut() {
                rule.retain(|_, v| !v.is_null());
            }
        }
    }
    if let Some(spec) = spec.as_object_mut() {
        spec.retain(|_, v| !v.is_null());
    }
    Ok(())
}

fn selector(at: &str, s: &Value) -> Result<(), Refused> {
    for (i, e) in list(s, "/matchExpressions").iter().enumerate() {
        let empty = list(e, "/values").is_empty();
        let fine = match text(e, "/operator") {
            "In" | "NotIn" => !empty,
            "Exists" | "DoesNotExist" => empty,
            _ => false,
        };
        if !fine || text(e, "/key").is_empty() {
            return no(format!("{at}.matchExpressions[{i}]: Invalid value: use In ou NotIn com valores, ou Exists e DoesNotExist sem"));
        }
    }
    Ok(())
}

fn job(object: &mut Value, new: bool) -> Result<(), Refused> {
    let name = text(object, "/metadata/name").to_string();
    let spec = &mut object["spec"];
    for (field, value) in [("parallelism", json!(1)), ("backoffLimit", json!(6)), ("completionMode", json!("NonIndexed")), ("suspend", json!(false))] {
        default(spec, field, value);
    }
    if spec["completions"].is_null() && spec["parallelism"] == 1 {
        spec["completions"] = json!(1);
    }
    if let Some(spec) = spec.as_object_mut() {
        spec.retain(|_, v| !v.is_null());
    }
    if new {
        // Dois trabalhos com o mesmo nome, um depois do outro, não se confundem.
        let mark = super::store::new_uid();
        if spec["selector"].is_null() {
            spec["selector"] = json!({"matchLabels": {"batch.kubernetes.io/controller-uid": mark}});
            let labels = &mut spec["template"]["metadata"]["labels"];
            for (k, v) in [("batch.kubernetes.io/controller-uid", &mark), ("batch.kubernetes.io/job-name", &name), ("job-name", &name)] {
                labels[k] = json!(v);
            }
        }
    }
    let restart = text(spec, "/template/spec/restartPolicy");
    if !matches!(restart, "OnFailure" | "Never") {
        return no("spec.template.spec.restartPolicy: Required value: valid values: \"OnFailure\", \"Never\"");
    }
    template(object, "Never")
}

fn service(object: &mut Value) -> Result<(), Refused> {
    let spec = &mut object["spec"];
    default(spec, "type", json!("ClusterIP"));
    default(spec, "sessionAffinity", json!("None"));
    default(spec, "internalTrafficPolicy", json!("Cluster"));
    let kind = text(spec, "/type").to_string();
    if !matches!(kind.as_str(), "ClusterIP" | "NodePort" | "LoadBalancer" | "ExternalName") {
        return no(format!("spec.type: Unsupported value: \"{kind}\""));
    }
    if kind == "ExternalName" {
        return Ok(());
    }
    let several = list(spec, "/ports").len() > 1;
    if list(spec, "/ports").is_empty() && text(spec, "/clusterIP") != "None" {
        return no("spec.ports: Required value: falta a porta");
    }
    for (i, p) in spec["ports"].as_array_mut().into_iter().flatten().enumerate() {
        if p["port"].as_u64().is_none_or(|n| n == 0 || n > 65535) {
            return no(format!("spec.ports[{i}].port: Invalid value: precisa ser um número de 1 a 65535"));
        }
        if several && text(p, "/name").is_empty() {
            return no(format!("spec.ports[{i}].name: Required value: com mais de uma porta, cada uma precisa de nome"));
        }
        default(p, "protocol", json!("TCP"));
        let port = p["port"].clone();
        default(p, "targetPort", port);
        if matches!(kind.as_str(), "ClusterIP") {
            p.as_object_mut().and_then(|p| p.remove("nodePort"));
        } else if p["nodePort"].as_u64().is_some_and(|n| !(30000..32768).contains(&n)) {
            return no(format!("spec.ports[{i}].nodePort: Invalid value: provided port is not in the valid range. The range of valid ports is 30000-32767"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::kinds::of;
    use super::*;

    fn refused(kind: &str, mut object: Value) -> String {
        admit(of(kind), &mut object, None).err().map(|r| r.0).unwrap_or_default()
    }

    #[test]
    fn a_pod_only_changes_its_image() {
        let mut pod = json!({"metadata": {"name": "a"}, "spec": {"containers": [{"name": "c", "image": "x"}]}});
        assert!(admit(of("Pod"), &mut pod, None).is_ok());
        let old = pod.clone();
        assert!(admit(of("Pod"), &mut pod, Some(&old)).is_ok());
        pod["spec"]["containers"][0]["image"] = json!("y");
        assert!(admit(of("Pod"), &mut pod, Some(&old)).is_ok());
        pod["spec"]["hostNetwork"] = json!(true);
        assert!(admit(of("Pod"), &mut pod, Some(&old)).is_err_and(|r| r.0.contains("`spec.hostNetwork`")));
    }

    #[test]
    fn fills_and_refuses() {
        let mut d = json!({"metadata": {"name": "web"}, "spec": {"selector": {"matchLabels": {"a": "b"}}, "template": {"metadata": {"labels": {"a": "b"}}, "spec": {"containers": [{"name": "c", "image": "nginx:1"}]}}}});
        assert!(admit(of("Deployment"), &mut d, None).is_ok());
        assert_eq!((&d["spec"]["replicas"], &d["spec"]["strategy"]["rollingUpdate"]["maxSurge"]), (&json!(1), &json!("25%")));
        assert_eq!(d["spec"]["template"]["spec"]["containers"][0]["imagePullPolicy"], "IfNotPresent");
        d["spec"]["selector"] = json!({"matchLabels": {"a": "c"}});
        assert!(refused("Deployment", d).contains("does not match"));
        assert!(refused("Pod", json!({"metadata": {"name": "A"}})).contains("metadata.name"));
        assert!(refused("Pod", json!({"metadata": {"name": "a"}, "spec": {"containers": [{"name": "c", "image": "x", "volumeMounts": [{"name": "v"}]}]}})).contains("Not found"));
        let mounts = json!([{"name": "dados", "mountPath": "/d"}]);
        let set = json!({"metadata": {"name": "s"}, "spec": {"selector": {"matchLabels": {"a": "b"}}, "volumeClaimTemplates": [{"metadata": {"name": "dados"}, "spec": {}}], "template": {"metadata": {"labels": {"a": "b"}}, "spec": {"containers": [{"name": "c", "image": "x", "volumeMounts": mounts}]}}}});
        assert_eq!(refused("StatefulSet", set), "");
        assert!(refused("Service", json!({"metadata": {"name": "s"}, "spec": {"ports": [{"port": 1}, {"port": 2}]}})).contains("name"));
    }

    #[test]
    fn typos_are_found() {
        let d = json!({"metadata": {}, "spec": {"replica": 1, "template": {"spec": {"containers": [{"name": "c", "imagem": "x"}]}}}});
        assert_eq!(super::super::schema::check("Deployment", &d).unknown, ["unknown field \"spec.replica\"", "unknown field \"spec.template.spec.containers[0].imagem\""]);
    }

    #[test]
    fn secrets_become_base64() {
        let mut s = json!({"metadata": {"name": "s"}, "stringData": {"senha": "abc"}});
        assert!(admit(of("Secret"), &mut s, None).is_ok());
        assert_eq!((&s["data"]["senha"], s.get("stringData")), (&json!("YWJj"), None));
    }
}
