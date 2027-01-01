//! CRD: tipos novos de objeto, que outros programas ensinam ao cluster. Cada
//! um traz a descrição dos próprios campos, e é por ela que se completa, se
//! limpa e se confere o que chega.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock, RwLock};

use regex::Regex;
use serde_json::{json, Map, Value};

use super::kinds::Kind;
use super::store::{leaving, list, name, now, text};

pub const CRD: &str = "CustomResourceDefinition";
/// Segura a definição até os objetos dela saírem.
const CLEANUP: &str = "customresourcecleanup.apiextensions.k8s.io";

/// O que um tipo ensinado tem a mais, em uma das versões dele.
#[derive(Debug)]
pub struct Custom {
    pub schema: Value,
    pub columns: Vec<Value>,
    pub singular: String,
    pub list: String,
    pub categories: Vec<String>,
    /// O estado é mudado por um caminho só dele.
    pub status: bool,
    /// Onde ficam as cópias: pedidas, prontas e o seletor.
    pub scale: Option<[String; 3]>,
}

struct Known {
    title: String,
    spec: Value,
    kinds: Vec<&'static Kind>,
}

#[derive(Default)]
struct Registry {
    version: u64,
    known: Vec<Known>,
}

fn registry() -> &'static RwLock<Registry> {
    static ALL: OnceLock<RwLock<Registry>> = OnceLock::new();
    ALL.get_or_init(RwLock::default)
}

/// Os tipos ensinados que são atendidos agora.
pub fn all() -> Vec<&'static Kind> {
    registry().read().unwrap_or_else(|e| e.into_inner()).known.iter().flat_map(|k| k.kinds.iter().copied()).collect()
}

fn leak(text: &str) -> &'static str {
    Box::leak(text.into())
}

/// Um por versão atendida. Ficam na memória até o programa fechar; por isso só
/// são refeitos quando a definição muda.
fn kinds_of(crd: &Value) -> Vec<&'static Kind> {
    let spec = &crd["spec"];
    let (names, words) = (&spec["names"], |at: &str| list(spec, at).iter().filter_map(Value::as_str).collect::<Vec<_>>());
    let (group, title) = (leak(text(spec, "/group")), leak(name(crd)));
    let short: &'static [&'static str] = Box::leak(words("/names/shortNames").into_iter().map(leak).collect());
    let one = |v: &Value| {
        let path = |field: &str| text(v, &format!("/subresources/scale/{field}")).split('.').skip(1).map(|p| format!("/{p}")).collect::<String>();
        let custom = Custom {
            schema: v.pointer("/schema/openAPIV3Schema").cloned().unwrap_or_default(),
            columns: list(v, "/additionalPrinterColumns").to_vec(),
            singular: text(names, "/singular").into(),
            list: text(names, "/listKind").into(),
            categories: words("/names/categories").into_iter().map(String::from).collect(),
            status: v.pointer("/subresources/status").is_some_and(Value::is_object),
            scale: v.pointer("/subresources/scale").filter(|s| s.is_object()).map(|_| ["specReplicasPath", "statusReplicasPath", "labelSelectorPath"].map(path)),
        };
        let kind = Kind {
            id: title, group, version: leak(text(v, "/name")), kind: leak(text(names, "/kind")), plural: leak(text(names, "/plural")), short,
            namespaced: text(spec, "/scope") == "Namespaced", in_all: custom.categories.iter().any(|c| c == "all"), custom: Some(Box::leak(Box::new(custom))),
        };
        &*Box::leak(Box::new(kind))
    };
    let mut out: Vec<&'static Kind> = list(spec, "/versions").iter().filter(|v| v["served"] == true).map(one).collect();
    // A melhor versão primeiro: é ela que o `kubectl` usa.
    out.sort_by_key(|k| std::cmp::Reverse(rank(k.version)));
    out
}

/// `v2` antes de `v1`, antes de `v2beta1`, antes de `v1alpha3`.
fn rank(version: &str) -> (u8, u32, u32) {
    let numbers = |t: &str, word: &str| t.split_once(word).and_then(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?)));
    let Some(rest) = version.strip_prefix('v') else { return (0, 0, 0) };
    if let Ok(n) = rest.parse() {
        return (3, n, 0);
    }
    numbers(rest, "beta").map(|(a, b)| (2, a, b)).or_else(|| numbers(rest, "alpha").map(|(a, b)| (1, a, b))).unwrap_or((0, 0, 0))
}

fn add(known: &mut Vec<Known>, crds: &[Value]) {
    for crd in crds {
        let title = name(crd);
        if known.iter().any(|k| k.title == title && k.spec == crd["spec"]) {
            continue;
        }
        known.retain(|k| k.title != title);
        known.push(Known { title: title.into(), spec: crd["spec"].clone(), kinds: kinds_of(crd) });
    }
}

/// Fica sabendo destas definições, e só delas. `version` é de quando foram
/// lidas: uma lista mais velha que a última não vale.
pub fn learn(version: u64, crds: &[Value], fresh: bool) {
    let mut all = registry().write().unwrap_or_else(|e| e.into_inner());
    if version < all.version && !fresh {
        return;
    }
    all.version = version;
    all.known.retain(|k| crds.iter().any(|c| name(c) == k.title));
    add(&mut all.known, crds);
}

/// Mais estas, sem esquecer as outras.
pub fn learn_more(crds: &[Value]) {
    add(&mut registry().write().unwrap_or_else(|e| e.into_inner()).known, crds);
}

fn no<T>(why: impl Into<String>) -> Result<T, String> {
    Err(why.into())
}

/// Confere e completa uma definição.
pub fn admit(crd: &mut Value, old: Option<&Value>, taken: impl Fn(&str) -> bool) -> Result<(), String> {
    let title = name(crd).to_string();
    let spec = &mut crd["spec"];
    let (group, plural, kind) = (text(spec, "/group").to_string(), text(spec, "/names/plural").to_string(), text(spec, "/names/kind").to_string());
    if title != format!("{plural}.{group}") || !group.contains('.') || plural.is_empty() {
        return no(format!("metadata.name: Invalid value: \"{title}\": must be spec.names.plural+\".\"+spec.group"));
    }
    if taken(&group) {
        return no(format!("spec.group: Invalid value: \"{group}\": este grupo já é do próprio Kubernetes"));
    }
    if kind.is_empty() || !kind.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return no(format!("spec.names.kind: Invalid value: \"{kind}\""));
    }
    if all().iter().any(|k| k.group == group && k.kind == kind && k.id != title) {
        return no(format!("spec.names.kind: Invalid value: \"{kind}\": já há outro tipo com este nome no grupo {group}"));
    }
    if !matches!(text(spec, "/scope"), "Namespaced" | "Cluster") {
        return no("spec.scope: Required value: use Namespaced ou Cluster");
    }
    for (field, usual) in [("singular", kind.to_ascii_lowercase()), ("listKind", format!("{kind}List"))] {
        if text(&spec["names"], &format!("/{field}")).is_empty() {
            spec["names"][field] = json!(usual);
        }
    }
    if spec["preserveUnknownFields"] == true {
        return no("spec.preserveUnknownFields: Invalid value: true: must be false");
    }
    let versions = list(spec, "/versions");
    if versions.iter().filter(|v| v["storage"] == true).count() != 1 {
        return no("spec.versions: Invalid value: must have exactly one version marked as storage version");
    }
    if text(spec, "/conversion/strategy") == "Webhook" && versions.iter().filter(|v| v["served"] == true).count() > 1 {
        return no("spec.conversion.strategy: Unsupported value: \"Webhook\": converter entre versões por um programa de fora ainda não funciona aqui; deixe só uma versão com served: true");
    }
    for (i, v) in versions.iter().enumerate() {
        let (at, title) = (format!("spec.versions[{i}]"), text(v, "/name"));
        if title.is_empty() || !title.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()) || versions[..i].iter().any(|o| text(o, "/name") == title) {
            return no(format!("{at}.name: Invalid value: \"{title}\": use um nome como v1 ou v1beta1, sem repetir"));
        }
        let Some(schema) = v.pointer("/schema/openAPIV3Schema").filter(|s| s.is_object()) else { return no(format!("{at}.schema.openAPIV3Schema: Required value: schemas are required")) };
        if schema["type"] != "object" {
            return no(format!("{at}.schema.openAPIV3Schema.type: Invalid value: {}: must be object at the root", schema["type"]));
        }
        patterns(schema, &format!("{at}.schema.openAPIV3Schema"))?;
    }
    if let Some(old) = old {
        for field in ["group", "scope", "names/plural", "names/kind"] {
            if spec.pointer(&format!("/{field}")) != old["spec"].pointer(&format!("/{field}")) {
                return no(format!("spec.{}: Invalid value: field is immutable", field.replace('/', ".")));
            }
        }
    } else {
        crd["metadata"]["finalizers"] = json!([CLEANUP]);
    }
    Ok(())
}

/// As expressões de conferência precisam funcionar desde já.
fn patterns(schema: &Value, at: &str) -> Result<(), String> {
    if let Some(p) = schema["pattern"].as_str() {
        pattern(p).ok_or_else(|| format!("{at}.pattern: Invalid value: \"{p}\""))?;
    }
    for (field, inner) in schema.as_object().into_iter().flatten() {
        match (field.as_str(), inner) {
            ("properties", Value::Object(all)) => all.iter().try_for_each(|(k, s)| patterns(s, &format!("{at}.properties[{k}]")))?,
            ("allOf" | "anyOf" | "oneOf", Value::Array(all)) => all.iter().try_for_each(|s| patterns(s, &format!("{at}.{field}")))?,
            ("items" | "additionalProperties" | "not", Value::Object(_)) => patterns(inner, &format!("{at}.{field}"))?,
            _ => {}
        }
    }
    Ok(())
}

fn pattern(text: &str) -> Option<Regex> {
    static KNOWN: OnceLock<Mutex<HashMap<String, Option<Regex>>>> = OnceLock::new();
    let mut known = KNOWN.get_or_init(Mutex::default).lock().unwrap_or_else(|e| e.into_inner());
    if known.len() > 2000 {
        known.clear();
    }
    known.entry(text.into()).or_insert_with(|| Regex::new(text).ok()).clone()
}

/// A definição aceita, com o que o `kubectl wait` procura.
pub fn status(crd: &Value) -> Value {
    let condition = |kind: &str, reason: &str, message: &str| {
        let since = list(crd, "/status/conditions").iter().find(|c| c["type"] == kind).map_or_else(|| json!(now()), |c| c["lastTransitionTime"].clone());
        json!({"type": kind, "status": "True", "reason": reason, "message": message, "lastTransitionTime": since})
    };
    let mut stored = list(crd, "/status/storedVersions").to_vec();
    for v in list(crd, "/spec/versions").iter().filter(|v| v["storage"] == true && !stored.contains(&v["name"])).collect::<Vec<_>>() {
        stored.push(v["name"].clone());
    }
    json!({
        "conditions": [condition("NamesAccepted", "NoConflicts", "no conflicts found"), condition("Established", "InitialNamesAccepted", "the initial names have been accepted")],
        "acceptedNames": crd["spec"]["names"], "storedVersions": stored,
    })
}

/// A definição usa regras que não sabemos conferir?
pub fn rules_ignored(schema: &Value) -> bool {
    match schema {
        Value::Object(o) => o.contains_key("x-kubernetes-validations") || o.values().any(rules_ignored),
        Value::Array(a) => a.iter().any(rules_ignored),
        _ => false,
    }
}

/// Apaga o que é de um tipo que está saindo. Diz se já pode sair.
pub fn empty(c: &super::Cluster, crd: &Value) -> bool {
    let all = c.store.list(name(crd), "");
    if let Some(kind) = super::kinds::find(name(crd)) {
        for o in all.iter().filter(|o| !leaving(o)) {
            let _ = super::api::remove(c, kind, super::store::space(o), name(o), &json!({}));
        }
    }
    c.store.list(name(crd), "").is_empty()
}

/// Tira o que a descrição não conhece, completa com os valores de sempre e
/// devolve os nomes desconhecidos.
pub fn settle(schema: &Value, object: &mut Value) -> Vec<String> {
    let mut unknown = Vec::new();
    prune(schema, object, "", true, &mut unknown);
    complete(schema, object);
    unknown
}

fn prune(schema: &Value, v: &mut Value, at: &str, whole: bool, unknown: &mut Vec<String>) {
    match v {
        Value::Array(items) => items.iter_mut().enumerate().for_each(|(i, v)| prune(&schema["items"], v, &format!("{at}[{i}]"), false, unknown)),
        Value::Object(o) => {
            let keeps = schema["x-kubernetes-preserve-unknown-fields"] == true;
            let whole = whole || schema["x-kubernetes-embedded-resource"] == true;
            let more = &schema["additionalProperties"];
            o.retain(|k, v| {
                let place = if at.is_empty() { k.clone() } else { format!("{at}.{k}") };
                if whole && matches!(k.as_str(), "apiVersion" | "kind" | "metadata") {
                    return true;
                }
                if let Some(inner) = schema["properties"].get(k) {
                    prune(inner, v, &place, false, unknown);
                    return true;
                }
                if more.is_object() {
                    prune(more, v, &place, false, unknown);
                    return true;
                }
                if !keeps && *more != true {
                    unknown.push(format!("unknown field \"{place}\""));
                    return false;
                }
                true
            });
        }
        _ => {}
    }
}

fn complete(schema: &Value, v: &mut Value) {
    match v {
        Value::Array(items) => items.iter_mut().for_each(|v| complete(&schema["items"], v)),
        Value::Object(o) => {
            for (k, inner) in schema["properties"].as_object().into_iter().flatten() {
                if let Some(usual) = inner.get("default") {
                    if o.get(k).is_none_or(|v| v.is_null() && inner["nullable"] != true) {
                        o.insert(k.clone(), usual.clone());
                    }
                }
            }
            for (k, v) in o {
                match schema["properties"].get(k) {
                    Some(inner) => complete(inner, v),
                    None if schema["additionalProperties"].is_object() => complete(&schema["additionalProperties"], v),
                    None => {}
                }
            }
        }
        _ => {}
    }
}

/// O primeiro problema de um objeto, no formato do Kubernetes.
pub fn check(schema: &Value, object: &Value) -> Result<(), String> {
    look(schema, object, "")
}

fn size(schema: &Value, field: &str) -> Option<usize> {
    schema[field].as_f64().map(|n| n as usize)
}

fn look(schema: &Value, v: &Value, at: &str) -> Result<(), String> {
    let place = if at.is_empty() { "<root>" } else { at };
    let shown = || if v.is_object() || v.is_array() { "\"object\"".into() } else { v.to_string() };
    let wrong = |why: String| Err(format!("{place}: Invalid value: {}: {place} in body {why}", shown()));
    if v.is_null() && schema["nullable"] == true {
        return Ok(());
    }
    let either = schema["x-kubernetes-int-or-string"] == true;
    let whole = |v: &Value| v.is_i64() || v.is_u64() || v.as_f64().is_some_and(|n| n.fract() == 0.0);
    let fits = match schema["type"].as_str() {
        _ if either => v.is_string() || whole(v),
        Some("object") => v.is_object(),
        Some("array") => v.is_array(),
        Some("string") => v.is_string(),
        Some("boolean") => v.is_boolean(),
        Some("number") => v.is_number(),
        Some("integer") => whole(v),
        _ => true,
    };
    if !fits {
        let wanted = if either { "integer or string" } else { text(schema, "/type") };
        let came = match v {
            Value::Null => "null",
            Value::Bool(_) => "boolean",
            Value::Number(_) => "number",
            Value::String(_) => "string",
            Value::Array(_) => "array",
            Value::Object(_) => "object",
        };
        return wrong(format!("must be of type {wanted}: \"{came}\""));
    }
    if let Some(some) = schema["enum"].as_array().filter(|e| !e.contains(v)) {
        let some: Vec<String> = some.iter().map(Value::to_string).collect();
        return Err(format!("{place}: Unsupported value: {}: supported values: {}", shown(), some.join(", ")));
    }
    if let Some(n) = v.as_f64() {
        if let Some(m) = schema["minimum"].as_f64().filter(|m| n < *m || n == *m && schema["exclusiveMinimum"] == true) {
            return wrong(format!("should be greater than or equal to {m}"));
        }
        if let Some(m) = schema["maximum"].as_f64().filter(|m| n > *m || n == *m && schema["exclusiveMaximum"] == true) {
            return wrong(format!("should be less than or equal to {m}"));
        }
        if let Some(m) = schema["multipleOf"].as_f64().filter(|m| *m > 0.0 && ((n / m) - (n / m).round()).abs() > 1e-9) {
            return wrong(format!("should be a multiple of {m}"));
        }
    }
    if let Some(s) = v.as_str() {
        let n = s.chars().count();
        if let Some(m) = size(schema, "minLength").filter(|m| n < *m) {
            return wrong(format!("should be at least {m} chars long"));
        }
        if let Some(m) = size(schema, "maxLength").filter(|m| n > *m) {
            return wrong(format!("should be at most {m} chars long"));
        }
        if let Some(p) = schema["pattern"].as_str().filter(|p| pattern(p).is_some_and(|r| !r.is_match(s))) {
            return wrong(format!("should match '{p}'"));
        }
        let format = text(schema, "/format");
        let fine = match format {
            "date-time" => chrono::DateTime::parse_from_rfc3339(s).is_ok(),
            "date" => s.parse::<chrono::NaiveDate>().is_ok(),
            "ipv4" => s.parse::<std::net::Ipv4Addr>().is_ok(),
            "ipv6" => s.parse::<std::net::Ipv6Addr>().is_ok(),
            "byte" => super::base64::decode(s).is_some(),
            _ => true,
        };
        if !fine {
            return wrong(format!("must be of type {format}: \"{s}\""));
        }
    }
    if let Some(items) = v.as_array() {
        if let Some(m) = size(schema, "minItems").filter(|m| items.len() < *m) {
            return wrong(format!("should have at least {m} items"));
        }
        if let Some(m) = size(schema, "maxItems").filter(|m| items.len() > *m) {
            return wrong(format!("should have at most {m} items"));
        }
        let keys = list(schema, "/x-kubernetes-list-map-keys");
        let set = schema["uniqueItems"] == true || schema["x-kubernetes-list-type"] == "set";
        let mut seen = std::collections::HashSet::new();
        for (i, one) in items.iter().enumerate() {
            let mark = if keys.is_empty() { one.to_string() } else { keys.iter().map(|k| one[k.as_str().unwrap_or("")].to_string()).collect::<Vec<_>>().join(",") };
            if (set || !keys.is_empty()) && !seen.insert(mark) {
                return Err(format!("{place}[{i}]: Duplicate value"));
            }
            look(&schema["items"], one, &format!("{at}[{i}]"))?;
        }
    }
    if let Some(o) = v.as_object() {
        let inner = |k: &str| if at.is_empty() { k.to_string() } else { format!("{at}.{k}") };
        if let Some(k) = list(schema, "/required").iter().filter_map(Value::as_str).find(|k| !o.contains_key(*k)) {
            return Err(format!("{}: Required value", inner(k)));
        }
        if size(schema, "minProperties").is_some_and(|m| o.len() < m) || size(schema, "maxProperties").is_some_and(|m| o.len() > m) {
            return wrong("has the wrong number of properties".into());
        }
        for (k, one) in o {
            match schema["properties"].get(k) {
                Some(s) => look(s, one, &inner(k))?,
                None if schema["additionalProperties"].is_object() => look(&schema["additionalProperties"], one, &inner(k))?,
                None => {}
            }
        }
    }
    let good = |s: &&Value| look(s, v, at).is_ok();
    list(schema, "/allOf").iter().try_for_each(|s| look(s, v, at))?;
    if let Some(any) = schema["anyOf"].as_array() {
        if !any.iter().any(|s| good(&s)) {
            return wrong("must validate at least one schema (anyOf)".into());
        }
    }
    if let Some(one) = schema["oneOf"].as_array() {
        if one.iter().filter(good).count() != 1 {
            return wrong("must validate one and only one schema (oneOf)".into());
        }
    }
    if schema["not"].is_object() && good(&&schema["not"]) {
        return wrong("must not validate the schema (not)".into());
    }
    Ok(())
}

/// O caminho curto das colunas: `.status.conditions[?(@.type=="Ready")].status`.
pub fn find<'a>(v: &'a Value, path: &str) -> Vec<&'a Value> {
    let (mut found, mut rest) = (vec![v], path.trim().trim_start_matches('{').trim_end_matches('}').trim_start_matches('$'));
    while !rest.is_empty() {
        if let Some(inside) = rest.strip_prefix('[') {
            let Some((step, after)) = close(inside) else { return Vec::new() };
            rest = after;
            let step = step.trim();
            if let Some(filter) = step.strip_prefix("?(@.").and_then(|f| f.strip_suffix(')')) {
                let Some((field, wanted)) = filter.split_once("==") else { return Vec::new() };
                let wanted = wanted.trim().trim_matches(['"', '\'']);
                let same = |v: &&Value| v[field.trim()].as_str().map_or_else(|| v[field.trim()].to_string(), String::from) == wanted;
                found = found.into_iter().flat_map(|v| v.as_array().into_iter().flatten().filter(same)).collect();
            } else if step == "*" {
                found = found.into_iter().flat_map(every).collect();
            } else if let Ok(n) = step.parse::<i64>() {
                let pick = |v: &'a Value| v.as_array().and_then(|a| a.get(usize::try_from(if n < 0 { a.len() as i64 + n } else { n }).ok()?));
                found = found.into_iter().filter_map(pick).collect();
            } else {
                let key = step.trim_matches(['"', '\'']);
                found = found.into_iter().filter_map(|v| v.get(key)).collect();
            }
            continue;
        }
        rest = rest.strip_prefix('.').unwrap_or(rest);
        let (mut key, mut end, mut escaped) = (String::new(), rest.len(), false);
        for (i, c) in rest.char_indices() {
            match c {
                '\\' if !escaped => escaped = true,
                '.' | '[' if !escaped => {
                    end = i;
                    break;
                }
                c => {
                    key.push(c);
                    escaped = false;
                }
            }
        }
        rest = &rest[end..];
        if key == "*" {
            found = found.into_iter().flat_map(every).collect();
        } else if !key.is_empty() {
            found = found.into_iter().filter_map(|v| v.get(&key)).collect();
        } else if end == 0 {
            return Vec::new();
        }
    }
    found
}

fn every(v: &Value) -> Vec<&Value> {
    match v {
        Value::Array(a) => a.iter().collect(),
        Value::Object(o) => o.values().collect(),
        _ => Vec::new(),
    }
}

/// Até o `]` que fecha, sem se confundir com um entre aspas.
fn close(text: &str) -> Option<(&str, &str)> {
    let mut quote = None;
    for (i, c) in text.char_indices() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (None, '"' | '\'') => quote = Some(c),
            (None, ']') => return Some((&text[..i], &text[i + 1..])),
            _ => {}
        }
    }
    None
}

/// Uma linha do `kubectl get`.
pub fn cells(custom: &Custom, o: &Value) -> Vec<Value> {
    let one = |c: &Value| {
        let v = find(o, text(c, "/jsonPath")).first().copied().cloned().unwrap_or_default();
        match (text(c, "/type"), &v) {
            (_, Value::Null) => json!(""),
            ("date", Value::String(s)) => json!(super::tables::age(s)),
            (_, Value::Object(_) | Value::Array(_)) => json!(v.to_string()),
            _ => v,
        }
    };
    let mut out = vec![json!(name(o))];
    out.extend(custom.columns.iter().map(one));
    if custom.columns.is_empty() {
        out.push(json!(super::tables::age(text(o, "/metadata/creationTimestamp"))));
    }
    out
}

/// Como o `kubectl explain` mostra.
pub fn described(kind: &Kind, custom: &Custom) -> (String, Value) {
    let mut schema = custom.schema.clone();
    let fields = schema.as_object_mut().map(|s| s.entry("properties").or_insert_with(|| json!({})));
    if let Some(Value::Object(fields)) = fields {
        let usual: Map<String, Value> = [("apiVersion", "string"), ("kind", "string"), ("metadata", "object")].into_iter().map(|(k, t)| (k.to_string(), json!({"type": t}))).collect();
        for (k, v) in usual {
            fields.entry(k).or_insert(v);
        }
    }
    schema["x-kubernetes-group-version-kind"] = json!([{"group": kind.group, "version": kind.version, "kind": kind.kind}]);
    let group: Vec<&str> = kind.group.rsplit('.').collect();
    (format!("{}.{}.{}", group.join("."), kind.version, kind.kind), schema)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn backup() -> Value {
        json!({"metadata": {"name": "copias.loja.com"}, "spec": {"group": "loja.com", "scope": "Namespaced", "names": {"plural": "copias", "kind": "Copia", "shortNames": ["cp"]}, "versions": [
            {"name": "v1alpha1", "served": true, "storage": false, "schema": {"openAPIV3Schema": {"type": "object"}}},
            {"name": "v1", "served": true, "storage": true, "subresources": {"scale": {"specReplicasPath": ".spec.vezes", "statusReplicasPath": ".status.vezes"}}, "schema": {"openAPIV3Schema": {"type": "object", "required": ["spec"], "properties": {"spec": {"type": "object", "required": ["onde"], "properties": {
                "onde": {"type": "string", "pattern": "^[a-z]+$"}, "vezes": {"type": "integer", "minimum": 1, "maximum": 5, "default": 2}, "modo": {"type": "string", "enum": ["tudo", "pouco"]},
                "porta": {"x-kubernetes-int-or-string": true}, "livre": {"type": "object", "x-kubernetes-preserve-unknown-fields": true}, "nomes": {"type": "object", "additionalProperties": {"type": "integer"}},
                "itens": {"type": "array", "x-kubernetes-list-type": "map", "x-kubernetes-list-map-keys": ["nome"], "items": {"type": "object", "properties": {"nome": {"type": "string"}, "peso": {"type": "number", "default": 1}}}},
            }}}}}},
        ]}})
    }

    #[test]
    fn a_definition_is_checked() {
        let mut ok = backup();
        assert_eq!(admit(&mut ok, None, |_| false), Ok(()));
        assert_eq!((&ok["spec"]["names"]["singular"], &ok["spec"]["names"]["listKind"]), (&json!("copia"), &json!("CopiaList")));
        let kinds = kinds_of(&ok);
        assert_eq!(kinds.iter().map(|k| k.version).collect::<Vec<_>>(), ["v1", "v1alpha1"]);
        assert_eq!(kinds[0].custom.unwrap().scale.as_ref().unwrap()[0], "/spec/vezes");
        let broken = |change: &dyn Fn(&mut Value)| {
            let mut c = backup();
            change(&mut c);
            admit(&mut c, None, |g| g == "apps").is_err()
        };
        assert!(broken(&|c| c["metadata"]["name"] = json!("x.loja.com")) && broken(&|c| c["spec"]["versions"][1]["storage"] = json!(false)));
        assert!(broken(&|c| c["spec"]["versions"][1]["schema"]["openAPIV3Schema"]["properties"]["spec"]["properties"]["onde"]["pattern"] = json!("(")));
        assert!(broken(&|c| c["spec"]["scope"] = json!("Lua")) && broken(&|c| c["spec"]["versions"][0]["schema"] = json!({})));
        let mut moved = backup();
        moved["spec"]["scope"] = json!("Cluster");
        assert!(admit(&mut moved, Some(&ok), |_| false).is_err());
    }

    #[test]
    fn objects_follow_their_definition() {
        let crd = backup();
        let schema = &crd["spec"]["versions"][1]["schema"]["openAPIV3Schema"];
        let mut o = json!({"apiVersion": "loja.com/v1", "kind": "Copia", "metadata": {"name": "a"}, "extra": 1, "spec": {"onde": "nuvem", "errado": 1, "livre": {"x": {"y": 1}}, "nomes": {"a": 1}, "porta": "http", "itens": [{"nome": "a"}, {"nome": "b", "zzz": 1}]}});
        let unknown = settle(schema, &mut o);
        assert_eq!(unknown.len(), 3);
        assert!(unknown.contains(&"unknown field \"spec.itens[1].zzz\"".to_string()));
        assert_eq!((&o["spec"]["vezes"], &o["spec"]["itens"][0]["peso"], &o["spec"]["livre"]["x"]["y"]), (&json!(2), &json!(1), &json!(1)));
        assert_eq!(check(schema, &o), Ok(()));
        for (field, bad) in [("onde", json!("A1")), ("onde", json!(3)), ("vezes", json!(9)), ("vezes", json!(1.5)), ("modo", json!("x")), ("porta", json!(true)), ("nomes", json!({"a": "b"})), ("itens", json!([{"nome": "a"}, {"nome": "a"}]))] {
            let mut wrong = o.clone();
            wrong["spec"][field] = bad.clone();
            assert!(check(schema, &wrong).is_err(), "{field} = {bad}");
        }
        assert!(check(schema, &json!({"spec": {}})).unwrap_err().starts_with("spec.onde: Required value"));
    }

    #[test]
    fn short_paths() {
        let o = json!({"metadata": {"labels": {"a.b/c": "x"}}, "status": {"conditions": [{"type": "Ready", "status": "True"}, {"type": "B", "status": "Não"}], "n": [1, 2]}});
        let at = |p: &str| find(&o, p).into_iter().cloned().collect::<Vec<_>>();
        assert_eq!(at(".status.conditions[?(@.type==\"Ready\")].status"), [json!("True")]);
        assert_eq!((at(".metadata.labels.a\\.b/c"), at(".metadata.labels['a.b/c']")), (vec![json!("x")], vec![json!("x")]));
        assert_eq!((at(".status.n[-1]"), at(".status.n[*]").len(), at(".nada.aqui"), at("[")), (vec![json!(2)], 2, vec![], vec![]));
    }
}
