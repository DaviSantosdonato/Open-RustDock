//! A porta do Hub para o time: o mesmo registro, pela rede, com criptografia,
//! senha por pessoa e cada equipe só com as imagens dela.

use std::collections::HashMap;
use std::io::{self, BufRead, Read};
use std::net::{IpAddr, Ipv4Addr, TcpListener};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use anyhow::Result;
use rd_core::Digest;
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use rustls::ServerConfig;

use super::super::http::{Conn, Request};
use crate::hub::{refused, Hub, Index};
use crate::kube::tls;
use crate::team::{keys, print, record, Role, Team, Who};

/// Quantas conexões ao mesmo tempo: ao todo, sem senha e sem senha do mesmo lugar.
const MOST: usize = 512;
const STRANGERS: usize = 256;
const FROM_ONE: usize = 64;
/// Quanto tempo alguém sem senha pode ficar.
const PATIENCE: Duration = Duration::from_secs(20);
/// Quanto tempo uma parte enviada espera a imagem que vai usá-la.
const WAITING: Duration = Duration::from_secs(6 * 3600);
const MINUTE: Duration = Duration::from_secs(60);

/// Quem entrou, e com que nome e senha.
struct Pass {
    name: String,
    password: String,
    who: Who,
}

struct Live {
    since: Instant,
    from: IpAddr,
    stream: UnixStream,
    pass: Option<Pass>,
}

#[derive(Debug)]
struct Badge(RwLock<Arc<CertifiedKey>>);

impl ResolvesServerCert for Badge {
    fn resolve(&self, _: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(self.0.read().unwrap().clone())
    }
}

pub struct Door {
    hub: Arc<Hub>,
    store: PathBuf,
    port: u16,
    team: Team,
    lives: Mutex<HashMap<u64, Live>>,
    next: AtomicU64,
    /// As partes que cada repositório recebeu e que nenhuma imagem usa ainda.
    sent: Mutex<HashMap<(String, String), Instant>>,
    /// O que já foi para o histórico há pouco, para não enchê-lo.
    told: Mutex<HashMap<String, Instant>>,
    badge: Arc<Badge>,
    addresses: Mutex<Vec<String>>,
    stop: Arc<AtomicBool>,
}

fn badge(team: &Team) -> Result<Arc<CertifiedKey>> {
    let (cert, key) = keys::identity(&team.root, &team.config().open_too())?;
    Ok(Arc::new(CertifiedKey::from_der(vec![cert], key, &tls::provider())?))
}

/// A porta anterior pode estar terminando de fechar.
fn bind(port: u16) -> io::Result<TcpListener> {
    let until = Instant::now() + Duration::from_secs(3);
    loop {
        match TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)) {
            Err(e) if e.kind() == io::ErrorKind::AddrInUse && Instant::now() < until => std::thread::sleep(Duration::from_millis(100)),
            done => return done,
        }
    }
}

impl Door {
    pub fn open(hub: &Arc<Hub>, store: &Path, port: u16) -> Result<Arc<Door>> {
        let listener = bind(port).map_err(|e| match e.kind() {
            io::ErrorKind::AddrInUse => anyhow::anyhow!("a porta {port} do computador já está em uso; escolha outra com `rustdock hub on --rede --porta-rede 5444`"),
            _ => anyhow::anyhow!("não deu para atender o time na porta {port}: {e}"),
        })?;
        let door = Arc::new(Door::new(hub, store, port)?);
        door.trust_ourselves();
        let mut config = ServerConfig::builder_with_provider(tls::provider()).with_safe_default_protocol_versions()?.with_no_client_auth().with_cert_resolver(door.badge.clone());
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        let its = door.clone();
        let root = door.team.root.clone();
        tls::serve_from(vec![listener], Arc::new(config), door.stop.clone(), Some(root), move |stream, from| its.clone().welcome(stream, from.ip()))?;
        Ok(door)
    }

    fn new(hub: &Arc<Hub>, store: &Path, port: u16) -> Result<Door> {
        let team = Team::at(store);
        Ok(Door {
            hub: hub.clone(),
            store: store.into(),
            port,
            lives: Mutex::default(),
            next: AtomicU64::new(0),
            sent: Mutex::default(),
            told: Mutex::default(),
            badge: Arc::new(Badge(RwLock::new(badge(&team)?))),
            addresses: Mutex::new(keys::addresses(&team.root, &team.config().open_too())),
            stop: Arc::default(),
            team,
        })
    }

    /// Os contêineres daqui também baixam do Hub pelo endereço da rede.
    fn trust_ourselves(&self) {
        let Ok(ca) = keys::own_ca(&self.team.root) else { return };
        for address in self.addresses.lock().unwrap().iter() {
            let _ = rd_core::registry::trust::keep(&self.store, &format!("{address}:{}", self.port), ca.as_bytes());
        }
    }

    pub fn close(&self) {
        self.stop.store(true, Ordering::SeqCst);
        for live in self.lives.lock().unwrap().values() {
            let _ = live.stream.shutdown(std::net::Shutdown::Both);
        }
    }

    /// De segundo em segundo: quem foi bloqueado, mudou de papel ou demorou
    /// demais para dizer quem é sai na hora.
    pub fn check(&self) {
        for live in self.lives.lock().unwrap().values() {
            let stays = match &live.pass {
                Some(p) => self.team.at_hub(&p.name, &p.password, &p.who.from).as_ref() == Some(&p.who),
                None => live.since.elapsed() < PATIENCE,
            };
            if !stays {
                let _ = live.stream.shutdown(std::net::Shutdown::Both);
            }
        }
        self.sent.lock().unwrap().retain(|_, when| when.elapsed() < WAITING);
    }

    /// O computador pode ganhar outro endereço: o certificado acompanha.
    pub fn follow_addresses(&self) {
        let now = keys::addresses(&self.team.root, &self.team.config().open_too());
        if *self.addresses.lock().unwrap() != now {
            if let Ok(new) = badge(&self.team) {
                *self.badge.0.write().unwrap() = new;
                *self.addresses.lock().unwrap() = now;
                self.trust_ourselves();
            }
        }
    }

    fn welcome(self: Arc<Self>, stream: UnixStream, from: IpAddr) {
        let from = from.to_canonical();
        let Ok(copy) = stream.try_clone() else { return };
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        {
            let mut lives = self.lives.lock().unwrap();
            // Quem entra logo diz a senha. No aperto, sai quem está parado há
            // mais tempo, e não quem acabou de chegar.
            for (limit, only) in [(FROM_ONE, Some(from)), (STRANGERS, None)] {
                let strangers = || lives.iter().filter(|(_, l)| l.pass.is_none() && only.is_none_or(|ip| l.from == ip));
                let oldest = strangers().min_by_key(|(_, l)| l.since).map(|(id, _)| *id);
                if let Some(gone) = oldest.filter(|_| strangers().count() >= limit).and_then(|id| lives.remove(&id)) {
                    let _ = gone.stream.shutdown(std::net::Shutdown::Both);
                }
            }
            if lives.len() >= MOST || self.stop.load(Ordering::SeqCst) {
                return;
            }
            lives.insert(id, Live { since: Instant::now(), from, stream: copy, pass: None });
        }
        std::thread::spawn(move || {
            self.converse(id, stream, &from.to_string());
            self.lives.lock().unwrap().remove(&id);
        });
    }

    fn converse(&self, id: u64, stream: UnixStream, from: &str) {
        let (short, long) = (Some(Duration::from_secs(10)), Some(Duration::from_secs(300)));
        let _ = stream.set_read_timeout(short).and_then(|()| stream.set_write_timeout(long));
        let nobody = Who { name: String::new(), role: Role::Leitor, team: String::new(), from: from.into() };
        let Ok(mut conn) = Conn::of(stream, nobody) else { return };
        while conn.reader.fill_buf().is_ok_and(|b| !b.is_empty()) {
            let Ok(Some(request)) = conn.next_request() else { return };
            if request.method == "GET" && request.path == "/ca.crt" {
                // Não é segredo: quem pede confere o código antes de confiar.
                let ca = keys::own_ca(&self.team.root).unwrap_or_default();
                let _ = conn.reply(200, &[("Content-Type", "application/x-pem-file"), ("Connection", "close")], ca.as_bytes());
                return;
            }
            let Some(pass) = self.pass(&request, from) else { return self.send_away(&request, &mut conn) };
            conn.who = pass.who.clone();
            self.team.note_seen(&pass.name);
            if let Some(live) = self.lives.lock().unwrap().get_mut(&id) {
                live.pass = Some(pass);
            }
            let _ = conn.reader.get_ref().set_read_timeout(long);
            if super::answer(&self.hub, Some(self), &request, &mut conn).is_err() || !conn.keep || self.stop.load(Ordering::SeqCst) {
                return;
            }
            // Entre um pedido e outro, uma conexão parada não fica para sempre.
            let _ = conn.reader.get_ref().set_read_timeout(Some(MINUTE));
        }
    }

    /// Quem está pedindo, se o nome e a senha valem.
    fn pass(&self, r: &Request, from: &str) -> Option<Pass> {
        let (name, password) = credentials(r)?;
        let password = print(password.as_bytes());
        let who = self.team.at_hub(&name, &password, from)?;
        Some(Pass { name, password, who })
    }

    fn send_away(&self, r: &Request, c: &mut Conn) {
        if let Some((name, _)) = credentials(r) {
            let who = Who { name: name.chars().filter(|c| !c.is_control()).take(40).collect(), ..c.who.clone() };
            self.tell(&format!("entrar {}", who.from), &who, "entrar no Hub", "", "negado", "usuário ou senha não valem");
        }
        // Fechar com parte do pedido por ler apagaria a resposta no caminho.
        let _ = io::copy(&mut c.take(64 * 1024), &mut io::sink());
        let body = serde_json::json!({"errors": [{"code": "UNAUTHORIZED", "message": "entre com o seu nome e a senha do Hub; quem cuida do servidor dá uma com rustdock team password"}]}).to_string();
        let headers = [("Content-Type", "application/json"), ("WWW-Authenticate", "Basic realm=\"Open RustDock\""), ("Connection", "close")];
        let _ = c.reply(401, &headers, if r.method == "HEAD" { b"" } else { body.as_bytes() });
    }

    /// No histórico, uma vez por minuto para cada assunto.
    fn tell(&self, subject: &str, who: &Who, what: &str, on: &str, result: &str, why: &str) {
        let fresh = {
            let mut told = self.told.lock().unwrap();
            told.retain(|_, when| when.elapsed() < MINUTE);
            told.insert(subject.into(), Instant::now()).is_none()
        };
        if fresh {
            record::write(&self.store, who, what, on, result, why);
        }
    }

    pub fn done(&self, who: &Who, what: &str, on: &str) {
        record::write(&self.store, who, what, on, "ok", "");
    }

    /// Para ler ou mudar este repositório. Só o nome decide, então a resposta
    /// não conta o que existe na equipe dos outros.
    pub fn allow(&self, who: &Who, name: &str, change: bool) -> Result<()> {
        let why = match (reads(who, name), change) {
            (false, _) => "esta imagem é de outra equipe",
            (true, true) if who.role == Role::Leitor => "o papel de leitor só baixa imagens",
            (true, true) if !writes(who, name) => "imagens sem equipe no nome são de todos, e a sua equipe só envia para as dela",
            _ => return Ok(()),
        };
        self.tell(&format!("{} {name} {change}", who.name), who, if change { "mudar imagem no Hub" } else { "baixar imagem do Hub" }, name, "negado", why);
        let hint = if change && who.role != Role::Leitor && !who.team.is_empty() { format!("; use um nome como {}/app", who.team) } else { String::new() };
        Err(refused(403, "DENIED", format!("{why}{hint}")))
    }

    /// Esta parte chegou para este repositório, então quem é dele pode usar.
    pub fn arrived(&self, name: &str, at: &Digest) {
        self.sent.lock().unwrap().insert((name.into(), at.encoded()), Instant::now());
    }

    /// O repositório já tem esta parte? As do motor e as dos outros não contam:
    /// saber o digest de uma camada não dá direito a ela.
    pub fn owns(&self, index: &Index, name: &str, at: &Digest) -> bool {
        let at = at.encoded();
        index.get(name).is_some_and(|r| r.manifests.values().any(|k| k.parts.contains_key(&at))) || self.sent.lock().unwrap().contains_key(&(name.to_string(), at))
    }
}

fn credentials(r: &Request) -> Option<(String, String)> {
    let (kind, text) = r.header("authorization").split_once(' ')?;
    let text = String::from_utf8(rd_core::auth::decode(text.trim())?).ok()?;
    let (name, password) = text.split_once(':')?;
    (kind.eq_ignore_ascii_case("basic") && !name.is_empty()).then(|| (name.into(), password.into()))
}

/// A equipe dona: o começo de `loja/web`. Sem barra, a imagem é de todos.
fn owner(name: &str) -> &str {
    name.split_once('/').map_or("", |n| n.0)
}

pub fn reads(who: &Who, name: &str) -> bool {
    who.role == Role::Administrador || owner(name).is_empty() || owner(name) == who.team
}

/// O que é de todos só muda por quem não é de uma equipe: senão uma equipe
/// trocaria a imagem que as outras usam.
fn writes(who: &Who, name: &str) -> bool {
    who.role == Role::Administrador || who.role == Role::Operador && owner(name) == who.team
}

/// O que a porta confere de tempos em tempos.
pub struct Clock {
    second: Instant,
    while_ago: Instant,
}

impl Clock {
    pub fn new() -> Clock {
        Clock { second: Instant::now(), while_ago: Instant::now() }
    }

    pub fn tick(&mut self, door: &Door) {
        if self.second.elapsed() >= Duration::from_secs(1) {
            self.second = Instant::now();
            door.check();
        }
        if self.while_ago.elapsed() >= Duration::from_secs(10) {
            self.while_ago = Instant::now();
            door.follow_addresses();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn each_team_has_its_own() {
        let who = |role, team: &str| Who { name: "x".into(), role, team: team.into(), from: String::new() };
        let (loja, free, reader, boss) = (who(Role::Operador, "loja"), who(Role::Operador, ""), who(Role::Leitor, "loja"), who(Role::Administrador, ""));
        for (one, name, can) in [
            (&loja, "loja/web", (true, true)), (&loja, "loja/a/b", (true, true)), (&loja, "base", (true, false)),
            (&loja, "lojas/web", (false, false)), (&loja, "caixa/web", (false, false)), (&loja, "loja", (true, false)),
            (&free, "base", (true, true)), (&free, "loja/web", (false, false)),
            (&reader, "loja/web", (true, false)), (&reader, "caixa/web", (false, false)), (&boss, "caixa/web", (true, true)),
        ] {
            assert_eq!((reads(one, name), writes(one, name)), can, "{:?} {name}", one);
        }
    }

    #[test]
    fn only_with_a_password_and_only_what_was_sent() {
        let root = std::env::temp_dir().join(format!("rd-hub-door-{}", rd_core::store::random_hex(6)));
        std::fs::create_dir_all(root.join("blobs/sha256")).unwrap();
        let team = Team::at(&root);
        for (name, group) in [("ana", "loja"), ("beto", "caixa")] {
            team.add(name, Role::Operador, group, 9, &root).unwrap();
        }
        let (ana, beto) = (team.new_password("ana").unwrap(), team.new_password("beto").unwrap());
        let door = Door::new(&Arc::new(Hub::at(&root)), &root, 1).unwrap();
        let ask = |who: &str, password: &str, method: &str, path: &str, body: &str| {
            use std::io::Write;
            let (mut client, server) = UnixStream::pair().unwrap();
            let key = rd_core::auth::encode(format!("{who}:{password}").as_bytes());
            write!(client, "{method} {path} HTTP/1.1\r\nHost: h\r\nAuthorization: Basic {key}\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
            client.shutdown(std::net::Shutdown::Write).unwrap();
            door.converse(0, server, "1.2.3.4");
            let mut answer = String::new();
            client.read_to_string(&mut answer).unwrap();
            answer
        };
        let of = |t: &str| Digest::sha256_bytes(t.as_bytes()).encoded();
        for (who, password) in [("ana", ""), ("ana", "x"), ("ana", beto.as_str()), ("", ana.as_str()), ("lia", ana.as_str())] {
            let answer = ask(who, password, "GET", "/v2/", "");
            assert!(answer.starts_with("HTTP/1.1 401") && answer.contains("WWW-Authenticate: Basic"), "{answer}");
        }
        assert!(ask("ana", &ana, "GET", "/v2/", "").starts_with("HTTP/1.1 200"));
        assert!(ask("", "", "GET", "/ca.crt", "").contains("BEGIN CERTIFICATE"));

        // Uma camada que só o motor tem não aparece nem entra numa imagem.
        std::fs::write(root.join("blobs/sha256").join(Digest::sha256_bytes(b"do motor").hex()), "do motor").unwrap();
        assert!(ask("ana", &ana, "HEAD", &format!("/v2/loja/web/blobs/{}", of("do motor")), "").starts_with("HTTP/1.1 404"));
        assert!(ask("ana", &ana, "POST", &format!("/v2/loja/web/blobs/uploads/?mount={}&from=base", of("do motor")), "").starts_with("HTTP/1.1 202"));
        let part = |t: &str| json!({"digest": of(t), "size": t.len()});
        let image = |layer: &str| json!({"schemaVersion": 2, "config": part("{}"), "layers": [part(layer)]}).to_string();
        let send = |who: &str, password: &str, repo: &str, text: &str| ask(who, password, "POST", &format!("/v2/{repo}/blobs/uploads/?digest={}", of(text)), text);
        assert!(send("ana", &ana, "loja/web", "{}").starts_with("HTTP/1.1 201"));
        assert!(ask("ana", &ana, "PUT", "/v2/loja/web/manifests/1", &image("do motor")).contains("MANIFEST_BLOB_UNKNOWN"));
        assert!(send("ana", &ana, "loja/web", "camada").starts_with("HTTP/1.1 201"));
        assert!(ask("ana", &ana, "PUT", "/v2/loja/web/manifests/1", &image("camada")).starts_with("HTTP/1.1 201"));

        // A outra equipe não vê, nem pelo digest.
        let blob = format!("blobs/{}", of("camada"));
        assert!(ask("ana", &ana, "GET", &format!("/v2/loja/web/{blob}"), "").ends_with("camada"));
        assert!(ask("beto", &beto, "GET", &format!("/v2/loja/web/{blob}"), "").starts_with("HTTP/1.1 403"));
        assert!(ask("beto", &beto, "GET", &format!("/v2/caixa/web/{blob}"), "").starts_with("HTTP/1.1 404"));
        assert!(ask("beto", &beto, "POST", &format!("/v2/caixa/web/blobs/uploads/?mount={}&from=loja/web", of("camada")), "").starts_with("HTTP/1.1 202"));
        send("beto", &beto, "caixa/web", "{}");
        assert!(ask("beto", &beto, "PUT", "/v2/caixa/web/manifests/1", &image("camada")).contains("MANIFEST_BLOB_UNKNOWN"));
        assert!(!ask("beto", &beto, "GET", "/v2/_catalog", "").contains("loja") && ask("ana", &ana, "GET", "/v2/_catalog", "").contains("loja/web"));
        team.edit("ana", |u| u.blocked = true).unwrap();
        assert!(ask("ana", &ana, "GET", "/v2/_catalog", "").starts_with("HTTP/1.1 401"));
        std::fs::remove_dir_all(root).unwrap();
    }
}
