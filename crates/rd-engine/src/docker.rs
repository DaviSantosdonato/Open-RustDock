//! Contêineres, imagens, redes e volumes descritos com os nomes de campo do
//! Docker, para o `inspect` e para os programas que conversam com ele.

use std::collections::BTreeMap;

use rd_core::error::Result;
use rd_core::store::ImageSummary;
use rd_core::Digest;
use serde_json::{json, Map, Value};

use crate::container::{ContainerRecord, Extra, MountSpec, PortSpec, Status};
use crate::network::Network;
use crate::util::uptime_words;
use crate::volume::VolumeMeta;
use crate::Engine;

const NEVER: &str = "0001-01-01T00:00:00Z";

pub fn status_word(status: Status) -> &'static str {
    match status {
        Status::Created => "created",
        Status::Running => "running",
        Status::Paused => "paused",
        Status::Restarting => "restarting",
        Status::Exited => "exited",
    }
}

/// `Up 5 minutes (healthy)`, em inglês porque outros programas leem isto.
pub fn status_text(c: &ContainerRecord) -> String {
    let s = &c.state;
    let up = || format!("Up {}", s.started_at.as_deref().map_or("Less than a second".into(), uptime_words));
    match s.status {
        Status::Created => "Created".into(),
        Status::Running => match s.health {
            Some(h) => format!("{} ({})", up(), json!(h).as_str().map(|w| if w == "starting" { "health: starting" } else { w }).unwrap_or_default()),
            None => up(),
        },
        Status::Paused => format!("{} (Paused)", up()),
        Status::Restarting => format!("Restarting ({}) {} ago", s.exit_code.unwrap_or(0), s.finished_at.as_deref().map_or("Less than a second".into(), uptime_words)),
        Status::Exited => format!("Exited ({}) {} ago", s.exit_code.unwrap_or(0), s.finished_at.as_deref().map_or("Less than a second".into(), uptime_words)),
    }
}

fn bindings(ports: &[PortSpec]) -> Value {
    let mut map: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for p in ports {
        map.entry(format!("{}/{}", p.container_port, p.protocol)).or_default().push(json!({"HostIp": p.host_ip, "HostPort": p.host_port.to_string()}));
    }
    json!(map)
}

pub fn unix_time(iso: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(iso).map_or(0, |t| t.timestamp())
}

impl crate::events::Event {
    pub fn view(&self) -> Value {
        let mut view = json!({
            "Type": self.kind, "Action": self.action, "scope": "local",
            "Actor": {"ID": self.id, "Attributes": self.attributes},
            "time": self.time.timestamp(), "timeNano": self.time.timestamp_nanos_opt(),
        });
        if self.kind == "container" || self.kind == "image" {
            view["status"] = json!(self.action);
            view["id"] = json!(self.id);
        }
        if let Some(image) = self.attributes.get("image").filter(|_| self.kind == "container") {
            view["from"] = json!(image);
        }
        view
    }
}

impl Engine {
    fn mount_view(&self, m: &MountSpec) -> Value {
        let mut view = json!({"Type": m.kind, "Source": m.source, "Destination": m.target, "Mode": if m.read_only { "ro" } else { "" }, "RW": !m.read_only, "Propagation": ""});
        if m.kind == "volume" {
            view["Name"] = json!(m.source);
            view["Driver"] = json!("local");
            view["Source"] = json!(self.volume_data_dir(&m.source));
        } else if m.kind == "bind" {
            view["Propagation"] = json!("rprivate");
        } else {
            view["Source"] = json!("");
        }
        view
    }

    fn endpoints(&self, c: &ContainerRecord) -> Value {
        let mut map = Map::new();
        for name in c.config.networks() {
            let net = self.known_network(name).ok();
            let active = c.state.status.is_active();
            let (ip6, fixed) = (c.address6(name).filter(|_| active).unwrap_or(""), c.config.fixed.get(name));
            let v6 = net.as_ref().filter(|_| !ip6.is_empty()).and_then(|n| n.lanes().into_iter().nth(1));
            let chosen = fixed.filter(|f| f.ip.is_some() || f.ip6.is_some()).map(|f| {
                let parts = [("IPv4Address", f.ip.map(|i| i.to_string())), ("IPv6Address", f.ip6.map(|i| i.to_string()))];
                parts.into_iter().filter_map(|(k, v)| Some((k.to_string(), json!(v?)))).collect::<Map<_, _>>()
            });
            let ip = c.address(name).filter(|_| c.state.status.is_active()).unwrap_or("");
            let names: Vec<&str> = c.config.aliases.iter().map(String::as_str).chain([c.short_id()]).collect();
            let known = [&[c.config.name.as_str()][..], &names].concat();
            map.insert(name.clone(), json!({
                "NetworkID": net.as_ref().map(Network::id).unwrap_or_default(),
                "EndpointID": if ip.is_empty() { String::new() } else { Digest::sha256_bytes(format!("{}{name}", c.config.id).as_bytes()).hex().to_string() },
                "Gateway": net.as_ref().filter(|n| !ip.is_empty() && n.has_gateway(false)).and_then(|n| n.gateway.clone()).unwrap_or_default(),
                "MacAddress": if active { c.mac(name) } else { fixed.and_then(|f| f.mac.clone()).unwrap_or_default() },
                "IPAddress": ip,
                "IPPrefixLen": net.as_ref().filter(|_| !ip.is_empty()).and_then(Network::range).map_or(0, |r| r.prefix),
                "IPv6Gateway": v6.as_ref().map(|l| l.gateway.to_string()).unwrap_or_default(),
                "GlobalIPv6Address": ip6, "GlobalIPv6PrefixLen": v6.map_or(0, |l| l.range.prefix),
                "Links": null, "DriverOpts": null, "IPAMConfig": chosen,
                "Aliases": names, "DNSNames": (known),
            }));
        }
        Value::Object(map)
    }

    /// Como `docker secret inspect` mostra: tudo, menos o valor.
    pub fn secret_view(&self, s: &crate::secret::Secret) -> Value {
        json!({"ID": s.id, "Version": {"Index": 1}, "CreatedAt": s.created, "UpdatedAt": s.updated, "Spec": {"Name": s.name, "Labels": s.labels}})
    }

    /// Como `docker inspect` mostra um contêiner.
    pub fn container_view(&self, c: &ContainerRecord) -> Value {
        let (cfg, s, x) = (&c.config, &c.state, &c.config.extra);
        let (policy, max) = cfg.restart.split_once(':').unwrap_or((&cfg.restart, "0"));
        let active = s.status.is_active();
        let networks = self.endpoints(c);
        let main = networks[&cfg.network].clone();
        let exposed: Map<String, Value> = cfg.ports.iter().map(|p| (format!("{}/{}", p.container_port, p.protocol), json!({}))).collect();
        let nanos = |d: std::time::Duration| d.as_nanos() as u64;
        let mode = |name: &Option<String>| name.clone().unwrap_or_default();
        let binds: Vec<String> = cfg.mounts.iter().filter(|m| m.kind != "tmpfs").map(|m| format!("{}:{}{}", m.source, m.target, if m.read_only { ":ro" } else { "" })).collect();
        let mut security: Vec<String> = x.seccomp.iter().map(|p| format!("seccomp={p}")).collect();
        security.extend(x.no_new_privileges.then(|| "no-new-privileges".to_string()));
        let mut state = json!({
            "Status": status_word(s.status),
            "Running": matches!(s.status, Status::Running | Status::Paused | Status::Restarting),
            "Paused": s.status == Status::Paused,
            "Restarting": s.status == Status::Restarting,
            "OOMKilled": s.oom_killed,
            "Dead": false,
            "Pid": s.pid.unwrap_or(0),
            "ExitCode": s.exit_code.unwrap_or(0),
            "Error": s.error.clone().unwrap_or_default(),
            "StartedAt": s.started_at.as_deref().unwrap_or(NEVER),
            "FinishedAt": s.finished_at.as_deref().unwrap_or(NEVER),
        });
        if let Some(health) = s.health {
            state["Health"] = json!({"Status": health, "FailingStreak": 0, "Log": []});
        }
        json!({
            "Id": cfg.id,
            "Created": cfg.created,
            "Path": cfg.argv.first(),
            "Args": cfg.argv.get(1..).unwrap_or_default(),
            "State": state,
            "Image": format!("sha256:{}", cfg.image_id),
            "ResolvConfPath": self.container_dir(&cfg.id).join("resolv.conf"),
            "HostnamePath": self.container_dir(&cfg.id).join("hostname"),
            "HostsPath": self.container_dir(&cfg.id).join("hosts"),
            "LogPath": self.container_log_path(&cfg.id),
            "Name": format!("/{}", cfg.name),
            "RestartCount": s.restart_count,
            "Driver": "overlay2",
            "Platform": "linux",
            "MountLabel": "", "ProcessLabel": "", "AppArmorProfile": "",
            "ExecIDs": null,
            "HostConfig": {
                "Binds": binds,
                "ContainerIDFile": "",
                "LogConfig": {"Type": "json-file", "Config": log_options(x)},
                "NetworkMode": cfg.network,
                "PortBindings": bindings(&cfg.ports),
                "RestartPolicy": {"Name": policy, "MaximumRetryCount": max.parse::<u32>().unwrap_or(0)},
                "AutoRemove": cfg.auto_remove,
                "VolumeDriver": "", "VolumesFrom": null, "ConsoleSize": [0, 0],
                "CapAdd": x.cap_add, "CapDrop": x.cap_drop,
                "CgroupnsMode": "private",
                "Dns": x.dns, "DnsOptions": x.dns_options, "DnsSearch": x.dns_search,
                "ExtraHosts": cfg.extra_hosts,
                "GroupAdd": x.group_add,
                "IpcMode": x.ipc_mode.clone().unwrap_or_else(|| "private".into()),
                "Cgroup": "", "Links": null,
                "OomScoreAdj": x.oom_score_adj.unwrap_or(0),
                "PidMode": mode(&x.pid_mode),
                "Privileged": x.privileged,
                "PublishAllPorts": false,
                "ReadonlyRootfs": x.read_only,
                "SecurityOpt": security,
                "UTSMode": "", "UsernsMode": "",
                "ShmSize": x.shm_size.unwrap_or(64 << 20),
                "Sysctls": x.sysctls,
                "Runtime": "rustdock",
                "Isolation": "",
                "CpuShares": x.cpu_shares.unwrap_or(0),
                "Memory": cfg.memory.unwrap_or(0),
                "NanoCpus": (cfg.cpus.unwrap_or(0.0) * 1e9).round() as u64,
                "CgroupParent": "", "CpuPeriod": 0, "CpuQuota": 0,
                "CpusetCpus": mode(&x.cpuset), "CpusetMems": "",
                "Devices": x.devices.iter().map(|d| json!({"PathOnHost": d.host, "PathInContainer": d.container, "CgroupPermissions": d.access})).collect::<Vec<_>>(),
                "DeviceRequests": null,
                "MemoryReservation": x.memory_reservation.unwrap_or(0),
                "MemorySwap": x.memory_swap.unwrap_or(0),
                "OomKillDisable": false,
                "PidsLimit": cfg.pids_limit,
                "Init": x.init,
                "Ulimits": x.ulimits.iter().map(|u| json!({"Name": u.name, "Soft": u.soft, "Hard": u.hard})).collect::<Vec<_>>(),
                "Tmpfs": cfg.mounts.iter().filter(|m| m.kind == "tmpfs").map(|m| (m.target.clone(), json!(m.source))).collect::<Map<_, _>>(),
            },
            "GraphDriver": {"Name": "overlay2", "Data": null},
            "Mounts": cfg.mounts.iter().map(|m| self.mount_view(m)).collect::<Vec<_>>(),
            "Config": {
                "Hostname": cfg.hostname, "Domainname": "",
                "User": cfg.user.clone().unwrap_or_default(),
                "AttachStdin": cfg.open_stdin && x.stdin_once, "AttachStdout": true, "AttachStderr": true,
                "ExposedPorts": exposed,
                "Tty": cfg.tty, "OpenStdin": cfg.open_stdin, "StdinOnce": x.stdin_once,
                "Env": cfg.env,
                "Cmd": c.command(),
                "Healthcheck": cfg.healthcheck.as_ref().map(|h| json!({
                    "Test": (std::iter::once("CMD").chain(h.command.iter().map(String::as_str)).collect::<Vec<_>>()), "Interval": nanos(h.interval), "Timeout": nanos(h.timeout),
                    "StartPeriod": nanos(h.start_period), "Retries": h.retries,
                })),
                "Image": cfg.image_ref,
                "Volumes": null,
                "WorkingDir": cfg.workdir,
                "Entrypoint": Some(c.entrypoint()).filter(|e| !e.is_empty()),
                "OnBuild": null,
                "Labels": cfg.labels,
                "StopSignal": cfg.stop_signal,
                "StopTimeout": cfg.stop_timeout,
            },
            "NetworkSettings": {
                "Bridge": "", "SandboxID": "", "SandboxKey": "",
                "Ports": if active { bindings(&cfg.ports) } else { json!({}) },
                "IPAddress": main["IPAddress"], "Gateway": main["Gateway"], "IPPrefixLen": main["IPPrefixLen"], "MacAddress": main["MacAddress"],
                "IPv6Gateway": main["IPv6Gateway"], "GlobalIPv6Address": main["GlobalIPv6Address"], "GlobalIPv6PrefixLen": main["GlobalIPv6PrefixLen"],
                "Networks": networks,
            },
        })
    }

    /// Uma linha da lista de contêineres.
    pub fn container_row(&self, c: &ContainerRecord) -> Value {
        let cfg = &c.config;
        let ports = |p: &PortSpec| json!({"IP": p.host_ip, "PrivatePort": p.container_port, "PublicPort": p.host_port, "Type": p.protocol});
        json!({
            "Id": cfg.id,
            "Names": [format!("/{}", cfg.name)],
            "Image": cfg.image_ref,
            "ImageID": format!("sha256:{}", cfg.image_id),
            "Command": cfg.argv.join(" "),
            "Created": unix_time(&cfg.created),
            "Ports": if c.state.status.is_active() { cfg.ports.iter().map(ports).collect() } else { Vec::new() },
            "Labels": cfg.labels,
            "State": status_word(c.state.status),
            "Status": status_text(c),
            "HostConfig": {"NetworkMode": cfg.network},
            "NetworkSettings": {"Networks": self.endpoints(c)},
            "Mounts": cfg.mounts.iter().map(|m| self.mount_view(m)).collect::<Vec<_>>(),
        })
    }

    /// As imagens com todos os nomes de cada uma juntos.
    pub fn image_rows(&self) -> Result<Vec<Value>> {
        let users = self.list_containers(true)?;
        let mut groups: BTreeMap<String, Vec<ImageSummary>> = BTreeMap::new();
        for image in self.list_images()? {
            groups.entry(image.id.clone()).or_default().push(image);
        }
        let mut rows = Vec::new();
        for (id, names) in groups {
            let first = &names[0];
            let digest: Digest = first.manifest_digest.parse()?;
            let labels = self.store.load_image(&digest)?.1.config.labels.unwrap_or_default();
            let tags: Vec<String> = names.iter().map(|n| format!("{}:{}", n.name, n.tag)).filter(|t| !t.ends_with(":<none>") && !t.starts_with(crate::archive::UNNAMED)).collect();
            rows.push(json!({
                "Id": format!("sha256:{id}"),
                "ParentId": "",
                "RepoTags": tags,
                "RepoDigests": names.iter().map(|n| format!("{}@{}", n.name, n.manifest_digest)).collect::<std::collections::BTreeSet<_>>(),
                "Created": first.created.as_deref().map_or(0, unix_time),
                "Size": first.size,
                "SharedSize": -1,
                "Labels": labels,
                "Containers": users.iter().filter(|c| c.config.image_id == id).count(),
            }));
        }
        rows.sort_by_key(|r| std::cmp::Reverse(r["Created"].as_i64()));
        Ok(rows)
    }

    pub fn network_view(&self, net: &Network) -> Result<Value> {
        let mut inside = Map::new();
        for c in self.list_containers(false)?.iter().filter(|c| c.config.networks().any(|n| *n == net.name)) {
            let lanes = net.lanes();
            let cidr = |ip: Option<&str>, lane: usize| ip.zip(lanes.get(lane)).map(|(ip, l)| format!("{ip}/{}", l.range.prefix)).unwrap_or_default();
            inside.insert(c.config.id.clone(), json!({
                "Name": c.config.name, "EndpointID": Digest::sha256_bytes(format!("{}{}", c.config.id, net.name).as_bytes()).hex(),
                "MacAddress": c.mac(&net.name), "IPv4Address": cidr(c.address(&net.name), 0), "IPv6Address": cidr(c.address6(&net.name), 1),
            }));
        }
        let ipam: Vec<Value> = net.pools().iter().map(|p| {
            let mut one = json!({"Subnet": p.subnet, "Gateway": p.gateway});
            if let Some(pool) = &p.pool {
                one["IPRange"] = json!(pool);
            }
            if !p.reserved.is_empty() {
                one["AuxiliaryAddresses"] = json!(p.reserved);
            }
            one
        }).collect();
        Ok(json!({
            "Name": net.name, "Id": net.id(), "Created": net.created, "Scope": "local",
            "Driver": if net.is_bridged() { "bridge" } else if net.kind == "none" { "null" } else { "host" },
            "EnableIPv4": true, "EnableIPv6": net.v6.is_some(),
            "IPAM": {"Driver": "default", "Options": null, "Config": ipam},
            "Internal": net.internal, "Attachable": false, "Ingress": false, "ConfigFrom": {"Network": ""}, "ConfigOnly": false,
            "Containers": inside, "Options": net.options, "Labels": net.labels,
        }))
    }

    pub fn volume_view(&self, v: &VolumeMeta) -> Value {
        json!({"Name": v.name, "Driver": "local", "Mountpoint": self.volume_data_dir(&v.name), "CreatedAt": v.created, "Labels": v.labels, "Scope": "local", "Options": {}})
    }
}

fn log_options(x: &Extra) -> Map<String, Value> {
    let options = [("max-size", x.log_size.map(|n| n.to_string())), ("max-file", x.log_files.map(|n| n.to_string()))];
    options.into_iter().filter_map(|(k, v)| Some((k.to_string(), v?.into()))).collect()
}
