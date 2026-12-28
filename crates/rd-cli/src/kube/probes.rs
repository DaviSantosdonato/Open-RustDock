//! As perguntas que dizem se um contêiner está vivo e pronto: um comando
//! dentro dele, um endereço HTTP ou só uma porta aberta.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use rd_engine::Engine;
use serde_json::Value;

use super::store::{list, number, text};

pub struct Target<'a> {
    pub engine: &'a Engine,
    pub id: &'a str,
    pub ip: String,
    pub spec: &'a Value,
}

/// Um `rustdock exec` deste mesmo motor.
pub fn exec(engine: &Engine, id: &str, argv: &[String]) -> Command {
    let mut cmd = Command::new("/proc/self/exe");
    cmd.arg("exec").env("RUSTDOCK_HOME", engine.store.root()).arg(id).args(argv);
    cmd
}

/// A porta, pelo número ou pelo nome que o contêiner deu a ela.
pub fn port(spec: &Value, wanted: &Value) -> Option<u16> {
    let named = |name: &str| list(spec, "/ports").iter().find(|p| text(p, "/name") == name)?["containerPort"].as_u64();
    let n = wanted.as_u64().or_else(|| wanted.as_str().and_then(|t| t.parse().ok().or_else(|| named(t))))?;
    u16::try_from(n).ok()
}

fn connect(host: &str, port: u16, limit: Duration) -> Result<TcpStream, String> {
    let place: SocketAddr = (host, port).to_socket_addrs().ok().and_then(|mut a| a.next()).ok_or_else(|| format!("endereço desconhecido: {host}"))?;
    TcpStream::connect_timeout(&place, limit).map_err(|e| format!("dial tcp {place}: {e}"))
}

/// Faz uma pergunta. O erro é o que mostrar para a pessoa.
pub fn act(at: &Target, what: &Value, limit: Duration) -> Result<(), String> {
    let until = Instant::now() + limit;
    if what["exec"].is_object() {
        let argv: Vec<String> = list(what, "/exec/command").iter().filter_map(|a| a.as_str().map(String::from)).collect();
        let mut child = exec(at.engine, at.id, &argv).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().map_err(|e| e.to_string())?;
        loop {
            match child.try_wait().map_err(|e| e.to_string())? {
                Some(status) if status.success() => return Ok(()),
                Some(status) => {
                    let mut said = String::new();
                    let _ = child.stderr.take().map(|e| e.take(1000).read_to_string(&mut said));
                    return Err(format!("command {argv:?} exited with {}: {}", status.code().unwrap_or(1), said.trim()));
                }
                None if Instant::now() >= until => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("command {argv:?} timed out"));
                }
                None => std::thread::sleep(Duration::from_millis(10)),
            }
        }
    }
    if what["sleep"].is_object() {
        std::thread::sleep(Duration::from_secs(what["sleep"]["seconds"].as_u64().unwrap_or(0)).min(limit));
        return Ok(());
    }
    let kind = ["httpGet", "tcpSocket", "grpc"].into_iter().find(|k| what[*k].is_object()).ok_or("não há o que perguntar")?;
    let ask = &what[kind];
    let port = port(at.spec, &ask["port"]).ok_or("a porta não existe no contêiner")?;
    let host = if text(ask, "/host").is_empty() { at.ip.as_str() } else { text(ask, "/host") };
    let mut stream = connect(host, port, limit)?;
    // Com HTTPS ou gRPC, só conferimos se a porta atende.
    if kind != "httpGet" || text(ask, "/scheme") == "HTTPS" {
        return Ok(());
    }
    let left = || Some(until.saturating_duration_since(Instant::now()).max(Duration::from_millis(1)));
    let path = if text(ask, "/path").is_empty() { "/" } else { text(ask, "/path") };
    let mut head = format!("GET {path} HTTP/1.1\r\nConnection: close\r\nUser-Agent: kube-probe/{}\r\nAccept: */*\r\n", super::VERSION);
    if !list(ask, "/httpHeaders").iter().any(|h| text(h, "/name").eq_ignore_ascii_case("host")) {
        head.push_str(&format!("Host: {host}:{port}\r\n"));
    }
    for h in list(ask, "/httpHeaders") {
        head.push_str(&format!("{}: {}\r\n", text(h, "/name"), text(h, "/value")));
    }
    stream.set_write_timeout(left()).and_then(|()| stream.write_all(format!("{head}\r\n").as_bytes())).map_err(|e| e.to_string())?;
    let mut got = Vec::new();
    while !got.contains(&b'\n') && got.len() < 1000 {
        let mut piece = [0; 256];
        let n = stream.set_read_timeout(left()).and_then(|()| stream.read(&mut piece)).map_err(|_| format!("Get \"http://{host}:{port}{path}\": context deadline exceeded"))?;
        if n == 0 {
            break;
        }
        got.extend(&piece[..n]);
    }
    let code: u16 = String::from_utf8_lossy(&got).split(' ').nth(1).and_then(|c| c.trim().parse().ok()).unwrap_or(0);
    if (200..400).contains(&code) { Ok(()) } else { Err(format!("HTTP probe failed with statuscode: {code}")) }
}

struct One {
    next: Instant,
    good: i64,
    bad: i64,
    fine: bool,
}

#[derive(Default)]
pub struct Probes {
    /// Início, vida e prontidão.
    all: [Option<One>; 3],
    pub must_restart: bool,
}

const NAMES: [(&str, &str); 3] = [("startupProbe", "Startup"), ("livenessProbe", "Liveness"), ("readinessProbe", "Readiness")];

impl Probes {
    pub fn new(spec: &Value) -> Probes {
        let one = |name: &str| spec[name].is_object().then(|| One { next: Instant::now() + Duration::from_secs(number(&spec[name], "/initialDelaySeconds").unwrap_or(0).max(0) as u64), good: 0, bad: 0, fine: false });
        Probes { all: NAMES.map(|(n, _)| one(n)), must_restart: false }
    }

    pub fn started(&self, spec: &Value) -> bool {
        !spec["startupProbe"].is_object() || self.all[0].as_ref().is_some_and(|p| p.fine)
    }

    pub fn ready(&self, spec: &Value) -> bool {
        self.started(spec) && (!spec["readinessProbe"].is_object() || self.all[2].as_ref().is_some_and(|p| p.fine))
    }

    /// Faz as perguntas que venceram. Devolve as que deram errado.
    pub fn look(&mut self, at: &Target) -> Vec<(&'static str, String)> {
        let mut out = Vec::new();
        // Depois de religado o motor, começa de novo.
        if self.all.iter().all(Option::is_none) {
            *self = Probes::new(at.spec);
        }
        for (i, (field, shown)) in NAMES.into_iter().enumerate() {
            let started = self.started(at.spec);
            let Some(p) = &mut self.all[i] else { continue };
            // As outras duas esperam o programa começar, e a de início só vale até aí.
            if (i > 0) != started || Instant::now() < p.next {
                continue;
            }
            let spec = &at.spec[field];
            let n = |name: &str, usual: i64| number(spec, name).unwrap_or(usual).max(1);
            let result = act(at, spec, Duration::from_secs(n("/timeoutSeconds", 1) as u64));
            p.next = Instant::now() + Duration::from_secs(n("/periodSeconds", 10) as u64);
            match result {
                Ok(()) => {
                    (p.good, p.bad) = (p.good + 1, 0);
                    p.fine |= p.good >= n("/successThreshold", 1);
                }
                Err(why) => {
                    (p.good, p.bad) = (0, p.bad + 1);
                    if p.bad >= n("/failureThreshold", 3) {
                        p.fine = false;
                        self.must_restart |= i < 2;
                    }
                    out.push((shown, why));
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ports_by_name() {
        let spec = json!({"ports": [{"name": "web", "containerPort": 8080}]});
        assert_eq!([json!("web"), json!(1), json!("80"), json!("x")].map(|p| port(&spec, &p)), [Some(8080), Some(1), Some(80), None]);
    }

    #[test]
    fn without_probes_it_is_ready() {
        let p = Probes::new(&json!({}));
        assert!(p.started(&json!({})) && p.ready(&json!({})));
        let spec = json!({"readinessProbe": {"tcpSocket": {"port": 1}}});
        assert!(!Probes::new(&spec).ready(&spec));
    }
}
