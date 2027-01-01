//! Os campos de cada tipo do Kubernetes 1.36, com o número que cada um tem em
//! protobuf. Serve para ler o que o `kubectl create` manda, para apontar um
//! campo com nome ou valor errado e para o `kubectl explain`.
//!
//! Em `schema.txt`, uma linha por tipo: `número:campo:formato`. No formato, `[`
//! é lista, `{` é mapa e `&` é o que pode faltar; `*` é um tipo cujos campos
//! ficam soltos dentro do outro. Os nomes e números são do projeto Kubernetes
//! (Apache 2.0).

use std::collections::HashMap;
use std::sync::OnceLock;

use serde_json::{json, Map, Value};

use super::{base64, kinds};

struct Field {
    number: u64,
    name: &'static str,
    shape: &'static str,
}

type Types = HashMap<&'static str, Vec<Field>>;

fn types() -> &'static Types {
    static TYPES: OnceLock<Types> = OnceLock::new();
    TYPES.get_or_init(|| {
        let field = |f: &'static str| {
            let mut parts = f.splitn(3, ':');
            Some(Field { number: parts.next()?.parse().ok()?, name: parts.next()?, shape: parts.next()? })
        };
        let line = |l: &'static str| l.split_once(' ').map(|(name, fields)| (name, fields.split(' ').filter_map(field).collect()));
        include_str!("schema.txt").lines().filter_map(line).collect()
    })
}

fn varint(bytes: &mut &[u8]) -> Option<u64> {
    let mut out = 0u64;
    for shift in (0..70).step_by(7) {
        let (first, rest) = bytes.split_first()?;
        *bytes = rest;
        out |= u64::from(first & 0x7f).checked_shl(shift)?;
        if first & 0x80 == 0 {
            return Some(out);
        }
    }
    None
}

/// Um valor como vem no fio.
#[derive(Clone, Copy)]
enum Wire<'a> {
    Number(u64),
    Bytes(&'a [u8]),
}

impl<'a> Wire<'a> {
    fn bytes(self) -> Option<&'a [u8]> {
        if let Wire::Bytes(b) = self { Some(b) } else { None }
    }
}

fn parts(mut bytes: &[u8]) -> Option<Vec<(u64, Wire<'_>)>> {
    let mut out = Vec::new();
    while !bytes.is_empty() {
        let key = varint(&mut bytes)?;
        let mut take = |n: usize| {
            let piece = bytes.get(..n)?;
            bytes = &bytes[n..];
            Some(piece)
        };
        let value = match key & 7 {
            0 => Wire::Number(varint(&mut bytes)?),
            1 => Wire::Number(u64::from_le_bytes(take(8)?.try_into().ok()?)),
            2 => {
                let size = usize::try_from(varint(&mut bytes)?).ok()?;
                let piece = bytes.get(..size)?;
                bytes = &bytes[size..];
                Wire::Bytes(piece)
            }
            5 => Wire::Number(u64::from(u32::from_le_bytes(take(4)?.try_into().ok()?))),
            _ => return None,
        };
        out.push((key >> 3, value));
    }
    Some(out)
}

fn find<'a>(parts: &[(u64, Wire<'a>)], number: u64) -> Option<Wire<'a>> {
    parts.iter().rev().find(|(n, _)| *n == number).map(|(_, v)| *v)
}

fn words(bytes: &[u8]) -> Option<Value> {
    Some(json!(std::str::from_utf8(bytes).ok()?))
}

fn one(shape: &str, wire: Wire, depth: usize) -> Option<Value> {
    Some(match (shape, wire) {
        ("int", Wire::Number(n)) => json!(n as i64),
        ("bool", Wire::Number(n)) => json!(n != 0),
        ("double", Wire::Number(n)) => json!(f64::from_bits(n)),
        ("string", Wire::Bytes(b)) => words(b)?,
        ("bytes", Wire::Bytes(b)) => json!(base64::encode(b)),
        ("quantity", Wire::Bytes(b)) => find(&parts(b)?, 1).map_or(Some(json!("0")), |v| words(v.bytes()?))?,
        ("raw" | "rawext", Wire::Bytes(b)) => find(&parts(b)?, 1).map_or(Some(Value::Null), |v| serde_json::from_slice(v.bytes()?).ok())?,
        ("intstr", Wire::Bytes(b)) => {
            let p = parts(b)?;
            match (find(&p, 1), find(&p, 2), find(&p, 3)) {
                (Some(Wire::Number(1)), _, Some(Wire::Bytes(s))) => words(s)?,
                (_, Some(Wire::Number(n)), _) => json!(n as i64),
                _ => json!(0),
            }
        }
        ("time", Wire::Bytes(b)) => {
            let p = parts(b)?;
            let number = |n| if let Some(Wire::Number(v)) = find(&p, n) { v as i64 } else { 0 };
            let (seconds, nanos) = (number(1), number(2));
            if p.is_empty() {
                return Some(Value::Null);
            }
            let when = chrono::DateTime::from_timestamp(seconds, u32::try_from(nanos).ok()?)?;
            json!(when.format(if nanos == 0 { "%Y-%m-%dT%H:%M:%SZ" } else { "%Y-%m-%dT%H:%M:%S%.6fZ" }).to_string())
        }
        (name, Wire::Bytes(b)) => Value::Object(message(name, b, depth + 1)?),
        _ => return None,
    })
}

/// O que o JSON não escreve quando está vazio.
fn blank(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Bool(b) => !b,
        Value::Number(n) => n.as_f64() == Some(0.0),
        Value::String(s) => s.is_empty(),
        Value::Object(o) => o.is_empty(),
        Value::Array(_) => false,
    }
}

fn message(name: &str, bytes: &[u8], depth: usize) -> Option<Map<String, Value>> {
    // Ninguém escreve um objeto tão fundo; quem tenta quer derrubar a gente.
    let fields = types().get(name).filter(|_| depth < 60)?;
    let mut out = Map::new();
    for (number, wire) in parts(bytes)? {
        // Um campo mais novo que nós: o resto continua valendo.
        let Some(f) = fields.iter().find(|f| f.number == number) else { continue };
        let shape = f.shape.trim_start_matches('&');
        if f.name == "*" {
            out.extend(message(shape, wire.bytes()?, depth + 1)?);
        } else if let Some(shape) = shape.strip_prefix('[') {
            let list = out.entry(f.name).or_insert_with(|| json!([])).as_array_mut()?;
            match wire {
                Wire::Bytes(mut packed) if shape == "int" => {
                    while !packed.is_empty() {
                        list.push(json!(varint(&mut packed)? as i64));
                    }
                }
                _ => list.push(one(shape, wire, depth)?),
            }
        } else if let Some(shape) = shape.strip_prefix('{') {
            let entry = parts(wire.bytes()?)?;
            let key = find(&entry, 1).map_or(Some(""), |k| std::str::from_utf8(k.bytes()?).ok())?;
            // Mapas de listas não têm como vir por este caminho.
            let empty = || if shape == "int" { json!(0) } else { json!("") };
            let value = find(&entry, 2).map_or_else(|| Some(empty()), |v| one(shape, v, depth))?;
            out.entry(f.name).or_insert_with(|| json!({})).as_object_mut()?.insert(key.into(), value);
        } else {
            let value = one(shape, wire, depth)?;
            if !blank(&value) || f.shape.starts_with('&') && !value.is_null() {
                out.insert(f.name.into(), value);
            }
        }
    }
    Some(out)
}

/// Um objeto inteiro, no envelope que o Kubernetes usa.
pub fn decode(bytes: &[u8]) -> Option<Value> {
    let envelope = parts(bytes.strip_prefix(b"k8s\0")?)?;
    let title = parts(find(&envelope, 1)?.bytes()?)?;
    let word = |n| find(&title, n).and_then(|v| std::str::from_utf8(v.bytes()?).ok());
    let kind = word(2)?;
    let mut out = message(kind, find(&envelope, 2).map_or(Some(&[][..]), Wire::bytes)?, 0)?;
    out.insert("kind".into(), json!(kind));
    out.insert("apiVersion".into(), json!(word(1)?));
    Some(Value::Object(out))
}

/// O que há de errado com os campos de um objeto.
#[derive(Default)]
pub struct Wrong {
    /// Nomes que não existem.
    pub unknown: Vec<String>,
    /// Um valor que não serve para o campo.
    pub misfit: Option<String>,
}

pub fn check(kind: &str, object: &Value) -> Wrong {
    let mut wrong = Wrong::default();
    look(kind, object, "", &mut wrong);
    wrong
}

fn field(name: &str, wanted: &str) -> Option<&'static str> {
    let fields = types().get(name)?;
    fields.iter().find_map(|f| if f.name == "*" { field(f.shape.trim_start_matches('&'), wanted) } else { (f.name == wanted).then_some(f.shape) })
}

fn look(shape: &str, v: &Value, at: &str, wrong: &mut Wrong) {
    let shape = shape.trim_start_matches('&');
    let fits = match shape {
        _ if v.is_null() => return,
        "string" | "bytes" | "time" | "duration" => v.is_string(),
        "bool" => v.is_boolean(),
        "int" => v.is_i64() || v.as_f64().is_some_and(|n| n.fract() == 0.0),
        "double" => v.is_number(),
        "quantity" | "intstr" => v.is_string() || v.is_number(),
        "raw" | "rawext" => true,
        _ if shape.starts_with('[') => v.is_array(),
        _ => v.is_object(),
    };
    if !fits {
        let wanted = match shape {
            "int" => "int64",
            s if s.starts_with('[') => "list",
            s if s.starts_with('{') || types().contains_key(s) => "object",
            s => s,
        };
        let came = match v {
            Value::String(_) => "string",
            Value::Number(_) => "number",
            Value::Bool(_) => "bool",
            Value::Array(_) => "array",
            _ => "object",
        };
        wrong.misfit.get_or_insert(format!("json: cannot unmarshal {came} into field {at} of type {wanted}"));
        return;
    }
    if let Some(inner) = shape.strip_prefix('[') {
        v.as_array().into_iter().flatten().enumerate().for_each(|(i, one)| look(inner, one, &format!("{at}[{i}]"), wrong));
    } else if let Some(inner) = shape.strip_prefix('{') {
        v.as_object().into_iter().flatten().for_each(|(k, one)| look(inner, one, &format!("{at}.{k}"), wrong));
    } else if types().contains_key(shape) {
        let whole = kinds::KINDS.iter().any(|k| k.kind == shape);
        for (k, one) in v.as_object().into_iter().flatten() {
            let place = if at.is_empty() { k.clone() } else { format!("{at}.{k}") };
            match field(shape, k) {
                Some(inner) => look(inner, one, &place, wrong),
                None if whole && matches!(k.as_str(), "kind" | "apiVersion") => {}
                None => wrong.unknown.push(format!("unknown field \"{place}\"")),
            }
        }
    }
}

fn title(name: &str) -> String {
    format!("io.k8s.api.{name}")
}

fn shown(shape: &str) -> Value {
    let shape = shape.trim_start_matches('&');
    if let Some(inner) = shape.strip_prefix('[') {
        return json!({"type": "array", "items": shown(inner)});
    }
    if let Some(inner) = shape.strip_prefix('{') {
        return json!({"type": "object", "additionalProperties": shown(inner)});
    }
    match shape {
        "int" => json!({"type": "integer", "format": "int64"}),
        "bool" => json!({"type": "boolean"}),
        "double" => json!({"type": "number", "format": "double"}),
        "string" | "quantity" | "duration" => json!({"type": "string"}),
        "bytes" => json!({"type": "string", "format": "byte"}),
        "time" => json!({"type": "string", "format": "date-time"}),
        "intstr" => json!({"type": "string", "format": "int-or-string"}),
        "raw" | "rawext" => json!({"type": "object"}),
        name => json!({"allOf": [{"$ref": format!("#/components/schemas/{}", title(name))}]}),
    }
}

/// Estes tipos e todos os que aparecem dentro deles, para o OpenAPI.
pub fn describe<'a>(wanted: impl Iterator<Item = &'a kinds::Kind>) -> Value {
    fn add(name: &str, out: &mut Map<String, Value>) {
        if out.contains_key(&title(name)) || !types().contains_key(name) {
            return;
        }
        out.insert(title(name), Value::Null);
        let mut fields = Map::new();
        properties(name, &mut fields, out);
        out.insert(title(name), json!({"type": "object", "properties": fields}));
    }
    fn properties(name: &str, fields: &mut Map<String, Value>, out: &mut Map<String, Value>) {
        for f in &types()[name] {
            let inner = f.shape.trim_start_matches(['&', '[', '{']);
            if f.name == "*" {
                properties(inner, fields, out);
            } else {
                add(inner, out);
                fields.insert(f.name.into(), shown(f.shape));
            }
        }
    }
    let mut out = Map::new();
    for k in wanted {
        if let Some(custom) = k.custom {
            let (title, schema) = super::crd::described(k, custom);
            out.insert(title, schema);
            continue;
        }
        add(k.kind, &mut out);
        let one = &mut out[&title(k.kind)];
        one["properties"]["apiVersion"] = json!({"type": "string"});
        one["properties"]["kind"] = json!({"type": "string"});
        one["x-kubernetes-group-version-kind"] = json!([{"group": k.group, "version": k.version, "kind": k.kind}]);
    }
    Value::Object(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(number: u8, inside: &[u8]) -> Vec<u8> {
        [&[number << 3 | 2, inside.len() as u8][..], inside].concat()
    }

    #[test]
    fn reads_what_kubectl_sends() {
        let meta = [put(1, b"web"), put(8, b"")].concat();
        let port = [put(1, b""), vec![3 << 3, 80], put(4, &[1 << 3, 1, 2 << 3, 0, 3 << 3 | 2, 4, b'h', b't', b't', b'p'])].concat();
        let spec = [put(1, &port), put(2, &[put(1, b"app"), put(2, b"web")].concat()), put(3, b"")].concat();
        let body = [put(1, &meta), put(2, &spec), put(3, b"")].concat();
        let bytes = [&b"k8s\0"[..], &put(1, &[put(1, b"v1"), put(2, b"Service")].concat()), &put(2, &body)].concat();
        assert_eq!(decode(&bytes), Some(json!({"kind": "Service", "apiVersion": "v1", "metadata": {"name": "web"}, "spec": {"ports": [{"port": 80, "targetPort": "http"}], "selector": {"app": "web"}}})));
        assert_eq!((decode(&bytes[..30]), decode(b"k8s\0"), decode(b"{}")), (None, None, None));
    }

    #[test]
    fn keeps_a_zero_somebody_asked_for() {
        let read = |name, bytes: &[u8]| Value::Object(message(name, bytes, 0).unwrap());
        assert_eq!(read("DeploymentSpec", &[1 << 3, 0, 5 << 3, 0]), json!({"replicas": 0}));
        assert_eq!(read("Secret", &put(2, &[put(1, b"a"), put(2, b"oi")].concat())), json!({"data": {"a": "b2k="}}));
        // O tipo do volume fica solto junto com o nome.
        assert_eq!(read("Volume", &[put(1, b"v"), put(2, &put(2, b""))].concat()), json!({"name": "v", "emptyDir": {}}));
    }

    #[test]
    fn finds_what_is_wrong() {
        let pod = json!({"apiVersion": "v1", "kind": "Pod", "metadata": {"name": "a", "labels": {"x": "y"}}, "spec": {"containers": [{"name": "a", "imagem": "b", "resources": {"limits": {"cpu": 1}}}], "volumes": [{"name": "v", "emptyDir": {}}]}});
        let wrong = check("Pod", &pod);
        assert_eq!((wrong.unknown, wrong.misfit), (vec!["unknown field \"spec.containers[0].imagem\"".into()], None));
        assert!(check("Deployment", &json!({"spec": {"replicas": "dois"}})).misfit.unwrap().contains("spec.replicas"));
        assert!(check("StatefulSet", &json!({"spec": {"volumeClaimTemplates": [{"kind": "PersistentVolumeClaim", "metadata": {}}]}})).unknown.is_empty());
    }

    #[test]
    fn every_kind_is_here() {
        assert!(kinds::KINDS.iter().all(|k| types().contains_key(k.kind)));
        let known = ["int", "bool", "double", "string", "bytes", "time", "duration", "quantity", "intstr", "raw", "rawext"];
        assert!(types().values().flatten().all(|f| f.name != "*" || types().contains_key(f.shape.trim_start_matches('&'))));
        assert!(types().values().flatten().map(|f| f.shape.trim_start_matches(['&', '[', '{'])).all(|s| known.contains(&s) || types().contains_key(s)));
        let all = describe(kinds::KINDS.iter().filter(|k| k.kind == "Pod"));
        assert!(all["io.k8s.api.Container"]["properties"]["image"]["type"] == "string" && all["io.k8s.api.Pod"]["x-kubernetes-group-version-kind"][0]["kind"] == "Pod");
    }
}
