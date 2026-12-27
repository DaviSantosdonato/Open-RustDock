//! `volume`.

use anyhow::Result;
use rd_engine::filter::Filters;
use rd_engine::util::{friendly_time, human_size};
use rd_engine::volume::Volume;
use rd_engine::Engine;
use serde_json::json;

use super::inspect::inspect;
use crate::args::{ListArgs, VolumeCmd};
use crate::output::{confirm, each, explain, yes_no, Table};
use crate::parse;
use crate::template::Template;

pub fn run(engine: &Engine, command: VolumeCmd) -> Result<i32> {
    match command {
        VolumeCmd::Create { name, labels } => {
            let labels = parse::labels(&labels)?;
            if let Some(name) = name.as_ref().filter(|n| engine.get_volume(n).is_ok()) {
                eprintln!("aviso: o volume {name} já existia");
            }
            println!("{}", engine.ensure_labeled_volume(name.as_deref(), name.is_none(), labels)?.name);
            Ok(0)
        }
        VolumeCmd::Ls { quiet, list } => self::list(engine, &list, quiet),
        VolumeCmd::Inspect(mut a) => {
            a.kind = Some("volume".into());
            inspect(engine, &a)
        }
        VolumeCmd::Rm { force, names } => each(&names, |name| {
            engine.remove_volume(name, force)?;
            Ok(name.into())
        }),
        VolumeCmd::Prune { all, force } => prune(engine, all, force),
    }
}

fn list(engine: &Engine, a: &ListArgs, quiet: bool) -> Result<i32> {
    let volumes = engine.filter_volumes(&Filters::from_words(&a.filter)?)?;
    if quiet {
        volumes.iter().for_each(|v| println!("{}", v.name));
        return Ok(0);
    }
    if let Some(format) = &a.format {
        let row = |v: &Volume| {
            let labels: Vec<String> = v.labels.iter().map(|(k, v)| format!("{k}={v}")).collect();
            json!({"Name": v.name, "Driver": "local", "Scope": "local", "Mountpoint": v.mountpoint, "Labels": labels.join(","), "Links": v.in_use.to_string(), "Size": human_size(v.size)})
        };
        let titles = json!({"Name": "VOLUME NAME", "Driver": "DRIVER", "Scope": "SCOPE", "Mountpoint": "MOUNTPOINT", "Labels": "LABELS", "Links": "LINKS", "Size": "SIZE"});
        return Template::new(format)?.print(&volumes.iter().map(row).collect::<Vec<_>>(), &titles).map(|()| 0);
    }
    if volumes.is_empty() && !a.filter.is_empty() {
        println!("nenhum volume combina com o que foi pedido");
        return Ok(0);
    }
    if volumes.is_empty() {
        println!("nenhum volume ainda; crie com `rustdock volume create <nome>` ou use -v num contêiner");
        return Ok(0);
    }
    let mut table = Table::new(["NOME", "TAMANHO", "EM USO", "ANÔNIMO", "CRIADO"], &[1, 2]);
    for v in &volumes {
        table.row([v.name.clone(), human_size(v.size), v.in_use.to_string(), yes_no(v.anonymous), friendly_time(&v.created)]);
    }
    table.print();
    Ok(0)
}

fn prune(engine: &Engine, all: bool, force: bool) -> Result<i32> {
    let mut unused = engine.list_volumes()?;
    unused.retain(|v| v.in_use == 0 && (all || v.anonymous));
    if unused.is_empty() {
        println!("nenhum volume sem uso para remover");
        return Ok(0);
    }
    if !force {
        println!("volumes sem uso que serão apagados, com tudo o que há dentro:");
        for v in &unused {
            println!("  {} ({}, {})", v.name, human_size(v.size), if v.anonymous { "sem nome" } else { "com nome" });
        }
        if !confirm("Continuar?")? {
            return Ok(0);
        }
    }
    let (mut removed, mut freed) = (0, 0);
    for v in &unused {
        // Sem forçar: um contêiner pode ter começado a usar nesse meio tempo.
        match engine.remove_volume(&v.name, false) {
            Ok(()) => {
                println!("{}", v.name);
                removed += 1;
                freed += v.size;
            }
            Err(e) => eprintln!("erro: {}", explain(&e.into())),
        }
    }
    println!("volumes removidos: {removed}   espaço liberado: {}", human_size(freed));
    Ok(i32::from(removed < unused.len()))
}
