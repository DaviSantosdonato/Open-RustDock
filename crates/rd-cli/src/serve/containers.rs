//! O que a API faz com contêineres prontos.

use std::io::{Read, Write};
use std::net::Shutdown;
use std::time::{Duration, Instant};

use anyhow::Result;
use rd_engine::container::attach::{self, Detach};
use rd_engine::container::stats::Sample;
use rd_engine::container::{Changes, CommitOptions, FileStat, LogOptions, LogPiece};
use rd_engine::runtime;
use rd_engine::util::parse_when;
use serde_json::{json, Value};

use super::http::{gone, Conn, Request};
use super::{create, exec, filters, name, permit, wait, wrong, Api};
use crate::commands::containers::tail;

const RAW: &str = "application/vnd.docker.raw-stream";
const MIXED: &str = "application/vnd.docker.multiplexed-stream";

pub fn list(api: &Api, r: &Request, c: &mut Conn) -> Result<()> {
    let limit = r.q("limit").parse::<usize>().ok().filter(|n| *n > 0);
    let mut found = api.engine_for(&c.who)?.filter_containers(r.yes("all") || limit.is_some(), &filters(r)?)?;
    found.truncate(limit.unwrap_or(usize::MAX));
    let sizes = if r.yes("size") { api.engine_for(&c.who)?.df()?.containers } else { Vec::new() };
    let engine = api.engine_for(&c.who)?;
    let rows = found.iter().map(|x| {
        let mut row = engine.container_row(x);
        if let Some(size) = sizes.iter().find(|s| s.name == x.config.name) {
            row["SizeRw"] = json!(size.size);
            row["SizeRootFs"] = json!(size.size);
        }
        row
    });
    Ok(c.json(200, &rows.collect())?)
}

pub fn prune(api: &Api, r: &Request, c: &mut Conn) -> Result<()> {
    let f = filters(r)?;
    let go: Vec<String> = api.engine_for(&c.who)?.filter_containers(true, &f)?.into_iter().filter(|x| permit::is_free(&c.who) || !permit::is_strong(&x.config)).map(|x| x.config.id).collect();
    let (removed, freed) = api.engine_for(&c.who)?.prune_containers(&|x| !go.contains(&x.config.id))?;
    Ok(c.json(200, &json!({"ContainersDeleted": removed, "SpaceReclaimed": freed}))?)
}

pub fn commit(api: &Api, r: &Request, c: &mut Conn) -> Result<()> {
    let options = CommitOptions {
        name: r.some("repo").map(|repo| r.some("tag").map_or(repo.clone(), |tag| format!("{repo}:{tag}"))),
        author: r.some("author"),
        message: r.some("comment"),
        changes: r.all("changes"),
        pause: r.q("pause").is_empty() || r.yes("pause"),
    };
    c.note = format!("{} em {}", r.q("container"), options.name.clone().unwrap_or_default());
    let id = api.engine_for(&c.who)?.commit_container(name(r.q("container")), &options)?;
    Ok(c.json(201, &json!({"Id": format!("sha256:{id}")}))?)
}

pub fn one(api: &Api, r: &Request, c: &mut Conn, method: &str, id: &str, what: &str) -> Result<()> {
    let e = &api.engine_for(&c.who)?;
    let time = |name: &str| r.q(name).parse::<i64>().ok().map(|t| if t < 0 { u64::from(u32::MAX) } else { t as u64 });
    match (method, what) {
        ("GET", "json") => {
            let rec = e.get_container(id)?;
            let mut view = e.container_view(&rec);
            permit::hide_container(&c.who, &rec.config, &mut view);
            return Ok(c.json(200, &view)?);
        }
        ("GET", "logs") => return logs(api, id, r, c),
        ("GET", "stats") => return stats(api, id, r, c),
        ("GET", "top") => {
            let rows = e.container_processes(id)?;
            let rows: Vec<Value> = rows.into_iter().map(|p| json!([p.user, p.pid.to_string(), p.parent.to_string(), "0", p.started, p.terminal, p.cpu_time, p.command])).collect();
            return Ok(c.json(200, &json!({"Titles": ["UID", "PID", "PPID", "C", "STIME", "TTY", "TIME", "CMD"], "Processes": rows}))?);
        }
        ("GET", "changes") => {
            let kind = |k| match k {
                'A' => 1,
                'D' => 2,
                _ => 0,
            };
            let rows = e.container_diff(id)?.into_iter().map(|(k, path)| json!({"Path": path, "Kind": kind(k)}));
            return Ok(c.json(200, &rows.collect())?);
        }
        ("GET", "export") => {
            e.get_container(id)?;
            let mut out = c.stream(&[("Content-Type", "application/x-tar")])?;
            e.export_container(id, &mut out)?;
            return Ok(out.finish()?);
        }
        ("HEAD" | "GET" | "PUT", "archive") => return archive(api, id, r, c, method),
        ("POST", "attach") => return attach(api, id, r, c),
        ("POST", "wait") => return wait::wait(api, id, r, c),
        ("POST", "exec") => return exec::create(api, id, c),
        ("POST", "start") => {
            if e.get_container(id)?.state.status.is_active() {
                return Ok(c.empty(304)?);
            }
            e.start_container(id)?;
        }
        ("POST", "stop") => {
            if !e.get_container(id)?.state.status.is_active() {
                return Ok(c.empty(304)?);
            }
            e.stop_container(id, time("t"))?;
        }
        ("POST", "restart") => drop(e.restart_container(id, time("t"))?),
        ("POST", "kill") => e.kill_container(id, r.some("signal").as_deref())?,
        ("POST", "pause") => e.pause_container(id)?,
        ("POST", "unpause") => e.unpause_container(id)?,
        ("POST", "rename") => e.rename_container(id, name(r.q("name")))?,
        ("POST", "update") => {
            let body = c.body()?;
            // Zero é "não mexer", e não "sem limite".
            let changes = Changes {
                memory: create::positive(&body, "Memory"),
                cpus: create::cpus(&body),
                pids_limit: create::positive(&body, "PidsLimit"),
                restart: create::restart(&body),
            };
            return Ok(c.json(200, &json!({"Warnings": e.update_container(id, &changes)?}))?);
        }
        ("POST", "resize") => {
            let id = e.get_container(id)?.config.id;
            let mut hub = runtime::attach(e, &id)?;
            attach::write_frame(&mut hub, attach::RESIZE, &attach::size_bytes(r.q("h").parse().unwrap_or(24), r.q("w").parse().unwrap_or(80)))?;
            return Ok(c.empty(200)?);
        }
        _ => return Err(wrong(404, format!("não atendemos {method} containers/…/{what}"))),
    }
    Ok(c.empty(204)?)
}

/// Um pedaço do registro como o cliente espera: puro, se há terminal, ou com a
/// saída e o tamanho na frente.
fn piece(p: &LogPiece, tty: bool, stamp: bool) -> Vec<u8> {
    let mut bytes = Vec::new();
    if stamp {
        bytes.extend(format!("{} ", p.time.as_deref().unwrap_or("-")).as_bytes());
    }
    bytes.extend(&p.bytes);
    if tty { bytes } else { attach::frame(p.stream, &bytes) }
}

/// Qual das saídas foi pedida; `None` são as duas.
fn chosen(r: &Request) -> Result<Option<u8>> {
    match (r.yes("stdout"), r.yes("stderr")) {
        (true, true) => Ok(None),
        (true, false) => Ok(Some(1)),
        (false, true) => Ok(Some(2)),
        _ => Err(wrong(400, "peça stdout, stderr ou os dois")),
    }
}

fn logs(api: &Api, id: &str, r: &Request, c: &mut Conn) -> Result<()> {
    let tty = api.engine_for(&c.who)?.get_container(id)?.config.tty;
    let when = |name: &str| r.some(name).filter(|t| t != "0").and_then(|t| parse_when(&t));
    let options = LogOptions { tail: tail(r.some("tail").as_deref())?, follow: r.yes("follow"), since: when("since"), until: when("until"), stream: chosen(r)? };
    let mut out = c.stream(&[("Content-Type", if tty { RAW } else { MIXED })])?;
    let (mut fresh, stamps) = (true, r.yes("timestamps"));
    api.engine_for(&c.who)?.log_pieces(id, &options, &mut |p| {
        let sent = out.write_all(&piece(p, tty, stamps && fresh)).is_ok();
        fresh = p.bytes.ends_with(b"\n");
        sent
    })?;
    Ok(out.finish()?)
}

fn attach(api: &Api, id: &str, r: &Request, c: &mut Conn) -> Result<()> {
    let rec = api.engine_for(&c.who)?.get_container(id)?;
    let (id, tty) = (rec.config.id.clone(), rec.config.tty);
    let live = r.yes("stream");
    let only = if live && !r.yes("stdout") && !r.yes("stderr") { Some(0) } else { chosen(r)? };
    // Antes de responder: o cliente liga o contêiner assim que vê a resposta.
    let engine = api.engine_for(&c.who)?;
    let mut hub = if live && rec.state.status.is_active() { Some(runtime::attach(&engine, &id)?) } else { None };
    let door = if live && hub.is_none() { Some(runtime::wait_attach(&engine, &id)?) } else { None };
    if live {
        api.engine_for(&c.who)?.note_attach(&rec);
    }
    let mut out = c.take_over(r, if tty { RAW } else { MIXED })?;
    if r.yes("logs") {
        let options = LogOptions { stream: only, ..Default::default() };
        api.engine_for(&c.who)?.log_pieces(&id, &options, &mut |p| out.write_all(&piece(p, tty, false)).is_ok())?;
    }
    if let Some((door, path)) = door {
        door.set_nonblocking(true)?;
        while hub.is_none() && !gone(&out) && path.exists() {
            match door.accept() {
                Ok((stream, _)) => hub = Some(stream),
                Err(_) => std::thread::sleep(Duration::from_millis(5)),
            }
        }
        // Quem liga o contêiner tira o arquivo logo depois de conectar.
        hub = hub.or_else(|| door.accept().ok().map(|(stream, _)| stream));
        let _ = std::fs::remove_file(path);
    }
    let Some(mut hub) = hub else { return Ok(()) };
    hub.set_nonblocking(false)?;
    let (mut keys, client) = (hub.try_clone()?, out.try_clone()?);
    let reader = &mut c.reader;
    let wants_input = r.yes("stdin");
    std::thread::scope(|scope| {
        scope.spawn(move || {
            let (mut buffer, mut detach) = ([0; 16 * 1024], Detach::default());
            while let Ok(n) = reader.read(&mut buffer) {
                if n == 0 {
                    if wants_input {
                        let _ = attach::write_frame(&mut keys, attach::END, &[]);
                    }
                    return;
                }
                let (bytes, leave) = if tty { detach.filter(&buffer[..n]) } else { (buffer[..n].to_vec(), false) };
                if wants_input && attach::write_frame(&mut keys, attach::INPUT, &bytes).is_err() || leave {
                    let _ = keys.shutdown(Shutdown::Both);
                    return;
                }
            }
        });
        while let Ok(Some((stream, bytes))) = attach::read_frame(&mut hub) {
            if only.is_some_and(|o| o != stream) {
                continue;
            }
            let sent = if tty { out.write_all(&bytes) } else { attach::write_frame(&mut out, stream, &bytes) };
            if sent.is_err() {
                break;
            }
        }
        let _ = hub.shutdown(Shutdown::Both);
        let _ = client.shutdown(Shutdown::Both);
    });
    Ok(())
}

fn sample(s: &Sample, base: Instant) -> Value {
    let cpus = std::thread::available_parallelism().map_or(1, usize::from);
    json!({
        "cpu_usage": {"total_usage": s.cpu_usec * 1000, "usage_in_usermode": s.cpu_user_usec * 1000, "usage_in_kernelmode": s.cpu_system_usec * 1000},
        // Só a diferença entre duas medidas importa: tempo vezes CPUs.
        "system_cpu_usage": (s.when.duration_since(base).as_nanos() as u64 + 1) * cpus as u64,
        "online_cpus": cpus,
        "throttling_data": {"periods": 0, "throttled_periods": 0, "throttled_time": 0},
    })
}

fn stats(api: &Api, id: &str, r: &Request, c: &mut Conn) -> Result<()> {
    let rec = api.engine_for(&c.who)?.get_container(id)?;
    let live = r.q("stream").is_empty() || r.yes("stream");
    let base = Instant::now();
    let engine = api.engine_for(&c.who)?;
    let measure = || engine.container_stats(&rec.config.id).ok();
    let mut before = measure();
    let mut out = c.stream(&[("Content-Type", "application/json")])?;
    loop {
        if before.is_some() && !r.yes("one-shot") {
            std::thread::sleep(Duration::from_secs(1));
        }
        let now = measure();
        let mut view = json!({"name": format!("/{}", rec.config.name), "id": rec.config.id, "num_procs": 0, "storage_stats": {}});
        for name in ["read", "preread"] {
            view[name] = json!(rd_engine::util::now_rfc3339());
        }
        for name in ["cpu_stats", "precpu_stats", "memory_stats", "pids_stats", "blkio_stats"] {
            view[name] = json!({});
        }
        if let Some(s) = &now {
            view["cpu_stats"] = sample(s, base);
            view["precpu_stats"] = before.as_ref().map_or(json!({}), |b| sample(b, base));
            view["memory_stats"] = json!({"usage": s.memory + s.memory_cache, "limit": s.memory_limit, "stats": {"inactive_file": s.memory_cache}});
            view["pids_stats"] = json!({"current": s.pids, "limit": s.pids_limit});
            view["blkio_stats"] = json!({"io_service_bytes_recursive": [{"major": 0, "minor": 0, "op": "read", "value": s.read_bytes}, {"major": 0, "minor": 0, "op": "write", "value": s.write_bytes}]});
            view["networks"] = json!(s.networks);
        }
        out.json(&view)?;
        if !live || now.is_none() {
            return Ok(out.finish()?);
        }
        before = now;
    }
}

/// As permissões como a linguagem Go escreve.
fn go_mode(mode: u32) -> u32 {
    let kind = match mode & 0o170000 {
        0o040000 => 1 << 31,
        0o120000 => 1 << 27,
        0o060000 => 1 << 26,
        0o020000 => 1 << 26 | 1 << 21,
        0o010000 => 1 << 25,
        0o140000 => 1 << 24,
        _ => 0,
    };
    let extra = [(0o4000, 23), (0o2000, 22), (0o1000, 20)].iter().filter(|(bit, _)| mode & bit != 0).map(|(_, to)| 1 << to).sum::<u32>();
    kind | extra | mode & 0o777
}

fn stat_header(s: &FileStat) -> String {
    let mtime = Moment::from(std::time::UNIX_EPOCH + Duration::from_secs(s.mtime.max(0) as u64)).to_rfc3339();
    rd_core::auth::encode(json!({"name": s.name, "size": s.size, "mode": go_mode(s.mode), "mtime": mtime, "linkTarget": s.link}).to_string().as_bytes())
}

use rd_engine::util::Moment;

fn archive(api: &Api, id: &str, r: &Request, c: &mut Conn, method: &str) -> Result<()> {
    let path = r.q("path");
    if method == "PUT" {
        api.engine_for(&c.who)?.stat_file(id, path)?;
        api.engine_for(&c.who)?.copy_in(id, path, &mut *c)?;
        return Ok(c.empty(200)?);
    }
    let stat = stat_header(&api.engine_for(&c.who)?.stat_file(id, path)?);
    let headers = [("Content-Type", "application/x-tar"), ("X-Docker-Container-Path-Stat", stat.as_str())];
    if method == "HEAD" {
        return Ok(c.only_head(&headers)?);
    }
    let mut out = c.stream(&headers)?;
    api.engine_for(&c.who)?.copy_out(id, path, false, None, std::io::BufWriter::new(&mut out))?;
    Ok(out.finish()?)
}

#[cfg(test)]
mod tests {
    #[test]
    fn modes_like_go() {
        assert_eq!(super::go_mode(0o100644), 0o644);
        assert_eq!(super::go_mode(0o041777), 1 << 31 | 1 << 20 | 0o777);
        assert_eq!(super::go_mode(0o120777), 1 << 27 | 0o777);
    }
}
