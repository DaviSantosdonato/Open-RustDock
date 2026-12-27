//! `run` e `create`.

use std::path::Path;

use anyhow::{bail, Context, Result};
use rd_core::registry::ProgressEvent;
use rd_core::Error;
use rd_engine::container::{valid_restart, ContainerRecord, CreateOptions, MountSpec};
use rd_engine::engine::create_options_from_image;
use rd_engine::util::{clean_container_path, parse_bytes, parse_signal, valid_name};
use rd_engine::{runtime, Engine};

use crate::args::{CommonRunArgs, CreateArgs, RunArgs};
use crate::output::Progress;
use crate::parse::{self, Mount, Source};

/// Confere tudo o que foi pedido e só depois baixa a imagem e cria volumes.
pub fn prepare(engine: &Engine, a: &CommonRunArgs, on_event: &mut dyn FnMut(ProgressEvent)) -> Result<CreateOptions> {
    runtime::ensure_supported()?;
    if let Some(name) = &a.name {
        if !valid_name(name) {
            bail!("nome de contêiner inválido: {name} (use letras, números, _ . - e comece com letra ou número)");
        }
        if engine.list_containers(true)?.iter().any(|c| c.config.name == *name) {
            bail!("já existe um contêiner chamado {name}");
        }
    }
    let ports = a.publish.iter().map(|p| parse::port(p)).collect::<Result<_>>()?;
    let labels = parse::labels(&a.label)?;
    let memory = a.memory.as_deref().map(parse_bytes).transpose().map_err(anyhow::Error::msg)?;
    if a.cpus.is_some_and(|c| !c.is_finite() || c <= 0.0) {
        bail!("--cpus precisa ser maior que zero, como 0.5");
    }
    if a.pids_limit == Some(0) {
        bail!("--pids-limit precisa ser maior que zero");
    }
    if let Some(signal) = a.stop_signal.as_ref().filter(|s| parse_signal(s).is_none()) {
        bail!("sinal desconhecido em --stop-signal: {signal} (use algo como SIGTERM ou 15)");
    }
    if let Some(policy) = a.restart.as_ref().filter(|r| !valid_restart(r)) {
        bail!("política de reinício inválida: {policy} (use no, on-failure[:N], always ou unless-stopped)");
    }
    if let Some(file) = a.env_file.iter().find(|f| !f.is_file()) {
        bail!("arquivo de ambiente não encontrado: {}", file.display());
    }
    if let Some(dir) = a.workdir.as_ref().filter(|w| clean_container_path(w).is_none()) {
        bail!("--workdir precisa começar com /: {dir}");
    }
    if let Some(network) = &a.network {
        engine.get_network(network)?;
    }
    let entrypoint = a.entrypoint.as_deref().map(parse::words).transpose()?;

    let volumes = a.volume.iter().map(|v| parse::volume(v));
    let mounts: Vec<Mount> = volumes.chain(a.mount.iter().map(|m| parse::mount(m))).collect::<Result<_>>()?;
    for (i, mount) in mounts.iter().enumerate() {
        if mounts[..i].iter().any(|m| m.target == mount.target) {
            bail!("o destino {} está montado mais de uma vez", mount.target);
        }
    }

    let image = engine.ensure_image(&a.image, a.platform.as_deref(), a.pull.to_policy(), Some(on_event))?;
    Ok(CreateOptions {
        name: a.name.clone(),
        command: a.command.clone(),
        entrypoint,
        env: a.env.clone(),
        env_files: a.env_file.clone(),
        workdir: a.workdir.clone(),
        user: a.user.clone(),
        hostname: a.hostname.clone(),
        tty: a.tty,
        open_stdin: a.interactive,
        mounts: mounts.into_iter().map(|m| resolve(engine, m)).collect::<Result<_>>()?,
        ports,
        network: a.network.clone(),
        labels,
        memory,
        cpus: a.cpus,
        pids_limit: a.pids_limit,
        restart: a.restart.clone(),
        auto_remove: a.auto_remove,
        stop_signal: a.stop_signal.clone(),
        stop_timeout: a.stop_timeout,
        platform: a.platform.clone(),
        ..create_options_from_image(&a.image, &image)
    })
}

fn resolve(engine: &Engine, mount: Mount) -> Result<MountSpec> {
    let (kind, source) = match mount.source {
        Source::Path(path) => ("bind", full_path(&path)?),
        Source::Memory(options) => ("tmpfs", options),
        Source::Volume(name) => ("volume", engine.ensure_volume(name.as_deref(), name.is_none())?.name),
    };
    Ok(MountSpec { kind: kind.into(), source, target: mount.target, read_only: mount.read_only })
}

/// Se o caminho não existir, quem avisa é o motor.
fn full_path(path: &str) -> Result<String> {
    let full = std::env::current_dir().context("não deu para descobrir a pasta atual")?.join(Path::new(path));
    let full = std::fs::canonicalize(&full).unwrap_or(full).to_string_lossy().into_owned();
    Ok(full.strip_prefix(r"\\?\").unwrap_or(&full).to_string())
}

fn make(engine: &Engine, a: &CommonRunArgs) -> Result<ContainerRecord> {
    let mut progress = Progress::default();
    let options = prepare(engine, a, &mut |e| progress.event(e))?;
    drop(progress);
    let container = engine.create_container(options)?;
    for warning in &container.state.warnings {
        eprintln!("aviso: {warning}");
    }
    Ok(container)
}

pub fn create(engine: &Engine, a: &CreateArgs) -> Result<i32> {
    println!("{}", make(engine, &a.common)?.config.id);
    Ok(0)
}

pub fn run(engine: &Engine, a: &RunArgs) -> Result<i32> {
    let id = make(engine, &a.common)?.config.id;
    let result = match a.detach {
        true => engine.start_container(&id).map(|_| 0),
        false => engine.run_foreground(&id),
    };
    match result {
        Ok(code) => {
            if a.detach {
                println!("{id}");
            }
            Ok(code)
        }
        Err(e) => {
            // Nem começou: não fica um contêiner quebrado na lista.
            let _ = engine.remove_container(&id, true, true);
            not_started(e)
        }
    }
}

/// Quando o programa não existe o código é o do shell: 126 ou 127.
pub fn not_started(error: Error) -> Result<i32> {
    match error {
        Error::Program { code, reason } => {
            eprintln!("erro: {reason}");
            Ok(code)
        }
        other => Err(other.into()),
    }
}
