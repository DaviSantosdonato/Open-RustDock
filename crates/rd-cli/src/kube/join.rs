//! Vários servidores em um cluster só, do lado de quem entrou: recebe do
//! gerente o que precisa saber, cuida dos pods que são daqui e conta como eles
//! estão. Se o gerente some, tudo o que já roda continua.

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::os::unix::net::UnixStream;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, ensure, Context, Result};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::mesh::{Mesh, Peer};
use super::nodes::{BEAT, SPEECH};
use super::store::{list, name, space, text, uid};
use super::{metrics, pods, tls, volumes, Cluster, Config, NODE};

/// Sem nada por este tempo, a conversa caiu.
const QUIET: Duration = Duration::from_secs(20);

/// O lugar deste servidor em um cluster, como ficou combinado na entrada.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Join {
    /// O gerente: `10.0.0.5:6444`.
    pub server: String,
    pub name: String,
    pub index: u8,
    pub key: String,
    pub ca: String,
    /// Por onde os outros chegam aqui, quando não é por onde saímos.
    pub address: String,
    /// A porta do túnel, em UDP.
    pub tunnel: u16,
    /// As faixas do cluster que já havia aqui, para quando este sair.
    pub before: (String, String),
}

pub struct Link {
    join: Join,
    mesh: Arc<Mesh>,
    tokens: Mutex<HashMap<(String, String), String>>,
    events: Mutex<VecDeque<Value>>,
    dropped: Mutex<Vec<String>>,
    /// A conversa aberta com o gerente, para desligar na hora.
    line: Mutex<Option<TcpStream>>,
}

type Wire = BufReader<StreamOwned<ClientConnection, TcpStream>>;

fn reach(server: &str) -> Result<SocketAddr> {
    let found = server.to_socket_addrs().with_context(|| format!("achar {server}"))?.collect::<Vec<_>>();
    found.iter().find(|a| a.is_ipv4()).or(found.first()).copied().ok_or_else(|| anyhow!("{server} não tem endereço"))
}

/// Um pedido ao gerente, conferindo que é ele. Devolve o código e o resto da
/// conversa, já depois dos cabeçalhos.
fn speak(server: &str, ca: &str, key: &str, method: &str, path: &str, body: &[u8]) -> Result<(u16, Wire)> {
    let mut roots = RootCertStore::empty();
    roots.add(CertificateDer::from_pem_slice(ca.as_bytes()).map_err(|_| anyhow!("o certificado do gerente não é válido"))?)?;
    let config = ClientConfig::builder_with_provider(tls::provider()).with_safe_default_protocol_versions()?.with_root_certificates(roots).with_no_client_auth();
    let stream = TcpStream::connect_timeout(&reach(server)?, Duration::from_secs(5)).with_context(|| format!("falar com {server}"))?;
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(QUIET))?;
    stream.set_write_timeout(Some(QUIET))?;
    let client = ClientConnection::new(Arc::new(config), ServerName::try_from(NODE)?)?;
    let mut wire = BufReader::new(StreamOwned::new(client, stream));
    let head = format!("{method} {path} HTTP/1.1\r\nHost: {NODE}\r\nAuthorization: Bearer {key}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
    wire.get_mut().write_all(&[head.as_bytes(), body].concat())?;
    wire.get_mut().flush()?;
    let mut first = String::new();
    wire.read_line(&mut first).context("o gerente desligou no meio")?;
    let code = first.split(' ').nth(1).and_then(|c| c.parse().ok()).ok_or_else(|| anyhow!("resposta estranha do gerente"))?;
    loop {
        let mut line = String::new();
        if wire.read_line(&mut line)? == 0 || line.trim().is_empty() {
            return Ok((code, wire));
        }
    }
}

fn ask(server: &str, ca: &str, key: &str, path: &str, body: &Value) -> Result<(u16, Value)> {
    let (code, wire) = speak(server, ca, key, "POST", path, &serde_json::to_vec(body)?)?;
    let mut bytes = Vec::new();
    // Quem fecha sem se despedir já mandou tudo: o JSON inteiro é a prova.
    let _ = wire.take(1 << 20).read_to_end(&mut bytes);
    Ok((code, serde_json::from_slice(&bytes).context("resposta estranha do gerente")?))
}

/// Entra em um cluster com o código do convite: o segredo e a marca do gerente.
pub fn enter(server: &str, code: &str, name: &str, address: &str, tunnel: u16) -> Result<(Join, Value)> {
    let (secret, mark) = code.trim().split_once('.').ok_or_else(|| anyhow!("o código do convite está incompleto"))?;
    // Ainda não se sabe com quem se fala: daqui só sai a pergunta.
    let http = reqwest::blocking::Client::builder().no_proxy().timeout(Duration::from_secs(20)).danger_accept_invalid_certs(true).redirect(reqwest::redirect::Policy::none()).build()?;
    let view: Value = http.get(format!("https://{server}/node/ca")).send().with_context(|| format!("falar com {server}"))?.json().context("quem respondeu não é um cluster do Open RustDock")?;
    let ca = text(&view, "/ca").to_string();
    ensure!(crate::team::print(ca.trim().as_bytes()) == mark, "quem respondeu em {server} não é o gerente deste convite; nada foi enviado");
    let (status, view) = ask(server, &ca, "", "/node/join", &json!({"code": secret, "name": name, "speech": SPEECH}))?;
    ensure!(status == 200, "{}", Some(text(&view, "/message")).filter(|m| !m.is_empty()).unwrap_or("o gerente recusou"));
    let index = view["index"].as_u64().and_then(|n| u8::try_from(n).ok()).ok_or_else(|| anyhow!("resposta estranha do gerente"))?;
    Ok((Join { server: server.into(), name: text(&view, "/name").into(), index, key: text(&view, "/key").into(), ca, address: address.into(), tunnel, before: Default::default() }, view))
}

/// Avisa o gerente que este servidor está saindo.
pub fn farewell(join: &Join) -> Result<()> {
    let (code, view) = ask(&join.server, &join.ca, &join.key, "/node/leave", &json!({}))?;
    ensure!(matches!(code, 200 | 410), "{}", text(&view, "/message"));
    Ok(())
}

impl Link {
    pub fn new(join: Join, mesh: Arc<Mesh>) -> Link {
        Link { join, mesh, tokens: Mutex::default(), events: Mutex::default(), dropped: Mutex::default(), line: Mutex::default() }
    }

    pub fn hang_up(&self) {
        if let Some(line) = self.line.lock().unwrap().take() {
            let _ = line.shutdown(Shutdown::Both);
        }
    }

    pub fn token(&self, ns: &str, account: &str) -> Option<String> {
        self.tokens.lock().unwrap().get(&(ns.to_string(), account.to_string())).cloned()
    }

    pub fn event(&self, about: &Value, kind: &str, reason: &str, message: &str, from: &str, field: &str) {
        let one = json!({"ns": space(about), "name": name(about), "uid": uid(about), "type": kind, "reason": reason, "message": message, "from": from, "field": field});
        let mut events = self.events.lock().unwrap();
        // O mesmo aviso, ainda na fila, não precisa ir duas vezes.
        if !events.contains(&one) {
            events.push_back(one);
        }
        if events.len() > 400 {
            events.pop_front();
        }
    }

    fn apply(&self, c: &Cluster, line: &Value) {
        if let Some(about) = line.get("about") {
            let peers: Vec<Peer> = serde_json::from_value(about["peers"].clone()).unwrap_or_default();
            let peers: Vec<Peer> = peers.into_iter().map(|p| Peer { address: p.address.or_else(|| Some(SocketAddr::new(reach(&self.join.server).ok()?.ip(), about["door"].as_u64()? as u16))), ..p }).collect();
            c.net.meet(peers.iter().map(|p| p.index));
            self.mesh.learn(text(about, "/tunnel").as_bytes(), &peers);
            *self.tokens.lock().unwrap() = list(about, "/tokens").iter().filter_map(|t| Some(((t[0].as_str()?.into(), t[1].as_str()?.into()), t[2].as_str()?.into()))).collect();
            for volume in list(about, "/drop").iter().filter_map(Value::as_str) {
                // Só some o que o cluster fez.
                let ours = c.engine.get_volume(volume).map(|v| v.labels.contains_key(rd_engine::KUBE_CLAIM));
                if !matches!(ours, Ok(true)) || c.engine.remove_volume(volume, true).is_ok() {
                    self.dropped.lock().unwrap().push(volume.into());
                }
            }
        }
        let gone: Vec<(String, String, String)> = list(line, "/gone").iter().filter_map(|g| Some((g[0].as_str()?.into(), g[1].as_str()?.into(), g[2].as_str()?.into()))).collect();
        c.store.mirror(&c.name, list(line, "/set"), &gone, line["whole"] == true);
    }

    fn listen(&self, c: &Cluster) -> Result<()> {
        let (code, mut wire) = speak(&self.join.server, &self.join.ca, &self.join.key, "GET", "/node/feed", &[])?;
        *self.line.lock().unwrap() = wire.get_ref().sock.try_clone().ok();
        match code {
            200 => {}
            410 => {
                // O gerente certo disse: os pods daqui já têm substitutos.
                eprintln!("kubernetes: este servidor foi retirado do cluster");
                return leave(&c.engine);
            }
            _ => {
                let mut why = String::new();
                let _ = wire.take(4096).read_to_string(&mut why);
                bail!("{}", serde_json::from_str::<Value>(&why).ok().map_or(format!("o gerente recusou ({code})"), |v| text(&v, "/message").to_string()));
            }
        }
        let mut line = Vec::new();
        while !c.stopping() {
            line.clear();
            if wire.read_until(b'\n', &mut line)? == 0 {
                bail!("o gerente desligou");
            }
            self.apply(c, &serde_json::from_slice(&line).context("o gerente mandou algo que não dá para ler")?);
        }
        Ok(())
    }

    fn hear(&self, c: &Cluster) {
        while !c.stopping() {
            if let Err(e) = self.listen(c) {
                c.complain(&format!("sem o gerente; o que já roda continua: {e:#}"));
            }
            pause(c, Duration::from_secs(2));
        }
    }

    fn tell(&self, c: &Cluster) {
        let (mut last, mut measured, mut usage) = (None::<Instant>, None::<Instant>, json!([]));
        while !c.stopping() {
            let seen = c.store.version();
            let waiting = c.store.pending() || !self.events.lock().unwrap().is_empty() || !self.dropped.lock().unwrap().is_empty();
            if waiting || last.is_none_or(|l| l.elapsed() > BEAT) {
                if measured.is_none_or(|m| m.elapsed() > Duration::from_secs(15)) {
                    usage = metrics::measure(c).into_iter().map(|((uid, name), (cpu, memory))| json!([uid, name, cpu, memory])).collect();
                    measured = Some(Instant::now());
                }
                let news = c.store.take_pending();
                let (pods, gone): (Vec<_>, Vec<_>) = news.iter().partition(|(_, (_, status))| status.is_some());
                let show = |all: Vec<(&(String, String), &(String, Option<Value>))>| all.into_iter().map(|((ns, name), (uid, status))| json!({"ns": ns, "name": name, "uid": uid, "status": status})).collect::<Vec<_>>();
                let events: Vec<Value> = self.events.lock().unwrap().drain(..).collect();
                let dropped: Vec<String> = std::mem::take(&mut self.dropped.lock().unwrap());
                let said = json!({
                    "session": self.mesh.session(), "tunnel": self.join.tunnel, "address": self.join.address, "port": c.config.port, "room": pods::node(c)["status"],
                    "pods": show(pods), "gone": show(gone), "events": events, "dropped": dropped, "usage": usage,
                });
                match ask(&self.join.server, &self.join.ca, &self.join.key, "/node/report", &said) {
                    Ok((200, answer)) => {
                        last = Some(Instant::now());
                        // Ele ficou um tempo sem nos ouvir: conta tudo de novo.
                        if answer["again"] == true {
                            c.store.tell_all(&c.name);
                        }
                    }
                    _ => {
                        c.store.give_back(news);
                        let mut queue = self.events.lock().unwrap();
                        events.into_iter().rev().for_each(|e| queue.push_front(e));
                        drop(queue);
                        self.dropped.lock().unwrap().extend(dropped);
                        pause(c, Duration::from_secs(2));
                    }
                }
            }
            let _ = c.store.since(seen, Duration::from_millis(500));
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

fn pause(c: &Cluster, time: Duration) {
    let until = Instant::now() + time;
    while Instant::now() < until && !c.stopping() {
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Sai do cluster: a configuração de antes volta, desligada.
pub fn leave(engine: &rd_engine::Engine) -> Result<()> {
    let config = Config::read(engine).unwrap_or_default();
    let Some((pods, services)) = config.join.as_ref().map(|j| j.before.clone()) else { return Ok(()) };
    Config { on: false, join: None, pods, services, ..config }.write(engine)
}

/// O gerente bate aqui, por dentro do túnel, para ver registros e dar comandos.
fn open_door(c: &Arc<Cluster>) -> Result<()> {
    let listener = TcpListener::bind((c.net.host(), c.config.port)).context("abrir a porta por onde o gerente vê os pods daqui")?;
    listener.set_nonblocking(true)?;
    let c = c.clone();
    std::thread::spawn(move || {
        while !c.stopping() {
            let Ok((client, _)) = listener.accept() else {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            };
            let (Ok((ours, theirs)), Ok(())) = (UnixStream::pair(), client.set_nonblocking(false)) else { continue };
            let _ = client.set_nodelay(true);
            let c = c.clone();
            std::thread::spawn(move || c.converse(theirs));
            std::thread::spawn(move || {
                let (Ok(mut from), Ok(mut to)) = (client.try_clone(), ours.try_clone()) else { return };
                let up = std::thread::spawn(move || {
                    let _ = std::io::copy(&mut from, &mut to);
                    let _ = to.shutdown(Shutdown::Both);
                });
                let (mut from, mut to) = (ours, client);
                let _ = std::io::copy(&mut from, &mut to);
                let _ = to.shutdown(Shutdown::Both);
                let _ = up.join();
            });
        }
    });
    Ok(())
}

/// Deixa tudo andando: ouvir, contar e manter a rede daqui.
pub fn run(c: &Arc<Cluster>) -> Result<()> {
    open_door(c)?;
    for work in [Link::hear, Link::tell] {
        let c = c.clone();
        std::thread::spawn(move || c.link.as_ref().map(|l| work(l, &c)));
    }
    let c = c.clone();
    std::thread::spawn(move || {
        let mut slow = 0u32;
        while !c.stop.load(Ordering::SeqCst) {
            let seen = c.store.version();
            c.net.sync(&c);
            if slow % 10 == 0 {
                volumes::refresh_all(&c);
            }
            slow += 1;
            if let Err(e) = c.store.save() {
                c.complain(&format!("{e:#}"));
            }
            let _ = c.store.since(seen, Duration::from_secs(1));
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = c.store.save();
    });
    Ok(())
}

/// O endereço com que este computador sai para a rede. Nada é enviado.
pub fn own_address() -> Option<IpAddr> {
    let socket = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
    Some(socket.local_addr().ok()?.ip()).filter(|ip| !ip.is_loopback() && !ip.is_unspecified())
}
