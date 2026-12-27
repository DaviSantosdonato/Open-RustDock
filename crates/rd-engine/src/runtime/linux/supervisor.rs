//! Supervisor de contêiner (`__supervise <id>`): inicia o `__init` nos
//! namespaces, monta rede/cgroups/portas, junta os logs em `console.log`,
//! registra o código de saída e aplica a política de reinício.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::os::fd::{AsRawFd, RawFd};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use rd_core::error::{Error, Result};

use crate::container::{ContainerConfig, ContainerRecord, Status};
use crate::netlink::{self, Netlink};
use crate::network::Network;
use crate::runtime::linux::helpers::*;
use crate::runtime::{BindMount, BridgeNet, InitSpec};
use crate::util::now_rfc3339;
use crate::Engine;

/// Entrada do subcomando `__supervise`.
pub fn supervise(id: &str) -> Result<i32> {
    let engine = Engine::open()?;
    let exe = std::env::current_exe().map_err(|e| Error::other(format!("executável do RustDock: {e}")))?;
    let attach = std::env::var("RD_ATTACH").map(|v| v == "1").unwrap_or(false);
    let mut attempt: u32 = 0;

    loop {
        attempt += 1;
        let rec = match engine.read_record(id) {
            Ok(r) => r,
            Err(_) => return Ok(0), // contêiner removido enquanto estava parado
        };
        let res = run_once(&engine, &rec, &exe, attach, attempt);
        let code = match res {
            Ok(c) => c,
            Err(e) => {
                if let Ok(mut r) = engine.read_record(id) {
                    r.state.status = Status::Exited;
                    r.state.pid = None;
                    r.state.error = Some(e.to_string());
                    r.state.finished_at = Some(now_rfc3339());
                    let _ = engine.save_record(&r);
                }
                if attach {
                    eprintln!("rustdock: {e}");
                }
                return Err(e);
            }
        };
        let mut rec = match engine.read_record(id) {
            Ok(r) => r,
            Err(_) => return Ok(code),
        };
        if rec.config.auto_remove {
            // Dá um instante para o log terminar de chegar ao disco e remove tudo.
            std::thread::sleep(Duration::from_millis(40));
            let _ = engine.cleanup_removed_container(id);
            return Ok(code);
        }
        if !rec.state.stop_requested && should_restart(&rec.config.restart, code, rec.state.restart_count) {
            rec.state.restart_count += 1;
            rec.state.status = Status::Created;
            rec.state.pid = None;
            rec.state.error = None;
            let _ = engine.save_record(&rec);
            std::thread::sleep(Duration::from_millis(600));
            // Alguém iniciou ou parou o contêiner enquanto esperávamos.
            match engine.read_record(id) {
                Ok(r) if r.state.status == Status::Created && !r.state.stop_requested => continue,
                _ => return Ok(code),
            }
        }
        return Ok(code);
    }
}

fn should_restart(policy: &str, code: i32, already: u32) -> bool {
    if policy == "always" {
        return true;
    }
    let (is_failure_policy, max) = match policy {
        "on-failure" => (true, u32::MAX),
        s if s.starts_with("on-failure:") => {
            let n = s["on-failure:".len()..].parse::<u32>().unwrap_or(0);
            (true, n)
        }
        _ => (false, 0),
    };
    is_failure_policy && code != 0 && already < max
}

/// Últimas linhas do log (para explicar falhas de inicialização).
fn log_tail(engine: &Engine, id: &str) -> String {
    let data = fs::read(engine.container_log_path(id)).unwrap_or_default();
    let text = String::from_utf8_lossy(&data);
    let all: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    let tail: Vec<&str> = all.iter().rev().take(4).rev().cloned().collect();
    let joined = tail.join(" | ");
    if joined.chars().count() > 500 {
        joined.chars().take(500).collect()
    } else {
        joined
    }
}

fn ignore_signals_in_supervisor() {
    unsafe {
        for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT] {
            libc::signal(sig, libc::SIG_IGN);
        }
    }
}

fn read_one(fd: RawFd) -> io::Result<u8> {
    let mut b = [0u8; 1];
    loop {
        let n = unsafe { libc::read(fd, b.as_mut_ptr() as *mut libc::c_void, 1) };
        if n == 1 {
            return Ok(b[0]);
        }
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "fim inesperado"));
        }
        let e = io::Error::last_os_error();
        if e.raw_os_error() != Some(libc::EINTR) {
            return Err(e);
        }
    }
}

fn send_byte(fd: RawFd, b: u8) -> io::Result<()> {
    let r = unsafe { libc::write(fd, &b as *const u8 as *const libc::c_void, 1) };
    if r == 1 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn run_once(engine: &Engine, rec: &ContainerRecord, exe: &Path, attach: bool, attempt: u32) -> Result<i32> {
    let id = rec.config.id.clone();
    let cfg = rec.config.clone();
    let dir = engine.container_dir(&id);
    let rootfs = engine.container_rootfs(&id);
    if !rootfs.is_dir() {
        return Err(Error::other(format!("o rootfs do contêiner {} não existe mais ({})", cfg.name, rootfs.display())));
    }
    let rootless = !crate::runtime::is_root();
    let network = engine.get_network(&cfg.network)?;
    let mut warnings: Vec<String> = Vec::new();

    // ---------- rede: decide o modo ----------
    let (bridge_net, host_if, peer_if) = if network.is_bridged() {
        if rootless {
            return Err(Error::other(
                "a rede bridge precisa de root (CAP_NET_ADMIN/CAP_SYS_ADMIN). Rode com sudo ou use --network host",
            ));
        }
        let ip = rec
            .state
            .ip
            .clone()
            .ok_or_else(|| Error::other("o contêiner não tem IP alocado; remova e crie de novo"))?;
        let (_, prefix) = network
            .base_and_prefix()
            .ok_or_else(|| Error::other(format!("a rede {} não tem sub-rede IPv4 válida", network.name)))?;
        let gw = network
            .gateway_ip()
            .ok_or_else(|| Error::other(format!("a rede {} não tem gateway", network.name)))?;
        let (h, p) = crate::network::veth_iface_names(&network.name, &id);
        (
            Some(BridgeNet { peer_iface: p.clone(), ip, prefix, gateway: gw.to_string() }),
            Some(h),
            Some(p),
        )
    } else {
        (None, None, None)
    };

    // ---------- mounts (volumes nomeados viram pasta no host) ----------
    let mut binds: Vec<BindMount> = Vec::new();
    for m in &cfg.mounts {
        let source = if m.kind == "volume" {
            engine.volume_data_dir(&m.source)
        } else {
            PathBuf::from(&m.source)
        };
        if !source.exists() {
            return Err(Error::other(format!(
                "origem da montagem não existe no host: {} ({})",
                m.source,
                source.display()
            )));
        }
        binds.push(BindMount { source, target: m.target.clone(), read_only: m.read_only });
    }

    // ---------- arquivos de sistema ----------
    let mut sys_files: BTreeMap<String, String> = BTreeMap::new();
    let resolv = if network.kind == "none" {
        String::new()
    } else {
        fs::read_to_string("/etc/resolv.conf")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "nameserver 1.1.1.1\nnameserver 8.8.8.8\n".to_string())
    };
    sys_files.insert("/etc/resolv.conf".into(), resolv);
    // Fica fora do rootfs e entra por bind: o host atualiza os nomes sem
    // seguir caminhos que o contêiner possa ter trocado.
    let hosts_path = dir.join("hosts");
    let running = engine.list_containers(false)?;
    fs::write(&hosts_path, hosts_content(rec, &neighbors(&running, rec, &network))).map_err(|e| Error::io(&hosts_path, e))?;
    binds.push(BindMount { source: hosts_path, target: "/etc/hosts".into(), read_only: false });
    sys_files.insert("/etc/hostname".into(), format!("{}\n", cfg.hostname));

    // ---------- ambiente ----------
    let mut env: BTreeMap<String, String> = BTreeMap::new();
    for e in &cfg.env {
        if let Some((k, v)) = e.split_once('=') {
            env.insert(k.to_string(), v.to_string());
        }
    }

    // ---------- spec do __init ----------
    let spec = InitSpec {
        container_id: id.clone(),
        rootfs: rootfs.clone(),
        argv: cfg.argv.clone(),
        env,
        workdir: cfg.workdir.clone(),
        user: cfg.user.clone(),
        hostname: cfg.hostname.clone(),
        tty: cfg.tty,
        mounts: binds,
        bridge: bridge_net.clone(),
        sys_files,
        mount_sys: !rootless,
    };
    if let Ok(rd) = fs::read_dir(&dir) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if n.starts_with("run-") && n.ends_with(".json") {
                let _ = fs::remove_file(e.path());
            }
        }
    }
    let spec_path = dir.join(format!("run-{attempt}.json"));
    fs::write(&spec_path, serde_json::to_vec(&spec)?).map_err(|e| Error::io(&spec_path, e))?;

    // ---------- stdio ----------
    let mut cmd = Command::new(exe);
    cmd.arg("__init").arg(&spec_path).env("RUSTDOCK_HOME", engine.store.root());
    let mut master: Option<File> = None;
    let mut pipe_reader: Option<File> = None;
    if cfg.tty {
        let (m, slave) = open_pty().map_err(|e| Error::other(format!("alocar pty: {e}")))?;
        let fd = slave.as_raw_fd();
        cmd.stdin(stdio_from_fd(fd).map_err(|e| Error::other(format!("pty: {e}")))?);
        cmd.stdout(stdio_from_fd(fd).map_err(|e| Error::other(format!("pty: {e}")))?);
        cmd.stderr(stdio_from_fd(fd).map_err(|e| Error::other(format!("pty: {e}")))?);
        drop(slave);
        master = Some(m);
    } else {
        let (r, w) = pipe_cloexec().map_err(|e| Error::other(format!("pipe de saída: {e}")))?;
        let wfd = w.as_raw_fd();
        if attach && cfg.open_stdin {
            cmd.stdin(Stdio::inherit());
        } else {
            cmd.stdin(Stdio::null());
        }
        cmd.stdout(stdio_from_fd(wfd).map_err(|e| Error::other(format!("pipe: {e}")))?);
        cmd.stderr(stdio_from_fd(wfd).map_err(|e| Error::other(format!("pipe: {e}")))?);
        drop(w);
        pipe_reader = Some(File::from(r));
    }

    // ---------- pipes de sincronização ----------
    // A: filho avisa que o namespace de rede existe (filho escreve sync_w; pai lê sync_r)
    let (sync_r, sync_w) = pipe_cloexec().map_err(|e| Error::other(format!("pipe de sync: {e}")))?;
    // B: pai libera o filho para continuar (pai escreve go_w; filho lê go_r)
    let (go_r, go_w) = pipe_cloexec().map_err(|e| Error::other(format!("pipe de sync: {e}")))?;
    // C: filho avisa que terminou a inicialização (filho escreve ready_w; pai lê ready_r)
    let (ready_r, ready_w) = pipe_cloexec().map_err(|e| Error::other(format!("pipe de sync: {e}")))?;
    cmd.env("RD_SYNC_READ_END", go_r.as_raw_fd().to_string())
        .env("RD_SYNC_WRITE_END", sync_w.as_raw_fd().to_string())
        .env("RD_READY_FD", ready_w.as_raw_fd().to_string());

    let ns = NsFlags {
        mount: true,
        uts: true,
        ipc: true,
        pid: true,
        net: network.kind != "host",
        user: rootless,
    };
    let usync = if rootless {
        Some(handshake_pipe().map_err(|e| Error::other(format!("pipe de userns: {e}")))?)
    } else {
        None
    };
    let usync_fds = usync.as_ref().map(|h| (h.child_r.as_raw_fd(), h.child_w.as_raw_fd()));
    let keep = vec![go_r.as_raw_fd(), sync_w.as_raw_fd(), ready_w.as_raw_fd()];
    unsafe {
        install_pre_exec(&mut cmd, ns.bits(), usync_fds, keep);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| Error::other(format!("não deu para iniciar o processo do contêiner: {e}")))?;
    let host_pid = child.id() as i32;

    // O filho herdou o que precisava; o pai fecha as pontas dele.
    drop(sync_w);
    drop(go_r);
    drop(ready_w);
    // No userns, as pontas do filho só existem no filho; as nossas fecham.
    let usync_parent: Option<(std::os::fd::OwnedFd, std::os::fd::OwnedFd)> = usync.map(|hs| {
        drop(hs.child_r);
        drop(hs.child_w);
        (hs.parent_r, hs.parent_w)
    });
    ignore_signals_in_supervisor();

    // ---------- userns: mapas ----------
    if let Some((pr, pw)) = &usync_parent {
        if let Err(e) = finish_userns(pr.as_raw_fd(), pw.as_raw_fd(), child.id()) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Error::other(format!("user namespace sem privilégio falhou: {e}")));
        }
    }
    drop(usync_parent);

    // ---------- cgroup (antes de liberar o filho, para ele herdar) ----------
    let cg_dir = setup_cgroup(&id, &cfg, &mut warnings);
    if let Some(cg) = &cg_dir {
        if let Err(e) = fs::write(cg.join("cgroup.procs"), format!("{host_pid}\n")) {
            warnings.push(format!("não deu para colocar o contêiner no cgroup: {e}"));
        }
    }

    // ---------- espera o namespace de rede ficar pronto ----------
    let r = read_one(sync_r.as_raw_fd());
    if !matches!(r, Ok(b'R')) {
        let code = drain_child(&mut child);
        let tail = log_tail(engine, &id);
        cleanup_cgroup(cg_dir.as_deref());
        return Err(Error::other(format!(
            "o contêiner não iniciou (código {code}){}",
            if tail.is_empty() { String::new() } else { format!(": {tail}") }
        )));
    }

    // ---------- rede no host ----------
    if let Some(bn) = &bridge_net {
        if let Err(e) = setup_bridge_host(
            &network,
            bn,
            host_pid,
            host_if.as_deref().unwrap_or(""),
            peer_if.as_deref().unwrap_or(""),
            &mut warnings,
        ) {
            let _ = kill_host(host_pid, libc::SIGKILL);
            let _ = drain_child(&mut child);
            cleanup_cgroup(cg_dir.as_deref());
            return Err(Error::other(format!("montar a rede bridge: {e}")));
        }
    }

    // ---------- portas publicadas (proxy TCP no supervisor) ----------
    let mut listeners: Vec<(TcpListener, SocketAddr)> = Vec::new();
    if let Some(bn) = &bridge_net {
        let target_ip: Ipv4Addr = bn.ip.parse().map_err(|_| Error::other("IP do contêiner inválido"))?;
        for p in &cfg.ports {
            let host_ip: IpAddr = p.host_ip.parse().unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
            let bind_addr = SocketAddr::new(host_ip, p.host_port);
            match TcpListener::bind(bind_addr) {
                Ok(l) => {
                    listeners.push((l, SocketAddr::new(IpAddr::V4(target_ip), p.container_port)));
                }
                Err(e) => {
                    let _ = kill_host(host_pid, libc::SIGKILL);
                    let _ = drain_child(&mut child);
                    cleanup_cgroup(cg_dir.as_deref());
                    remove_veth(host_if.as_deref());
                    let msg = if e.kind() == io::ErrorKind::AddrInUse {
                        format!("a porta {bind_addr} já está em uso no host")
                    } else {
                        format!("não deu para publicar {bind_addr}: {e}")
                    };
                    return Err(Error::other(msg));
                }
            }
        }
    }

    // ---------- libera o filho e espera ele terminar a inicialização ----------
    if let Err(e) = send_byte(go_w.as_raw_fd(), b'G') {
        let _ = kill_host(host_pid, libc::SIGKILL);
        let _ = drain_child(&mut child);
        cleanup_cgroup(cg_dir.as_deref());
        remove_veth(host_if.as_deref());
        return Err(Error::other(format!("não deu para liberar o contêiner: {e}")));
    }
    drop(go_w);
    let ready = read_one(ready_r.as_raw_fd());
    if !matches!(ready, Ok(b'S')) {
        let code = drain_child(&mut child);
        let tail = log_tail(engine, &id);
        let _ = fs::remove_file(&spec_path);
        cleanup_cgroup(cg_dir.as_deref());
        remove_veth(host_if.as_deref());
        return Err(Error::other(format!(
            "o contêiner não terminou de iniciar (código {code}){}",
            if tail.is_empty() { String::new() } else { format!(": {tail}") }
        )));
    }
    drop(sync_r);
    drop(ready_r);

    // ---------- estado: rodando ----------
    let mut state = engine.read_record(&id)?.state;
    state.warnings = warnings.clone();
    state.status = Status::Running;
    state.pid = Some(host_pid);
    state.exit_code = None;
    state.error = None;
    state.started_at = Some(now_rfc3339());
    state.finished_at = None;
    state.rootless = rootless;
    state.cgroup = cg_dir.as_ref().map(|p| p.display().to_string());
    {
        let mut r = engine.read_record(&id)?;
        r.state = state.clone();
        engine.save_record(&r)?;
    }
    refresh_hosts(engine, &network);
    for w in &warnings {
        if attach {
            eprintln!("rustdock: aviso: {w}");
        }
    }

    // ---------- threads: log/saída, teclado e portas ----------
    let done = Arc::new(AtomicBool::new(false));
    let mut raw_guard: Option<RawMode> = None;
    if let Some(m) = master {
        let mfd = m.as_raw_fd();
        copy_winsize(0, mfd);
        let reader_src = m.try_clone().map_err(|e| Error::other(format!("pty: {e}")))?;
        spawn_reader(reader_src, engine.container_log_path(&id), attach, done.clone());
        if attach {
            if is_tty(0) {
                raw_guard = Some(RawMode::enable(0));
            }
            spawn_stdin_pump(m, 0);
        }
    } else if let Some(src) = pipe_reader {
        spawn_reader(src, engine.container_log_path(&id), attach, done.clone());
    }
    for (l, target) in listeners {
        spawn_port_proxy(l, target);
    }

    // ---------- espera o contêiner terminar ----------
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                let _ = kill_host(host_pid, libc::SIGKILL);
                return Err(Error::other(format!("waitpid: {e}")));
            }
        }
    };
    let code = status_to_code(status);

    // deixa o leitor terminar de drenar o log
    for _ in 0..50 {
        if done.load(Ordering::SeqCst) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(raw_guard);

    // ---------- limpeza ----------
    remove_veth(host_if.as_deref());
    cleanup_cgroup(cg_dir.as_deref());
    let _ = fs::remove_file(&spec_path);

    // ---------- estado: parado ----------
    // Se o contêiner já foi iniciado de novo, o registro é do outro supervisor.
    let ours = |s: &crate::container::ContainerState| s.pid == Some(host_pid) || s.status == Status::Exited;
    if let Some(mut r) = engine.read_record(&id).ok().filter(|r| ours(&r.state)) {
        r.state.status = Status::Exited;
        r.state.pid = None;
        r.state.exit_code = Some(code);
        r.state.finished_at = Some(now_rfc3339());
        r.state.error = None;
        let _ = engine.save_record(&r);
    }
    refresh_hosts(engine, &network);
    Ok(code)
}

/// `/etc/hosts` de um contêiner: ele mesmo e os vizinhos da rede, pelo nome.
fn hosts_content(rec: &ContainerRecord, neighbors: &[&ContainerRecord]) -> String {
    let cfg = &rec.config;
    let self_ip = rec.state.ip.as_deref().unwrap_or("127.0.0.1");
    let mut out = format!(
        "127.0.0.1 localhost\n::1 localhost ip6-localhost ip6-loopback\nfe00::0 ip6-localnet\nff00::0 ip6-mcastprefix\nff02::1 ip6-allnodes\nff02::2 ip6-allrouters\n{self_ip} {} {}\n",
        cfg.hostname, cfg.name
    );
    for n in neighbors {
        if let Some(ip) = &n.state.ip {
            out.push_str(&format!("{ip} {} {}\n", n.config.name, n.config.hostname));
        }
    }
    out
}

/// Reescreve os nomes em todos os contêineres rodando na rede. Grava no mesmo
/// arquivo (sem trocar), porque ele está montado dentro dos contêineres.
fn refresh_hosts(engine: &Engine, network: &Network) {
    if !network.is_bridged() {
        return;
    }
    let Ok(all) = engine.list_containers(false) else { return };
    for rec in all.iter().filter(|c| c.config.network == network.name) {
        let content = hosts_content(rec, &neighbors(&all, rec, network));
        let _ = fs::write(engine.container_dir(&rec.config.id).join("hosts"), content);
    }
}

/// Os outros contêineres rodando na mesma rede com bridge.
fn neighbors<'a>(running: &'a [ContainerRecord], rec: &ContainerRecord, network: &Network) -> Vec<&'a ContainerRecord> {
    let same = |c: &&ContainerRecord| network.is_bridged() && c.config.network == network.name && c.config.id != rec.config.id;
    running.iter().filter(same).collect()
}

fn dup_fd_cloexec(fd: RawFd) -> io::Result<std::os::fd::OwnedFd> {
    dup_cloexec(fd)
}

/// Espera o processo terminar (para quando a inicialização falha).
fn drain_child(child: &mut Child) -> i32 {
    for _ in 0..200 {
        match child.try_wait() {
            Ok(Some(s)) => return status_to_code(s),
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(_) => break,
        }
    }
    let _ = child.kill();
    match child.wait() {
        Ok(s) => status_to_code(s),
        Err(_) => -1,
    }
}

fn kill_host(pid: i32, sig: i32) -> io::Result<()> {
    let r = unsafe { libc::kill(pid, sig) };
    if r == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn remove_veth(host_if: Option<&str>) {
    if let Some(name) = host_if {
        if netlink::if_exists(name) {
            if let Ok(mut nl) = Netlink::open() {
                let _ = nl.delete_link(name);
            }
        }
    }
}

/// Lê a saída do contêiner (pipe ou pty), grava em `console.log` e espelha no
/// stdout do supervisor quando `attach`.
fn spawn_reader(mut src: File, log_path: PathBuf, attach: bool, done: Arc<AtomicBool>) {
    std::thread::spawn(move || {
        let mut log = OpenOptions::new().create(true).append(true).open(&log_path).ok();
        let mut out = if attach { dup_cloexec(1).ok().map(File::from) } else { None };
        let mut buf = [0u8; 65536];
        loop {
            match src.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if let Some(l) = log.as_mut() {
                        let _ = l.write_all(&buf[..n]);
                    }
                    if let Some(o) = out.as_mut() {
                        let _ = o.write_all(&buf[..n]);
                        let _ = o.flush();
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break, // EIO: o outro lado do pty fechou
            }
        }
        done.store(true, Ordering::SeqCst);
    });
}

/// Copia a entrada padrão do supervisor para o pty master (modo interativo).
fn spawn_stdin_pump(master: File, from_fd: RawFd) {
    let Ok(src_owned) = dup_cloexec(from_fd) else { return };
    let mut src = File::from(src_owned);
    let mut dst = master;
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        loop {
            match src.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if dst.write_all(&buf[..n]).is_err() {
                        break;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
    });
}

/// Aceita conexões na porta do host e repassa para `ip:porta` do contêiner.
fn spawn_port_proxy(listener: TcpListener, target: SocketAddr) {
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            match conn {
                Ok(client) => {
                    std::thread::spawn(move || {
                        let _ = proxy_one(client, target);
                    });
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
    });
}

fn proxy_one(client: TcpStream, target: SocketAddr) -> io::Result<()> {
    let upstream = TcpStream::connect_timeout(&target, Duration::from_secs(5))?;
    let _ = client.set_nodelay(true);
    let _ = upstream.set_nodelay(true);
    let mut c_read = client.try_clone()?;
    let mut c_write = client;
    let mut u_read = upstream.try_clone()?;
    let mut u_write = upstream;
    std::thread::spawn(move || {
        let _ = io::copy(&mut c_read, &mut u_write);
        let _ = u_write.shutdown(std::net::Shutdown::Write);
    });
    let _ = io::copy(&mut u_read, &mut c_write);
    let _ = c_write.shutdown(std::net::Shutdown::Write);
    Ok(())
}

// ---------------------------------------------------------------------------
// Cgroups v2 (best-effort)
// ---------------------------------------------------------------------------

/// Cria o cgroup do contêiner e escreve os limites pedidos. Devolve o caminho
/// (ou None) e acrescenta avisos em `warnings` quando algo não está disponível.
fn setup_cgroup(id: &str, cfg: &ContainerConfig, warnings: &mut Vec<String>) -> Option<PathBuf> {
    let base = Path::new("/sys/fs/cgroup");
    if !base.join("cgroup.controllers").exists() {
        if cfg.memory.is_some() || cfg.pids_limit.is_some() || cfg.cpus.is_some() {
            warnings.push("limites de memória/CPU/pids ignorados: cgroups v2 indisponíveis neste kernel".into());
        }
        return None;
    }
    // Tenta habilitar controladores para os filhos (melhor esforço).
    let _ = fs::write(base.join("cgroup.subtree_control"), "+cpu +memory +pids");
    let parent = base.join("rustdock");
    if let Err(e) = fs::create_dir_all(&parent) {
        warnings.push(format!("cgroup indisponível: {e}"));
        return None;
    }
    let _ = fs::write(parent.join("cgroup.subtree_control"), "+cpu +memory +pids");
    let dir = parent.join(id);
    let _ = fs::remove_dir_all(&dir);
    if let Err(e) = fs::create_dir(&dir) {
        warnings.push(format!("cgroup do contêiner indisponível: {e}"));
        return None;
    }
    if let Some(m) = cfg.memory {
        if let Err(e) = fs::write(dir.join("memory.max"), format!("{m}\n")) {
            warnings.push(format!("limite de memória não aplicado: {e}"));
        }
    }
    if let Some(p) = cfg.pids_limit {
        if let Err(e) = fs::write(dir.join("pids.max"), format!("{p}\n")) {
            warnings.push(format!("limite de pids não aplicado: {e}"));
        }
    }
    if let Some(c) = cfg.cpus {
        let quota = (c * 100_000.0).round().max(1000.0) as u64;
        if let Err(e) = fs::write(dir.join("cpu.max"), format!("{quota} 100000\n")) {
            warnings.push(format!("limite de CPU não aplicado: {e}"));
        }
        let _ = fs::write(dir.join("cpu.weight"), format!("{}\n", (100.0 * c).clamp(1.0, 10000.0) as u64));
    }
    Some(dir)
}

fn cleanup_cgroup(dir: Option<&Path>) {
    let Some(dir) = dir else { return };
    // mata o que sobrou no cgroup (PID 1 do contêiner já morreu, mas garante)
    let _ = fs::write(dir.join("cgroup.kill"), "1\n");
    for _ in 0..20 {
        if fs::remove_dir(dir).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
}

// ---------------------------------------------------------------------------
// Rede do host: bridge, NAT e veth
// ---------------------------------------------------------------------------

fn finish_userns(parent_r: RawFd, parent_w: RawFd, child_pid: u32) -> io::Result<()> {
    let _ = read_byte(parent_r)?;
    write_id_maps(child_pid)?;
    write_byte(parent_w, b'G')
}

/// Garante a bridge da rede (cria, configura IP/up e NAT).
fn ensure_bridge(net: &Network, warnings: &mut Vec<String>) -> Result<String> {
    let br_name = net.bridge.clone().unwrap_or_else(|| crate::network::bridge_iface_name(&net.name));
    let (_, prefix) = net
        .base_and_prefix()
        .ok_or_else(|| Error::other(format!("rede {} sem sub-rede IPv4", net.name)))?;
    let gw = net.gateway_ip().ok_or_else(|| Error::other(format!("rede {} sem gateway", net.name)))?;
    let mut nl = Netlink::open().map_err(|e| Error::other(format!("abrir netlink: {e}")))?;
    if !netlink::if_exists(&br_name) {
        nl.create_bridge(&br_name).map_err(|e| Error::other(format!("criar bridge {br_name}: {e}")))?;
        let idx = netlink::if_index(&br_name).map_err(|e| Error::other(format!("bridge {br_name} não apareceu: {e}")))?;
        if let Err(e) = nl.add_ipv4(idx, gw.octets(), prefix) {
            if e.raw_os_error() != Some(libc::EEXIST) {
                return Err(Error::other(format!("atribuir gateway {gw}/{prefix} à bridge {br_name}: {e}")));
            }
        }
        nl.set_up(idx).map_err(|e| Error::other(format!("subir bridge {br_name}: {e}")))?;
    } else if let Ok(idx) = netlink::if_index(&br_name) {
        let _ = nl.set_up(idx);
    }
    // Saída para a internet: a bridge pode ter sobrado de antes sem o NAT.
    let _ = fs::write("/proc/sys/net/ipv4/ip_forward", "1\n");
    if let Some((base, _)) = net.base_and_prefix() {
        if let Err(e) = crate::nft::ensure_masquerade(&br_name, base, prefix) {
            warnings.push(format!("os contêineres desta rede ficam sem internet: o NAT do kernel recusou a regra ({e})"));
        }
    }
    allow_forward(&br_name);
    Ok(br_name)
}

/// Quando há `iptables` no host, a cadeia FORWARD pode bloquear por padrão
/// (o Docker faz isso); libera o tráfego da nossa bridge.
fn allow_forward(bridge: &str) {
    let Some(iptables) = ["/usr/sbin/iptables", "/sbin/iptables"].into_iter().find(|p| Path::new(p).exists()) else { return };
    let run = |args: &[&str]| Command::new(iptables).args(args).output().map(|o| o.status.success()).unwrap_or(false);
    let incoming: &[&str] = &["-i", bridge, "-j", "ACCEPT"];
    let replies: &[&str] = &["-o", bridge, "-m", "conntrack", "--ctstate", "RELATED,ESTABLISHED", "-j", "ACCEPT"];
    for rule in [incoming, replies] {
        if !run(&[&["-C", "FORWARD"], rule].concat()) {
            run(&[&["-I", "FORWARD", "1"], rule].concat());
        }
    }
}

/// Cria o par veth, liga a ponta do host na bridge e move a outra para o
/// namespace de rede do filho (`host_pid`).
fn setup_bridge_host(
    net: &Network,
    bn: &BridgeNet,
    host_pid: i32,
    host_if: &str,
    peer_if: &str,
    warnings: &mut Vec<String>,
) -> Result<()> {
    if host_if.is_empty() || peer_if.is_empty() {
        return Err(Error::other("nomes de veth vazios"));
    }
    let br_name = ensure_bridge(net, warnings)?;
    let mut nl = Netlink::open().map_err(|e| Error::other(format!("netlink: {e}")))?;
    // limpa restos de tentativas anteriores
    let _ = nl.delete_link(host_if);
    let _ = nl.delete_link(peer_if);
    nl.create_veth(host_if, peer_if).map_err(|e| Error::other(format!("criar veth {host_if}<->{peer_if}: {e}")))?;
    let host_idx = netlink::if_index(host_if).map_err(|e| Error::other(format!("veth {host_if}: {e}")))?;
    let peer_idx = netlink::if_index(peer_if).map_err(|e| Error::other(format!("veth {peer_if}: {e}")))?;
    let br_idx = netlink::if_index(&br_name).map_err(|e| Error::other(format!("bridge {br_name}: {e}")))?;
    nl.set_master(host_idx, br_idx as u32).map_err(|e| Error::other(format!("ligar {host_if} na bridge: {e}")))?;
    nl.set_up(host_idx).map_err(|e| Error::other(format!("subir {host_if}: {e}")))?;
    nl.set_netns_pid(peer_idx, host_pid).map_err(|e| Error::other(format!("mover {peer_if} para o contêiner: {e}")))?;
    Ok(())
}
