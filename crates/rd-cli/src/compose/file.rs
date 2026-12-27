//! Acha os arquivos do projeto e junta todos em um só, já com as variáveis
//! trocadas e cada campo escrito de um jeito único.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use rd_engine::build::is_address;
use serde_json::{json, Map, Value};

use super::model::local;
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
    load_inside(files, dir, vars, &mut Vec::new())
}

/// `open` são os arquivos que estão sendo lidos agora, um incluindo o outro.
fn load_inside(files: &[PathBuf], dir: &Path, vars: &Vars, open: &mut Vec<PathBuf>) -> Result<Value> {
    let mut all = json!({});
    for path in files {
        if open.contains(path) {
            bail!("{} inclui a si mesmo", path.display());
        }
        open.push(path.clone());
        for document in read(path, vars)? {
            let mut document = extend_all(document, path, dir, vars)?;
            let list = document.as_object_mut().and_then(|d| d.remove("include")).unwrap_or_default();
            include(&mut document, list, dir, vars, open).with_context(|| format!("{}: include", path.display()))?;
            merge(&mut all, document, "");
        }
        open.pop();
    }
    Ok(all)
}

/// Junta ao documento os projetos do `include`. Cada um é lido como se
/// estivesse sozinho, na pasta dele e com o `.env` dele; o que este projeto já
/// definiu nas variáveis vale mais.
fn include(document: &mut Value, mut list: Value, dir: &Path, vars: &Vars, open: &mut Vec<PathBuf>) -> Result<()> {
    if list.is_null() {
        return Ok(());
    }
    one_or_many(&mut list);
    for mut item in list.as_array_mut().ok_or_else(|| anyhow!("aqui vai uma lista de arquivos"))?.drain(..) {
        if item.is_string() {
            item = json!({"path": item});
        }
        if let Some(other) = item.as_object().ok_or_else(|| anyhow!("cada item é um arquivo ou um bloco com path:"))?.keys().find(|k| !matches!(k.as_str(), "path" | "project_directory" | "env_file")) {
            bail!("o campo '{other}' não existe; confira a escrita");
        }
        let mut paths = |name: &str| -> Result<Vec<PathBuf>> {
            let Some(value) = item.get_mut(name).filter(|v| !v.is_null()) else { return Ok(Vec::new()) };
            one_or_many(value);
            let text = |v: &Value| match v.as_str() {
                Some(p) if is_address(p) => bail!("só dá para incluir arquivos deste computador: {p}"),
                Some(p) => Ok(local(p, dir)),
                None => bail!("{name}: aqui vai um caminho"),
            };
            value.as_array().into_iter().flatten().map(text).collect()
        };
        let (files, folder, mut env_files) = (paths("path")?, paths("project_directory")?, paths("env_file")?);
        let first = files.first().ok_or_else(|| anyhow!("falta path:"))?;
        let there = folder.into_iter().next().or_else(|| first.parent().map(Path::to_path_buf)).unwrap_or_default();
        if env_files.is_empty() {
            env_files.extend(Some(there.join(".env")).filter(|p| p.is_file()));
        }
        let mut inner = vars.child();
        for file in env_files {
            let text = fs::read_to_string(&file).with_context(|| format!("não deu para ler {}", file.display()))?;
            inner.read_defaults(&text).with_context(|| file.display().to_string())?;
        }
        let mut other = load_inside(&files, &there, &inner, open)?;
        vars.take_missing(&inner);
        for service in other.get_mut("services").and_then(Value::as_object_mut).into_iter().flat_map(Map::values_mut) {
            anchor(service, &there);
        }
        for kind in ["secrets", "configs"] {
            for one in other.get_mut(kind).and_then(Value::as_object_mut).into_iter().flat_map(Map::values_mut) {
                one.get_mut("file").into_iter().for_each(|f| fix(f, &there));
            }
        }
        join(document, other)?;
    }
    Ok(())
}

/// Dois arquivos não podem dizer coisas diferentes da mesma parte.
fn join(document: &mut Value, other: Value) -> Result<()> {
    let (Some(document), Value::Object(other)) = (document.as_object_mut(), other) else { return Ok(()) };
    for (kind, items) in other {
        if matches!(kind.as_str(), "name" | "version") || kind.starts_with("x-") || items.is_null() {
            continue;
        }
        let here = document.entry(kind.clone()).or_insert(Value::Null);
        if here.is_null() {
            *here = items;
            continue;
        }
        let (Some(here), Value::Object(items)) = (here.as_object_mut(), items) else { bail!("{kind}: aqui vai um bloco com nomes") };
        for (name, item) in items {
            if here.get(&name).is_some_and(|known| *known != item) {
                bail!("{kind}.{name} já existe neste projeto com outro conteúdo");
            }
            here.insert(name, item);
        }
    }
    Ok(())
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
        for name in ["args", "labels", "additional_contexts"] {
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
    let fix = |value: &mut Value| fix(value, dir);
    if let Some(build) = service.get_mut("build").and_then(Value::as_object_mut) {
        fix(build.entry("context").or_insert_with(|| ".".into()));
        build.get_mut("additional_contexts").and_then(Value::as_object_mut).into_iter().flat_map(Map::values_mut).for_each(fix);
    }
    if let Some(files) = service.get_mut("label_file") {
        one_or_many(files);
        files.as_array_mut().into_iter().flatten().for_each(fix);
    }
    for rule in service.get_mut("develop").and_then(|d| d.get_mut("watch")).and_then(Value::as_array_mut).into_iter().flatten() {
        rule.get_mut("path").into_iter().for_each(fix);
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
                let (here, rest) = text.split_once(':').unwrap_or((text, ""));
                *text = format!("{}:{rest}", local(here, dir).display()).trim_end_matches(':').into();
            }
        } else if volume["type"] == "bind" {
            fix(&mut volume["source"]);
        }
    }
}

fn fix(value: &mut Value, dir: &Path) {
    if let Value::String(text) = value {
        if !is_address(text) && !text.starts_with("service:") {
            *text = local(text, dir).to_string_lossy().into_owned();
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
    fn includes_other_projects() {
        let dir = folder(&[
            ("c.yaml", "include: [banco/c.yaml, {path: [b.yaml], env_file: b.env}]\nservices:\n  web: {image: w, depends_on: [db]}\n"),
            ("banco/c.yaml", "name: outro\nservices:\n  db: {image: 'db:${V}', build: {dockerfile_inline: FROM x}, volumes: ['./d:/d:ro', 'n:/n'], environment: {SENHA: '${SENHA}'}}\nvolumes: {n: }\nsecrets: {s: {file: s.txt}}\n"),
            ("banco/.env", "V=9\nSENHA=abc\n"),
            ("b.yaml", "services: {b: {image: 'b:${W}'}}\nvolumes: {n: }\n"),
            ("b.env", "W=1\n"),
            ("volta.yaml", "include: volta.yaml\n"),
            ("briga.yaml", "include: [b.yaml]\nservices: {b: {image: outra}}\n"),
        ]);
        let all = load(&[dir.join("c.yaml")], &dir, &Vars::default()).unwrap();
        let db = &all["services"]["db"];
        assert_eq!((db["image"].as_str(), db["environment"]["SENHA"].as_str()), (Some("db:9"), Some("abc")));
        let there = dir.join("banco");
        assert_eq!(db["build"]["context"], there.to_str().unwrap());
        assert_eq!(db["volumes"], json!([format!("{}:/d:ro", there.join("d").display()), "n:/n"]));
        assert_eq!(all["secrets"]["s"]["file"], there.join("s.txt").to_str().unwrap());
        assert_eq!((all["services"]["b"]["image"].as_str(), all.get("name")), (Some("b:1"), None));
        for (file, why) in [("volta.yaml", "a si mesmo"), ("briga.yaml", "services.b já existe")] {
            assert!(format!("{:#}", load(&[dir.join(file)], &dir, &Vars::default()).unwrap_err()).contains(why), "{file}");
        }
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
