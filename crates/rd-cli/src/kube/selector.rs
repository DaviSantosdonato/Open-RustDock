//! Quem é de quem: seletores de etiquetas e de campos.

use serde_json::Value;

/// `matchLabels` e `matchExpressions`, ou o jeito curto dos Services.
pub fn matches(selector: &Value, labels: &Value) -> bool {
    let Some(map) = selector.as_object() else { return false };
    let has = |k: &str, v: &Value| labels.get(k).is_some_and(|l| l == v);
    if !map.contains_key("matchLabels") && !map.contains_key("matchExpressions") {
        return !map.is_empty() && map.iter().all(|(k, v)| has(k, v));
    }
    let simple = selector["matchLabels"].as_object().into_iter().flatten().all(|(k, v)| has(k, v));
    simple
        && selector["matchExpressions"].as_array().into_iter().flatten().all(|e| {
            let label = labels.get(e["key"].as_str().unwrap_or(""));
            let listed = || label.is_some_and(|l| e["values"].as_array().is_some_and(|v| v.contains(l)));
            match e["operator"].as_str().unwrap_or("") {
                "In" => listed(),
                "NotIn" => !listed(),
                "Exists" => label.is_some(),
                "DoesNotExist" => label.is_none(),
                _ => false,
            }
        })
}

/// `app=web,tier!=db,env in (a,b),!velho`
pub fn labels_match(query: &str, labels: &Value) -> bool {
    let (mut parts, mut depth, mut start) = (Vec::new(), 0, 0);
    for (i, c) in query.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(&query[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&query[start..]);
    let value = |k: &str| labels.get(k.trim()).and_then(Value::as_str);
    parts.into_iter().map(str::trim).filter(|p| !p.is_empty()).all(|p| {
        let set = |word: &str| {
            let (key, rest) = p.split_once(word)?;
            let inside = rest.trim().strip_prefix('(')?.strip_suffix(')')?;
            Some(value(key).is_some_and(|v| inside.split(',').any(|i| i.trim() == v)))
        };
        if let Some(found) = set(" notin ") {
            !found
        } else if let Some(found) = set(" in ") {
            found
        } else if let Some((k, v)) = p.split_once("!=") {
            value(k) != Some(v.trim())
        } else if let Some((k, v)) = p.split_once("==").or_else(|| p.split_once('=')) {
            value(k) == Some(v.trim())
        } else if let Some(k) = p.strip_prefix('!') {
            value(k).is_none()
        } else {
            value(p).is_some()
        }
    })
}

/// `metadata.name=x,status.phase!=Running`
pub fn fields_match(query: &str, object: &Value) -> bool {
    query.split(',').filter(|p| !p.is_empty()).all(|p| {
        let (path, wanted, equal) = match p.split_once("!=") {
            Some((k, v)) => (k, v, false),
            None => {
                let (k, v) = p.split_once("==").or_else(|| p.split_once('=')).unwrap_or((p, ""));
                (k, v, true)
            }
        };
        let found = object.pointer(&format!("/{}", path.replace('.', "/")));
        let found = found.map(|v| v.as_str().map_or_else(|| v.to_string(), String::from)).unwrap_or_default();
        (found == wanted) == equal
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn labels() {
        let l = json!({"app": "web", "env": "b"});
        assert!(["app=web", "app==web,env in (a, b)", "app", "!velho", "env notin (c),app!=x", ""].iter().all(|q| labels_match(q, &l)));
        assert!(["app=x", "env in (a)", "!app", "velho"].iter().all(|q| !labels_match(q, &l)));
        assert!(matches(&json!({"matchLabels": {"app": "web"}, "matchExpressions": [{"key": "env", "operator": "In", "values": ["b"]}]}), &l));
        assert!(matches(&json!({"app": "web"}), &l) && !matches(&json!({}), &l) && !matches(&Value::Null, &l));
    }

    #[test]
    fn fields() {
        let o = json!({"metadata": {"name": "a"}, "status": {"phase": "Running"}});
        assert!(fields_match("metadata.name=a,status.phase!=Failed", &o) && !fields_match("metadata.name=b", &o));
    }
}
