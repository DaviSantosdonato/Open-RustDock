//! `compose`.

use std::collections::BTreeMap;
use std::io::{IsTerminal, Write};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use rd_engine::container::ContainerRecord;
use rd_engine::Engine;

use super::containers::status;
use super::create::not_started;
use crate::args::{ComposeArgs, ComposeCmd, ComposeUp};
use crate::compose::{self, DownOptions, Say, UpOptions, Where};
use crate::output::{short_line, Progress, Table};

pub fn run(engine: &Engine, a: ComposeArgs) -> Result<i32> {
    let place = Where { files: a.file, name: a.project_name, env_files: a.env_file, folder: a.project_directory };
    let mut profiles = a.profile;
    if let Ok(more) = std::env::var("COMPOSE_PROFILES") {
        profiles.extend(more.split(',').filter(|p| !p.is_empty()).map(String::from));
    }
    let mut screen = Screen::default();
    let tell = &mut |say| screen.show(say);
    let find = |services: &[String]| compose::containers(engine, &place.running_name()?, services);
    match a.command {
        ComposeCmd::Up(up) => return self::up(engine, &place, profiles, up),
        ComposeCmd::Down { volumes, rmi, timeout, remove_orphans: _ } => {
            let options = DownOptions { volumes, built_images: rmi.as_deref() == Some("local"), all_images: rmi.as_deref() == Some("all"), timeout };
            compose::down(engine, &place.running_name()?, &options, tell)?;
        }
        ComposeCmd::Build { no_cache, pull, services } => compose::build_all(engine, &place.project()?, &services, &profiles, no_cache, pull, tell)?,
        ComposeCmd::Pull { services } => compose::pull_all(engine, &place.project()?, &services, &profiles, tell)?,
        ComposeCmd::Start { services } => compose::start(engine, some(find(&services)?)?, tell)?,
        ComposeCmd::Stop { timeout, services } => compose::stop(engine, some(find(&services)?)?, timeout, tell)?,
        ComposeCmd::Restart { timeout, services } => compose::restart(engine, some(find(&services)?)?, timeout, tell)?,
        ComposeCmd::Ps { all, quiet, services } => {
            let mut list = find(&services)?;
            list.retain(|c| all || c.state.status.is_active());
            if quiet {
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
            let list = find(std::slice::from_ref(&service))?;
            let c = list.into_iter().filter(|c| c.state.status.is_active()).nth(index.saturating_sub(1) as usize);
            let c = c.ok_or_else(|| anyhow!("o serviço {service} não está em execução"))?;
            let tty = !no_tty && has_terminal();
            let options = rd_engine::container::ExecOptions { argv: command, env, workdir, user, tty, ..Default::default() };
            return engine.exec_container(&c.config.id, options).or_else(not_started);
        }
        ComposeCmd::Run { rm, detach, no_deps, no_tty, env, name, mut words } => {
            let (command, service) = (words.split_off(1), words.remove(0));
            let project = place.project()?;
            let change = |options: &mut rd_engine::CreateOptions| {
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
        ComposeCmd::Config { quiet, services, images, volumes } => {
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
                    println!("{}", compose::yaml::write(&whole));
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
    let scale = |text: &String| {
        let (name, n) = text.split_once('=').ok_or_else(|| anyhow!("--scale {text}: escreva serviço=número"))?;
        Ok((name.to_string(), n.parse().map_err(|_| anyhow!("--scale {text}: '{n}' não é um número"))?))
    };
    let options = UpOptions {
        scale: a.scale.iter().map(scale).collect::<Result<BTreeMap<_, _>>>()?,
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
    // O que eles já tinham escrito antes não aparece de novo.
    let old: BTreeMap<String, usize> = compose::containers(engine, &project.name, &[])?
        .into_iter()
        .map(|c| (c.config.id.clone(), if c.state.status.is_active() { usize::MAX } else { lines(engine, &c) }))
        .collect();
    let mut screen = Screen::default();
    let list = compose::up(engine, &project, &options, &mut |say| screen.show(say))?;
    if a.detach || a.wait {
        return Ok(0);
    }

    // Ctrl+C para tudo com calma; de novo, à força.
    catch_interrupt();
    let begin = |c: &ContainerRecord| match old.get(&c.config.id) {
        Some(&usize::MAX) => lines(engine, c),
        Some(&n) => n,
        None => 0,
    };
    let sources: Vec<_> = list.iter().map(|c| (c, begin(c))).collect();
    std::thread::scope(|scope| {
        let logs = scope.spawn(|| show_logs(engine, sources, None, true, true));
        while !logs.is_finished() && INTERRUPTED.load(Ordering::Relaxed) == 0 {
            std::thread::sleep(Duration::from_millis(100));
        }
        if INTERRUPTED.load(Ordering::Relaxed) == 0 {
            return Ok(0);
        }
        eprintln!("\n… parando tudo (Ctrl+C de novo força)");
        let stopping = scope.spawn(|| compose::stop(engine, list.clone(), a.timeout, &mut |say| Screen::default().show(say)));
        while !stopping.is_finished() {
            if INTERRUPTED.load(Ordering::Relaxed) > 1 {
                list.iter().for_each(|c| drop(engine.kill_container(&c.config.id, None)));
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        stopping.join().map_err(|_| anyhow!("não deu para parar tudo"))??;
        Ok(130)
    })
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
