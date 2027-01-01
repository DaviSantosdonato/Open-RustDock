//! O que aconteceu no motor, uma linha por fato em `events.jsonl`. Cada
//! comando é um processo separado, por isso o recado fica em um arquivo.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::time::Duration;

use chrono::{DateTime, SecondsFormat, Utc};
use rd_core::error::Result;
use serde::{Deserialize, Serialize};

use crate::container::ContainerRecord;
use crate::container::Tail;
use crate::Engine;

const MAX: u64 = 4 * 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Event {
    pub time: DateTime<Utc>,
    /// `container`, `image`, `volume` ou `network`.
    pub kind: String,
    /// `start`, `die`, `pull`... os mesmos nomes do Docker.
    pub action: String,
    pub id: String,
    #[serde(default)]
    pub attributes: BTreeMap<String, String>,
}

impl Engine {
    /// Anota. Não conseguir anotar nunca atrapalha o que foi feito.
    pub(crate) fn event(&self, kind: &str, action: &str, id: &str, mut attributes: BTreeMap<String, String>) {
        // As imagens não têm etiqueta de dono: quem mexeu é que diz.
        if kind == "image" {
            self.sign(&mut attributes);
        }
        let event = Event { time: Utc::now(), kind: kind.into(), action: action.into(), id: id.into(), attributes };
        let path = self.store.root().join("events.jsonl");
        if fs::metadata(&path).is_ok_and(|m| m.len() > MAX) {
            let _ = fs::rename(&path, path.with_extension("jsonl.1"));
        }
        let Ok(mut line) = serde_json::to_vec(&event) else { return };
        line.push(b'\n');
        // Uma escrita só, no fim do arquivo: linhas de processos diferentes não
        // se misturam.
        let _ = OpenOptions::new().create(true).append(true).open(&path).and_then(|mut f| f.write_all(&line));
    }

    pub(crate) fn container_event(&self, rec: &ContainerRecord, action: &str, more: &[(&str, String)]) {
        let mut attributes = rec.config.labels.clone();
        attributes.insert("image".into(), rec.config.image_ref.clone());
        attributes.insert("name".into(), rec.config.name.clone());
        attributes.extend(more.iter().map(|(k, v)| (k.to_string(), v.clone())));
        self.event("container", action, &rec.config.id, attributes);
    }

    pub fn note_attach(&self, rec: &ContainerRecord) {
        self.container_event(rec, "attach", &[]);
    }

    /// Entrega o que aconteceu desde `since` e continua até `until`, ou para
    /// sempre, só do que este motor enxerga. Sem `since`, só o que acontecer daqui em diante. `on_event`
    /// devolve `false` para parar; com `None` só diz que o tempo passou.
    pub fn events(&self, since: Option<DateTime<Utc>>, until: Option<DateTime<Utc>>, on_event: &mut dyn FnMut(Option<&Event>) -> bool) -> Result<()> {
        let path = self.store.root().join("events.jsonl");
        let from = since.unwrap_or_else(Utc::now);
        let mut tail = Tail::new(path.clone());
        let mut bytes = if since.is_some() { fs::read(path.with_extension("jsonl.1")).unwrap_or_default() } else { Vec::new() };
        loop {
            let over = until.is_some_and(|u| Utc::now() >= u);
            bytes.extend(tail.more());
            let whole = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |n| n + 1);
            let rest = bytes.split_off(whole);
            for line in bytes.split(|b| *b == b'\n') {
                let Ok(event) = serde_json::from_slice::<Event>(line) else { continue };
                if !self.sees(&event.attributes) {
                    continue;
                }
                if event.time >= from && until.is_none_or(|u| event.time <= u) && !on_event(Some(&event)) {
                    return Ok(());
                }
            }
            bytes = rest;
            if over || !on_event(None) {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Event {
    pub fn stamp(&self) -> String {
        self.time.to_rfc3339_opts(SecondsFormat::Nanos, true)
    }
}
