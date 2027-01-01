//! O que cada contêiner recebe do pod: pastas, arquivos de configuração,
//! segredos e variáveis.

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};

use serde_json::{json, Value};

use super::store::{leaving, list, name, space, text, uid};
use super::{base64, Cluster};

/// Por que um contêiner não pôde começar: motivo e explicação.
pub struct Trouble(pub &'static str, pub String);

fn wait(why: impl Into<String>) -> Trouble {
    Trouble("ContainerCreating", why.into())
}

fn config(why: impl Into<String>) -> Trouble {
    Trouble("CreateContainerConfigError", why.into())
}

/// O conteúdo de um ConfigMap ou Secret, já em bytes.
fn contents(o: &Value) -> Vec<(String, Vec<u8>)> {
    let secret = o["kind"] == "Secret";
    let plain = o["data"].as_object().into_iter().flatten().map(|(k, v)| {
        let v = v.as_str().unwrap_or("");
        (k.clone(), if secret { base64::decode(v).unwrap_or_default() } else { v.as_bytes().to_vec() })
    });
    plain.chain(o["binaryData"].as_object().into_iter().flatten().map(|(k, v)| (k.clone(), base64::decode(v.as_str().unwrap_or("")).unwrap_or_default()))).collect()
}

/// Só para dentro: nada de `..` nem de caminho absoluto.
fn inside(dir: &Path, path: &str) -> Option<PathBuf> {
    let path = Path::new(path);
    path.components().all(|c| matches!(c, Component::Normal(_) | Component::CurDir)).then(|| dir.join(path))
}

fn write(dir: &Path, path: &str, bytes: &[u8], mode: u32) -> Result<(), Trouble> {
    let to = inside(dir, path).ok_or_else(|| wait(format!("caminho inválido no volume: {path}")))?;
    if std::fs::read(&to).is_ok_and(|old| old == bytes) {
        return Ok(());
    }
    let put = || {
        to.parent().map_or(Ok(()), std::fs::create_dir_all)?;
        std::fs::write(&to, bytes)?;
        std::fs::set_permissions(&to, std::fs::Permissions::from_mode(mode))
    };
    put().map_err(|e| wait(format!("escrever {path}: {e}")))
}

/// Um campo do próprio pod, como `metadata.labels['app']`.
fn field(pod: &Value, path: &str, ip: &str) -> Option<String> {
    if let Some((map, key)) = path.strip_suffix("']").and_then(|p| p.split_once("['")) {
        return Some(pod["metadata"][map.strip_prefix("metadata.")?][key].as_str().unwrap_or("").into());
    }
    Some(match path {
        "metadata.labels" | "metadata.annotations" => pod["metadata"][&path[9..]].as_object().into_iter().flatten().map(|(k, v)| format!("{k}={:?}\n", v.as_str().unwrap_or(""))).collect(),
        "status.podIP" | "status.podIPs" => ip.into(),
        "status.hostIP" | "status.hostIPs" => text(pod, "/status/hostIP").into(),
        _ => pod.pointer(&format!("/{}", path.replace('.', "/")))?.as_str()?.into(),
    })
}

fn resource(pod: &Value, spec: &Value, from: &Value) -> Option<String> {
    let other = text(from, "/containerName");
    let spec = list(pod, "/spec/containers").iter().find(|c| text(c, "/name") == other).unwrap_or(spec);
    let (group, what) = text(from, "/resource").split_once('.')?;
    let value = super::pods::quantity(&spec["resources"][group][what])?;
    let divisor = super::pods::quantity(&from["divisor"]).filter(|d| *d > 0.0).unwrap_or(1.0);
    Some(((value / divisor).ceil() as u64).to_string())
}

fn fill(c: &Cluster, pod: &Value, dir: &Path, kind: &str, source: &Value, usual: u32) -> Result<(), Trouble> {
    let mode = source["defaultMode"].as_u64().map_or(usual, |m| m as u32);
    if kind == "downwardAPI" {
        for item in list(source, "/items") {
            let ip = text(pod, "/status/podIP");
            let value = if item["fieldRef"].is_object() { field(pod, text(item, "/fieldRef/fieldPath"), ip) } else { resource(pod, &Value::Null, &item["resourceFieldRef"]) };
            write(dir, text(item, "/path"), value.unwrap_or_default().as_bytes(), mode)?;
        }
        return Ok(());
    }
    let (type_name, key) = if kind == "secret" { ("Secret", if source["secretName"].is_string() { "/secretName" } else { "/name" }) } else { ("ConfigMap", "/name") };
    let wanted = text(source, key);
    let Some(found) = c.store.get(type_name, space(pod), wanted) else {
        return if source["optional"] == true { Ok(()) } else { Err(wait(format!("MountVolume.SetUp failed: {} \"{wanted}\" not found", type_name.to_ascii_lowercase()))) };
    };
    let all = contents(&found);
    let items = list(source, "/items");
    if items.is_empty() {
        return all.iter().try_for_each(|(k, v)| write(dir, k, v, mode));
    }
    for item in items {
        match all.iter().find(|(k, _)| k == text(item, "/key")) {
            Some((_, bytes)) => write(dir, text(item, "/path"), bytes, item["mode"].as_u64().map_or(mode, |m| m as u32))?,
            None if source["optional"] == true => {}
            None => return Err(wait(format!("references non-existent config key: {}", text(item, "/key")))),
        }
    }
    Ok(())
}

/// A etiqueta que diz de qual pedido é um volume.
pub fn mark(claim: &Value) -> BTreeMap<String, String> {
    [(rd_engine::KUBE_CLAIM.to_string(), format!("{}/{}", space(claim), name(claim)))].into()
}

/// Atualiza as configurações de todos os pods daqui.
pub fn refresh_all(c: &Cluster) {
    for p in c.store.list("Pod", "").iter().filter(|p| c.has(p) && text(p, "/status/phase") == "Running" && !leaving(p)) {
        refresh(c, p);
    }
}

/// Escreve de novo o que mudou em configurações já montadas.
fn refresh(c: &Cluster, pod: &Value) {
    for v in list(pod, "/spec/volumes").iter().filter(|v| ["configMap", "secret", "projected"].iter().any(|k| v[*k].is_object())) {
        let _ = place(c, pod, v);
    }
}

/// Onde fica um volume do pod no computador.
fn place(c: &Cluster, pod: &Value, v: &Value) -> Result<PathBuf, Trouble> {
    let secret = v["secret"].is_object() || v["projected"].is_object();
    let dir = if secret { c.secret_dir(uid(pod)) } else { c.pod_dir(uid(pod)) }.join(text(v, "/name"));
    let new = !dir.exists();
    let make = |mode: u32| {
        if new {
            std::fs::create_dir_all(&dir).and_then(|()| std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode))).map_err(|e| wait(format!("criar {}: {e}", dir.display())))?;
            if let Some(group) = pod["spec"]["securityContext"]["fsGroup"].as_u64() {
                let _ = std::os::unix::fs::chown(&dir, None, Some(group as u32));
            }
        }
        Ok(())
    };
    let kind = v.as_object().into_iter().flatten().map(|(k, _)| k.as_str()).find(|k| *k != "name").unwrap_or("emptyDir");
    let source = &v[kind];
    match kind {
        "emptyDir" => make(0o777)?,
        "configMap" | "secret" | "downwardAPI" => {
            make(0o755)?;
            fill(c, pod, &dir, kind, source, 0o644)?;
        }
        "projected" => {
            make(0o755)?;
            for (kind, one) in list(source, "/sources").iter().flat_map(|s| s.as_object().into_iter().flatten()) {
                if kind == "serviceAccountToken" {
                    write(&dir, text(one, "/path"), key_of(c, pod).as_bytes(), 0o644)?;
                } else if matches!(kind.as_str(), "configMap" | "secret" | "downwardAPI") {
                    fill(c, pod, &dir, kind, one, source["defaultMode"].as_u64().unwrap_or(0o644) as u32)?;
                }
            }
        }
        "hostPath" => {
            let path = PathBuf::from(text(source, "/path"));
            let (want, exists) = (text(source, "/type"), path.exists());
            match want {
                "DirectoryOrCreate" | "" if !exists => std::fs::create_dir_all(&path).map_err(|e| wait(format!("criar {}: {e}", path.display())))?,
                "FileOrCreate" if !exists => std::fs::write(&path, "").map_err(|e| wait(format!("criar {}: {e}", path.display())))?,
                "Directory" if !path.is_dir() => return Err(wait(format!("hostPath type check failed: {} is not a directory", path.display()))),
                "File" if !path.is_file() => return Err(wait(format!("hostPath type check failed: {} is not a file", path.display()))),
                _ => {}
            }
            return Ok(path);
        }
        "persistentVolumeClaim" => {
            let claim = text(source, "/claimName");
            let found = c.store.get("PersistentVolumeClaim", space(pod), claim).ok_or_else(|| wait(format!("persistentvolumeclaim \"{claim}\" not found")))?;
            let volume = text(&found, "/spec/volumeName");
            if found["status"]["phase"] != "Bound" || volume.is_empty() {
                return Err(wait(format!("persistentvolumeclaim \"{claim}\" ainda não está pronto")));
            }
            c.engine.ensure_labeled_volume(Some(volume), false, mark(&found)).map_err(|e| wait(e.to_string()))?;
            return Ok(c.engine.volume_data_dir(volume));
        }
        other => return Err(wait(format!("volumes do tipo {other} ainda não funcionam no Open RustDock"))),
    }
    Ok(dir)
}

/// Onde todo programa do Kubernetes procura a chave para falar com o cluster.
const ACCOUNT: &str = "/var/run/secrets/kubernetes.io/serviceaccount";

fn key_of(c: &Cluster, pod: &Value) -> String {
    let account = Some(text(pod, "/spec/serviceAccountName")).filter(|a| !a.is_empty()).unwrap_or("default");
    super::rbac::token(c, space(pod), account).unwrap_or_default()
}

fn account(c: &Cluster, pod: &Value) -> Result<Option<PathBuf>, Trouble> {
    let wanted = text(pod, "/spec/serviceAccountName");
    let found = c.store.get("ServiceAccount", space(pod), wanted).ok_or_else(|| wait(format!("serviceaccount \"{wanted}\" not found")))?;
    let own = &pod["spec"]["automountServiceAccountToken"];
    if *own == false || own.is_null() && found["automountServiceAccountToken"] == false {
        return Ok(None);
    }
    // Um ponto no nome não repete o de nenhum volume da pessoa.
    let dir = c.secret_dir(uid(pod)).join(".account");
    write(&dir, "token", key_of(c, pod).as_bytes(), 0o644)?;
    write(&dir, "ca.crt", c.authority.as_bytes(), 0o644)?;
    write(&dir, "namespace", space(pod).as_bytes(), 0o644)?;
    Ok(Some(dir))
}

/// As montagens de um contêiner, no formato da API do Docker.
pub fn mounts(c: &Cluster, pod: &Value, spec: &Value) -> Result<Vec<Value>, Trouble> {
    let mut out = Vec::new();
    for m in list(spec, "/volumeMounts") {
        let v = list(pod, "/spec/volumes").iter().find(|v| text(v, "/name") == text(m, "/name")).ok_or_else(|| config(format!("volume {} não existe", text(m, "/name"))))?;
        let mut from = place(c, pod, v)?;
        let sub = text(m, "/subPath");
        if !sub.is_empty() {
            from = inside(&from, sub).ok_or_else(|| config(format!("subPath inválido: {sub}")))?;
            if !from.exists() {
                std::fs::create_dir_all(&from).map_err(|e| wait(format!("criar {}: {e}", from.display())))?;
            }
        }
        // Configuração é sempre só para leitura, como no Kubernetes.
        let fixed = ["configMap", "secret", "projected", "downwardAPI"].iter().any(|k| v[*k].is_object());
        out.push(json!({"Type": "bind", "Source": from.to_string_lossy(), "Target": text(m, "/mountPath"), "ReadOnly": fixed || m["readOnly"] == true}));
    }
    if let Some(dir) = account(c, pod)?.filter(|_| !list(spec, "/volumeMounts").iter().any(|m| text(m, "/mountPath").trim_end_matches('/') == ACCOUNT)) {
        out.push(json!({"Type": "bind", "Source": dir.to_string_lossy(), "Target": ACCOUNT, "ReadOnly": true}));
    }
    Ok(out)
}

/// `$(NOME)` vira o valor; `$$(NOME)` fica como está.
pub fn expand(text: &str, env: &[(String, String)]) -> String {
    let (mut out, mut rest) = (String::new(), text);
    while let Some(at) = rest.find('$') {
        out.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        if let Some(after) = rest.strip_prefix('$') {
            out.push('$');
            rest = after;
        } else if let Some((name, after)) = rest.strip_prefix('(').and_then(|r| r.split_once(')')) {
            match env.iter().rev().find(|(k, _)| k == name) {
                Some((_, v)) => out.push_str(v),
                None => out.push_str(&format!("$({name})")),
            }
            rest = after;
        } else {
            out.push('$');
        }
    }
    out + rest
}

/// Os Services que já existem, no formato antigo do Docker.
fn neighbors(c: &Cluster, ns: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for s in c.store.list("Service", ns) {
        let ip = text(&s, "/spec/clusterIP");
        let Some(port) = s["spec"]["ports"][0]["port"].as_u64().filter(|_| !ip.is_empty() && ip != "None") else { continue };
        let upper = name(&s).to_ascii_uppercase().replace(['-', '.'], "_");
        let protocol = text(&s, "/spec/ports/0/protocol").to_ascii_lowercase();
        out.extend([(format!("{upper}_SERVICE_HOST"), ip.into()), (format!("{upper}_SERVICE_PORT"), port.to_string()), (format!("{upper}_PORT"), format!("{protocol}://{ip}:{port}"))]);
    }
    out
}

pub fn environment(c: &Cluster, pod: &Value, spec: &Value, ip: &str) -> Result<Vec<(String, String)>, Trouble> {
    let mut env = if pod["spec"]["enableServiceLinks"] == false { Vec::new() } else { neighbors(c, space(pod)) };
    env.retain(|(k, _)| !k.starts_with("KUBERNETES_"));
    env.extend([("KUBERNETES_SERVICE_HOST".into(), c.net.api().to_string()), ("KUBERNETES_SERVICE_PORT".into(), "443".into()), ("KUBERNETES_SERVICE_PORT_HTTPS".into(), "443".into())]);
    let get = |kind: &str, source: &Value| -> Result<Option<Value>, Trouble> {
        let wanted = text(source, "/name");
        match c.store.get(kind, space(pod), wanted) {
            None if source["optional"] != true => Err(config(format!("{} \"{wanted}\" not found", kind.to_ascii_lowercase()))),
            found => Ok(found),
        }
    };
    for from in list(spec, "/envFrom") {
        for (field, kind) in [("configMapRef", "ConfigMap"), ("secretRef", "Secret")] {
            if from[field].is_object() {
                for (k, v) in get(kind, &from[field])?.iter().flat_map(contents) {
                    env.push((format!("{}{k}", text(from, "/prefix")), String::from_utf8_lossy(&v).into_owned()));
                }
            }
        }
    }
    for e in list(spec, "/env") {
        let (key, from) = (text(e, "/name").to_string(), &e["valueFrom"]);
        let value = if !from.is_object() {
            // Sem aspas no arquivo, um número chega como número.
            Some(e["value"].as_str().map_or_else(|| if e["value"].is_null() { String::new() } else { e["value"].to_string() }, |v| expand(v, &env)))
        } else if from["fieldRef"].is_object() {
            field(pod, text(from, "/fieldRef/fieldPath"), ip)
        } else if from["resourceFieldRef"].is_object() {
            resource(pod, spec, &from["resourceFieldRef"])
        } else {
            let (kind, source) = if from["secretKeyRef"].is_object() { ("Secret", &from["secretKeyRef"]) } else { ("ConfigMap", &from["configMapKeyRef"]) };
            let wanted = text(source, "/key");
            let found = get(kind, source)?.and_then(|o| contents(&o).into_iter().find(|(k, _)| k == wanted));
            if found.is_none() && source["optional"] != true {
                return Err(config(format!("couldn't find key {wanted} in {kind} {}/{}", space(pod), text(source, "/name"))));
            }
            found.map(|(_, v)| String::from_utf8_lossy(&v).into_owned())
        };
        env.retain(|(k, _)| *k != key || value.is_none());
        env.extend(value.map(|v| (key, v)));
    }
    Ok(env)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variables_inside_text() {
        let env = [("A".to_string(), "1".to_string())];
        assert_eq!(expand("x$(A)$$(A)$(B)$A$", &env), "x1$(A)$(B)$A$");
    }

    #[test]
    fn fields_of_the_pod() {
        let pod = json!({"metadata": {"name": "p", "labels": {"a/b": "c"}}});
        assert_eq!(field(&pod, "metadata.labels['a/b']", "").as_deref(), Some("c"));
        assert_eq!((field(&pod, "metadata.name", "").as_deref(), field(&pod, "status.podIP", "1.2.3.4").as_deref()), (Some("p"), Some("1.2.3.4")));
        assert_eq!(field(&pod, "metadata.labels", "").as_deref(), Some("a/b=\"c\"\n"));
    }

    #[test]
    fn paths_stay_inside() {
        let dir = Path::new("/v");
        assert!(inside(dir, "a/b").is_some() && inside(dir, "../x").is_none() && inside(dir, "/etc").is_none());
    }
}
