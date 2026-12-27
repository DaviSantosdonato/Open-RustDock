//! Lê YAML para o formato que o resto do Compose usa.

use anyhow::{anyhow, bail, Result};
use serde_json::{Map, Number, Value};
use yaml_rust2::{Yaml, YamlEmitter, YamlLoader};

/// Cada documento do arquivo.
pub fn read(text: &str) -> Result<Vec<Value>> {
    let documents = YamlLoader::load_from_str(text).map_err(|e| {
        let at = e.marker();
        anyhow!("o arquivo não é um YAML válido, linha {}, coluna {}: {}", at.line(), at.col() + 1, e.info())
    })?;
    documents.into_iter().map(value).collect()
}

fn value(yaml: Yaml) -> Result<Value> {
    Ok(match yaml {
        Yaml::Null => Value::Null,
        Yaml::Boolean(b) => Value::Bool(b),
        Yaml::Integer(n) => Value::Number(Number::from(n)),
        // Como está escrito: `3.10` não vira `3.1`.
        Yaml::Real(text) | Yaml::String(text) => Value::String(text),
        Yaml::Array(items) => Value::Array(items.into_iter().map(value).collect::<Result<_>>()?),
        Yaml::Hash(pairs) => {
            let (mut map, mut inherited) = (Map::new(), Vec::new());
            for (key, item) in pairs {
                let item = value(item)?;
                match value(key)? {
                    Value::String(key) if key == "<<" => inherited.push(item),
                    Value::String(key) => drop(map.insert(key, item)),
                    Value::Null => bail!("há um nome vazio no arquivo"),
                    key @ (Value::Bool(_) | Value::Number(_)) => drop(map.insert(key.to_string(), item)),
                    _ => bail!("há uma lista no lugar de um nome"),
                }
            }
            inherited.into_iter().try_for_each(|base| inherit(&mut map, base))?;
            Value::Object(map)
        }
        Yaml::Alias(_) | Yaml::BadValue => bail!("há um valor que o Open RustDock não entende (etiquetas como !reset ainda não funcionam)"),
    })
}

/// `<<: *base`: o que já está escrito vale mais.
fn inherit(map: &mut Map<String, Value>, base: Value) -> Result<()> {
    match base {
        Value::Object(base) => {
            for (k, v) in base {
                map.entry(k).or_insert(v);
            }
        }
        Value::Array(list) => list.into_iter().try_for_each(|b| inherit(map, b))?,
        Value::Null => {}
        _ => bail!("depois de << vem um bloco, como *nome"),
    }
    Ok(())
}

pub fn write(value: &Value) -> String {
    fn yaml(value: &Value) -> Yaml {
        match value {
            Value::Null => Yaml::Null,
            Value::Bool(b) => Yaml::Boolean(*b),
            Value::Number(n) => n.as_i64().map_or_else(|| Yaml::Real(n.to_string()), Yaml::Integer),
            Value::String(s) => Yaml::String(s.clone()),
            Value::Array(list) => Yaml::Array(list.iter().map(yaml).collect()),
            Value::Object(map) => Yaml::Hash(map.iter().map(|(k, v)| (Yaml::String(k.clone()), yaml(v))).collect()),
        }
    }
    let mut out = String::new();
    let _ = YamlEmitter::new(&mut out).dump(&yaml(value));
    out.strip_prefix("---\n").unwrap_or(&out).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn keeps_what_is_written() {
        let text = "x: &base\n  a: 1\n  b: 3.10\ny:\n  <<: *base\n  a: 2\n  portas: [22:22, no, 'sim']\n  1: ~\n";
        assert_eq!(
            read(text).unwrap(),
            [json!({"x": {"a": 1, "b": "3.10"}, "y": {"a": 2, "b": "3.10", "portas": ["22:22", "no", "sim"], "1": null}})]
        );
    }

    #[test]
    fn says_where_the_mistake_is() {
        let error = read("a: 1\n b: 2\n").unwrap_err().to_string();
        assert!(error.contains("linha 2"), "{error}");
        assert!(read("a: 1\na: 2\n").is_err());
    }

    #[test]
    fn writes_what_it_reads() {
        let value = json!({"a": [1, "2", true, null], "b": {"c": "x: y"}});
        assert_eq!(read(&write(&value)).unwrap(), [value]);
    }
}
