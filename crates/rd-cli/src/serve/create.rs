//! O pedido de criação do Docker, traduzido para o nosso.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};
use rd_core::Reference;
use rd_engine::container::{Device, Extra, HealthOptions, MountSpec, Ulimit};
use rd_engine::network::Fixed;
use rd_engine::{create_options_from_image, CreateOptions, Engine, PullPolicy};
use serde_json::{json, Value};

use super::http::{Conn, Request};
use super::{wrong, Api};
use crate::commands::create::{borrow_volumes, ports, resolve};
use crate::compose::model::port;
use crate::parse::{self, memory_options, Mount, Source};

pub fn text(v: &Value, name: &str) -> Option<String> {
    v[name].as_str().filter(|t| !t.is_empty()).map(String::from)
}

/// Uma lista de textos, ou um só no lugar dela.
pub fn texts(v: &Value, name: &str) -> Vec<String> {
    match &v[name] {
        Value::String(one) => vec![one.clone()],
        Value::Array(list) => list.iter().filter_map(|t| t.as_str().map(String::from)).collect(),
        _ => Vec::new(),
    }
}

/// O Docker escreve zero quando ninguém pediu.
pub fn positive(v: &Value, name: &str) -> Option<u64> {
    v[name].as_u64().filter(|n| *n > 0)
}

fn yes(v: &Value, name: &str) -> bool {
    v[name].as_bool().unwrap_or(false)
}

fn map(v: &Value, name: &str) -> BTreeMap<String, String> {
    v[name].as_object().into_iter().flatten().map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_string())).collect()
}

pub fn cpus(v: &Value) -> Option<f64> {
    let quota = positive(v, "CpuQuota").map(|q| q as f64 / positive(v, "CpuPeriod").unwrap_or(100_000) as f64);
    positive(v, "NanoCpus").map(|n| n as f64 / 1e9).or(quota)
}

pub fn restart(v: &Value) -> Option<String> {
    let policy = &v["RestartPolicy"];
    let name = text(policy, "Name")?;
    Some(match positive(policy, "MaximumRetryCount") {
        Some(max) if name == "on-failure" => format!("{name}:{max}"),
        _ => name,
    })
}

/// `C:\pasta` de um cliente do Windows é `/mnt/c/pasta` aqui.
fn from_windows(path: &str) -> String {
    if let Ok(Some(socket)) = parse::engine_socket(path) {
        return socket;
    }
    let bytes = path.as_bytes();
    if bytes.len() > 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && matches!(bytes[2], b'\\' | b'/') {
        return format!("/mnt/{}{}", path[..1].to_ascii_lowercase(), path[2..].replace('\\', "/"));
    }
    path.to_string()
}

/// `free` é de quem pode usar as pastas do computador.
fn mounts(body: &Value, host: &Value, free: bool) -> Result<Vec<Mount>> {
    let mut out = Vec::new();
    let closed = || wrong(403, "só um administrador pode usar pastas e arquivos do computador; use um volume");
    for bind in texts(host, "Binds") {
        let mut mount = parse::volume(&bind)?;
        if let Source::Path(path) = &mut mount.source {
            // Antes de olhar: nem saber se a pasta existe cabe a essa pessoa.
            if !free {
                return Err(closed());
            }
            *path = from_windows(path);
            // Como o Docker: a pasta que não existe é criada.
            if !Path::new(path).exists() {
                std::fs::create_dir_all(&*path).with_context(|| format!("criar {path}"))?;
            }
        }
        out.push(mount);
    }
    for m in host["Mounts"].as_array().into_iter().flatten() {
        let target = text(m, "Target").and_then(|t| rd_engine::util::clean_container_path(&t)).ok_or_else(|| wrong(400, "falta o destino de uma montagem"))?;
        let source = match (m["Type"].as_str().unwrap_or("volume"), text(m, "Source")) {
            ("bind", _) if !free => return Err(closed()),
            ("bind", Some(path)) => Source::Path(from_windows(&path)),
            ("volume", name) => Source::Volume(name),
            ("tmpfs", _) => Source::Memory(memory_options(positive(&m["TmpfsOptions"], "SizeBytes"), positive(&m["TmpfsOptions"], "Mode").map(|m| m as u32))),
            (other, _) => return Err(wrong(400, format!("montagem do tipo {other} não funciona aqui"))),
        };
        out.push(Mount { source, target, read_only: yes(m, "ReadOnly") });
    }
    for (target, options) in map(host, "Tmpfs") {
        out.push(parse::tmpfs(&format!("{target}:{options}"))?);
    }
    for target in body["Volumes"].as_object().into_iter().flatten().map(|(k, _)| k) {
        if !out.iter().any(|m| m.target == *target) {
            out.push(parse::volume(target)?);
        }
    }
    Ok(out)
}

fn extra(body: &Value, host: &Value, warnings: &mut Vec<String>) -> Result<Extra> {
    // Estes nomes são o jeito do Docker de dizer "o normal".
    let mode = |name: &str| text(host, name).filter(|m| !matches!(m.as_str(), "private" | "shareable"));
    let devices = host["Devices"].as_array().into_iter().flatten().filter_map(|d| {
        let host = text(d, "PathOnHost")?;
        Some(Device { container: text(d, "PathInContainer").unwrap_or_else(|| host.clone()), access: text(d, "CgroupPermissions").unwrap_or_else(|| "rwm".into()), host })
    });
    let ulimits = host["Ulimits"].as_array().into_iter().flatten().filter_map(|u| Some(Ulimit { name: text(u, "Name")?, soft: u["Soft"].as_i64()?, hard: u["Hard"].as_i64()? }));
    let mut extra = Extra {
        stdin_once: yes(body, "StdinOnce"),
        privileged: yes(host, "Privileged"),
        cap_add: texts(host, "CapAdd"),
        cap_drop: texts(host, "CapDrop"),
        read_only: yes(host, "ReadonlyRootfs"),
        devices: devices.collect(),
        dns: texts(host, "Dns"),
        dns_search: texts(host, "DnsSearch"),
        dns_options: texts(host, "DnsOptions"),
        ulimits: ulimits.collect(),
        sysctls: map(host, "Sysctls"),
        shm_size: positive(host, "ShmSize"),
        init: yes(host, "Init"),
        group_add: texts(host, "GroupAdd"),
        oom_score_adj: host["OomScoreAdj"].as_i64().filter(|n| *n != 0).map(|n| n as i32),
        pid_mode: mode("PidMode"),
        ipc_mode: mode("IpcMode"),
        cpuset: text(host, "CpusetCpus"),
        cpu_shares: positive(host, "CpuShares"),
        memory_swap: host["MemorySwap"].as_i64().filter(|n| *n != 0),
        memory_reservation: positive(host, "MemoryReservation"),
        ..Default::default()
    };
    warnings.extend(parse::security(&texts(host, "SecurityOpt"), Path::new("/"), &mut extra)?);
    warnings.extend(extra.set_logging(&text(&host["LogConfig"], "Type").unwrap_or_default(), &map(&host["LogConfig"], "Config"))?);
    if host["DeviceRequests"].as_array().is_some_and(|d| !d.is_empty()) {
        return Err(wrong(400, "GPU ainda não funciona no Open RustDock"));
    }
    Ok(extra)
}

pub fn options(engine: &Engine, free: bool, name: Option<String>, platform: Option<String>, body: &Value, warnings: &mut Vec<String>) -> Result<CreateOptions> {
    let host = &body["HostConfig"];
    let image_name = text(body, "Image").ok_or_else(|| wrong(400, "falta a imagem"))?;
    let image = engine.ensure_image(&image_name, platform.as_deref(), PullPolicy::Never, None)?;

    let mut wanted = Vec::new();
    for (inside, places) in host["PortBindings"].as_object().into_iter().flatten() {
        for place in places.as_array().into_iter().flatten() {
            let ip = text(place, "HostIp").filter(|ip| ip != "::" && ip != "0.0.0.0").unwrap_or_else(|| "0.0.0.0".into());
            let outside = text(place, "HostPort").filter(|p| p != "0").unwrap_or_default();
            for port in port(&format!("{ip}:{outside}:{inside}"))? {
                // A mesma porta em IPv4 e IPv6 é uma só para nós.
                let same = |p: &crate::compose::model::Port| p.spec.host_ip == port.spec.host_ip && p.spec.host_port == port.spec.host_port && p.spec.container_port == port.spec.container_port && p.spec.protocol == port.spec.protocol;
                if port.spec.host_port == 0 || !wanted.iter().any(same) {
                    wanted.push(port);
                }
            }
        }
    }
    let declared = body["ExposedPorts"].as_object().into_iter().flatten().map(|(p, _)| p).chain(image.config.config.exposed_ports.iter().flat_map(|p| p.keys()));
    let ports = ports(yes(host, "PublishAllPorts"), wanted, declared)?;

    let mounts = mounts(body, host, free)?;
    let borrowed = borrow_volumes(engine, &texts(host, "VolumesFrom"), &mounts)?;
    let mut mounts: Vec<MountSpec> = mounts.into_iter().map(|m| resolve(engine, m)).collect::<Result<_>>()?;
    mounts.extend(borrowed);

    let named = |key: &str| -> Result<String> { Ok(if key.starts_with("container:") { key.to_string() } else { engine.get_network(key)?.name }) };
    let ends = body["NetworkingConfig"]["EndpointsConfig"].as_object();
    let mut networks: Vec<String> = Vec::new();
    let main = text(host, "NetworkMode").filter(|m| m != "default");
    for key in main.iter().chain(ends.into_iter().flatten().map(|(k, _)| k).filter(|k| *k != "default")) {
        let name = named(key)?;
        if !networks.contains(&name) {
            networks.push(name);
        }
    }
    let mut aliases: Vec<String> = ends.into_iter().flatten().flat_map(|(_, e)| texts(e, "Aliases")).collect();
    aliases.sort();
    aliases.dedup();
    let mut fixed = BTreeMap::new();
    for (key, end) in ends.into_iter().flatten() {
        let name = if key == "default" { "bridge".into() } else { named(key)? };
        fixed.insert(name, super::system::fixed(end)?);
    }
    // O jeito antigo, fora das redes.
    if let Some(mac) = text(body, "MacAddress") {
        let main = networks.first().cloned().unwrap_or_else(|| "bridge".into());
        fixed.entry(main).or_default().mac = Fixed::read(None, None, Some(&mac))?.mac;
    }
    fixed.retain(|_, f| !f.is_empty());
    let extra = extra(body, host, warnings)?;
    extra.check(networks.first().is_some_and(|n| n == "host"))?;
    let mut networks = networks.into_iter();
    // `[""]` é "sem entrypoint".
    let entrypoint = Some(texts(body, "Entrypoint")).filter(|e| !e.is_empty()).map(|e| if e == [""] { Vec::new() } else { e });
    let shown = Reference::parse(&image_name).map_or(image_name.clone(), |r| if r.digest.is_some() { image_name.clone() } else { r.display() });
    Ok(CreateOptions {
        name: name.map(|n| n.trim_start_matches('/').to_string()),
        command: texts(body, "Cmd"),
        entrypoint,
        // Sem o `=`, viria o valor que a variável tem neste computador.
        env: texts(body, "Env").into_iter().filter(|e| e.contains('=')).collect(),
        workdir: text(body, "WorkingDir"),
        user: text(body, "User"),
        hostname: text(body, "Hostname"),
        tty: yes(body, "Tty"),
        open_stdin: yes(body, "OpenStdin"),
        mounts,
        ports,
        network: networks.next(),
        extra_networks: networks.collect(),
        aliases,
        fixed,
        extra_hosts: texts(host, "ExtraHosts").iter().map(|h| parse::host(h)).collect::<Result<_>>()?,
        healthcheck: HealthOptions::from_docker(&body["Healthcheck"]),
        labels: map(body, "Labels"),
        memory: positive(host, "Memory"),
        cpus: cpus(host),
        pids_limit: positive(host, "PidsLimit"),
        restart: restart(host),
        auto_remove: yes(host, "AutoRemove"),
        stop_signal: text(body, "StopSignal"),
        stop_timeout: body["StopTimeout"].as_u64(),
        platform,
        extra,
        ..create_options_from_image(&shown, &image)
    })
}

pub fn create(api: &Api, r: &Request, c: &mut Conn) -> Result<()> {
    let body = c.body()?;
    let mut warnings = Vec::new();
    let image = text(&body, "Image").unwrap_or_default();
    c.note = r.some("name").map_or(image.clone(), |n| format!("{n} ({image})"));
    let engine = api.engine_for(&c.who)?;
    let wanted = options(&engine, super::permit::is_free(&c.who), r.some("name"), r.some("platform"), &body, &mut warnings)?;
    super::permit::creation(&engine, &c.who, &wanted)?;
    let made = engine.create_container(wanted)?;
    c.note = format!("{} ({})", made.config.name, made.config.image_ref);
    warnings.extend(made.state.warnings);
    Ok(c.json(201, &json!({"Id": made.config.id, "Warnings": warnings}))?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn docker_values() {
        let host = json!({"NanoCpus": 0, "CpuQuota": 50000, "RestartPolicy": {"Name": "on-failure", "MaximumRetryCount": 3}, "Memory": 0, "IpcMode": "private", "Ulimits": [{"Name": "nofile", "Soft": 1, "Hard": 2}]});
        assert_eq!((cpus(&host), restart(&host), positive(&host, "Memory")), (Some(0.5), Some("on-failure:3".into()), None));
        assert_eq!(restart(&json!({"RestartPolicy": {"Name": "always", "MaximumRetryCount": 0}})), Some("always".into()));
        let e = extra(&json!({"StdinOnce": true}), &host, &mut Vec::new()).unwrap();
        assert_eq!((e.stdin_once, e.ipc_mode, e.ulimits.len()), (true, None, 1));
        assert_eq!(from_windows(r"C:\Users\eu"), "/mnt/c/Users/eu");
        assert_eq!(from_windows("/c:/x"), "/c:/x");
        let m = mounts(&json!({"Volumes": {"/a": {}, "/b": {}}}), &json!({"Mounts": [{"Type": "volume", "Source": "v", "Target": "/a"}], "Tmpfs": {"/t": ""}}), true).unwrap();
        assert_eq!(m.iter().map(|m| m.target.as_str()).collect::<Vec<_>>(), ["/a", "/t", "/b"]);
    }
}
