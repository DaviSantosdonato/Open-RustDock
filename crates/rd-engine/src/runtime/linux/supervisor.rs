//! Quem cuida de um contêiner do começo ao fim: um processo por contêiner, que
//! continua vivo depois que o terminal ou o aplicativo fecha.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use rd_core::error::{Error, Result};

use super::cgroup::Cgroup;
use super::host_net::{publish, Cable};
use super::hub::Hub;
use super::init::ISOLATED;
use super::launch::{launch, Failure};
use super::sys::{self, Doing};
use super::terminal::{self, pump};
use crate::container::{write_piece, ContainerRecord, Extra, Health, Status};
use crate::network::Network;
use crate::runtime::{BindMount, Guard, InitSpec, Program, Rootfs};
use crate::util::now_rfc3339;
use crate::Engine;

const STARTED: &str = "iniciado";

/// Liga o contêiner em um processo separado e volta quando o programa dele
/// começou de verdade, ou com o motivo de não ter começado.
pub fn start_detached(engine: &Engine, id: &str) -> Result<()> {
    let mut cmd = Command::new("/proc/self/exe");
    cmd.arg("__supervise").arg(id).env("RUSTDOCK_HOME", engine.store.root());
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    // Sessão própria: fechar a janela que ligou o contêiner não o derruba.
    unsafe { cmd.pre_exec(|| sys::check(libc::setsid()).map(drop)) };
    let mut child = cmd.spawn().map_err(|e| Error::other(format!("abrir o processo do contêiner: {e}")))?;
    let mut answer = String::new();
    if let Some(mut out) = child.stdout.take() {
        let _ = out.read_to_string(&mut answer);
    }
    if answer == STARTED {
        // Recolhe o processo quando terminar, para programas que ficam abertos.
        std::thread::spawn(move || child.wait());
        return Ok(());
    }
    let _ = child.wait();
    Err(match serde_json::from_str::<Failure>(&answer) {
        Ok(f) => Error::Program { code: f.code, reason: f.reason },
        Err(_) => Error::other("o processo que cuida do contêiner parou antes da hora"),
    })
}

/// Cuida do contêiner até o fim. `attach` liga este terminal a ele.
pub fn supervise(engine: &Engine, id: &str, attach: bool) -> Result<i32> {
    let result = Supervisor::new(engine, id, attach).and_then(|mut s| {
        let code = s.run()?;
        // Quem espera o fim lê daqui, mesmo que o contêiner já tenha saído.
        let _ = write!(s.owned, "{code}");
        Ok(code)
    });
    if let (false, Err(e)) = (attach, &result) {
        let failure = match e {
            Error::Program { code, reason } => Failure::new(*code, reason),
            other => Failure::new(126, other),
        };
        print!("{}", serde_json::to_string(&failure).unwrap_or_default());
        let _ = io::stdout().flush();
    }
    result
}

struct Supervisor<'a> {
    engine: &'a Engine,
    rec: ContainerRecord,
    /// A principal primeiro.
    networks: Vec<Network>,
    attach: bool,
    announced: bool,
    /// Enquanto existir, ninguém mais cuida deste contêiner.
    owned: File,
}

impl<'a> Supervisor<'a> {
    fn new(engine: &'a Engine, id: &str, attach: bool) -> Result<Self> {
        let owned = engine.own_container(id)?;
        let rec = engine.prepare_start(id)?;
        let networks = rec.config.networks().map(|n| engine.get_network(n)).collect::<Result<_>>()?;
        Ok(Supervisor { engine, rec, networks, attach, announced: false, owned })
    }

    fn id(&self) -> &str {
        &self.rec.config.id
    }

    fn run(&mut self) -> Result<i32> {
        for sig in [libc::SIGINT, libc::SIGQUIT] {
            // Em primeiro plano o Ctrl+C chega direto ao contêiner.
            sys::on_signal(sig, libc::SIG_IGN);
        }
        if let Err(e) = self.publish_ports() {
            return Err(self.never_started(Failure::from(e)));
        }
        let mut quick_failures = 0u32;
        loop {
            let started = Instant::now();
            if let Err(e) = super::attendant::call_if_needed(self.engine, &self.rec) {
                eprintln!("{e}");
                if !self.announced {
                    return Err(self.never_started(Failure::new(126, e)));
                }
            }
            // Enquanto rodava podem ter mudado o nome, os limites ou as redes.
            if self.announced {
                if let Ok(rec) = self.engine.read_record(self.id()) {
                    let networks = rec.config.networks().map(|n| self.engine.get_network(n)).collect::<Result<_>>();
                    self.networks = networks.unwrap_or_else(|_| std::mem::take(&mut self.networks));
                    self.rec = rec;
                }
            }
            let code = match self.run_once() {
                Ok(code) => code,
                Err(failure) if !self.announced => return Err(self.never_started(failure)),
                Err(failure) => {
                    self.update(|r| r.state.error = Some(failure.reason.clone()));
                    failure.code
                }
            };
            let rec = self.update(|r| {
                r.state.status = Status::Exited;
                r.state.pid = None;
                r.state.cgroup = None;
                r.state.health = None;
                r.state.exit_code = Some(code);
                r.state.finished_at = Some(now_rfc3339());
            });
            refresh_hosts(self.engine, &self.networks);
            let Some(rec) = rec else { return Ok(code) };
            self.engine.container_event(&rec, "die", &[("exitCode", code.to_string())]);
            if rec.config.auto_remove {
                self.engine.delete_container(&rec, true)?;
                return Ok(code);
            }
            quick_failures = if started.elapsed() > Duration::from_secs(10) { 0 } else { quick_failures + 1 };
            if !rec.config.should_restart(code, &rec.state) || !self.rest(quick_failures) {
                return Ok(code);
            }
        }
    }

    /// Espera antes de religar, cada vez mais se o programa cai logo ao abrir.
    /// `false` se a pessoa mandou parar enquanto isso.
    fn rest(&self, failures: u32) -> bool {
        let Some(_) = self.update(|r| {
            r.state.status = Status::Restarting;
            r.state.restart_count += 1;
        }) else {
            return false;
        };
        let until = Instant::now() + Duration::from_millis(100 << failures.min(9)).min(Duration::from_secs(60));
        while Instant::now() < until {
            std::thread::sleep(Duration::from_millis(100));
            if self.engine.read_record(self.id()).map_or(true, |r| r.state.stop_requested) {
                self.update(|r| r.state.status = Status::Exited);
                return false;
            }
        }
        true
    }

    fn update(&self, change: impl FnOnce(&mut ContainerRecord)) -> Option<ContainerRecord> {
        self.engine.update_record(self.id(), change).ok()
    }

    fn never_started(&self, failure: Failure) -> Error {
        self.update(|r| {
            r.state.status = Status::Exited;
            r.state.exit_code = Some(failure.code);
            r.state.error = Some(failure.reason.clone());
            r.state.finished_at = Some(now_rfc3339());
        });
        Error::Program { code: failure.code, reason: failure.reason }
    }

    fn publish_ports(&self) -> io::Result<()> {
        if self.networks.iter().all(|n| n.internal || !n.is_bridged()) || self.rec.config.ports.is_empty() {
            return Ok(());
        }
        // Só relê de vez em quando: um site movimentado abre muitas conexões.
        let (engine, id) = (Engine::open_at(self.engine.store.root()).map_err(|e| sys::invalid(e.to_string()))?, self.id().to_string());
        let known = Mutex::new((Instant::now(), self.rec.state.ip.as_ref().and_then(|ip| ip.parse().ok())));
        publish(&self.rec.config.ports, move || {
            let mut known = known.lock().unwrap();
            if known.0.elapsed() > Duration::from_secs(1) {
                *known = (Instant::now(), engine.read_record(&id).ok().and_then(|r| r.state.ip?.parse().ok()));
            }
            known.1
        })
    }

    fn run_once(&mut self) -> std::result::Result<i32, Failure> {
        let cfg = &self.rec.config;
        let dir = self.engine.container_dir(&cfg.id);
        let mut warnings = self.rec.state.warnings.clone();
        let spec = self.spec(&dir)?;

        let mut namespaces = ISOLATED;
        if !matches!(self.networks[0].kind.as_str(), "host" | "container") {
            namespaces |= libc::CLONE_NEWNET;
        }
        let common = |mode: &Option<String>| mode.as_ref().is_some_and(|m| m == "host" || m.starts_with("container:"));
        if common(&cfg.extra.pid_mode) {
            namespaces &= !libc::CLONE_NEWPID;
        }
        if common(&cfg.extra.ipc_mode) {
            namespaces &= !libc::CLONE_NEWIPC;
        }
        if !sys::is_root() {
            namespaces |= libc::CLONE_NEWUSER;
        }
        let keyboard = self.attach && cfg.open_stdin;
        let mut outputs = Vec::new();
        let mut input = None;
        let mut run = launch("__init", namespaces, |cmd| {
            if cfg.tty {
                // O terminal nasce lá dentro e chega pelo canal.
                cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
                return;
            }
            cmd.stdin(match sys::pipe() {
                _ if keyboard => Stdio::inherit(),
                Ok((from, to)) if cfg.open_stdin => {
                    input = Some(File::from(to));
                    from.into()
                }
                _ => Stdio::null(),
            });
            if let (Ok((out, out_w)), Ok((err, err_w))) = (sys::pipe(), sys::pipe()) {
                cmd.stdout(out_w).stderr(err_w);
                outputs = vec![(1, File::from(out)), (2, File::from(err))];
            }
        })
        .doing("isolar o contêiner")?;

        let cgroup = Cgroup::create(cfg, &mut warnings);
        if let Some(group) = &cgroup {
            group.add(run.pid()).doing("aplicar os limites")?;
        }
        let mut cables = Vec::new();
        for (i, net) in self.networks.iter().enumerate().take(spec.bridges.len()) {
            cables.push(Cable::plug(net, i, &cfg.id, run.pid(), &mut warnings)?);
        }
        let master = run.begin(&spec)?;

        sys::forward_signals(run.pid(), [libc::SIGTERM].into_iter().chain(self.attach.then_some(libc::SIGHUP)));
        let log = Arc::new(Mutex::new(Log::open(self.engine.container_log_path(&cfg.id), &cfg.extra)));
        let mut terminal = None;
        if let Some(master) = master {
            if self.attach {
                terminal = terminal::Bridge::connect(&master).ok();
            }
            outputs = vec![(1, master)];
        }
        let window = outputs.first().filter(|_| cfg.tty).and_then(|(_, m)| m.try_clone().ok());
        let keys = if cfg.open_stdin { input.or_else(|| window.as_ref()?.try_clone().ok()) } else { None };
        let guests = Hub::open(&dir, keys, window, cfg.extra.stdin_once && !cfg.tty);
        let readers: Vec<_> = outputs.into_iter().map(|(fd, from)| record(from, fd, log.clone(), guests.hub(), self.attach)).collect();

        let now = self.update(|r| {
            r.state.status = Status::Running;
            r.state.pid = Some(run.pid());
            r.state.cgroup = cgroup.as_ref().map(|c| c.path().display().to_string());
            r.state.started_at = Some(now_rfc3339());
            r.state.finished_at = None;
            r.state.exit_code = None;
            r.state.error = None;
            r.state.oom_killed = false;
            r.state.warnings = warnings;
            r.state.health = r.config.healthcheck.as_ref().map(|_| Health::Starting);
        });
        if let Some(rec) = &now {
            self.engine.container_event(rec, "start", &[]);
        }
        if now.is_none_or(|r| r.state.stop_requested) {
            // Mandaram parar bem na hora em que religava.
            let _ = sys::signal(run.pid(), libc::SIGKILL);
        }
        refresh_hosts(self.engine, &self.networks);
        self.announce();

        let code = std::thread::scope(|scope| {
            // Solto no fim, ele avisa a verificação de saúde que acabou.
            let (_running, ended) = mpsc::channel::<()>();
            let (engine, config) = (self.engine, &self.rec.config);
            if let Some(check) = &config.healthcheck {
                scope.spawn(move || check.watch(engine, &config.id, &ended));
            }
            run.wait()
        });
        if cgroup.as_ref().is_some_and(Cgroup::ran_out_of_memory) {
            self.update(|r| r.state.oom_killed = true);
        }
        // Os limites saem primeiro: isso encerra o que tiver sobrado e solta
        // as saídas que os leitores esperam terminar.
        drop(cgroup);
        for reader in readers {
            let _ = reader.join();
        }
        drop(guests);
        drop(terminal);
        Ok(code)
    }

    fn announce(&mut self) {
        if !self.announced && !self.attach {
            print!("{STARTED}");
            let _ = io::stdout().flush();
            sys::close_stdout();
        }
        self.announced = true;
    }

    fn spec(&self, dir: &Path) -> io::Result<InitSpec> {
        let cfg = &self.rec.config;
        let part = |name: &str| dir.join(name);
        let rootfs = if part("upper").is_dir() {
            let lower = self.engine.store.rootfs_dir().join(&cfg.image_id);
            if !lower.is_dir() {
                return Err(io::Error::new(io::ErrorKind::NotFound, format!("a imagem {} foi apagada do disco; baixe de novo", cfg.image_ref)));
            }
            Rootfs::Overlay { lower, upper: part("upper"), work: part("work"), merged: part("rootfs") }
        } else {
            Rootfs::Folder(part("rootfs"))
        };

        let mut mounts = Vec::new();
        for m in &cfg.mounts {
            if m.kind == "tmpfs" {
                mounts.push(BindMount { source: PathBuf::from(&m.source), target: m.target.clone(), read_only: m.read_only, in_memory: true });
                continue;
            }
            let source = if m.kind == "volume" { self.engine.volume_data_dir(&m.source) } else { PathBuf::from(&m.source) };
            if !source.exists() {
                return Err(io::Error::new(io::ErrorKind::NotFound, format!("não existe no computador: {}", m.source)));
            }
            mounts.push(BindMount { source, target: m.target.clone(), read_only: m.read_only, in_memory: false });
        }
        // Ficam fora da imagem e entram por cima: o motor atualiza os nomes
        // sem mexer nos arquivos do contêiner.
        let running = self.engine.list_containers(false).unwrap_or_default();
        let files = [
            ("hosts", "/etc/hosts", hosts(&self.rec, &running, &self.networks)),
            ("hostname", "/etc/hostname", format!("{}\n", cfg.hostname)),
            ("resolv.conf", "/etc/resolv.conf", resolvers(&self.networks[0], &cfg.extra)),
        ];
        let landlord = self.networks[0].owner().map(|id| self.engine.container_dir(id));
        for (name, target, text) in files {
            if mounts.iter().any(|m| m.target == target) {
                continue;
            }
            if let Some(source) = landlord.as_ref().filter(|_| name != "hostname").map(|dir| dir.join(name)) {
                // Mesma rede, mesmos nomes.
                mounts.push(BindMount { source, target: target.into(), read_only: false, in_memory: false });
            } else {
                fs::write(part(name), text)?;
                mounts.push(BindMount { source: part(name), target: target.into(), read_only: false, in_memory: false });
            }
        }
        // Pasta de fora antes da de dentro, senão uma esconderia a outra.
        mounts.sort_by(|a, b| a.target.cmp(&b.target));

        let bridges = self.networks.iter().filter_map(|n| n.ends(&self.rec)).collect();
        let env: BTreeMap<_, _> = cfg.env.iter().filter_map(|e| e.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect();
        let guard = Guard::new(&cfg.extra).map_err(|e| sys::invalid(e.to_string()))?;
        let program = Program { argv: cfg.argv.clone(), env, workdir: cfg.workdir.clone(), user: cfg.user.clone(), tty: cfg.tty, guard };
        let of = |id: &str| -> io::Result<i32> {
            let other = self.engine.get_container(id).map_err(|e| sys::invalid(e.to_string()))?;
            let pid = other.state.pid.filter(|_| other.state.status == Status::Running);
            pid.ok_or_else(|| sys::invalid(format!("o contêiner {} precisa estar em execução, porque este divide partes com ele", other.config.name)))
        };
        Ok(InitSpec {
            rootfs,
            hostname: cfg.hostname.clone(),
            mounts,
            bridges,
            program,
            share_pid: Extra::shares_with(&cfg.extra.pid_mode).map(of).transpose()?,
            share_ipc: Extra::shares_with(&cfg.extra.ipc_mode).map(of).transpose()?,
            share_net: self.networks[0].owner().map(of).transpose()?,
            secrets: cfg.extra.secrets.iter().map(|s| self.engine.open_secret(&s.id).map(hex::encode).map_err(|e| sys::invalid(format!("segredo {}: {e}", s.name)))).collect::<io::Result<_>>()?,
            extra: cfg.extra.clone(),
        })
    }
}

/// Quem resolve nomes na internet. Um endereço local do computador (como o do
/// systemd-resolved) não existe dentro do contêiner.
fn resolvers(net: &Network, extra: &Extra) -> String {
    let base = if net.kind == "none" { String::new() } else { own_resolvers(net) };
    let replaced = |line: &&str| {
        let word = line.split_whitespace().next().unwrap_or("");
        !(word == "nameserver" && !extra.dns.is_empty() || matches!(word, "search" | "domain") && !extra.dns_search.is_empty() || word == "options" && !extra.dns_options.is_empty())
    };
    let mut out: String = base.lines().filter(replaced).map(|l| format!("{l}\n")).collect();
    extra.dns.iter().for_each(|ip| out.push_str(&format!("nameserver {ip}\n")));
    if !extra.dns_search.is_empty() && extra.dns_search != ["."] {
        out.push_str(&format!("search {}\n", extra.dns_search.join(" ")));
    }
    if !extra.dns_options.is_empty() {
        out.push_str(&format!("options {}\n", extra.dns_options.join(" ")));
    }
    out
}

pub fn own_resolvers(net: &Network) -> String {
    let own = |text: String| -> String {
        let useful = |l: &&str| !l.trim_start().starts_with("nameserver") || net.kind == "host" || !l.contains(" 127.");
        text.lines().filter(useful).map(|l| format!("{l}\n")).collect()
    };
    ["/etc/resolv.conf", "/run/systemd/resolve/resolv.conf"]
        .iter()
        .filter_map(|path| crate::util::read_system_file(path).map(own))
        .find(|text| text.contains("nameserver"))
        .unwrap_or_else(|| "nameserver 1.1.1.1\nnameserver 8.8.8.8\n".into())
}

/// `/etc/hosts` de um contêiner: ele mesmo, os nomes fixos que pediram e os
/// vizinhos de cada rede, pelo nome e pelos apelidos.
fn hosts(rec: &ContainerRecord, running: &[ContainerRecord], nets: &[Network]) -> String {
    let mut out = String::from("127.0.0.1 localhost\n::1 localhost ip6-localhost ip6-loopback\n");
    let mut add = |ip: &str, c: &ContainerRecord| {
        let aliases: String = c.config.aliases.iter().map(|a| format!(" {a}")).collect();
        out.push_str(&format!("{ip} {} {}{aliases}\n", c.config.name, c.config.hostname));
    };
    add(rec.state.ip.as_deref().unwrap_or("127.0.0.1"), rec);
    rec.state.ips6.values().next().into_iter().for_each(|ip| add(ip, rec));
    for c in running.iter().filter(|c| c.config.id != rec.config.id) {
        // Em mais de uma rede em comum, um endereço basta.
        // No Kubernetes quem dá os nomes é o DNS do cluster.
        let shared = || nets.iter().filter(|n| n.is_bridged() && !n.labels.contains_key(crate::KUBE));
        for ip in [shared().find_map(|n| c.address(&n.name)), shared().find_map(|n| c.address6(&n.name))].into_iter().flatten() {
            add(ip, c);
        }
    }
    for (name, ip) in rec.config.extra_hosts.iter().filter_map(|h| h.split_once(':')) {
        let gateway = nets[0].gateway.as_deref().unwrap_or("127.0.0.1");
        out.push_str(&format!("{} {name}\n", if ip == "host-gateway" { gateway } else { ip }));
    }
    out
}

/// Reescreve os nomes nos contêineres destas redes. Grava no mesmo arquivo,
/// sem trocar, porque é ele que está montado lá dentro.
pub fn refresh_hosts(engine: &Engine, nets: &[Network]) {
    let running = engine.list_containers(false).unwrap_or_default();
    let shares = |c: &&ContainerRecord| nets.iter().any(|n| n.is_bridged() && c.config.networks().any(|m| *m == n.name));
    for rec in running.iter().filter(shares) {
        let nets: Vec<Network> = rec.config.networks().filter_map(|n| engine.get_network(n).ok()).collect();
        if !nets.is_empty() {
            let _ = fs::write(engine.container_dir(&rec.config.id).join("hosts"), hosts(rec, &running, &nets));
        }
    }
}

/// Guarda o que sai do contêiner, manda para quem acompanha e, se pedido,
/// mostra neste terminal.
fn record(mut from: File, fd: i32, log: Arc<Mutex<Log>>, guests: Arc<Hub>, show: bool) -> JoinHandle<()> {
    std::thread::spawn(move || {
        let mut screen = show.then(|| sys::dup(fd).ok()).flatten().map(File::from);
        pump(&mut from, |bytes| {
            log.lock().unwrap().write(fd as u8, bytes);
            guests.send(fd as u8, bytes);
            if let Some(out) = &mut screen {
                let _ = out.write_all(bytes);
            }
            Ok(())
        });
    })
}

/// O registro do contêiner. Quando fica grande, guarda uma volta e recomeça:
/// um programa falador não enche o disco.
struct Log {
    path: PathBuf,
    file: Option<File>,
    size: u64,
    max: u64,
    /// Quantos cheios ficam guardados, além do atual.
    old: u32,
}

impl Log {
    fn open(path: PathBuf, extra: &Extra) -> Log {
        Log::reopen(path, extra.log_size.unwrap_or(32 << 20), extra.log_files.unwrap_or(2) - 1)
    }

    fn reopen(path: PathBuf, max: u64, old: u32) -> Log {
        let file = OpenOptions::new().create(true).append(true).open(&path).ok();
        let size = file.as_ref().and_then(|f| f.metadata().ok()).map_or(0, |m| m.len());
        Log { path, file, size, max, old }
    }

    fn write(&mut self, stream: u8, bytes: &[u8]) {
        if self.size > self.max {
            // O mais velho cai fora quando o de antes toma o lugar dele.
            for n in (1..self.old).rev() {
                let _ = fs::rename(self.path.with_extension(format!("log.{n}")), self.path.with_extension(format!("log.{}", n + 1)));
            }
            let _ = if self.old == 0 { fs::remove_file(&self.path) } else { fs::rename(&self.path, self.path.with_extension("log.1")) };
            *self = Log::reopen(std::mem::take(&mut self.path), self.max, self.old);
        }
        if let Some(file) = &mut self.file {
            if write_piece(file, stream, bytes).is_ok() {
                self.size += bytes.len() as u64;
            }
        }
    }
}
