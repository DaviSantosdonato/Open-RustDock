//! `--filter`: escolhe itens de uma lista com as mesmas palavras do Docker.
//! O mesmo nome repetido quer dizer "um ou outro"; nomes diferentes, "e".

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use rd_core::error::{Error, Result};
use rd_core::reference::Reference;
use rd_core::store::ImageSummary;
use serde_json::{json, Value};

use crate::container::{ContainerRecord, Status};
use crate::docker::status_word;
use crate::events::Event;
use crate::network::Network;
use crate::util::parse_when;
use crate::volume::Volume;
use crate::Engine;

#[derive(Clone, Debug, Default)]
pub struct Filters(BTreeMap<String, Vec<String>>);

fn has_label(labels: &BTreeMap<String, String>, wanted: &str) -> bool {
    match wanted.split_once('=') {
        Some((k, v)) => labels.get(k).is_some_and(|have| have == v),
        None => labels.contains_key(wanted),
    }
}

/// `*` e `?`, como nos nomes de arquivo.
fn glob(pattern: &[u8], text: &[u8]) -> bool {
    match pattern.split_first() {
        None => text.is_empty(),
        Some((b'*', rest)) => (0..=text.len()).any(|i| glob(rest, &text[i..])),
        Some((b'?', rest)) => !text.is_empty() && glob(rest, &text[1..]),
        Some((c, rest)) => text.first() == Some(c) && glob(rest, &text[1..]),
    }
}

impl Filters {
    /// De `nome=valor`, como no terminal.
    pub fn from_words(words: &[String]) -> Result<Filters> {
        let mut out = Filters::default();
        for word in words {
            let (name, value) = word.split_once('=').ok_or_else(|| Error::other(format!("filtro inválido: {word} (use nome=valor, como status=running)")))?;
            out.0.entry(name.trim().to_lowercase()).or_default().push(value.trim().into());
        }
        Ok(out)
    }

    /// Do JSON da API: `{"label": ["a"]}` ou `{"label": {"a": true}}`.
    pub fn from_json(text: &str) -> Result<Filters> {
        let mut out = Filters::default();
        if text.is_empty() {
            return Ok(out);
        }
        for (name, values) in serde_json::from_str::<serde_json::Map<String, Value>>(text)? {
            let list = match values {
                Value::Array(list) => list.iter().filter_map(|v| v.as_str().map(String::from)).collect(),
                Value::Object(map) => map.into_iter().filter(|(_, on)| on != &json!(false)).map(|(k, _)| k).collect(),
                _ => Vec::new(),
            };
            out.0.insert(name.to_lowercase(), list);
        }
        Ok(out)
    }

    pub fn only(&self, known: &[&str]) -> Result<()> {
        match self.0.keys().find(|k| !known.contains(&k.as_str())) {
            Some(k) => Err(Error::other(format!("o filtro {k} não existe aqui; use {}", known.join(", ")))),
            None => Ok(()),
        }
    }

    pub fn has(&self, name: &str) -> bool {
        self.0.contains_key(name)
    }

    /// Verdade se ninguém pediu este filtro ou se algum valor serve.
    fn any(&self, name: &str, fits: impl FnMut(&String) -> bool) -> bool {
        self.0.get(name).is_none_or(|values| values.iter().any(fits))
    }

    fn labels(&self, labels: &BTreeMap<String, String>) -> bool {
        // Rótulos são todos de uma vez, e `label!` tira.
        self.0.get("label").is_none_or(|v| v.iter().all(|w| has_label(labels, w))) && !self.0.get("label!").is_some_and(|v| v.iter().any(|w| has_label(labels, w)))
    }

    pub fn times(&self, name: &str) -> Result<Vec<DateTime<Utc>>> {
        self.0.get(name).into_iter().flatten().map(|t| parse_when(t).ok_or_else(|| Error::other(format!("não entendi a data {t}")))).collect()
    }
}

fn date(iso: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(iso).ok().map(|t| t.with_timezone(&Utc))
}

impl Engine {
    /// Os contêineres que combinam, do mais novo ao mais antigo.
    pub fn filter_containers(&self, all: bool, f: &Filters) -> Result<Vec<ContainerRecord>> {
        f.only(&["id", "name", "label", "label!", "status", "exited", "ancestor", "before", "since", "volume", "network", "publish", "expose", "health", "is-task"])?;
        let everyone = self.list_containers(true)?;
        let created = |key: &str| -> Result<Option<String>> {
            f.0.get(key).and_then(|v| v.first()).map(|k| self.get_container(k).map(|c| c.config.created)).transpose()
        };
        let (before, since) = (created("before")?, created("since")?);
        let images: Option<Vec<String>> = f.0.get("ancestor").map(|v| v.iter().filter_map(|k| self.inspect_image(k).ok()?["Id"].as_str().map(|i| i.trim_start_matches("sha256:").to_string())).collect());
        // Pedir um estado já é pedir os parados.
        let all = all || f.has("status") || f.has("exited");
        let port = |c: &ContainerRecord, wanted: &String| {
            let (n, proto) = wanted.split_once('/').unwrap_or((wanted, "tcp"));
            c.config.ports.iter().any(|p| p.protocol == proto && [p.host_port, p.container_port].iter().any(|x| x.to_string() == n))
        };
        let fits = |c: &ContainerRecord| {
            let cfg = &c.config;
            (all || c.state.status.is_active())
                && f.any("id", |v| cfg.id.starts_with(v.as_str()))
                && f.any("name", |v| {
                    let (v, start) = v.trim_start_matches('/').strip_prefix('^').map_or((v.trim_start_matches('/'), false), |v| (v.trim_start_matches('/'), true));
                    match (start, v.strip_suffix('$')) {
                        (true, Some(v)) => cfg.name == v,
                        (true, None) => cfg.name.starts_with(v),
                        (false, Some(v)) => cfg.name.ends_with(v),
                        (false, None) => cfg.name.contains(v),
                    }
                })
                && f.labels(&cfg.labels)
                && f.any("status", |v| status_word(c.state.status) == v)
                && f.any("exited", |v| c.state.status == Status::Exited && c.state.exit_code.is_some_and(|n| n.to_string() == *v))
                && images.as_ref().is_none_or(|ids| ids.contains(&cfg.image_id))
                && before.as_ref().is_none_or(|t| cfg.created < *t)
                && since.as_ref().is_none_or(|t| cfg.created > *t)
                && f.any("volume", |v| cfg.mounts.iter().any(|m| m.source == *v || m.target == *v))
                && f.any("network", |v| cfg.networks().any(|n| n == v || self.get_network(n).is_ok_and(|n| n.id().starts_with(v.as_str()))))
                && f.any("publish", |v| port(c, v))
                && f.any("expose", |v| port(c, v))
                && f.any("health", |v| c.state.health.map_or(v == "none", |h| json!(h) == json!(v)))
                && f.any("is-task", |v| v == "false")
        };
        Ok(everyone.into_iter().filter(fits).collect())
    }

    pub fn filter_images(&self, f: &Filters, name: Option<&str>) -> Result<Vec<ImageSummary>> {
        f.only(&["reference", "label", "label!", "dangling", "before", "since", "until"])?;
        let mut found = self.list_images()?;
        let created = |key: &str| -> Result<Option<DateTime<Utc>>> {
            f.0.get(key).and_then(|v| v.first()).map(|k| self.inspect_image(k)).transpose().map(|v| v.and_then(|v| date(v["Created"].as_str()?)))
        };
        let (before, since, until) = (created("before")?, created("since")?, f.times("until")?);
        let named = |i: &ImageSummary, wanted: &str| {
            let full = format!("{}:{}", i.name, i.tag);
            let same = Reference::parse(wanted).is_ok_and(|r| {
                let tagged = wanted.rsplit('/').next().is_some_and(|last| last.contains(':'));
                r.name() == i.name && (!tagged || r.tag.as_deref() == Some(i.tag.as_str()))
            });
            same || glob(wanted.as_bytes(), full.as_bytes()) || glob(wanted.as_bytes(), i.name.as_bytes())
        };
        found.retain(|i| {
            let time = i.created.as_deref().and_then(date);
            let labels = || i.manifest_digest.parse().ok().and_then(|d| self.store.load_image(&d).ok()).and_then(|(_, c)| c.config.labels).unwrap_or_default();
            let unnamed = i.tag == "<none>" || format!("{}:{}", i.name, i.tag).starts_with(crate::archive::UNNAMED);
            name.is_none_or(|n| named(i, n))
                && f.any("reference", |v| named(i, v))
                && f.any("dangling", |v| unnamed == matches!(v.as_str(), "true" | "1"))
                && (!f.has("label") && !f.has("label!") || f.labels(&labels()))
                && before.is_none_or(|t| time.is_some_and(|c| c < t))
                && since.is_none_or(|t| time.is_some_and(|c| c > t))
                && until.iter().all(|t| time.is_some_and(|c| c < *t))
        });
        Ok(found)
    }

    pub fn filter_networks(&self, f: &Filters) -> Result<Vec<Network>> {
        f.only(&["id", "name", "label", "label!", "driver", "type", "dangling", "scope"])?;
        let usage = self.network_usage()?;
        let mut found = self.list_networks()?;
        found.retain(|n| {
            f.any("id", |v| n.id().starts_with(v.as_str()))
                && f.any("name", |v| n.name.contains(v.trim_start_matches('^').trim_end_matches('$')))
                && f.labels(&n.labels)
                && f.any("driver", |v| n.kind == *v || n.is_bridged() && v == "bridge")
                && f.any("type", |v| (v == "builtin") == n.builtin)
                && f.any("scope", |v| v == "local")
                && f.any("dangling", |v| matches!(v.as_str(), "true" | "1") == (!n.builtin && usage.get(&n.name).copied().unwrap_or(0) == 0))
        });
        Ok(found)
    }

    pub fn filter_secrets(&self, f: &Filters) -> Result<Vec<crate::secret::Secret>> {
        f.only(&["name", "names", "id", "label"])?;
        let mut found = self.list_secrets();
        found.retain(|s| f.any("name", |w| s.name.contains(w.as_str())) && f.any("names", |w| s.name == *w) && f.any("id", |w| s.id.starts_with(w.as_str())) && f.labels(&s.labels));
        Ok(found)
    }

    pub fn filter_volumes(&self, f: &Filters) -> Result<Vec<Volume>> {
        f.only(&["name", "label", "label!", "driver", "dangling", "all"])?;
        let mut found = self.list_volumes()?;
        found.retain(|v| {
            f.any("name", |w| v.name.contains(w.as_str()))
                && f.labels(&v.labels)
                && f.any("driver", |w| w == "local")
                && f.any("dangling", |w| matches!(w.as_str(), "true" | "1") == (v.in_use == 0))
        });
        Ok(found)
    }
}

impl Event {
    pub fn fits(&self, f: &Filters) -> bool {
        let named = |kind: &str| {
            f.any(kind, |v| {
                let name = self.attributes.get("name");
                self.kind == kind && (self.id.trim_start_matches("sha256:").starts_with(v.as_str()) || self.id == *v || name == Some(v)) || kind == "image" && self.kind == "container" && self.attributes.get("image") == Some(v)
            })
        };
        // `event=health_status` pega todos os `health_status: ...`.
        let action = |v: &String| self.action == *v || self.action.split(':').next() == Some(v);
        f.any("type", |v| self.kind == *v) && f.any("event", action) && f.any("action", action) && ["container", "image", "volume", "network"].iter().all(|k| named(k)) && f.labels(&self.attributes)
    }
}

pub const EVENT_FILTERS: &[&str] = &["type", "event", "action", "container", "image", "volume", "network", "label", "label!", "scope", "daemon"];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_both_forms() {
        let f = Filters::from_json(r#"{"label":{"a=1":true,"b":true},"status":["running"]}"#).unwrap();
        let labels = |l: &[(&str, &str)]| f.labels(&l.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect());
        assert!(labels(&[("a", "1"), ("b", "x")]) && !labels(&[("a", "1")]) && !labels(&[("a", "2"), ("b", "")]));
        assert!(f.any("status", |v| v == "running") && f.any("name", |_| false));
        assert!(Filters::from_words(&["sem-igual".into()]).is_err());
        assert!(Filters::from_words(&["nada=1".into()]).unwrap().only(&["name"]).is_err());
    }

    #[test]
    fn wildcards() {
        assert!(glob(b"al*:3.?", b"alpine:3.2") && !glob(b"al*:3.?", b"alpine:3.22") && glob(b"*", b""));
    }
}
