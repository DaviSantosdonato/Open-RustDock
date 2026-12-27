//! Acha os arquivos do projeto e junta todos em um só, já com as variáveis
//! trocadas e cada campo escrito de um jeito único.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Map, Value};

use super::vars::Vars;
use super::yaml;

const NAMES: [&str; 4] = ["compose.yaml", "compose.yml", "docker-compose.yml", "docker-compose.yaml"];

/// O arquivo desta pasta ou da mais próxima acima dela, com o complemento
/// (`compose.override.yaml`) se houver.
pub fn find(from: &Path) -> Option<Vec<PathBuf>> {
    let main = from.ancestors().find_map(|dir| NAMES.iter().map(|n| dir.join(n)).find(|p| p.is_file()))?;
    let dir = main.parent()?;
    let extra = NAMES.iter().map(|n| dir.join(n.replace(".y", ".override.y"))).find(|p| p.is_file());
    Some([main].into_iter().chain(extra).collect())
}

/// Tudo junto. Caminhos relativos partem de `dir`.
pub fn load(files: &[PathBuf], dir: &Path, vars: &Vars) -> Result<Value> {
    let mut all = json!({});
    for path in files {
        for document in read(path, vars)? {
            merge(&mut all, extend_all(document, path, dir, vars)?, "");
        }
    }
    Ok(all)
}

fn read(path: &Path, vars: &Vars) -> Result<Vec<Value>> {
    let place = || path.display().to_string();
    let text = match path.to_str() {
        Some("-") => std::io::read_to_string(std::io::stdin()),
        _ => fs::read_to_string(path),
    };
    let mut documents = yaml::read(&text.with_context(|| format!("não deu para ler {}", place()))?).with_context(place)?;
    documents.retain(|d| !d.is_null());
    for document in &mut documents {
        if !document.is_object() {
            bail!("{} não é um arquivo do Compose", place());
        }
        vars.fill(document).with_context(place)?;
        if let Some(services) = document.get_mut("services").and_then(Value::as_object_mut) {
            services.values_mut().for_each(tidy);
        }
    }
    Ok(documents)
}

/// Lista e bloco dizem a mesma coisa em vários campos: fica sempre o bloco.
fn tidy(service: &mut Value) {
    let Some(service) = service.as_object_mut() else { return };
    let mut change = |name: &str, change: &dyn Fn(&mut Value)| {
        if let Some(value) = service.get_mut(name) {
            change(value);
        }
    };
    change("build", &|build| {
        if build.is_string() {
            *build = json!({"context": build});
        }
        for name in ["args", "labels"] {
            if let Some(list) = build.get_mut(name) {
                pairs(list, "=");
            }
        }
    });
    change("environment", &|v| pairs(v, "="));
    change("labels", &|v| pairs(v, "="));
    change("depends_on", &|v| names(v, json!({"condition": "service_started"})));
    change("networks", &|v| names(v, Value::Null));
    change("env_file", &one_or_many);
    change("tmpfs", &one_or_many);
}

/// `[A=1, B]` vira `{A: "1", B: null}`.
fn pairs(value: &mut Value, separator: &str) {
    let Value::Array(list) = value else { return };
    let mut map = Map::new();
    for item in list {
        let Value::String(item) = item else { return };
        let (name, value) = item.split_once(separator).map_or((item.as_str(), Value::Null), |(k, v)| (k, v.into()));
        map.insert(name.to_string(), value);
    }
    *value = Value::Object(map);
}

fn names(value: &mut Value, each: Value) {
    if let Value::Array(list) = value {
        if list.iter().all(Value::is_string) {
            *value = list.iter().filter_map(Value::as_str).map(|name| (name.to_string(), each.clone())).collect::<Map<_, _>>().into();
        }
    }
}

fn one_or_many(value: &mut Value) {
    if value.is_string() || value.is_object() {
        *value = json!([value]);
    }
}

/// O que vem depois completa ou troca o que já estava.
fn merge(old: &mut Value, new: Value, name: &str) {
    match (old, new) {
        (_, Value::Null) => {}
        (Value::Object(old), Value::Object(new)) => {
            for (key, value) in new {
                match old.get_mut(&key) {
                    Some(known) if !known.is_null() => merge(known, value, &key),
                    _ => drop(old.insert(key, value)),
                }
            }
        }
        // Um comando novo não se mistura com o anterior.
        (Value::Array(old), Value::Array(new)) if !matches!(name, "command" | "entrypoint" | "test") => {
            for item in new {
                if name == "volumes" {
                    old.retain(|o| target(o) != target(&item));
                }
                if !old.contains(&item) {
                    old.push(item);
                }
            }
        }
        (old, new) => *old = new,
    }
}

/// Onde o volume aparece no contêiner.
fn target(volume: &Value) -> Option<String> {
    match volume {
        Value::String(text) => crate::parse::volume(text).ok().map(|m| m.target),
        other => other["target"].as_str().map(str::to_string),
    }
}

/// Resolve o `extends` de cada serviço.
fn extend_all(mut document: Value, path: &Path, dir: &Path, vars: &Vars) -> Result<Value> {
    let all = document["services"].clone();
    if let Some(services) = document.get_mut("services").and_then(Value::as_object_mut) {
        for (name, service) in services {
            *service = extend(name, &all, path, dir, vars, &mut Vec::new()).with_context(|| path.display().to_string())?;
        }
    }
    Ok(document)
}

fn extend(name: &str, services: &Value, path: &Path, dir: &Path, vars: &Vars, seen: &mut Vec<(PathBuf, String)>) -> Result<Value> {
    let step = (path.to_path_buf(), name.to_string());
    if seen.contains(&step) {
        bail!("o serviço {name} estende a si mesmo");
    }
    seen.push(step);
    let mut service = services.get(name).cloned().ok_or_else(|| anyhow!("o serviço {name} não existe"))?;
    let Some(base) = service.as_object_mut().and_then(|s| s.remove("extends")) else { return Ok(service) };
    let from = base.as_str().or(base["service"].as_str()).ok_or_else(|| anyhow!("services.{name}.extends: diga qual serviço"))?;
    let mut whole = match base["file"].as_str() {
        None => extend(from, services, path, dir, vars, seen)?,
        Some(file) => {
            let file = dir.join(file);
            let there = file.parent().unwrap_or(dir).to_path_buf();
            let other = read(&file, vars)?.into_iter().next().unwrap_or_default();
            let mut base = extend(from, &other["services"], &file, &there, vars, seen)?;
            anchor(&mut base, &there);
            base
        }
    };
    merge(&mut whole, service, "");
    Ok(whole)
}

/// Um serviço que veio de outra pasta continua apontando para os arquivos de lá.
fn anchor(service: &mut Value, dir: &Path) {
    let fix = |value: &mut Value| {
        if let Value::String(text) = value {
            if !text.contains("://") && !text.starts_with('~') {
                *text = dir.join(&*text).to_string_lossy().into_owned();
            }
        }
    };
    if let Some(context) = service.get_mut("build").and_then(|b| b.get_mut("context")) {
        fix(context);
    }
    for file in service.get_mut("env_file").and_then(Value::as_array_mut).into_iter().flatten() {
        match file.get_mut("path") {
            Some(path) => fix(path),
            None => fix(file),
        }
    }
    for volume in service.get_mut("volumes").and_then(Value::as_array_mut).into_iter().flatten() {
        if let Value::String(text) = volume {
            if text.starts_with('.') {
                *text = dir.join(&*text).to_string_lossy().into_owned();
            }
        } else if volume["type"] == "bind" {
            fix(&mut volume["source"]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(files: &[(&str, &str)]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rd-compose-{}", rd_core::store::random_hex(6)));
        for (name, text) in files {
            let path = dir.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        dir
    }

    #[test]
    fn finds_the_nearest_file_and_its_complement() {
        let dir = folder(&[("docker-compose.yml", "{}"), ("docker-compose.override.yml", "{}"), ("a/b/x", "")]);
        let found = find(&dir.join("a/b")).unwrap();
        assert_eq!(found, [dir.join("docker-compose.yml"), dir.join("docker-compose.override.yml")]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn joins_files() {
        let dir = folder(&[
            ("a.yaml", "services:\n  web:\n    command: [a, b]\n    environment: [A=1, B=2]\n    ports: ['80:80']\n    volumes: ['x:/d', '/y']\n    depends_on: [db]\n"),
            ("b.yaml", "services:\n  web:\n    command: [c]\n    environment: {B: 3, C: }\n    ports: ['80:80', '81:81']\n    volumes: ['z:/d:ro']\n  db: {image: x}\n"),
        ]);
        let all = load(&[dir.join("a.yaml"), dir.join("b.yaml")], &dir, &Vars::default()).unwrap();
        assert_eq!(
            all["services"]["web"],
            json!({"command": ["c"], "environment": {"A": "1", "B": 3, "C": null}, "ports": ["80:80", "81:81"],
                "volumes": ["/y", "z:/d:ro"], "depends_on": {"db": {"condition": "service_started"}}})
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn extends_other_services() {
        let dir = folder(&[
            ("c.yaml", "services:\n  web:\n    extends: {service: base, file: outra/c.yaml}\n    environment: [B=2]\n  volta: {extends: volta}\n"),
            ("so.yaml", "services:\n  web:\n    extends: {service: base, file: outra/c.yaml}\n    environment: [B=2]\n"),
            ("outra/c.yaml", "services:\n  base:\n    extends: fundo\n    build: .\n    volumes: ['./d:/d', 'n:/n']\n  fundo: {environment: {A: 1, B: 1}}\n"),
        ]);
        let web = load(&[dir.join("so.yaml")], &dir, &Vars::default()).unwrap()["services"]["web"].clone();
        assert_eq!(web["environment"], json!({"A": 1, "B": "2"}));
        assert!(web["build"]["context"].as_str().unwrap().contains("outra"));
        assert!(web["volumes"][0].as_str().unwrap().contains("outra") && web["volumes"][1] == "n:/n");
        assert!(format!("{:#}", load(&[dir.join("c.yaml")], &dir, &Vars::default()).unwrap_err()).contains("a si mesmo"));
        fs::remove_dir_all(dir).unwrap();
    }
}
