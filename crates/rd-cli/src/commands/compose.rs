//! `compose`.

use std::collections::BTreeMap;
use std::io::{IsTerminal, Write};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use rd_engine::container::ContainerRecord;
use rd_engine::Engine;

use super::containers::{self as containers_command, status};
use super::create::{not_started, ports, resolve};
use crate::args::{AttachArgs, ComposeArgs, ComposeCmd, ComposeUp, CpArgs, KillArgs, PortArgs, PushArgs, StatsArgs, TopArgs, WaitArgs};
use crate::compose::{self, DownOptions, Say, UpOptions, Where};
use crate::output::{confirm, short_id, short_line, Progress, Table};
use crate::parse;

pub fn run(engine: &Engine, a: ComposeArgs) -> Result<i32> {
    let place = Where { files: a.file, name: a.project_name, env_files: a.env_file, folder: a.project_directory };
    let mut profiles = a.profile;
    if let Ok(more) = std::env::var("COMPOSE_PROFILES") {
        profiles.extend(more.split(',').filter(|p| !p.is_empty()).map(String::from));
    }
    let mut screen = Screen::default();
    let tell = &mut |say| screen.show(say);
    let find = |services: &[String]| compose::containers(engine, &place.running_name()?, services);
    let ids = |services: &[String]| Ok::<Vec<String>, anyhow::Error>(some(find(services)?)?.into_iter().map(|c| c.config.id).collect());
    let ids_on = |services: &[String]| Ok::<Vec<String>, anyhow::Error>(some(find(services)?)?.into_iter().filter(|c| c.state.status.is_active()).map(|c| c.config.id).collect());
    let nth = |service: &str, index: u32| {
        let c = find(&[service.to_string()])?.into_iter().filter(|c| c.state.status.is_active()).nth(index.saturating_sub(1) as usize);
        c.ok_or_else(|| anyhow!("o serviço {service} não está em execução"))
    };
    match a.command {
        ComposeCmd::Up(up) => return self::up(engine, &place, profiles, up),
        ComposeCmd::Create(up) => return self::up(engine, &place, profiles, ComposeUp { no_start: true, ..up }),
        ComposeCmd::Watch { no_up, services } => {
            let project = place.project()?;
            let mut names = project.choose(&services, &profiles)?;
            if services.is_empty() {
                names.retain(|n| project.services.get(n).is_some_and(|s| !s.watch.is_empty()));
            }
            if !no_up {
                compose::up(engine, &project, &UpOptions { services, profiles, ..Default::default() }, tell)?;
            }
            catch_interrupt();
            compose::watch::watch(engine, &project, &names, &|| INTERRUPTED.load(Ordering::Relaxed) > 0, &mut |_| {}, tell)?;
        }
        ComposeCmd::Rm { force, stop, volumes, services } => {
            let mut list = find(&services)?;
            if stop {
                compose::stop(engine, list.clone(), None, tell)?;
            } else {
                list.retain(|c| !c.state.status.is_active());
            }
            if list.is_empty() {
                eprintln!("nenhum contêiner parado");
            } else if force || confirm(&format!("Remover {}?", list.iter().map(|c| c.config.name.as_str()).collect::<Vec<_>>().join(", ")))? {
                compose::remove(engine, list, volumes, tell)?;
            }
        }
        ComposeCmd::Kill { signal, services } => return containers_command::kill(engine, &KillArgs { signal, containers: ids_on(&services)? }),
        ComposeCmd::Pause { services } => return containers_command::pause(engine, &WaitArgs { containers: ids_on(&services)? }),
        ComposeCmd::Unpause { services } => return containers_command::unpause(engine, &WaitArgs { containers: ids_on(&services)? }),
        ComposeCmd::Wait { services } => {
            let mut code = 0;
            for id in ids(&services)? {
                code = engine.wait_container(&id)?;
                println!("{code}");
            }
            return Ok(code);
        }
        ComposeCmd::Scale { no_deps, items } => {
            let scale = scales(&items)?;
            let options = UpOptions { services: scale.keys().cloned().collect(), scale, no_deps, no_recreate: true, profiles, ..Default::default() };
            compose::up(engine, &place.project()?, &options, tell)?;
        }
        ComposeCmd::Top { services } => {
            for c in some(find(&services)?)?.into_iter().filter(|c| c.state.status.is_active()) {
                println!("{}", c.config.name);
                super::watch::top(engine, &TopArgs { words: vec![c.config.id] })?;
                println!();
            }
        }
        ComposeCmd::Stats { no_stream, services } => {
            return super::watch::stats(engine, &StatsArgs { no_stream, all: false, no_trunc: false, format: None, containers: ids(&services)? });
        }
        ComposeCmd::Port { protocol, index, service, port } => {
            return containers_command::port(engine, &PortArgs { container: nth(&service, index)?.config.id, port: Some(format!("{port}/{protocol}")) });
        }
        ComposeCmd::Images { quiet, services } => {
            let mut table = Table::new(["CONTÊINER", "IMAGEM", "ID"], &[]);
            let mut seen = std::collections::BTreeSet::new();
            for c in find(&services)? {
                if !quiet {
                    table.row([c.config.name, c.config.image_ref, short_id(&c.config.image_id)]);
                } else if seen.insert(c.config.image_id.clone()) {
                    println!("{}", c.config.image_id);
                }
            }
            if !quiet {
                table.print();
            }
        }
        ComposeCmd::Cp { index, copy } => {
            // `serviço:/pasta` vira o contêiner de verdade; `C:\pasta` e `./x:y` não.
            let place = |text: String| match text.split_once(':') {
                Some((service, path)) if service.len() > 1 && !service.contains(['/', '\\', '.']) => {
                    let all = find(&[service.to_string()])?;
                    let c = all.get(index.saturating_sub(1) as usize).ok_or_else(|| anyhow!("o serviço {service} não tem {index} contêineres"))?;
                    Ok(format!("{}:{path}", c.config.id))
                }
                _ => Ok::<_, anyhow::Error>(text),
            };
            return super::files::copy(engine, &CpArgs { source: place(copy.source)?, target: place(copy.target)?, ..copy });
        }
        ComposeCmd::Attach { no_stdin, index, service } => return containers_command::attach(engine, &AttachArgs { no_stdin, container: nth(&service, index)?.config.id }),
        ComposeCmd::Push { services } => {
            let project = place.project()?;
            for name in project.choose(&services, &profiles)? {
                let service = project.service(&name)?;
                if service.build.is_some() {
                    let image = if service.image.rsplit('/').next().is_some_and(|n| n.contains([':', '@'])) { service.image.clone() } else { format!("{}:latest", service.image) };
                    super::registry::push(engine, &PushArgs { image })?;
                }
            }
        }
        ComposeCmd::Volumes { quiet } => {
            let project = place.running_name()?;
            let mut table = Table::new(["TIPO", "NOME"], &[]);
            for volume in engine.list_volumes()?.into_iter().filter(|v| v.labels.get(rd_engine::PROJECT) == Some(&project)) {
                if quiet {
                    println!("{}", volume.name);
                } else {
                    table.row(["local".into(), volume.name]);
                }
            }
            if !quiet {
                table.print();
            }
        }
        ComposeCmd::Version { short } => println!("{}{}", if short { "" } else { "Open RustDock, versão " }, env!("CARGO_PKG_VERSION")),
        ComposeCmd::Down { volumes, rmi, timeout, remove_orphans: _ } => {
            let options = DownOptions { volumes, built_images: rmi.as_deref() == Some("local"), all_images: rmi.as_deref() == Some("all"), timeout };
            compose::down(engine, &place.running_name()?, &options, tell)?;
        }
        ComposeCmd::Build { no_cache, pull, services } => compose::build_all(engine, &place.project()?, &services, &profiles, no_cache, pull, tell)?,
        ComposeCmd::Pull { services } => compose::pull_all(engine, &place.project()?, &services, &profiles, tell)?,
        ComposeCmd::Start { services } => compose::start(engine, some(find(&services)?)?, tell)?,
        ComposeCmd::Stop { timeout, services } => compose::stop(engine, some(find(&services)?)?, timeout, tell)?,
        ComposeCmd::Restart { timeout, services } => compose::restart(engine, some(find(&services)?)?, timeout, tell)?,
        ComposeCmd::Ps { all, quiet, only_services, format, services } => {
            let mut list = find(&services)?;
            list.retain(|c| all || c.state.status.is_active());
            if only_services {
                list.dedup_by_key(|c| compose::service_of(c).to_string());
                list.iter().for_each(|c| println!("{}", compose::service_of(c)));
            } else if let Some(format) = format.filter(|f| f != "table") {
                containers_command::print(engine, &list, &format)?;
            } else if quiet {
                list.iter().for_each(|c| println!("{}", c.config.id));
            } else {
                table(&list);
            }
        }
        ComposeCmd::Logs { follow, tail, no_log_prefix, services } => {
            let tail = super::containers::tail(tail.as_deref())?;
            let list = some(find(&services)?)?;
            show_logs(engine, list.iter().map(|c| (c, 0)).collect(), tail, follow, !no_log_prefix);
        }
        ComposeCmd::Exec { no_tty, env, workdir, user, index, mut words } => {
            let (command, service) = (words.split_off(1), words.remove(0));
            let c = nth(&service, index)?;
            let tty = !no_tty && has_terminal();
            let options = rd_engine::container::ExecOptions { argv: command, env, workdir, user, tty, ..Default::default() };
            return engine.exec_container(&c.config.id, options).or_else(not_started);
        }
        ComposeCmd::Run { rm, detach, no_deps, no_tty, env, name, workdir, user, entrypoint, publish, service_ports, volumes, mut words } => {
            let (command, service) = (words.split_off(1), words.remove(0));
            let project = place.project()?;
            let mut wanted = Vec::new();
            for port in &publish {
                wanted.extend(compose::model::port(port)?);
            }
            if service_ports {
                wanted.extend(project.service(&service)?.ports.iter().cloned());
            }
            let ports = ports(false, wanted, [].into_iter())?;
            let mounts = volumes.iter().map(|v| resolve(engine, parse::volume(v)?)).collect::<Result<Vec<_>>>()?;
            let entrypoint = entrypoint.as_deref().map(parse::words).transpose()?;
            let change = |options: &mut rd_engine::CreateOptions| {
                options.ports = ports;
                options.mounts.retain(|m| !mounts.iter().any(|new| new.target == m.target));
                options.mounts.extend(mounts);
                options.workdir = workdir.or(options.workdir.take());
                options.user = user.or(options.user.take());
                if entrypoint.is_some() {
                    options.entrypoint = entrypoint;
                    options.command.clear();
                }
                options.tty = !no_tty && !detach && has_terminal();
                options.open_stdin = !detach;
                options.auto_remove = rm;
                options.restart = None;
                options.env.extend(env);
                if !command.is_empty() {
                    options.command = command;
                }
                if name.is_some() {
                    options.name = name;
                }
            };
            let c = compose::one_off(engine, &project, &service, !no_deps, change, tell)?;
            if detach {
                engine.start_container(&c.config.id)?;
                println!("{}", c.config.name);
                return Ok(0);
            }
            return engine.run_foreground(&c.config.id).or_else(not_started);
        }
        ComposeCmd::Config { format, profiles: true, .. } => {
            let _ = format;
            let all: std::collections::BTreeSet<String> = place.project()?.services.into_values().flat_map(|s| s.profiles).collect();
            all.iter().for_each(|p| println!("{p}"));
        }
        ComposeCmd::Config { quiet, services, images, volumes, format, .. } => {
            let project = place.project()?;
            project.warnings.iter().for_each(|w| eprintln!("aviso: {w}"));
            match (quiet, services, images, volumes) {
                (true, ..) => {}
                (_, true, ..) => project.services.keys().for_each(|s| println!("{s}")),
                (_, _, true, _) => project.services.values().for_each(|s| println!("{}", s.image)),
                (_, _, _, true) => project.volumes.keys().for_each(|v| println!("{v}")),
                _ => {
                    let mut whole = place.whole()?.0;
                    whole["name"] = project.name.into();
                    println!("{}", if format == "json" { serde_json::to_string_pretty(&whole)? } else { compose::yaml::write(&whole) });
                }
            }
        }
        ComposeCmd::Ls { quiet } => {
            let mut table = Table::new(["NOME", "STATUS", "ARQUIVOS"], &[]);
            for (name, list) in compose::projects(engine)? {
                if quiet {
                    println!("{name}");
                    continue;
                }
                let on = list.iter().filter(|c| c.state.status.is_active()).count();
                let files = list[0].config.labels.get(compose::FILES).cloned().unwrap_or_default();
                table.row([name, format!("{on} de {} em execução", list.len()), files]);
            }
            if !quiet {
                table.print();
            }
        }
    }
    Ok(0)
}

fn some(list: Vec<ContainerRecord>) -> Result<Vec<ContainerRecord>> {
    if list.is_empty() {
        bail!("este projeto não tem contêineres; suba com: rustdock compose up -d");
    }
    Ok(list)
}

fn has_terminal() -> bool {
    std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
}

fn table(list: &[ContainerRecord]) {
    let mut table = Table::new(["NOME", "IMAGEM", "COMANDO", "SERVIÇO", "STATUS", "PORTAS"], &[]);
    for c in list {
        let ports: Vec<String> = c.config.ports.iter().map(|p| p.short()).collect();
        table.row([
            c.config.name.clone(),
            short_line(&c.config.image_ref, 30),
            format!("\"{}\"", short_line(&c.config.argv.join(" "), 24)),
            compose::service_of(c).to_string(),
            status(c),
            ports.join(", "),
        ]);
    }
    table.print();
}

/// O andamento vai para a saída de erro: a outra é dos dados e dos registros.
#[derive(Default)]
struct Screen(Progress);

impl Screen {
    fn show(&mut self, say: Say) {
        match say {
            Say::Done(text) => eprintln!("✓ {text}"),
            Say::Doing(text) => eprintln!("… {text}"),
            Say::Warning(text) => eprintln!("aviso: {text}"),
            Say::Download(event) => self.0.event(event),
            Say::Build(event) => super::build::show(event, &mut self.0),
        }
    }
}

fn up(engine: &Engine, place: &Where, profiles: Vec<String>, a: ComposeUp) -> Result<i32> {
    let options = UpOptions {
        scale: scales(&a.scale)?,
        no_start: a.no_start,
        services: a.services,
        profiles,
        build: a.build,
        no_build: a.no_build,
        pull: a.pull.map(|p| p.to_policy()),
        force_recreate: a.force_recreate,
        no_recreate: a.no_recreate,
        no_deps: a.no_deps,
        remove_orphans: a.remove_orphans,
        wait: a.wait,
        wait_limit: a.wait_timeout.map(Duration::from_secs),
        timeout: a.timeout,
    };
    let project = place.project()?;
    if let Some(name) = &a.exit_code_from {
        project.service(name)?;
    }
    // O que eles já tinham escrito antes não aparece de novo.
    let old: BTreeMap<String, usize> = compose::containers(engine, &project.name, &[])?
        .into_iter()
        .map(|c| (c.config.id.clone(), if c.state.status.is_active() { usize::MAX } else { lines(engine, &c) }))
        .collect();
    let mut screen = Screen::default();
    let list = compose::up(engine, &project, &options, &mut |say| screen.show(say))?;
    if a.detach || a.wait || a.no_start {
        return Ok(0);
    }

    // Ctrl+C para tudo com calma; de novo, à força.
    catch_interrupt();
    let begin = |c: &ContainerRecord| match old.get(&c.config.id) {
        Some(&usize::MAX) => lines(engine, c),
        Some(&n) => n,
        None => 0,
    };
    let shown = |c: &ContainerRecord| project.services.get(compose::service_of(c)).is_none_or(|s| s.attach);
    let sources: Vec<_> = list.iter().filter(|c| shown(c)).map(|c| (c, begin(c))).collect();
    let watched: Vec<String> = project.services.values().filter(|s| a.watch && !s.watch.is_empty() && list.iter().any(|c| compose::service_of(c) == s.name)).map(|s| s.name.clone()).collect();
    if a.watch && watched.is_empty() {
        bail!("nenhum serviço tem develop: com watch: no arquivo");
    }
    let interrupted = || INTERRUPTED.load(Ordering::Relaxed);
    let over = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let logs = scope.spawn(|| show_logs(engine, sources, None, true, true));
        let watching = a.watch.then(|| {
            scope.spawn(|| {
                let show = |list: Vec<(ContainerRecord, usize)>| {
                    scope.spawn(move || show_logs(engine, list.iter().map(|(c, n)| (c, *n)).collect(), None, true, true));
                };
                compose::watch::watch(engine, &project, &watched, &|| interrupted() > 0 || over.load(Ordering::Relaxed), &mut { show }, &mut |say| Screen::default().show(say))
            })
        });
        // Quem manda parar, com o código dele.
        let ended = || {
            let list = compose::containers(engine, &project.name, &[]).unwrap_or_default();
            let mut over = list.iter().filter(|c| !c.state.status.is_active() && c.state.exit_code.is_some());
            match &a.exit_code_from {
                Some(name) => over.find(|c| compose::service_of(c) == name.as_str()),
                None => over.next().filter(|_| a.abort_on_container_exit),
            }
            .and_then(|c| c.state.exit_code)
        };
        let mut code = None;
        let mut turn = 0;
        while interrupted() == 0 && code.is_none() && (!logs.is_finished() || watching.as_ref().is_some_and(|w| !w.is_finished())) {
            std::thread::sleep(Duration::from_millis(100));
            turn += 1;
            if turn % 5 == 0 {
                code = ended();
            }
        }
        code = code.or_else(ended);
        if interrupted() == 0 && code.is_none() {
            return watching.map_or(Ok(0), |w| w.join().map_err(|_| anyhow!("o watch parou no meio"))?.map(|()| 0));
        }
        eprintln!("\n… parando tudo (Ctrl+C de novo força)");
        // O watch pode ter trocado alguns.
        let names: Vec<&str> = list.iter().map(compose::service_of).collect();
        let list: Vec<_> = compose::containers(engine, &project.name, &[])?.into_iter().filter(|c| names.contains(&compose::service_of(c))).collect();
        over.store(true, Ordering::Relaxed);
        let (going, timeout) = (list.clone(), a.timeout);
        let stopping = scope.spawn(move || compose::stop(engine, going, timeout, &mut |say| Screen::default().show(say)));
        while !stopping.is_finished() {
            if interrupted() > 1 {
                list.iter().for_each(|c| drop(engine.kill_container(&c.config.id, None)));
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        stopping.join().map_err(|_| anyhow!("não deu para parar tudo"))??;
        Ok(code.unwrap_or(130))
    })
}

fn scales(items: &[String]) -> Result<BTreeMap<String, u32>> {
    let one = |text: &String| {
        let (name, n) = text.split_once('=').ok_or_else(|| anyhow!("{text}: escreva serviço=número"))?;
        Ok((name.to_string(), n.parse().map_err(|_| anyhow!("{text}: '{n}' não é um número"))?))
    };
    items.iter().map(one).collect()
}

static INTERRUPTED: AtomicUsize = AtomicUsize::new(0);

fn catch_interrupt() {
    #[cfg(unix)]
    {
        extern "C" fn count(_: libc::c_int) {
            INTERRUPTED.fetch_add(1, Ordering::Relaxed);
        }
        let count = count as extern "C" fn(libc::c_int) as libc::sighandler_t;
        unsafe {
            libc::signal(libc::SIGINT, count);
            libc::signal(libc::SIGTERM, count);
        }
    }
}

fn lines(engine: &Engine, c: &ContainerRecord) -> usize {
    let mut count = 0;
    let _ = engine.container_logs(&c.config.id, None, false, &mut |_| count += 1);
    count
}

/// Todos ao mesmo tempo, cada linha com o nome de quem escreveu. O número é
/// quantas linhas pular.
fn show_logs(engine: &Engine, list: Vec<(&ContainerRecord, usize)>, tail: Option<usize>, follow: bool, prefix: bool) {
    const COLORS: [u8; 6] = [36, 33, 32, 35, 34, 31];
    let color = std::io::stdout().is_terminal();
    let short = |c: &ContainerRecord| {
        let project = c.config.labels.get(rd_engine::PROJECT).map_or("", String::as_str);
        c.config.name.strip_prefix(&format!("{project}-")).unwrap_or(&c.config.name).to_string()
    };
    let width = list.iter().map(|(c, _)| short(c).chars().count()).max().unwrap_or(0);
    let out = Mutex::new(std::io::stdout());
    let one = |(i, (c, skip)): (usize, (&ContainerRecord, usize))| {
        let name = match (prefix, color) {
            (false, _) => String::new(),
            (true, false) => format!("{:<width$} | ", short(c)),
            (true, true) => format!("\x1b[{}m{:<width$} |\x1b[0m ", COLORS[i % COLORS.len()], short(c)),
        };
        let mut seen = 0;
        let _ = engine.container_logs(&c.config.id, tail, follow, &mut |line| {
            seen += 1;
            if seen > skip {
                let mut out = out.lock().unwrap();
                let _ = writeln!(out, "{name}{line}").and_then(|()| out.flush());
            }
        });
    };
    if !follow {
        list.into_iter().enumerate().for_each(one);
        return;
    }
    let one = &one;
    std::thread::scope(|scope| {
        for source in list.into_iter().enumerate() {
            scope.spawn(move || one(source));
        }
    });
}
