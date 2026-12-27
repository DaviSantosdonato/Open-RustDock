//! O que se faz com contêineres que já existem.

use std::io::Write;

use anyhow::{bail, Result};
use rd_engine::container::{ContainerRecord, Status};
use rd_engine::util::{relative_time, uptime_between};
use rd_engine::Engine;

use super::create::not_started;
use crate::args::{ExecArgs, KillArgs, LogsArgs, PsArgs, RmArgs, StartArgs, StopArgs, WaitArgs};
use crate::output::{each, short_id, short_line, Table};

fn name(engine: &Engine, key: &str) -> Result<String> {
    Ok(engine.get_container(key)?.config.name)
}

pub fn start(engine: &Engine, a: &StartArgs) -> Result<i32> {
    match &a.containers[..] {
        [key] if a.attach => engine.run_foreground(key).or_else(not_started),
        _ if a.attach => bail!("-a acompanha um contêiner por vez"),
        keys => each(keys, |key| name(engine, &engine.start_container(key)?)),
    }
}

pub fn stop(engine: &Engine, a: &StopArgs) -> Result<i32> {
    each(&a.containers, |key| {
        // O nome antes: com `--rm` o contêiner some ao parar.
        let name = name(engine, key)?;
        engine.stop_container(key, a.time)?;
        Ok(name)
    })
}

pub fn restart(engine: &Engine, a: &StopArgs) -> Result<i32> {
    each(&a.containers, |key| {
        let name = name(engine, key)?;
        engine.restart_container(key, a.time)?;
        Ok(name)
    })
}

pub fn kill(engine: &Engine, a: &KillArgs) -> Result<i32> {
    each(&a.containers, |key| {
        let name = name(engine, key)?;
        engine.kill_container(key, a.signal.as_deref())?;
        Ok(name)
    })
}

pub fn remove(engine: &Engine, a: &RmArgs) -> Result<i32> {
    each(&a.containers, |key| Ok(engine.remove_container(key, a.force, a.volumes)?))
}

pub fn wait(engine: &Engine, a: &WaitArgs) -> Result<i32> {
    each(&a.containers, |key| Ok(engine.wait_container(key)?.to_string()))
}

pub fn exec(engine: &Engine, a: ExecArgs) -> Result<i32> {
    engine.exec_container(&a.container, a.command, a.env, a.workdir, a.user, a.tty).or_else(not_started)
}

pub fn tail(text: Option<&str>) -> Result<Option<usize>> {
    match text {
        None | Some("all") => Ok(None),
        Some(n) => n.parse().map(Some).or_else(|_| bail!("--tail precisa ser um número de linhas ou all")),
    }
}

pub fn logs(engine: &Engine, a: &LogsArgs) -> Result<i32> {
    let tail = tail(a.tail.as_deref())?;
    let mut out = std::io::stdout().lock();
    engine.container_logs(&a.container, tail, a.follow, &mut |line| {
        let _ = writeln!(out, "{line}").and_then(|_| out.flush());
    })?;
    Ok(0)
}

pub fn status(c: &ContainerRecord) -> String {
    let s = &c.state;
    match s.status {
        Status::Created => "criado".into(),
        Status::Running => {
            let time = s.started_at.as_deref().map_or("-".into(), |t| uptime_between(t, None));
            let health = s.health.map_or(String::new(), |h| format!(" ({})", h.label()));
            format!("em execução há {time}{health}")
        }
        Status::Restarting => format!("reiniciando ({}ª vez)", s.restart_count),
        Status::Exited => {
            let when = relative_time(s.finished_at.as_deref().or(s.started_at.as_deref()).unwrap_or(&c.config.created));
            s.exit_code.map_or_else(|| format!("parado {when}"), |code| format!("parado ({code}) {when}"))
        }
    }
}

pub fn list(engine: &Engine, a: &PsArgs) -> Result<i32> {
    let containers = engine.list_containers(a.all)?;
    if a.quiet {
        containers.iter().for_each(|c| println!("{}", c.config.id));
        return Ok(0);
    }
    let mut table = Table::new(["CONTAINER ID", "IMAGEM", "COMANDO", "CRIADO", "STATUS", "PORTAS", "NOMES"], &[]);
    for c in &containers {
        let ports: Vec<String> = c.config.ports.iter().map(|p| p.short()).collect();
        table.row([
            short_id(&c.config.id),
            short_line(&c.config.image_ref, 24),
            format!("\"{}\"", short_line(&c.config.argv.join(" "), 28)),
            relative_time(&c.config.created),
            status(c),
            ports.join(", "),
            c.config.name.clone(),
        ]);
    }
    table.print();
    Ok(0)
}
