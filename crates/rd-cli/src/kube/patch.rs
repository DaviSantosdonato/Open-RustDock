//! As três formas de mandar só a diferença: a do Kubernetes, que sabe juntar
//! listas pelo nome de cada item, a simples (`merge`) e a passo a passo (`json`).

use serde_json::{json, Map, Value};

/// O campo que diz qual item da lista é qual. `None`: a lista é trocada inteira.
fn key_of(field: &str, item: &Value) -> Option<&'static str> {
    Some(match field {
        "containers" | "initContainers" | "ephemeralContainers" | "env" | "volumes" | "imagePullSecrets" => "name",
        "ports" if item.get("containerPort").is_some() => "containerPort",
        "ports" => "port",
        "volumeMounts" => "mountPath",
        "volumeDevices" => "devicePath",
        "conditions" => "type",
        "hostAliases" => "ip",
        "ownerReferences" => "uid",
        "topologySpreadConstraints" => "topologyKey",
        _ => return None,
    })
}

/// Listas de textos que só crescem.
fn grows(field: &str) -> bool {
    field == "finalizers"
}

/// O jeito do Kubernetes. Com `strategic` desligado, o `merge` simples.
pub fn merge(target: &mut Value, patch: &Value, strategic: bool) {
    let Value::Object(patch) = patch else {
        *target = patch.clone();
        return;
    };
    if strategic && patch.get("$patch").is_some_and(|p| p == "replace") {
        *target = Value::Object(patch.iter().filter(|(k, _)| !k.starts_with('$')).map(|(k, v)| (k.clone(), v.clone())).collect());
        return;
    }
    if !target.is_object() {
        *target = Value::Object(Map::new());
    }
    let Value::Object(target) = target else { return };
    for (field, value) in patch {
        if strategic {
            if let Some(name) = field.strip_prefix("$deleteFromPrimitiveList/") {
                let gone = value.as_array().cloned().unwrap_or_default();
                if let Some(Value::Array(list)) = target.get_mut(name) {
                    list.retain(|v| !gone.contains(v));
                }
                continue;
            }
            if field == "$retainKeys" {
                let kept = value.as_array().cloned().unwrap_or_default();
                target.retain(|k, _| kept.iter().any(|v| v == k));
                continue;
            }
            if field.starts_with('$') {
                continue;
            }
            if let Value::Array(items) = value {
                merge_list(target.entry(field.clone()).or_insert(Value::Null), field, items);
                continue;
            }
        }
        match value {
            Value::Null => drop(target.remove(field)),
            Value::Object(_) => merge(target.entry(field.clone()).or_insert(Value::Null), value, strategic),
            _ => drop(target.insert(field.clone(), value.clone())),
        }
    }
    if strategic {
        for (field, order) in patch.iter().filter_map(|(k, v)| Some((k.strip_prefix("$setElementOrder/")?, v.as_array()?))) {
            if let Some(Value::Array(list)) = target.get_mut(field) {
                let place = |item: &Value| {
                    order.iter().position(|o| match key_of(field, item) {
                        Some(key) => o.get(key) == item.get(key),
                        None => o == item,
                    })
                };
                list.sort_by_key(|item| place(item).unwrap_or(usize::MAX));
            }
        }
    }
}

fn merge_list(target: &mut Value, field: &str, items: &[Value]) {
    let real = |v: &&Value| v.get("$patch").is_none();
    if items.iter().any(|v| v.get("$patch").is_some_and(|p| p == "replace")) {
        *target = items.iter().filter(real).cloned().collect();
        return;
    }
    let mut list = target.as_array().cloned().unwrap_or_default();
    for item in items {
        if grows(field) {
            if !list.contains(item) {
                list.push(item.clone());
            }
            continue;
        }
        let Some(key) = item.as_object().and_then(|_| key_of(field, item)) else {
            *target = Value::Array(items.to_vec());
            return;
        };
        let same = |v: &Value| v.get(key) == item.get(key) && (key != "containerPort" && key != "port" || v.get("protocol").unwrap_or(&json!("TCP")) == item.get("protocol").unwrap_or(&json!("TCP")));
        let at = list.iter().position(same);
        match (at, item.get("$patch").and_then(Value::as_str)) {
            (Some(at), Some("delete")) => drop(list.remove(at)),
            (None, Some("delete")) => {}
            (Some(at), _) => merge(&mut list[at], item, true),
            (None, _) => {
                let mut new = json!({});
                merge(&mut new, item, true);
                list.push(new);
            }
        }
    }
    *target = Value::Array(list);
}

/// JSON Patch (RFC 6902).
pub fn steps(target: &mut Value, steps: &Value) -> Result<(), String> {
    for step in steps.as_array().ok_or("a mudança precisa ser uma lista de passos")? {
        let (op, path) = (step["op"].as_str().unwrap_or(""), step["path"].as_str().unwrap_or(""));
        let lost = || format!("o caminho {path} não existe");
        match op {
            "test" if target.pointer(path) != Some(&step["value"]) => return Err(format!("{path} não tem o valor esperado")),
            "test" => {}
            "add" => add(target, path, step["value"].clone())?,
            "remove" => drop(take(target, path).ok_or_else(lost)?),
            "replace" => *target.pointer_mut(path).ok_or_else(lost)? = step["value"].clone(),
            "copy" | "move" => {
                let from = step["from"].as_str().unwrap_or("");
                let value = if op == "copy" { target.pointer(from).cloned() } else { take(target, from) };
                add(target, path, value.ok_or_else(|| format!("o caminho {from} não existe"))?)?;
            }
            _ => return Err(format!("passo desconhecido: {op}")),
        }
    }
    Ok(())
}

fn split(path: &str) -> (&str, String) {
    let (parent, last) = path.rsplit_once('/').unwrap_or(("", path));
    (parent, last.replace("~1", "/").replace("~0", "~"))
}

fn add(target: &mut Value, path: &str, value: Value) -> Result<(), String> {
    if path.is_empty() {
        *target = value;
        return Ok(());
    }
    let (parent, last) = split(path);
    match target.pointer_mut(parent) {
        Some(Value::Object(map)) => drop(map.insert(last, value)),
        Some(Value::Array(list)) if last == "-" => list.push(value),
        Some(Value::Array(list)) => match last.parse::<usize>() {
            Ok(at) if at <= list.len() => list.insert(at, value),
            _ => return Err(format!("a posição {path} não existe")),
        },
        _ => return Err(format!("o caminho {path} não existe")),
    }
    Ok(())
}

fn take(target: &mut Value, path: &str) -> Option<Value> {
    let (parent, last) = split(path);
    match target.pointer_mut(parent)? {
        Value::Object(map) => map.remove(&last),
        Value::Array(list) => last.parse().ok().filter(|at| *at < list.len()).map(|at| list.remove(at)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_join_by_name() {
        let mut pod = json!({"spec": {"containers": [{"name": "a", "image": "x", "env": [{"name": "E", "value": "1"}]}, {"name": "b", "image": "y"}], "args": [1]}});
        let patch = json!({"spec": {"$setElementOrder/containers": [{"name": "c"}, {"name": "a"}], "containers": [{"name": "a", "image": "z", "env": [{"name": "F", "value": "2"}]}, {"name": "b", "$patch": "delete"}, {"name": "c"}], "args": [2]}});
        merge(&mut pod, &patch, true);
        assert_eq!(pod, json!({"spec": {"containers": [{"name": "c"}, {"name": "a", "image": "z", "env": [{"name": "E", "value": "1"}, {"name": "F", "value": "2"}]}], "args": [2]}}));
    }

    #[test]
    fn same_port_in_two_protocols() {
        let mut s = json!({"ports": [{"port": 53, "protocol": "UDP"}]});
        merge(&mut s, &json!({"ports": [{"port": 53, "protocol": "TCP"}]}), true);
        assert_eq!(s["ports"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn simple_merge_and_steps() {
        let mut v = json!({"a": {"b": 1, "c": [1, 2]}});
        merge(&mut v, &json!({"a": {"b": null, "c": [3]}}), false);
        assert_eq!(v, json!({"a": {"c": [3]}}));
        steps(&mut v, &json!([{"op": "add", "path": "/a/c/-", "value": 4}, {"op": "add", "path": "/a/x~1y", "value": 5}, {"op": "remove", "path": "/a/c/0"}, {"op": "test", "path": "/a/c/0", "value": 4}])).unwrap();
        assert_eq!(v, json!({"a": {"c": [4], "x/y": 5}}));
        assert!(steps(&mut v, &json!([{"op": "remove", "path": "/nada"}])).is_err());
    }
}
