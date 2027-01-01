//! `run` e `create`.

use std::collections::HashSet;
use std::path::Path;

use anyhow::{anyhow, bail, Context, Result};
use rd_core::registry::ProgressEvent;
use rd_core::Error;
use rd_engine::container::{valid_restart, ContainerRecord, CreateOptions, Extra, HealthOptions, MountSpec, PortSpec};
use rd_engine::network::Fixed;
use rd_engine::engine::create_options_from_image;
use rd_engine::util::{clean_container_path, parse_bytes, parse_duration, parse_signal, valid_name};
use rd_engine::{runtime, Engine};

use crate::args::{CommonRunArgs, CreateArgs, RunArgs};
use crate::compose::{self, model::Port};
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
    let wanted: Vec<Port> = a.publish.iter().map(|p| compose::model::port(p)).collect::<Result<Vec<_>>>()?.into_iter().flatten().collect();
    let mut labels = std::collections::BTreeMap::new();
    for file in &a.label_file {
        labels.extend(parse::label_file(file)?);
    }
    labels.extend(parse::labels(&a.label)?);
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
    if let Some(file) = a.cidfile.as_ref().filter(|f| f.exists()) {
        bail!("o arquivo de --cidfile já existe: {}", file.display());
    }
    let mut joined = a.network.iter().map(|n| parse::network(n)).collect::<Result<Vec<_>>>()?;
    let simple = Fixed::read(a.ip.as_deref(), a.ip6.as_deref(), a.mac_address.as_deref())?;
    if joined.is_empty() {
        joined.push(parse::network("bridge")?);
    }
    if !simple.is_empty() {
        if !joined[0].fixed.is_empty() {
            bail!("diga o endereço em --network ou em --ip, não nos dois");
        }
        joined[0].fixed = simple;
    }
    for net in &mut joined {
        if !net.name.starts_with("container:") {
            net.name = engine.get_network(&net.name)?.name;
        }
    }
    let extra_hosts = a.add_host.iter().map(|h| parse::host(h)).collect::<Result<_>>()?;
    let mut extra = extra(a, memory)?;
    extra.secrets = a.secrets.iter().map(|s| s.parse()).collect::<rd_core::Result<_>>()?;
    extra.check(joined[0].name == "host")?;
    let healthcheck = health(a)?;
    let entrypoint = a.entrypoint.as_deref().map(parse::words).transpose()?;

    let volumes = a.volume.iter().map(|v| parse::volume(v));
    let mounts: Vec<Mount> = volumes.chain(a.mount.iter().map(|m| parse::mount(m))).chain(a.tmpfs.iter().map(|t| parse::tmpfs(t))).collect::<Result<_>>()?;
    for (i, mount) in mounts.iter().enumerate() {
        if mounts[..i].iter().any(|m| m.target == mount.target) {
            bail!("o destino {} está montado mais de uma vez", mount.target);
        }
    }

    let borrowed = borrow_volumes(engine, &a.volumes_from, &mounts)?;
    let image = engine.ensure_image(a.image(), a.platform.as_deref(), a.pull.to_policy(), Some(on_event))?;
    let ports = ports(a.publish_all, wanted, image.config.config.exposed_ports.iter().flat_map(|p| p.keys()))?;
    let fixed = joined.iter().map(|n| (n.name.clone(), n.fixed.clone())).collect();
    let aliases = a.network_alias.iter().chain(joined.iter().flat_map(|n| &n.aliases)).cloned().collect();
    let mut networks = joined.into_iter().map(|n| n.name);
    let mut mounts: Vec<MountSpec> = mounts.into_iter().map(|m| resolve(engine, m)).collect::<Result<_>>()?;
    mounts.extend(borrowed);
    Ok(CreateOptions {
        name: a.name.clone(),
        command: a.command().to_vec(),
        entrypoint,
        env: a.env.clone(),
        env_files: a.env_file.clone(),
        workdir: a.workdir.clone(),
        user: a.user.clone(),
        hostname: a.hostname.clone(),
        tty: a.tty,
        open_stdin: a.interactive,
        mounts,
        ports,
        network: networks.next(),
        extra_networks: networks.collect(),
        aliases,
        fixed,
        extra_hosts,
        healthcheck,
        extra,
        labels,
        memory,
        cpus: a.cpus,
        pids_limit: a.pids_limit,
        restart: a.restart.clone(),
        auto_remove: a.auto_remove,
        stop_signal: a.stop_signal.clone(),
        stop_timeout: a.stop_timeout,
        platform: a.platform.clone(),
        ..create_options_from_image(a.image(), &image)
    })
}

/// As montagens de outros contêineres que não batem com as pedidas.
pub fn borrow_volumes(engine: &Engine, items: &[String], mounts: &[Mount]) -> Result<Vec<MountSpec>> {
    let mut borrowed = Vec::new();
    for item in items {
        let (key, access) = item.split_once(':').unwrap_or((item, ""));
        if !matches!(access, "" | "ro" | "rw") {
            bail!("--volumes-from {item}: use ro ou rw depois do nome");
        }
        for m in engine.get_container(key)?.config.mounts.into_iter().filter(|m| m.kind != "tmpfs") {
            if !mounts.iter().any(|x| x.target == m.target) && !borrowed.iter().any(|x: &MountSpec| x.target == m.target) {
                borrowed.push(MountSpec { read_only: m.read_only || access == "ro", ..m });
            }
        }
    }
    Ok(borrowed)
}

/// As portas pedidas e, com `-P`, as que a imagem declara, já com uma livre
/// para cada uma que não disse qual quer.
pub fn ports<'a>(all: bool, mut wanted: Vec<Port>, declared: impl Iterator<Item = &'a String>) -> Result<Vec<PortSpec>> {
    for port in declared.filter(|_| all) {
        for port in compose::model::port(port)? {
            if !wanted.iter().any(|w| w.spec.container_port == port.spec.container_port && w.spec.protocol == port.spec.protocol) {
                wanted.push(port);
            }
        }
    }
    let mut taken = HashSet::new();
    let mut out = Vec::new();
    for port in wanted {
        let host_port = compose::up::free_port(&port, &taken).ok_or_else(|| anyhow!("não sobrou porta livre para {}", port.spec.container_port))?;
        taken.insert((host_port, port.spec.protocol.clone()));
        out.push(PortSpec { host_port, ..port.spec });
    }
    Ok(out)
}

fn extra(a: &CommonRunArgs, memory: Option<u64>) -> Result<Extra> {
    let size = |text: &Option<String>| text.as_deref().map(parse_bytes).transpose().map_err(anyhow::Error::msg);
    let memory_swap = a.memory_swap.as_deref().map(parse::swap).transpose()?;
    match (memory, memory_swap) {
        (None, Some(n)) if n > 0 => bail!("--memory-swap precisa de --memory junto"),
        (Some(m), Some(n)) if n > 0 && (n as u64) < m => bail!("--memory-swap é a memória mais o swap, então não pode ser menor que --memory"),
        _ => {}
    }
    let mut extra = Extra {
        stdin_once: a.interactive,
        privileged: a.privileged,
        cap_add: a.cap_add.clone(),
        cap_drop: a.cap_drop.clone(),
        read_only: a.read_only,
        devices: a.device.iter().map(|d| Ok(d.parse()?)).collect::<Result<_>>()?,
        dns: a.dns.clone(),
        dns_search: a.dns_search.clone(),
        dns_options: a.dns_option.clone(),
        ulimits: a.ulimit.iter().map(|u| Ok(u.parse()?)).collect::<Result<_>>()?,
        sysctls: parse::labels(&a.sysctl)?,
        shm_size: size(&a.shm_size)?,
        init: a.init,
        group_add: a.group_add.clone(),
        oom_score_adj: a.oom_score_adj,
        pid_mode: a.pid.clone(),
        ipc_mode: a.ipc.clone(),
        cpuset: a.cpuset_cpus.clone(),
        cpu_shares: a.cpu_shares,
        memory_swap,
        memory_reservation: size(&a.memory_reservation)?,
        ..Default::default()
    };
    for warning in parse::security(&a.security_opt, Path::new("."), &mut extra)? {
        eprintln!("aviso: {warning}");
    }
    for warning in extra.set_logging(a.log_driver.as_deref().unwrap_or_default(), &parse::labels(&a.log_opt)?)? {
        eprintln!("aviso: {warning}");
    }
    Ok(extra)
}

fn health(a: &CommonRunArgs) -> Result<HealthOptions> {
    let time = |flag: &str, text: &Option<String>| {
        text.as_deref().map(|t| parse_duration(t).ok_or_else(|| anyhow!("--{flag} {t}: escreva algo como 30s ou 1m30s"))).transpose()
    };
    if a.no_healthcheck && a.health_cmd.is_some() {
        bail!("--no-healthcheck e --health-cmd não combinam");
    }
    let test = a.health_cmd.as_ref().map(|c| vec!["CMD-SHELL".to_string(), c.clone()]);
    Ok(HealthOptions {
        test: if a.no_healthcheck { Some(vec!["NONE".into()]) } else { test },
        interval: time("health-interval", &a.health_interval)?,
        timeout: time("health-timeout", &a.health_timeout)?,
        start_period: time("health-start-period", &a.health_start_period)?,
        retries: a.health_retries,
    })
}

pub fn resolve(engine: &Engine, mount: Mount) -> Result<MountSpec> {
    let (kind, source) = match mount.source {
        Source::Path(path) => ("bind", parse::engine_socket(&path)?.map_or_else(|| full_path(&path), Ok)?),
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

fn make(engine: &Engine, a: &CommonRunArgs, detached: bool) -> Result<ContainerRecord> {
    let mut progress = Progress::default();
    let mut options = prepare(engine, a, &mut |e| progress.event(e))?;
    options.extra.stdin_once &= !detached;
    drop(progress);
    let container = engine.create_container(options)?;
    if let Some(file) = &a.cidfile {
        std::fs::write(file, &container.config.id).with_context(|| format!("gravar {}", file.display()))?;
    }
    for warning in &container.state.warnings {
        eprintln!("aviso: {warning}");
    }
    Ok(container)
}

pub fn create(engine: &Engine, a: &CreateArgs) -> Result<i32> {
    println!("{}", make(engine, &a.common, false)?.config.id);
    Ok(0)
}

pub fn run(engine: &Engine, a: &RunArgs) -> Result<i32> {
    let id = make(engine, &a.common, a.detach)?.config.id;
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
