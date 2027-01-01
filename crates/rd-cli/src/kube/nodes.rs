//! Vários servidores em um cluster só, do lado do gerente: quem foi convidado,
//! o que cada um precisa saber e quem parou de responder. Cada servidor liga
//! para cá por HTTPS; o gerente nunca entrega a chave do cluster.

use std::collections::{BTreeSet, HashMap};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpStream};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{ensure, Result};
use rd_core::store::random_hex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::api::{fail, same, Answer};
use super::mesh::{Mesh, Peer};
use super::metrics::Usage;
use super::net::Block;
use super::place::{is_over, KEPT_ON};
use super::store::{leaving, list, name, space, text, uid};
use super::{kinds, rbac, Cluster, NODE};
use crate::serve::http::{gone, Conn, Request};

/// Sem notícia por este tempo, ninguém mais manda visitas para lá.
const SILENT: Duration = Duration::from_secs(20);
/// E, por este, os programas dele recomeçam em outro servidor.
const LOST: Duration = Duration::from_secs(60);
pub const BEAT: Duration = Duration::from_secs(5);
/// Conexões abertas de quem ainda não provou quem é.
const STRANGERS: usize = 64;
/// Quanto tempo ele tem para provar.
const PATIENCE: Duration = Duration::from_secs(15);
/// Muda quando a conversa entre os servidores deixa de ser compatível.
pub const SPEECH: u64 = 1;

fn print(secret: &str) -> String {
    hex::encode(Sha256::digest(secret))
}

#[derive(Clone, Serialize, Deserialize)]
struct Invite {
    print: String,
    until: i64,
}

#[derive(Clone, Serialize, Deserialize)]
struct Member {
    name: String,
    index: u8,
    key: String,
    /// Volumes de pedidos apagados, que ele ainda precisa apagar.
    #[serde(default)]
    drop: BTreeSet<String>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Book {
    invites: Vec<Invite>,
    members: Vec<Member>,
    /// A chave do túnel. Troca quando alguém sai.
    tunnel: String,
    /// Quem foi retirado, para saber por que não entra mais.
    removed: Vec<String>,
}

struct Life {
    heard: Instant,
    session: u64,
    address: Option<SocketAddr>,
    port: u16,
    usage: HashMap<(String, String), Usage>,
}

pub struct Nodes {
    file: PathBuf,
    book: Mutex<Book>,
    lives: Mutex<HashMap<String, Life>>,
    span: Block,
    mesh: Arc<Mesh>,
    strangers: Mutex<HashMap<u64, (Instant, UnixStream)>>,
    visits: AtomicU64,
}

fn valid(name: &str) -> bool {
    let edge = |c: Option<char>| c.is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    name.len() <= 63 && edge(name.chars().next()) && edge(name.chars().last()) && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '.'))
}

/// Os outros servidores só precisam saber como achar este pod: nada de
/// variáveis nem de comandos.
fn slim(pod: &Value) -> Value {
    let (spec, status) = (&pod["spec"], &pod["status"]);
    let containers: Vec<Value> = list(spec, "/containers").iter().map(|c| json!({"name": c["name"], "ports": c["ports"]})).collect();
    json!({
        "kind": "Pod", "apiVersion": "v1", "metadata": {"name": name(pod), "namespace": space(pod), "uid": uid(pod), "labels": pod["metadata"]["labels"]},
        "spec": {"nodeName": spec["nodeName"], "hostNetwork": spec["hostNetwork"], "containers": containers}, "status": {"phase": status["phase"], "podIP": status["podIP"]},
    })
}

/// As configurações e os segredos que um pod usa.
fn needs(pod: &Value) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    let mut add = |kind, name: &Value| out.extend(name.as_str().map(|n| (kind, n.to_string())));
    for v in list(pod, "/spec/volumes") {
        add("ConfigMap", &v["configMap"]["name"]);
        add("Secret", &v["secret"]["secretName"]);
        for s in list(v, "/projected/sources") {
            add("ConfigMap", &s["configMap"]["name"]);
            add("Secret", &s["secret"]["name"]);
        }
    }
    for c in list(pod, "/spec/containers").iter().chain(list(pod, "/spec/initContainers")) {
        for e in list(c, "/envFrom") {
            add("ConfigMap", &e["configMapRef"]["name"]);
            add("Secret", &e["secretRef"]["name"]);
        }
        for e in list(c, "/env") {
            add("ConfigMap", &e["valueFrom"]["configMapKeyRef"]["name"]);
            add("Secret", &e["valueFrom"]["secretKeyRef"]["name"]);
        }
    }
    out
}

impl Nodes {
    pub fn open(file: PathBuf, span: Block, mesh: Arc<Mesh>) -> Result<Nodes> {
        let mut book: Book = match std::fs::read(&file) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(_) => Book::default(),
        };
        if book.tunnel.is_empty() {
            book.tunnel = random_hex(32);
        }
        // Quem já era daqui tem um prazo inteiro para aparecer.
        let fresh = || Life { heard: Instant::now(), session: 0, address: None, port: 0, usage: HashMap::new() };
        let lives = book.members.iter().map(|m| (m.name.clone(), fresh())).collect();
        let nodes = Nodes { file, book: Mutex::new(book), lives: Mutex::new(lives), span, mesh, strangers: Mutex::default(), visits: AtomicU64::new(0) };
        nodes.save(&nodes.book.lock().unwrap())?;
        nodes.introduce();
        Ok(nodes)
    }

    fn save(&self, book: &Book) -> Result<()> {
        super::keep_secret(&self.file, &serde_json::to_vec(book)?)
    }

    /// Os vizinhos de agora, com o gerente na frente.
    fn peers(&self) -> Vec<Peer> {
        let (book, lives) = (self.book.lock().unwrap(), self.lives.lock().unwrap());
        let mut out = vec![Peer { index: 0, session: self.mesh.session(), address: None }];
        out.extend(book.members.iter().filter_map(|m| lives.get(&m.name).filter(|l| l.session != 0).map(|l| Peer { index: m.index, session: l.session, address: l.address })));
        out
    }

    /// Conta ao nosso lado do túnel quem existe.
    fn introduce(&self) {
        let peers = self.peers();
        let secret = self.book.lock().unwrap().tunnel.clone();
        self.mesh.learn(secret.as_bytes(), &peers);
    }

    /// Um código que serve para um servidor só.
    pub fn invite(&self, hours: i64) -> Result<String> {
        let code = random_hex(16);
        let mut book = self.book.lock().unwrap();
        let now = chrono::Utc::now().timestamp();
        book.invites.retain(|i| i.until > now);
        book.invites.push(Invite { print: print(&code), until: now + hours.clamp(1, 24 * 7) * 3600 });
        self.save(&book)?;
        Ok(code)
    }

    fn known(&self, r: &Request) -> Answer<Member> {
        let given = r.header("authorization").strip_prefix("Bearer ").unwrap_or("");
        let book = self.book.lock().unwrap();
        if let Some(m) = book.members.iter().find(|m| same(&m.key, given)) {
            return Ok(m.clone());
        }
        if book.removed.contains(&print(given)) {
            return Err(fail(410, "Gone", "este servidor foi retirado do cluster"));
        }
        Err(fail(401, "Unauthorized", "o gerente não conhece este servidor"))
    }

    pub fn attend(&self, c: &Cluster, stream: UnixStream, from: SocketAddr) {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
        let visit = self.visits.fetch_add(1, Ordering::Relaxed);
        let Ok(copy) = stream.try_clone() else { return };
        {
            let mut strangers = self.strangers.lock().unwrap();
            if strangers.len() >= STRANGERS {
                return;
            }
            strangers.insert(visit, (Instant::now(), copy));
        }
        {
            let conn = Conn::new(stream).and_then(|mut conn| Ok(conn.next_request()?.map(|r| (conn, r))));
            if let Ok(Some((mut conn, r))) = conn {
                conn.keep = false;
                let member = match (r.method.as_str(), r.path.as_str()) {
                    ("GET", "/node/ca") => Err(Ok(json!({"ca": c.authority}))),
                    ("POST", "/node/join") => Err(self.join(c, &r, &mut conn)),
                    _ => self.known(&r).map_err(Err),
                };
                self.strangers.lock().unwrap().remove(&visit);
                let done = match member {
                    Err(done) => done,
                    Ok(m) => match r.path.as_str() {
                        "/node/feed" => return drop(self.feed(c, &m, &r, &mut conn)),
                        "/node/report" => self.report(c, &m, &mut conn, from),
                        "/node/leave" => {
                            c.store.remove("Node", "", &m.name);
                            Ok(json!({}))
                        }
                        _ => Err(fail(404, "NotFound", "não existe")),
                    },
                };
                let (code, view) = done.map_or_else(|e| (e.code(), json!({"message": e.message()})), |v| (200, v));
                let _ = conn.reply(code, &[("Content-Type", "application/json"), ("Connection", "close")], view.to_string().as_bytes());
                return;
            }
        }
        self.strangers.lock().unwrap().remove(&visit);
    }

    fn join(&self, c: &Cluster, r: &Request, conn: &mut Conn) -> Answer<Value> {
        let bad = |why: &str| fail(400, "BadRequest", why);
        if r.header("content-length").parse::<u64>().is_ok_and(|n| n > 16 * 1024) {
            return Err(bad("pedido grande demais"));
        }
        let mut bytes = Vec::new();
        conn.take(16 * 1024).read_to_end(&mut bytes)?;
        let ask: Value = serde_json::from_slice(&bytes).map_err(|_| bad("pedido inválido"))?;
        let title = text(&ask, "/name").to_string();
        let code = print(text(&ask, "/code"));
        let now = chrono::Utc::now().timestamp();
        let mut book = self.book.lock().unwrap();
        if !book.invites.iter().any(|i| i.until > now && same(&i.print, &code)) {
            return Err(fail(401, "Unauthorized", "o convite não vale mais; peça outro com `rustdock kube invite`"));
        }
        // Daqui para baixo, só quem foi convidado lê o motivo.
        if ask["speech"] != SPEECH {
            return Err(bad("as versões do Open RustDock não combinam; use a mesma nos dois servidores"));
        }
        if !valid(&title) {
            return Err(bad("o nome do servidor só pode ter letras minúsculas, números, ponto e hífen; escolha um com --nome"));
        }
        if title == NODE || book.members.iter().any(|m| m.name == title) {
            return Err(fail(409, "AlreadyExists", format!("já há um servidor chamado {title} no cluster; escolha outro com --nome ou retire o antigo com `rustdock kube delete node {title}`")));
        }
        let index = (1..=self.span.pieces()).find(|i| book.members.iter().all(|m| m.index != *i)).ok_or_else(|| fail(409, "Conflict", "não cabem mais servidores nesta faixa de endereços"))?;
        let member = Member { name: title.clone(), index, key: random_hex(32), drop: BTreeSet::new() };
        // O objeto vem antes: um servidor da lista sem objeto é um que apagaram.
        c.store.remove("Node", "", &title);
        self.enlist(c, &member);
        book.invites.retain(|i| i.print != code);
        book.members.push(member.clone());
        self.save(&book)?;
        drop(book);
        self.lives.lock().unwrap().insert(title.clone(), Life { heard: Instant::now(), session: 0, address: None, port: 0, usage: HashMap::new() });
        Ok(json!({"name": title, "index": index, "key": member.key, "ca": c.authority, "pods": c.config.pods, "services": c.config.services}))
    }

    fn enlist(&self, c: &Cluster, m: &Member) {
        let waiting = json!([{"type": "Ready", "status": "False", "reason": "NodeStatusNeverUpdated", "message": "o servidor ainda está chegando", "lastTransitionTime": super::store::now()}]);
        let range = self.span.piece(m.index).to_string();
        c.store.create(kinds::of("Node"), json!({"metadata": {"name": m.name, "labels": {"kubernetes.io/hostname": m.name, "kubernetes.io/os": "linux"}}, "spec": {"podCIDR": range, "podCIDRs": [range]}, "status": {"conditions": waiting}}));
    }

    /// Ao ligar, todos da lista têm um objeto: só conta como apagado o que
    /// sumir com o cluster ligado.
    pub fn restore(&self, c: &Cluster) {
        self.book.lock().unwrap().members.iter().for_each(|m| self.enlist(c, m));
    }

    /// Tudo o que este servidor precisa ter: a chave de cada um é a versão dele.
    fn gather(c: &Cluster, node: &str) -> HashMap<(&'static str, String, String), (u64, Value)> {
        let mut out = HashMap::new();
        let mut put = |kind: &'static str, o: Value| {
            let mut hasher = DefaultHasher::new();
            match text(&o, "/metadata/resourceVersion") {
                "" => o.to_string().hash(&mut hasher),
                version => version.hash(&mut hasher),
            }
            out.insert((kind, space(&o).to_string(), name(&o).to_string()), (hasher.finish(), o));
        };
        for kind in ["Namespace", "Service", "Endpoints", "NetworkPolicy", "ServiceAccount", "PersistentVolumeClaim"] {
            c.store.list(kind, "").into_iter().for_each(|o| put(kind, o));
        }
        for p in c.store.list("Pod", "") {
            if text(&p, "/spec/nodeName") != node {
                put("Pod", slim(&p));
                continue;
            }
            for (kind, wanted) in needs(&p) {
                c.store.get(kind, space(&p), &wanted).into_iter().for_each(|o| put(kind, o));
            }
            put("Pod", p);
        }
        out
    }

    fn about(&self, c: &Cluster, node: &str) -> Value {
        let account = |p: &Value| Some(text(p, "/spec/serviceAccountName")).filter(|a| !a.is_empty()).unwrap_or("default").to_string();
        let accounts: BTreeSet<(String, String)> = c.store.list("Pod", "").iter().filter(|p| text(p, "/spec/nodeName") == node).map(|p| (space(p).to_string(), account(p))).collect();
        let tokens: Vec<Value> = accounts.iter().filter_map(|(ns, a)| Some(json!([ns, a, rbac::token(c, ns, a)?]))).collect();
        let peers = self.peers();
        let book = self.book.lock().unwrap();
        let drop = book.members.iter().find(|m| m.name == node).map(|m| m.drop.clone()).unwrap_or_default();
        json!({"tunnel": book.tunnel, "peers": peers, "tokens": tokens, "drop": drop, "door": c.config.share.as_ref().map(|s| s.tunnel)})
    }

    fn is_member(&self, m: &Member) -> bool {
        self.book.lock().unwrap().members.iter().any(|o| o.key == m.key)
    }

    /// A lista inteira primeiro e, depois, só o que muda.
    fn feed(&self, c: &Cluster, m: &Member, r: &Request, conn: &mut Conn) -> std::io::Result<()> {
        let mut out = conn.take_over(r, "application/json")?;
        out.set_write_timeout(Some(SILENT))?;
        let (mut sent, mut told): (HashMap<_, u64>, Value) = Default::default();
        let (mut first, mut last) = (true, Instant::now());
        while !c.stopping() && !gone(&out) && self.is_member(m) {
            let seen = c.store.version();
            let now = Nodes::gather(c, &m.name);
            let left: Vec<Value> = sent.keys().filter(|k| !now.contains_key(*k)).map(|(kind, ns, name): &(&str, String, String)| json!([kind, ns, name])).collect();
            let set: Vec<&Value> = now.iter().filter(|(k, (v, _))| sent.get(*k) != Some(v)).map(|(_, (_, o))| o).collect();
            let about = self.about(c, &m.name);
            if first || !left.is_empty() || !set.is_empty() || about != told || last.elapsed() > BEAT {
                let mut line = json!({"whole": first, "set": set, "gone": left});
                if about != told {
                    line["about"] = about.clone();
                }
                let mut bytes = serde_json::to_vec(&line)?;
                bytes.push(b'\n');
                out.write_all(&bytes)?;
                sent = now.into_iter().map(|(k, (v, _))| (k, v)).collect();
                (first, told, last) = (false, about, Instant::now());
            }
            let _ = c.store.since(seen, Duration::from_secs(1));
            // Muitas mudanças juntas vão de uma vez.
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = out.shutdown(Shutdown::Both);
        Ok(())
    }

    /// O que um servidor conta: só vale para os pods que são dele.
    fn report(&self, c: &Cluster, m: &Member, conn: &mut Conn, from: SocketAddr) -> Answer<Value> {
        let said = conn.body()?;
        let port = |at: &str| said[at].as_u64().and_then(|n| u16::try_from(n).ok()).unwrap_or(0);
        let ip = text(&said, "/address").parse::<IpAddr>().unwrap_or(from.ip());
        let usage = list(&said, "/usage").iter().filter_map(|u| Some(((u[0].as_str()?.into(), u[1].as_str()?.into()), (u[2].as_u64()?, u[3].as_u64()?)))).collect();
        let session = said["session"].as_u64().unwrap_or(0);
        let life = Life { heard: Instant::now(), session, address: Some(SocketAddr::new(ip, port("tunnel"))), port: port("port"), usage };
        let before = self.lives.lock().unwrap().insert(m.name.clone(), life);
        let late = before.is_none_or(|b| b.session != session || b.heard.elapsed() > SILENT);
        self.introduce();
        let mine = |p: &Value, about: &Value| text(p, "/spec/nodeName") == m.name && uid(p) == text(about, "/uid");
        let piece = self.span.piece(m.index);
        for one in list(&said, "/pods") {
            let mut status = one["status"].clone();
            // Um endereço de outro servidor levaria para cá as visitas dele.
            if text(&status, "/podIP").parse().is_ok_and(|ip| self.span.piece_of(ip) != Some(m.index)) {
                status["podIP"] = json!("");
                status["podIPs"] = json!([]);
            }
            let _ = c.store.edit::<()>("Pod", text(one, "/ns"), text(one, "/name"), |p| {
                if !mine(p, one) || !status.is_object() {
                    return Err(());
                }
                p["status"] = status;
                Ok(())
            });
        }
        for one in list(&said, "/gone") {
            if c.store.get("Pod", text(one, "/ns"), text(one, "/name")).is_some_and(|p| mine(&p, one) && leaving(&p)) {
                c.store.remove("Pod", text(one, "/ns"), text(one, "/name"));
            }
        }
        for e in list(&said, "/events").iter().take(500) {
            if let Some(p) = c.store.get("Pod", text(e, "/ns"), text(e, "/name")).filter(|p| mine(p, e)) {
                let kind = if text(e, "/type") == "Warning" { "Warning" } else { "Normal" };
                c.event_at(&m.name, &p, kind, text(e, "/reason"), text(e, "/message"), text(e, "/from"), text(e, "/field").into());
            }
        }
        let dropped = list(&said, "/dropped");
        if !dropped.is_empty() {
            let mut book = self.book.lock().unwrap();
            book.members.iter_mut().filter(|o| o.name == m.name).for_each(|o| o.drop.retain(|v| !dropped.iter().any(|d| d == v.as_str())));
            self.save(&book)?;
        }
        let mut room = said["room"].clone();
        if room.is_object() {
            room["addresses"] = json!([{"type": "InternalIP", "address": ip.to_string()}, {"type": "Hostname", "address": m.name}]);
            c.store.change("Node", "", &m.name, |n| {
                let old = list(n, "/status/conditions").iter().find(|o| o["type"] == "Ready" && o["status"] == "True").map(|o| o["lastTransitionTime"].clone());
                let since = old.unwrap_or_else(|| json!(super::store::now()));
                for o in room["conditions"].as_array_mut().into_iter().flatten() {
                    (o["lastTransitionTime"], o["lastHeartbeatTime"]) = (since.clone(), since.clone());
                }
                n["metadata"]["labels"]["kubernetes.io/arch"] = room["nodeInfo"]["architecture"].clone();
                n["spec"]["podCIDR"] = json!(piece.to_string());
                n["status"] = room;
            });
        }
        Ok(json!({"again": late}))
    }

    /// Confere quem está de pé. Roda junto com os controladores.
    pub fn watch(&self, c: &Cluster) {
        let members = self.book.lock().unwrap().members.clone();
        c.net.meet(members.iter().map(|m| m.index));
        for (since, stream) in self.strangers.lock().unwrap().values() {
            if since.elapsed() > PATIENCE {
                let _ = stream.shutdown(Shutdown::Both);
            }
        }
        for m in members {
            let Some(node) = c.store.get("Node", "", &m.name) else {
                self.forget(c, &m);
                continue;
            };
            let quiet = self.lives.lock().unwrap().get(&m.name).map_or(LOST, |l| l.heard.elapsed());
            let was = list(&node, "/status/conditions").iter().find(|o| o["type"] == "Ready").map_or("", |o| text(o, "/status")).to_string();
            if quiet > SILENT && was == "True" {
                c.store.change("Node", "", &m.name, |n| {
                    for o in n["status"]["conditions"].as_array_mut().into_iter().flatten() {
                        (o["status"], o["reason"], o["message"], o["lastTransitionTime"]) = (json!("Unknown"), json!("NodeStatusUnknown"), json!("o servidor parou de dar notícias"), json!(super::store::now()));
                    }
                });
                c.event(&node, "Warning", "NodeNotReady", &format!("o servidor {} parou de responder", m.name), "node-controller", String::new());
            }
            if quiet > SILENT {
                c.forget_ready(|p| text(p, "/spec/nodeName") == m.name);
            }
            if quiet > LOST {
                self.evacuate(c, &m.name, false);
            }
        }
    }

    /// Tira do cadastro os pods de um servidor: os donos fazem outros no lugar.
    /// Os de StatefulSet só saem quando a pessoa diz que ele não volta, porque
    /// dois iguais ligados ao mesmo tempo estragariam os dados.
    fn evacuate(&self, c: &Cluster, node: &str, for_good: bool) {
        for p in c.store.list("Pod", "").iter().filter(|p| text(p, "/spec/nodeName") == node) {
            let owner = list(p, "/metadata/ownerReferences").iter().find(|o| o["controller"] == true).map_or("", |o| text(o, "/kind"));
            // Com `--force`, a pessoa disse que ele não roda mais.
            let forced = p["metadata"]["deletionGracePeriodSeconds"] == 0;
            if for_good || leaving(p) && (owner != "StatefulSet" || forced) || matches!(owner, "ReplicaSet" | "Job") && !is_over(p) {
                c.store.remove("Pod", space(p), name(p));
            }
        }
    }

    /// Alguém apagou o servidor do cluster.
    fn forget(&self, c: &Cluster, m: &Member) {
        {
            let mut book = self.book.lock().unwrap();
            book.members.retain(|o| o.name != m.name);
            book.removed.push(print(&m.key));
            // Quem saiu conhece a chave de antes.
            book.tunnel = random_hex(32);
            if let Err(e) = self.save(&book) {
                c.complain(&format!("guardar a lista de servidores: {e:#}"));
            }
        }
        self.lives.lock().unwrap().remove(&m.name);
        self.introduce();
        self.evacuate(c, &m.name, true);
    }

    /// O volume de um pedido apagado, se ele mora em outro servidor.
    pub fn drop_volume(&self, claim: &Value, volume: &str) {
        let node = claim["metadata"]["annotations"][KEPT_ON].as_str().unwrap_or("");
        let mut book = self.book.lock().unwrap();
        if let Some(m) = book.members.iter_mut().find(|m| m.name == node) {
            m.drop.insert(volume.into());
            let _ = self.save(&book);
        }
    }

    /// O uso de CPU e memória que os outros servidores contaram.
    pub fn usage(&self) -> HashMap<(String, String), Usage> {
        self.lives.lock().unwrap().values().filter(|l| l.heard.elapsed() < SILENT).flat_map(|l| l.usage.clone()).collect()
    }

    /// Registros e comandos de um pod de outro servidor: quem responde é ele.
    pub fn pass(&self, c: &Cluster, node: &str, r: &Request, conn: &mut Conn) -> Answer<()> {
        let member = self.book.lock().unwrap().members.iter().find(|m| m.name == node).cloned();
        let away = || fail(503, "ServiceUnavailable", format!("o servidor {node}, onde este pod roda, não está respondendo"));
        let member = member.ok_or_else(away)?;
        let port = self.lives.lock().unwrap().get(node).map_or(0, |l| l.port);
        let at = SocketAddr::new(self.span.piece(member.index).nth(1).into(), port);
        let mut there = TcpStream::connect_timeout(&at, Duration::from_secs(5)).map_err(|_| away())?;
        let _ = there.set_nodelay(true);
        there.write_all(r.again(&member.key).as_bytes())?;
        let (early, mut here) = conn.hand_over()?;
        there.write_all(&early)?;
        let (mut from, mut to) = (here.try_clone()?, there.try_clone()?);
        let up = std::thread::spawn(move || {
            let _ = std::io::copy(&mut from, &mut to);
            let _ = to.shutdown(Shutdown::Write);
        });
        let _ = there.set_read_timeout(Some(Duration::from_millis(500)));
        let mut buffer = [0; 16 * 1024];
        while !c.stopping() {
            match there.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) if here.write_all(&buffer[..n]).is_ok() => {}
                // Calado, mas ainda lá.
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => {}
                _ => break,
            }
        }
        let _ = here.shutdown(Shutdown::Both);
        let _ = there.shutdown(Shutdown::Both);
        let _ = up.join();
        Ok(())
    }
}

/// Apagar o cluster leva também os volumes que moram nos outros servidores.
pub fn drop_all(file: &std::path::Path, claims: &[Value]) -> Result<()> {
    let Ok(bytes) = std::fs::read(file) else { return Ok(()) };
    let mut book: Book = serde_json::from_slice(&bytes)?;
    for claim in claims {
        let node = claim["metadata"]["annotations"][KEPT_ON].as_str().unwrap_or("");
        for m in book.members.iter_mut().filter(|m| m.name == node) {
            m.drop.insert(text(claim, "/spec/volumeName").into());
        }
    }
    super::keep_secret(file, &serde_json::to_vec(&book)?)
}

/// A faixa precisa caber em pedaços.
pub fn check(span: Block) -> Result<()> {
    ensure!(span.pieces() >= 2, "a faixa dos pods é pequena para vários servidores; use uma de /16 até /22 com `rustdock kube on --rede`");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn others_see_only_the_address() {
        let pod = json!({"metadata": {"name": "a", "namespace": "n", "uid": "u", "annotations": {"x": "segredo"}}, "spec": {"nodeName": "b", "containers": [{"name": "c", "env": [{"name": "S", "value": "segredo"}], "command": ["segredo"], "ports": [{"containerPort": 80}]}]}, "status": {"podIP": "10.244.1.3"}});
        let seen = slim(&pod);
        assert!(!seen.to_string().contains("segredo"));
        assert_eq!((text(&seen, "/status/podIP"), &seen["spec"]["containers"][0]["ports"][0]["containerPort"]), ("10.244.1.3", &json!(80)));
    }

    #[test]
    fn finds_what_a_pod_uses() {
        let pod = json!({"spec": {
            "volumes": [{"secret": {"secretName": "a"}}, {"configMap": {"name": "b"}}, {"projected": {"sources": [{"secret": {"name": "c"}}, {"configMap": {"name": "d"}}]}}],
            "containers": [{"envFrom": [{"secretRef": {"name": "e"}}], "env": [{"valueFrom": {"secretKeyRef": {"name": "f"}}}]}], "initContainers": [{"env": [{"valueFrom": {"configMapKeyRef": {"name": "g"}}}]}],
        }});
        let found: Vec<String> = needs(&pod).into_iter().map(|(k, n)| format!("{}{n}", &k[..1])).collect();
        assert_eq!(found, ["Sa", "Cb", "Sc", "Cd", "Se", "Sf", "Cg"].map(String::from));
    }

    #[test]
    fn names_of_servers() {
        assert!(valid("loja-1") && valid("a.b") && !valid("") && !valid("-a") && !valid("A") && !valid("a b") && !valid("a/../b") && !valid(&"a".repeat(64)));
    }
}
