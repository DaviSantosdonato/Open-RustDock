//! O que se faz com contêineres que já existem.

use std::io::Write;

use anyhow::{bail, Result};
use rd_engine::container::{valid_restart, Changes, ContainerRecord, ExecOptions, LogOptions, Status};
use rd_engine::docker::{status_text, status_word};
use rd_engine::filter::Filters;
use rd_engine::util::{docker_time, human_size, parse_bytes, relative_time, uptime_between, uptime_words};
use rd_engine::Engine;
use serde_json::{json, Value};

use super::create::not_started;
use super::watch::when;
use crate::args::{AttachArgs, ExecArgs, KillArgs, LogsArgs, PortArgs, PruneArgs, PsArgs, RenameArgs, RmArgs, StartArgs, StopArgs, UpdateArgs, WaitArgs};
use crate::output::{confirm, each, short_id, short_line, Table};
use crate::template::Template;

fn name(engine: &Engine, key: &str) -> Result<String> {
    Ok(engine.get_container(key)?.config.name)
}

pub fn start(engine: &Engine, a: &StartArgs) -> Result<i32> {
    match &a.containers[..] {
        [key] if a.attach || a.interactive => engine.run_foreground(key).or_else(not_started),
        _ if a.attach || a.interactive => bail!("-a acompanha um contêiner por vez"),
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

pub fn exec(engine: &Engine, mut a: ExecArgs) -> Result<i32> {
    if a.detach {
        return exec_behind(engine, &a);
    }
    let options = ExecOptions { argv: a.words.split_off(1), env: a.env, env_files: a.env_file, workdir: a.workdir, user: a.user, tty: a.tty, privileged: a.privileged };
    engine.exec_container(&a.words[0], options).or_else(not_started)
}

/// O mesmo comando em outro processo, que não depende deste terminal.
fn exec_behind(engine: &Engine, a: &ExecArgs) -> Result<i32> {
    let c = engine.get_container(&a.words[0])?;
    if c.state.status != Status::Running {
        bail!("o contêiner {} não está em execução", c.config.name);
    }
    let mut cmd = std::process::Command::new(std::env::current_exe()?);
    cmd.arg("exec");
    for (flag, on) in [("--privileged", a.privileged), ("--tty", a.tty)] {
        cmd.args(on.then_some(flag));
    }
    for e in &a.env {
        cmd.args(["--env", e]);
    }
    for file in &a.env_file {
        cmd.arg("--env-file").arg(file);
    }
    for (flag, value) in [("--workdir", &a.workdir), ("--user", &a.user)] {
        cmd.args(value.iter().flat_map(|v| [flag, v]));
    }
    let nothing = std::process::Stdio::null;
    cmd.arg(&c.config.id).args(&a.words[1..]).stdin(nothing()).stdout(nothing()).stderr(nothing());
    #[cfg(unix)]
    unsafe {
        std::os::unix::process::CommandExt::pre_exec(&mut cmd, || {
            libc::setsid();
            Ok(())
        });
    }
    cmd.spawn()?;
    Ok(0)
}

#[cfg(target_os = "linux")]
pub fn attach(engine: &Engine, a: &AttachArgs) -> Result<i32> {
    use rd_engine::runtime;
    let c = engine.get_container(&a.container)?;
    match c.state.status {
        Status::Running => {}
        Status::Paused => bail!("o contêiner {} está pausado; solte com unpause", c.config.name),
        _ => bail!("o contêiner {} não está em execução", c.config.name),
    }
    let (id, tty) = (c.config.id.clone(), c.config.tty);
    if tty {
        // O Ctrl+C passa como letra pelo terminal; os outros são para nós.
        unsafe { libc::pthread_sigmask(libc::SIG_UNBLOCK, &stop_signals(), std::ptr::null_mut()) };
    } else {
        send_signals_to(&id)?;
    }
    let stream = runtime::attach(engine, &id)?;
    engine.note_attach(&c);
    // Começa a esperar antes: com `--rm` ele some assim que acaba.
    let waiting = std::thread::spawn({
        let (root, id) = (engine.store.root().to_path_buf(), id.clone());
        move || Ok::<_, anyhow::Error>(Engine::open_at(&root)?.wait_container(&id)?)
    });
    if runtime::attach_here(stream, tty, !a.no_stdin && c.config.open_stdin)? {
        println!("\r\nsolto: {} continua rodando", c.config.name);
        // Quem espera o fim não vai acabar agora.
        std::process::exit(0);
    }
    waiting.join().map_err(|_| anyhow::anyhow!("não deu para esperar o contêiner"))?
}

#[cfg(not(target_os = "linux"))]
pub fn attach(_: &Engine, _: &AttachArgs) -> Result<i32> {
    rd_engine::runtime::ensure_supported()?;
    Ok(1)
}

/// O Ctrl+C e os outros pedidos de parada, que vão para o programa do contêiner.
#[cfg(target_os = "linux")]
fn stop_signals() -> libc::sigset_t {
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT] {
            libc::sigaddset(&mut set, signal);
        }
        set
    }
}

#[cfg(target_os = "linux")]
pub fn hold_signals() {
    unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, &stop_signals(), std::ptr::null_mut()) };
}

#[cfg(target_os = "linux")]
fn send_signals_to(id: &str) -> Result<()> {
    let (engine, id) = (Engine::open()?, id.to_string());
    std::thread::spawn(move || loop {
        let mut signal = 0;
        if unsafe { libc::sigwait(&stop_signals(), &mut signal) } == 0 {
            let _ = engine.kill_container(&id, Some(&signal.to_string()));
        }
    });
    Ok(())
}

pub fn pause(engine: &Engine, a: &WaitArgs) -> Result<i32> {
    each(&a.containers, |key| {
        engine.pause_container(key)?;
        Ok(key.into())
    })
}

pub fn unpause(engine: &Engine, a: &WaitArgs) -> Result<i32> {
    each(&a.containers, |key| {
        engine.unpause_container(key)?;
        Ok(key.into())
    })
}

pub fn rename(engine: &Engine, a: &RenameArgs) -> Result<i32> {
    engine.rename_container(&a.container, &a.name)?;
    Ok(0)
}

pub fn port(engine: &Engine, a: &PortArgs) -> Result<i32> {
    let c = engine.get_container(&a.container)?;
    let ports = c.config.ports.iter().filter(|_| c.state.status.is_active());
    let Some(wanted) = &a.port else {
        ports.for_each(|p| println!("{}/{} -> {}:{}", p.container_port, p.protocol, p.shown_ip(), p.host_port));
        return Ok(0);
    };
    let (number, protocol) = wanted.split_once('/').unwrap_or((wanted, "tcp"));
    let found: Vec<_> = ports.filter(|p| p.container_port.to_string() == number && p.protocol == protocol).collect();
    if found.is_empty() {
        bail!("a porta {wanted} de {} não está publicada", c.config.name);
    }
    found.iter().for_each(|p| println!("{}:{}", p.shown_ip(), p.host_port));
    Ok(0)
}

pub fn update(engine: &Engine, a: &UpdateArgs) -> Result<i32> {
    if let Some(policy) = a.restart.as_ref().filter(|r| !valid_restart(r)) {
        bail!("política de reinício inválida: {policy} (use no, on-failure[:N], always ou unless-stopped)");
    }
    let changes = Changes {
        memory: a.memory.as_deref().map(parse_bytes).transpose().map_err(anyhow::Error::msg)?,
        cpus: a.cpus,
        pids_limit: a.pids_limit,
        restart: a.restart.clone(),
    };
    if a.memory.is_none() && a.cpus.is_none() && a.pids_limit.is_none() && a.restart.is_none() {
        bail!("diga o que mudar: --memory, --cpus, --pids-limit ou --restart");
    }
    each(&a.containers, |key| {
        engine.update_container(key, &changes)?.iter().for_each(|w| eprintln!("aviso: {w}"));
        Ok(key.into())
    })
}

pub fn prune(engine: &Engine, a: &PruneArgs) -> Result<i32> {
    if !a.force && !confirm("Isto apaga todos os contêineres parados. Continuar?")? {
        return Ok(0);
    }
    let (removed, freed) = engine.prune_containers(&|_| false)?;
    removed.iter().for_each(|id| println!("{id}"));
    println!("contêineres removidos: {}   espaço liberado: {}", removed.len(), human_size(freed));
    Ok(0)
}

pub fn tail(text: Option<&str>) -> Result<Option<usize>> {
    match text {
        None | Some("all") => Ok(None),
        Some(n) => n.parse().map(Some).or_else(|_| bail!("--tail precisa ser um número de linhas ou all")),
    }
}

pub fn logs(engine: &Engine, a: &LogsArgs) -> Result<i32> {
    let options = LogOptions {
        tail: tail(a.tail.as_deref())?,
        follow: a.follow,
        since: when(a.since.as_deref(), "--since")?,
        until: when(a.until.as_deref(), "--until")?,
        stream: None,
    };
    let (mut out, mut errors) = (std::io::stdout().lock(), std::io::stderr().lock());
    let mut fresh = true;
    engine.log_pieces(&a.container, &options, &mut |piece| {
        // Cada saída volta pela mesma, para `2>/dev/null` funcionar.
        let to: &mut dyn Write = if piece.stream == 2 { &mut errors } else { &mut out };
        if a.timestamps && fresh {
            let _ = write!(to, "{} ", piece.time.as_deref().unwrap_or("-"));
        }
        fresh = piece.bytes.ends_with(b"\n");
        to.write_all(&piece.bytes).and_then(|()| to.flush()).is_ok()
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
        Status::Paused => format!("pausado, ligado há {}", s.started_at.as_deref().map_or("-".into(), |t| uptime_between(t, None))),
        Status::Restarting => format!("reiniciando ({}ª vez)", s.restart_count),
        Status::Exited => {
            let when = relative_time(s.finished_at.as_deref().or(s.started_at.as_deref()).unwrap_or(&c.config.created));
            s.exit_code.map_or_else(|| format!("parado {when}"), |code| format!("parado ({code}) {when}"))
        }
    }
}

fn row(engine: &Engine, c: &ContainerRecord, whole: bool, size: Option<u64>) -> Value {
    let cfg = &c.config;
    let list = |items: Vec<String>| items.join(",");
    let command = if whole { cfg.argv.join(" ") } else { short_line(&cfg.argv.join(" "), 20) };
    json!({
        "ID": if whole { cfg.id.clone() } else { short_id(&cfg.id) },
        "Names": cfg.name, "Image": cfg.image_ref, "Command": format!("\"{command}\""),
        "CreatedAt": docker_time(&cfg.created), "RunningFor": format!("{} ago", uptime_words(&cfg.created)),
        "Ports": if c.state.status.is_active() { cfg.ports.iter().map(|p| format!("{}:{}->{}/{}", p.shown_ip(), p.host_port, p.container_port, p.protocol)).collect::<Vec<_>>().join(", ") } else { String::new() },
        "State": status_word(c.state.status), "Status": status_text(c),
        "Size": size.map_or("0B".into(), human_size),
        "Labels": list(cfg.labels.iter().map(|(k, v)| format!("{k}={v}")).collect()),
        "Mounts": list(cfg.mounts.iter().filter(|m| m.kind != "tmpfs").map(|m| m.source.clone()).collect()),
        "Networks": list(cfg.networks().filter_map(|n| Some(engine.get_network(n).ok()?.name)).collect()),
        "LocalVolumes": cfg.mounts.iter().filter(|m| m.kind == "volume").count().to_string(),
    })
}

fn titles() -> Value {
    json!({
        "ID": "CONTAINER ID", "Names": "NAMES", "Image": "IMAGE", "Command": "COMMAND", "CreatedAt": "CREATED AT", "RunningFor": "CREATED", "Ports": "PORTS",
        "State": "STATE", "Status": "STATUS", "Size": "SIZE", "Labels": "LABELS", "Mounts": "MOUNTS", "Networks": "NETWORKS", "LocalVolumes": "LOCAL VOLUMES",
        "Name": "NAME", "Service": "SERVICE", "Project": "PROJECT", "Health": "HEALTH", "ExitCode": "EXIT CODE",
    })
}

/// Para o `compose ps`, com os campos a mais que ele tem.
pub fn print(engine: &Engine, list: &[ContainerRecord], format: &str) -> Result<()> {
    let rows: Vec<Value> = list
        .iter()
        .map(|c| {
            let mut row = row(engine, c, true, None);
            row["Name"] = c.config.name.clone().into();
            row["Service"] = crate::compose::service_of(c).into();
            row["Project"] = c.config.labels.get(rd_engine::PROJECT).cloned().unwrap_or_default().into();
            row["Health"] = c.state.health.map_or("".into(), |h| json!(h));
            row["ExitCode"] = c.state.exit_code.unwrap_or(0).into();
            row
        })
        .collect();
    Template::new(format)?.print(&rows, &titles())
}

pub fn list(engine: &Engine, a: &PsArgs) -> Result<i32> {
    let last = if a.latest { Some(1) } else { a.last };
    for (id, _) in engine.damaged_containers() {
        eprintln!("aviso: o cadastro do contêiner {} está estragado; para apagar, use rm -f {0}", short_id(&id));
    }
    let mut containers = engine.filter_containers(a.all || last.is_some(), &Filters::from_words(&a.list.filter)?)?;
    containers.truncate(last.unwrap_or(usize::MAX));
    if a.quiet {
        containers.iter().for_each(|c| println!("{}", c.config.id));
        return Ok(0);
    }
    let sizes = if a.size { engine.df()?.containers } else { Vec::new() };
    let size = |c: &ContainerRecord| sizes.iter().find(|s| s.name == c.config.name).map(|s| s.size);
    if let Some(format) = &a.list.format {
        let rows: Vec<Value> = containers.iter().map(|c| row(engine, c, a.no_trunc, size(c))).collect();
        return Template::new(format)?.print(&rows, &titles()).map(|()| 0);
    }
    let short = |text: &str, max: usize| short_line(text, if a.no_trunc { usize::MAX } else { max });
    let mut table = Table::new(["CONTAINER ID", "IMAGEM", "COMANDO", "CRIADO", "STATUS", "PORTAS", "NOMES", if a.size { "TAMANHO" } else { "" }], &[]);
    for c in &containers {
        let ports: Vec<String> = c.config.ports.iter().map(|p| p.short()).collect();
        table.row([
            if a.no_trunc { c.config.id.clone() } else { short_id(&c.config.id) },
            short(&c.config.image_ref, 24),
            format!("\"{}\"", short(&c.config.argv.join(" "), 28)),
            relative_time(&c.config.created),
            status(c),
            ports.join(", "),
            c.config.name.clone(),
            if a.size { size(c).map_or("-".into(), human_size) } else { String::new() },
        ]);
    }
    table.print();
    Ok(0)
}
