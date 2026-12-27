//! O que acontece agora: `stats`, `top` e `events`.

use std::collections::HashMap;
use std::io::{IsTerminal, Write};
use std::time::Duration;

use anyhow::{anyhow, Result};
use rd_engine::container::{stats::Sample, ContainerRecord, Status};
use rd_engine::filter::{Filters, EVENT_FILTERS};
use rd_engine::util::{human_size, parse_when};
use rd_engine::Engine;
use serde_json::{json, Value};

use crate::args::{EventsArgs, StatsArgs, TopArgs};
use crate::output::{short_id, Table};
use crate::template::Template;

pub fn when(text: Option<&str>, flag: &str) -> Result<Option<rd_engine::util::Moment>> {
    text.map(|t| parse_when(t).ok_or_else(|| anyhow!("não entendi {flag} {t}; use algo como 10m ou 2026-01-31T10:00:00Z"))).transpose()
}

fn chosen(engine: &Engine, a: &StatsArgs) -> Result<Vec<ContainerRecord>> {
    if a.containers.is_empty() {
        return Ok(engine.list_containers(a.all)?);
    }
    a.containers.iter().map(|key| Ok(engine.get_container(key)?)).collect()
}

fn measure(engine: &Engine, list: &[ContainerRecord]) -> HashMap<String, Sample> {
    let alive = list.iter().filter(|c| matches!(c.state.status, Status::Running | Status::Paused));
    alive.filter_map(|c| Some((c.config.id.clone(), engine.container_stats(&c.config.id).ok()?))).collect()
}

fn stats_row(c: &ContainerRecord, now: Option<&Sample>, before: Option<&Sample>, whole: bool) -> Value {
    let id = if whole { c.config.id.clone() } else { short_id(&c.config.id) };
    let Some(s) = now else {
        return json!({"Container": id, "ID": id, "Name": c.config.name, "CPUPerc": "--", "MemUsage": "-- / --", "MemPerc": "--", "NetIO": "--", "BlockIO": "--", "PIDs": "--"});
    };
    let (received, sent) = s.traffic();
    json!({
        "Container": id, "ID": id, "Name": c.config.name,
        "CPUPerc": format!("{:.2}%", before.map_or(0.0, |b| s.cpu_percent(b))),
        "MemUsage": format!("{} / {}", human_size(s.memory), human_size(s.memory_limit)),
        "MemPerc": format!("{:.2}%", s.memory as f64 * 100.0 / s.memory_limit.max(1) as f64),
        "NetIO": format!("{} / {}", human_size(received), human_size(sent)),
        "BlockIO": format!("{} / {}", human_size(s.read_bytes), human_size(s.write_bytes)),
        "PIDs": s.pids.to_string(),
    })
}

pub fn stats(engine: &Engine, a: &StatsArgs) -> Result<i32> {
    let template = a.format.as_deref().map(Template::new).transpose()?;
    let live = !a.no_stream && std::io::stdout().is_terminal();
    let mut before = measure(engine, &chosen(engine, a)?);
    loop {
        // A CPU é quanto se gastou entre uma medida e outra.
        std::thread::sleep(Duration::from_secs(1));
        let list = chosen(engine, a)?;
        let now = measure(engine, &list);
        let rows: Vec<Value> = list.iter().map(|c| stats_row(c, now.get(&c.config.id), before.get(&c.config.id), a.no_trunc)).collect();
        if live {
            print!("\x1b[H\x1b[2J");
        }
        match &template {
            Some(t) => t.print(&rows, &json!({"Container": "CONTAINER", "ID": "CONTAINER ID", "Name": "NAME", "CPUPerc": "CPU %", "MemUsage": "MEM USAGE / LIMIT", "MemPerc": "MEM %", "NetIO": "NET I/O", "BlockIO": "BLOCK I/O", "PIDs": "PIDS"}))?,
            None => {
                let mut table = Table::new(["CONTAINER ID", "NOME", "CPU", "MEMÓRIA / LIMITE", "MEMÓRIA %", "REDE (ENTROU / SAIU)", "DISCO (LEU / GRAVOU)", "PROCESSOS"], &[2, 4, 7]);
                for r in &rows {
                    table.row(["ID", "Name", "CPUPerc", "MemUsage", "MemPerc", "NetIO", "BlockIO", "PIDs"].map(|k| r[k].as_str().unwrap_or_default().to_string()));
                }
                table.print();
            }
        }
        std::io::stdout().flush()?;
        if a.no_stream {
            return Ok(0);
        }
        before = now;
    }
}

pub fn top(engine: &Engine, a: &TopArgs) -> Result<i32> {
    let mut table = Table::new(["USUÁRIO", "PID", "PAI", "COMEÇOU", "TERMINAL", "TEMPO", "COMANDO"], &[1, 2]);
    for p in engine.container_processes(&a.words[0])? {
        table.row([p.user, p.pid.to_string(), p.parent.to_string(), p.started, p.terminal, p.cpu_time, p.command]);
    }
    table.print();
    Ok(0)
}

pub fn events(engine: &Engine, a: &EventsArgs) -> Result<i32> {
    let filters = Filters::from_words(&a.list.filter)?;
    filters.only(EVENT_FILTERS)?;
    let template = a.list.format.as_deref().map(Template::new).transpose()?;
    let (since, until) = (when(a.since.as_deref(), "--since")?, when(a.until.as_deref(), "--until")?);
    let mut failed = Ok(());
    // Com `--until` e sem `--since`, o Docker também começa de agora.
    engine.events(since, until, &mut |event| {
        let Some(e) = event.filter(|e| e.fits(&filters)) else { return true };
        let text = match &template {
            Some(t) => t.text(&e.view()),
            None => {
                let details: Vec<String> = e.attributes.iter().map(|(k, v)| format!("{k}={v}")).collect();
                Ok(format!("{} {} {} {} ({})", e.stamp(), e.kind, e.action, e.id, details.join(", ")))
            }
        };
        match text {
            Ok(text) => {
                println!("{text}");
                true
            }
            Err(e) => {
                failed = Err(e);
                false
            }
        }
    })?;
    failed.map(|()| 0)
}
