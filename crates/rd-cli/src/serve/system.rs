//! O motor, os acontecimentos, as redes e os volumes pela API.

use std::collections::BTreeMap;

use anyhow::Result;
use rd_engine::container::{stats::total_memory, Status};
use rd_engine::network::{sort_options, Fixed, NewNetwork, Pool};
use rd_engine::filter::{Filters, EVENT_FILTERS};
use rd_engine::util::{parse_when, rfc3339};
use serde_json::{json, Value};

use super::create::{text, texts};
use super::http::{gone, Conn, Request};
use super::{filters, permit, wrong, Api, API, API_MIN};

/// O construtor que temos é o antigo do Docker.
const ABOUT: [(&str, &str); 5] = [("Docker-Experimental", "false"), ("Ostype", "linux"), ("Builder-Version", "2"), ("Swarm", "inactive"), ("Cache-Control", "no-cache")];

pub fn ping(r: &Request, c: &mut Conn) -> Result<()> {
    if r.method == "HEAD" {
        return Ok(c.only_head(&[&ABOUT[..], &[("Content-Length", "0")]].concat())?);
    }
    Ok(c.text("OK", &ABOUT)?)
}

fn arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        other => other,
    }
}

pub fn version(c: &mut Conn) -> Result<()> {
    let version = env!("CARGO_PKG_VERSION");
    let kernel = rd_engine::runtime::kernel_release();
    let commit = option_env!("RD_COMMIT").unwrap_or("dev");
    Ok(c.json(200, &json!({
        "Platform": {"Name": "Open RustDock"},
        "Components": [{"Name": "Engine", "Version": version, "Details": {"ApiVersion": API, "MinAPIVersion": API_MIN, "Os": "linux", "Arch": arch(), "KernelVersion": kernel, "GitCommit": commit, "GoVersion": "", "BuildTime": "", "Experimental": "false"}}],
        "Version": version, "ApiVersion": API, "MinAPIVersion": API_MIN, "GitCommit": commit, "GoVersion": "", "BuildTime": "",
        "Os": "linux", "Arch": arch(), "KernelVersion": kernel,
    }))?)
}

pub fn info(api: &Api, c: &mut Conn) -> Result<()> {
    let e = &api.engine_for(&c.who)?;
    let (i, all) = (e.info()?, e.list_containers(true)?);
    let count = |s: Status| all.iter().filter(|c| c.state.status == s).count();
    let system = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
    let system = system.lines().find_map(|l| l.strip_prefix("PRETTY_NAME=")).map_or("Linux", |n| n.trim_matches('"')).to_string();
    let host = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
    Ok(c.json(200, &json!({
        "ID": rd_core::Digest::sha256_bytes(i.store.as_bytes()).hex(),
        "Containers": all.len(), "ContainersRunning": count(Status::Running), "ContainersPaused": count(Status::Paused),
        "ContainersStopped": all.iter().filter(|c| !c.state.status.is_active()).count(),
        "Images": e.image_rows()?.len(),
        "Driver": "overlay2", "DriverStatus": [], "DockerRootDir": i.store,
        "Plugins": {"Volume": ["local"], "Network": ["bridge", "host", "null"], "Authorization": null, "Log": ["json-file"]},
        "MemoryLimit": true, "SwapLimit": true, "CpuCfsPeriod": true, "CpuCfsQuota": true, "CPUShares": true, "CPUSet": true, "PidsLimit": true,
        "IPv4Forwarding": true, "OomKillDisable": false, "Debug": false, "NFd": 0, "NGoroutines": 0, "NEventsListener": 0,
        "SystemTime": rd_engine::util::now_rfc3339(), "LoggingDriver": "json-file", "CgroupDriver": "cgroupfs", "CgroupVersion": "2",
        "KernelVersion": i.kernel, "OperatingSystem": system, "OSVersion": "", "OSType": "linux", "Architecture": std::env::consts::ARCH,
        "NCPU": std::thread::available_parallelism().map_or(1, usize::from), "MemTotal": total_memory(),
        "IndexServerAddress": "https://index.docker.io/v1/", "RegistryConfig": {"InsecureRegistryCIDRs": ["127.0.0.0/8"], "IndexConfigs": {}, "Mirrors": []},
        "GenericResources": null, "HttpProxy": "", "HttpsProxy": "", "NoProxy": "", "Name": host.trim(), "Labels": [],
        "ExperimentalBuild": false, "ServerVersion": i.version,
        "Runtimes": {"rustdock": {"path": "rustdock"}}, "DefaultRuntime": "rustdock", "InitBinary": "rustdock-init", "Isolation": "", "LiveRestoreEnabled": true,
        "Swarm": {"NodeID": "", "NodeAddr": "", "LocalNodeState": "inactive", "ControlAvailable": false, "Error": "", "RemoteManagers": null},
        "SecurityOptions": ["name=seccomp,profile=builtin", "name=cgroupns"], "Warnings": [],
    }))?)
}

pub fn events(api: &Api, r: &Request, c: &mut Conn) -> Result<()> {
    let f = filters(r)?;
    f.only(EVENT_FILTERS)?;
    let when = |name: &str| r.some(name).and_then(|t| parse_when(&t));
    let (since, until) = (when("since"), when("until"));
    let mut out = c.stream(&[("Content-Type", "application/json")])?;
    api.engine_for(&c.who)?.events(since, until, &mut |event| match event {
        Some(e) if e.fits(&f) => out.json(&e.view()).is_ok(),
        Some(_) => true,
        None => !gone(out.peer()),
    })?;
    Ok(out.finish()?)
}

pub fn df(api: &Api, c: &mut Conn) -> Result<()> {
    let e = &api.engine_for(&c.who)?;
    let df = e.df()?;
    let containers: Vec<Value> = e.list_containers(true)?.iter().map(|x| {
        let mut row = e.container_row(x);
        row["SizeRw"] = json!(df.containers.iter().find(|s| s.name == x.config.name).map_or(0, |s| s.size));
        row
    }).collect();
    let volumes = df.volumes.iter().map(|v| -> Result<Value> {
        let mut view = e.volume_view(&e.get_volume(&v.name)?);
        view["UsageData"] = json!({"Size": v.size, "RefCount": v.in_use});
        Ok(view)
    });
    let volumes = volumes.collect::<Result<Vec<_>>>()?;
    let build: Vec<Value> = e.build_cache().iter().map(|b| {
        json!({"ID": b.id, "Type": b.kind, "Description": b.about, "InUse": false, "Shared": false, "Size": b.size, "UsageCount": 1,
            "CreatedAt": rfc3339(b.used), "LastUsedAt": rfc3339(b.used)})
    }).collect();
    let layers: u64 = df.images.iter().map(|i| i.size).sum();
    Ok(c.json(200, &json!({"LayersSize": layers, "Images": e.image_rows()?, "Containers": containers, "Volumes": volumes, "BuildCache": build}))?)
}

pub fn login(api: &Api, c: &mut Conn) -> Result<()> {
    let body = c.body()?;
    let server = text(&body, "serveraddress").unwrap_or_else(|| "docker.io".into());
    let field = |name: &str| text(&body, name).unwrap_or_default();
    match api.engine_for(&c.who)?.check_login(&server, &field("username"), &field("password")) {
        Ok(()) => Ok(c.json(200, &json!({"Status": "Login Succeeded", "IdentityToken": ""}))?),
        Err(e) => Err(wrong(401, e.to_string())),
    }
}

pub fn networks(api: &Api, r: &Request, c: &mut Conn) -> Result<()> {
    let rows = api.engine_for(&c.who)?.filter_networks(&filters(r)?)?;
    let rows = rows.iter().map(|n| Ok(api.engine_for(&c.who)?.network_view(n)?)).collect::<Result<Vec<_>>>()?;
    Ok(c.json(200, &json!(rows))?)
}

pub fn create_network(api: &Api, c: &mut Conn) -> Result<()> {
    let body = c.body()?;
    c.note = text(&body, "Name").unwrap_or_default();
    permit::labels(&c.who, &body["Labels"])?;
    if let Some(driver) = text(&body, "Driver").filter(|d| d != "bridge" && d != "default") {
        return Err(wrong(400, format!("rede do tipo {driver} ainda não funciona; use bridge")));
    }
    if body["EnableIPv4"].as_bool() == Some(false) {
        return Err(wrong(400, "rede só com IPv6 ainda não funciona"));
    }
    let read = |p: &Value| Pool { subnet: text(p, "Subnet"), gateway: text(p, "Gateway"), pool: text(p, "IPRange"), reserved: serde_json::from_value(p["AuxiliaryAddresses"].clone()).unwrap_or_default() };
    let yes = |name: &str| body[name].as_bool() == Some(true);
    let labels = serde_json::from_value(body["Labels"].clone()).unwrap_or_default();
    let pools: Vec<Pool> = body["IPAM"]["Config"].as_array().into_iter().flatten().map(read).collect();
    let options = serde_json::from_value(body["Options"].clone()).unwrap_or_default();
    let ignored = sort_options(BTreeMap::clone(&options)).1;
    let wanted = NewNetwork { options, pools: pools.into_iter().filter(|p| *p != Pool::default()).collect(), ipv6: yes("EnableIPv6"), internal: yes("Internal"), labels };
    let net = api.engine_for(&c.who)?.create_network(&text(&body, "Name").unwrap_or_default(), wanted)?;
    let warning = if ignored.is_empty() { String::new() } else { format!("opções que ainda não funcionam: {}", ignored.join(", ")) };
    Ok(c.json(201, &json!({"Id": net.id(), "Warning": warning}))?)
}

/// O endereço que pediram para um contêiner em uma rede.
pub fn fixed(end: &Value) -> Result<Fixed> {
    let ip = |name: &str| text(&end["IPAMConfig"], name);
    Ok(Fixed::read(ip("IPv4Address").as_deref(), ip("IPv6Address").as_deref(), text(end, "MacAddress").as_deref())?)
}

pub fn connect(api: &Api, network: &str, c: &mut Conn) -> Result<()> {
    let body = c.body()?;
    let container = text(&body, "Container").unwrap_or_default();
    c.note = format!("{container} em {network}");
    let container = permit::touch(&*api.engine_for(&c.who)?, &c.who, &container)?;
    api.engine_for(&c.who)?.connect_network(network, &container, &texts(&body["EndpointConfig"], "Aliases"), &fixed(&body["EndpointConfig"])?)?;
    Ok(c.empty(200)?)
}

pub fn disconnect(api: &Api, network: &str, c: &mut Conn) -> Result<()> {
    let body = c.body()?;
    let container = text(&body, "Container").unwrap_or_default();
    c.note = format!("{container} de {network}");
    let container = permit::touch(&*api.engine_for(&c.who)?, &c.who, &container)?;
    api.engine_for(&c.who)?.disconnect_network(network, &container)?;
    Ok(c.empty(200)?)
}

pub fn prune_networks(api: &Api, r: &Request, c: &mut Conn) -> Result<()> {
    let engine = api.engine_for(&c.who)?;
    let fits: Vec<String> = engine.filter_networks(&filters(r)?)?.into_iter().map(|n| n.name).collect();
    let mut unused = engine.filter_networks(&Filters::from_words(&["dangling=true".into()])?)?;
    unused.retain(|n| permit::is_free(&c.who) || permit::labels(&c.who, &json!(n.labels)).is_ok());
    let removed: Vec<String> = unused.into_iter().map(|n| n.name).filter(|n| fits.contains(n) && engine.remove_network(n).is_ok()).collect();
    Ok(c.json(200, &json!({"NetworksDeleted": removed}))?)
}

pub fn volumes(api: &Api, r: &Request, c: &mut Conn) -> Result<()> {
    let rows = api.engine_for(&c.who)?.filter_volumes(&filters(r)?)?;
    let rows = rows.iter().map(|v| Ok(api.engine_for(&c.who)?.volume_view(&api.engine_for(&c.who)?.get_volume(&v.name)?))).collect::<Result<Vec<_>>>()?;
    Ok(c.json(200, &json!({"Volumes": rows, "Warnings": null}))?)
}

pub fn secrets(api: &Api, r: &Request, c: &mut Conn) -> Result<()> {
    let engine = api.engine_for(&c.who)?;
    let all = engine.filter_secrets(&filters(r)?)?;
    Ok(c.json(200, &json!(all.iter().map(|s| engine.secret_view(s)).collect::<Vec<_>>()))?)
}

pub fn create_secret(api: &Api, c: &mut Conn) -> Result<()> {
    let body = c.body()?;
    c.note = text(&body, "Name").unwrap_or_default();
    permit::labels(&c.who, &body["Labels"])?;
    let value = body["Data"].as_str().and_then(rd_core::auth::decode).ok_or_else(|| wrong(400, "falta o valor do segredo, em base64"))?;
    let labels = serde_json::from_value(body["Labels"].clone()).unwrap_or_default();
    let made = api.engine_for(&c.who)?.create_secret(&text(&body, "Name").unwrap_or_default(), &value, labels)?;
    Ok(c.json(201, &json!({"ID": made.id}))?)
}

pub fn create_volume(api: &Api, c: &mut Conn) -> Result<()> {
    let body = c.body()?;
    c.note = text(&body, "Name").unwrap_or_default();
    permit::labels(&c.who, &body["Labels"])?;
    if text(&body, "Driver").is_some_and(|d| d != "local") || body["DriverOpts"].as_object().is_some_and(|o| !o.is_empty()) {
        return Err(wrong(400, "só volumes locais, sem opções, funcionam por enquanto"));
    }
    let name = text(&body, "Name");
    let labels = serde_json::from_value(body["Labels"].clone()).unwrap_or_default();
    let made = api.engine_for(&c.who)?.ensure_labeled_volume(name.as_deref(), name.is_none(), labels)?;
    Ok(c.json(201, &api.engine_for(&c.who)?.volume_view(&made))?)
}

pub fn prune_volumes(api: &Api, r: &Request, c: &mut Conn) -> Result<()> {
    // `all` é nosso, não um filtro da lista.
    let mut wanted: Value = serde_json::from_str(r.some("filters").as_deref().unwrap_or("{}"))?;
    let all = wanted.as_object_mut().and_then(|w| w.remove("all")).is_some_and(|v| v.to_string().contains("true") || v.to_string().contains("\"1\""));
    let (mut removed, mut freed) = (Vec::new(), 0);
    for v in api.engine_for(&c.who)?.filter_volumes(&Filters::from_json(&wanted.to_string())?)? {
        if v.in_use == 0 && (all || api.engine_for(&c.who)?.get_volume(&v.name)?.anonymous) && api.engine_for(&c.who)?.remove_volume(&v.name, false).is_ok() {
            freed += v.size;
            removed.push(v.name);
        }
    }
    Ok(c.json(200, &json!({"VolumesDeleted": removed, "SpaceReclaimed": freed}))?)
}
