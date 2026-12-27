//! `volume`.

use anyhow::Result;
use rd_engine::util::{friendly_time, human_size};
use rd_engine::Engine;
use serde_json::json;

use crate::args::VolumeCmd;
use crate::output::{confirm, each, explain, yes_no, Table};

pub fn run(engine: &Engine, command: VolumeCmd) -> Result<i32> {
    match command {
        VolumeCmd::Create { name } => {
            if let Some(name) = name.as_ref().filter(|n| engine.get_volume(n).is_ok()) {
                eprintln!("aviso: o volume {name} já existia");
            }
            println!("{}", engine.ensure_volume(name.as_deref(), name.is_none())?.name);
            Ok(0)
        }
        VolumeCmd::Ls { quiet } => list(engine, quiet),
        VolumeCmd::Inspect { name } => {
            let v = engine.get_volume(&name)?;
            let view = json!({
                "Name": v.name,
                "CreatedAt": v.created,
                "Driver": "local",
                "Mountpoint": engine.volume_data_dir(&v.name),
                "Labels": v.labels,
                "Anonymous": v.anonymous,
            });
            println!("{}", serde_json::to_string_pretty(&view)?);
            Ok(0)
        }
        VolumeCmd::Rm { force, names } => each(&names, |name| {
            engine.remove_volume(name, force)?;
            Ok(name.into())
        }),
        VolumeCmd::Prune { all, force } => prune(engine, all, force),
    }
}

fn list(engine: &Engine, quiet: bool) -> Result<i32> {
    let volumes = engine.list_volumes()?;
    if quiet {
        volumes.iter().for_each(|v| println!("{}", v.name));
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
