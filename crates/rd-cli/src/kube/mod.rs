//! Kubernetes neste computador: um cluster feito aqui, que mora dentro do
//! `serve` e que o `kubectl` de sempre entende. Outros servidores podem entrar
//! nele; quem manda é o primeiro, o gerente, ou um de vários (`council`).

mod admit;
mod api;
mod base64;
mod control;
mod council;
mod crd;
mod cron;
mod dns;
mod hpa;
mod ingress;
mod join;
mod kinds;
mod mesh;
mod metrics;
mod net;
mod nodes;
mod patch;
mod place;
mod pods;
mod policy;
mod probes;
mod raft;
mod rbac;
mod schema;
mod selector;
mod spdy;
mod store;
mod streams;
mod tables;
pub mod tls;
mod volumes;

pub mod command;
pub mod view;

use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::net::{Ipv4Addr, TcpListener};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use rd_core::store::{random_hex, write_atomic};
use rd_engine::{ContainerRecord, Engine, PullPolicy};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::serve::http::Conn;
use council::{Head, Membership, Throne, World};
use join::{Join, Link};
use mesh::Mesh;
use net::{Block, Net};
use nodes::{Nodes, Shelf};
use store::{name, number, space, text, uid, Store};
use volumes::Trouble;

/// A versão do Kubernetes que imitamos.
const VERSION: &str = "v1.36.0+rustdock";
const ZONE: &str = "cluster.local";
/// O nome do gerente no cluster.
const NODE: &str = "open-rustdock";
const KUBE: &str = rd_engine::KUBE;
/// A imagem de quem só segura a rede.
const PAUSE: &str = "openworld/pause:1";

/// As portas por onde outros servidores chegam ao gerente.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Share {
    /// A conversa, em TCP.
    pub port: u16,
    /// O túnel dos pods, em UDP.
    pub tunnel: u16,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub on: bool,
    pub port: u16,
    pub token: String,
    /// Muda a cada pedido para ligar: uma falha antiga é tentada de novo.
    pub asked: String,
    pub pods: String,
    pub services: String,
    /// As portas da entrada dos sites, abertas só quando há um Ingress.
    pub http: u16,
    pub https: u16,
    /// Este é o gerente de vários servidores.
    pub share: Option<Share>,
    /// Este servidor entrou no cluster de outro.
    pub join: Option<Join>,
    /// Este é um de vários gerentes. Os pods daqui são como os de quem entrou.
    pub council: Option<Membership>,
}

impl Default for Config {
    fn default() -> Config {
        Config { on: false, port: 6443, token: random_hex(32), asked: String::new(), pods: "10.244.0.0/16".into(), services: "10.96.0.0/16".into(), http: 80, https: 443, share: None, join: None, council: None }
    }
}

/// Onde ficam os segredos dos pods: na memória, e no disco só se não houver
/// `/run` na memória.
fn memory(engine: &Engine) -> PathBuf {
    let mut about: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(c"/run".as_ptr(), &mut about) } != 0 || about.f_type as i64 != libc::TMPFS_MAGIC as i64 {
        return folder(engine).join("pods");
    }
    let root = engine.store.root();
    let root = root.canonicalize().unwrap_or_else(|_| root.into());
    PathBuf::from("/run/rustdock-pods").join(&hex::encode(Sha256::digest(root.as_os_str().as_encoded_bytes()))[..16])
}

fn folder(engine: &Engine) -> PathBuf {
    engine.store.root().join("kube")
}

impl Config {
    pub fn read(engine: &Engine) -> Option<Config> {
        serde_json::from_slice(&std::fs::read(folder(engine).join("config.json")).ok()?).ok()
    }

    pub fn write(&self, engine: &Engine) -> Result<()> {
        keep_secret(&folder(engine).join("config.json"), &serde_json::to_vec_pretty(self)?)
    }

    /// A rede dos pods. Dois clusters em faixas diferentes não se misturam.
    fn network(&self) -> String {
        if self.pods == Config::default().pods { "kube".into() } else { format!("kube-{}", self.pods.replace(['.', '/'], "-")) }
    }

    fn check(&self) -> Result<()> {
        let (pods, services) = (Block::parse(&self.pods)?, Block::parse(&self.services)?);
        anyhow::ensure!(!pods.overlaps(services), "a faixa dos pods e a dos Services não podem se misturar");
        let ports = [self.port, self.http, self.https];
        anyhow::ensure!(!ports.contains(&0) && ports[0] != ports[1] && ports[1] != ports[2] && ports[0] != ports[2], "a porta da API e as dos sites precisam ser três portas diferentes");
        if let Some(share) = &self.share {
            nodes::check(pods)?;
            anyhow::ensure!(!ports.contains(&share.port) && share.port != 0 && share.tunnel != 0, "a porta dos outros servidores precisa ser diferente das outras");
        }
        Ok(())
    }

    /// O arquivo que o `kubectl` lê para chegar aqui.
    pub fn kubeconfig(&self, authority: &str) -> String {
        format!(
            "apiVersion: v1\nkind: Config\ncurrent-context: open-rustdock\nclusters:\n- name: open-rustdock\n  cluster:\n    server: https://127.0.0.1:{}\n    certificate-authority-data: {}\ncontexts:\n- name: open-rustdock\n  context:\n    cluster: open-rustdock\n    user: open-rustdock\nusers:\n- name: open-rustdock\n  user:\n    token: {}\n",
            self.port, base64::encode(authority.as_bytes()), self.token
        )
    }
}

/// Só o dono lê: a chave do cluster está lá dentro.
use crate::team::keep_secret;

/// Como o cluster está, para quem pergunta de fora.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct State {
    /// `off`, `starting`, `on`, `stopping` ou `error`.
    pub state: String,
    pub error: String,
    /// O motor que cuida dele.
    pub engine: u32,
}

impl State {
    pub fn read(engine: &Engine) -> State {
        std::fs::read(folder(engine).join("state.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    /// Há um motor atendendo?
    pub fn alive(&self) -> bool {
        crate::hub::serving(self.engine)
    }

    fn write(engine: &Engine, state: &str, error: &str) {
        State { state: state.into(), error: error.into(), engine: std::process::id() }.save(engine);
    }

    fn save(self, engine: &Engine) {
        let state = self;
        if State::read(engine) != state {
            if let Ok(bytes) = serde_json::to_vec(&state) {
                let _ = std::fs::create_dir_all(folder(engine)).map(|()| write_atomic(&folder(engine).join("state.json"), &bytes));
            }
        }
    }
}

pub struct Cluster {
    engine: Engine,
    /// O nome deste servidor.
    name: String,
    /// Os outros servidores, se este é o gerente deles.
    nodes: Option<Nodes>,
    /// A conversa com o gerente, se ele é outro.
    link: Option<Link>,
    /// Só em quem manda, quando há vários gerentes.
    throne: Option<Throne>,
    /// Só em um servidor que é um dos gerentes.
    head: Option<Arc<Head>>,
    store: Store,
    net: Net,
    config: Config,
    /// O certificado que prova que somos nós.
    authority: String,
    meter: metrics::Meter,
    since: String,
    stop: Arc<AtomicBool>,
    /// A última reclamação, para não repetir a cada segundo.
    said: Mutex<String>,
}

fn version() -> Value {
    let arch = if std::env::consts::ARCH == "aarch64" { "arm64" } else { "amd64" };
    json!({"major": "1", "minor": "36", "gitVersion": VERSION, "gitCommit": "", "gitTreeState": "clean", "buildDate": "2026-01-01T00:00:00Z", "goVersion": "", "compiler": "rustc", "platform": format!("linux/{arch}")})
}

/// O final sorteado do nome de um pod.
fn suffix() -> String {
    const LETTERS: &[u8] = b"bcdfghjklmnpqrstvwxz2456789";
    random_hex(5).as_bytes().chunks(2).map(|h| LETTERS[usize::from_str_radix(&String::from_utf8_lossy(h), 16).unwrap_or(0) % LETTERS.len()] as char).collect()
}

/// Um programa que só dorme, escrito byte por byte: 132 bytes no total.
fn pause_program() -> Vec<u8> {
    let (machine, code): (u16, &[u8]) = if cfg!(target_arch = "aarch64") {
        // ppoll(0, 0, 0, 0), de novo se acordar.
        (183, &[0x00, 0x00, 0x80, 0xd2, 0x01, 0x00, 0x80, 0xd2, 0x02, 0x00, 0x80, 0xd2, 0x03, 0x00, 0x80, 0xd2, 0x28, 0x09, 0x80, 0xd2, 0x01, 0x00, 0x00, 0xd4, 0xfa, 0xff, 0xff, 0x17])
    } else {
        // pause(), de novo se acordar.
        (62, &[0xb8, 0x22, 0x00, 0x00, 0x00, 0x0f, 0x05, 0xeb, 0xf7])
    };
    const BASE: u64 = 0x40_0000;
    let size = 120 + code.len() as u64;
    let mut out = b"\x7fELF\x02\x01\x01\0\0\0\0\0\0\0\0\0\x02\0".to_vec();
    out.extend(machine.to_le_bytes());
    out.extend(1u32.to_le_bytes());
    [BASE + 120, 64, 0].iter().for_each(|n| out.extend(n.to_le_bytes()));
    out.extend(0u32.to_le_bytes());
    [64u16, 56, 1, 0, 0, 0].iter().for_each(|n| out.extend(n.to_le_bytes()));
    [1u32, 5].iter().for_each(|n| out.extend(n.to_le_bytes()));
    [0, BASE, BASE, size, size, 0x1000].iter().for_each(|n: &u64| out.extend(n.to_le_bytes()));
    out.extend(code);
    out
}

/// Um tar com um arquivo só.
fn tar_of(name: &str, bytes: &[u8]) -> Vec<u8> {
    let mut head = [0u8; 512];
    let mut put = |at: usize, text: &str| head[at..at + text.len()].copy_from_slice(text.as_bytes());
    put(0, name);
    put(100, "0000755\0");
    put(108, "0000000\0");
    put(116, "0000000\0");
    put(124, &format!("{:011o}\0", bytes.len()));
    put(136, "00000000000\0");
    put(148, "        ");
    put(156, "0");
    put(257, "ustar\x0000");
    let sum: u32 = head.iter().map(|b| u32::from(*b)).sum();
    head[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    let mut out = head.to_vec();
    out.extend(bytes);
    out.resize(out.len().next_multiple_of(512) + 1024, 0);
    out
}

/// Alguém pode ter limpado as imagens.
fn ensure_pause(engine: &Engine) -> Result<()> {
    if engine.ensure_image(PAUSE, None, PullPolicy::Never, None).is_err() {
        engine.import_image(&tar_of("pause", &pause_program())[..], Some(PAUSE), None, &["ENTRYPOINT [\"/pause\"]".into()]).context("preparar a imagem que segura a rede")?;
        engine.sign_image(PAUSE, &rd_core::sign::PrivateKey::own(engine.store.root())?, false)?;
    }
    Ok(())
}

impl Cluster {
    fn start(root: &Path, config: Config) -> Result<Arc<Cluster>> {
        config.check()?;
        let engine = Engine::open_at(root)?;
        let (dir, span) = (folder(&engine), Block::parse(&config.pods)?);
        let root = engine.store.root().into();
        let net = Net::new(&config.pods, &config.services)?;
        if let Some(join) = config.join.clone() {
            let doors = match (&config.council, &config.share) {
                (Some(_), Some(s)) => {
                    let local = TcpListener::bind((Ipv4Addr::LOCALHOST, config.port)).with_context(|| format!("a porta {} do computador já está em uso", config.port))?;
                    Some((TcpListener::bind((Ipv4Addr::UNSPECIFIED, s.port)).with_context(|| format!("a porta {}, dos outros servidores, já está em uso", s.port))?, local))
                }
                _ => None,
            };
            ensure_pause(&engine)?;
            let mesh = Arc::new(Mesh::open(span, join.index, join.tunnel)?);
            let store = Store::open_mirror(dir.join("mirror.json"), root)?;
            let (name, authority, net) = (join.name.clone(), join.ca.clone(), net.only(join.index));
            let link = Some(Link::new(join, mesh.clone(), dir.join("servidores.json")));
            let head = doors.map(|d| Head::start(&engine, &config, d)).transpose()?;
            let cluster = Arc::new(Cluster { engine, name, nodes: None, link, throne: None, head, store, net, config, authority, meter: Default::default(), since: store::now(), stop: Arc::default(), said: Mutex::default() });
            if let Err(e) = cluster.settle(Some(mesh)) {
                cluster.head.iter().for_each(|h| h.close());
                return Err(e);
            }
            join::run(&cluster)?;
            let c = cluster.clone();
            std::thread::spawn(move || pods::run(&c));
            return Ok(cluster);
        }
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, config.port)).with_context(|| format!("a porta {} do computador já está em uso; escolha outra com --porta", config.port))?;
        // Antes de mexer em qualquer coisa: uma porta ocupada não derruba o que já roda.
        let share = match &config.share {
            Some(s) => {
                let door = TcpListener::bind((Ipv4Addr::UNSPECIFIED, s.port)).with_context(|| format!("a porta {}, dos outros servidores, já está em uso", s.port))?;
                Some((door, Arc::new(Mesh::open(span, 0, s.tunnel)?)))
            }
            None => None,
        };
        ensure_pause(&engine)?;
        let (authority, key) = tls::own_authority(&dir)?;
        let store = Store::open(dir.join("objects.json"), root)?;
        let (door, mesh) = share.unzip();
        let net = if mesh.is_some() { net.only(0) } else { net };
        let nodes = mesh.clone().map(|m| Nodes::open(Shelf::File(dir.join("nodes.json")), span, Some(m))).transpose()?;
        let cluster = Arc::new(Cluster { engine, name: NODE.into(), nodes, link: None, throne: None, head: None, store, net, config, authority, meter: Default::default(), since: store::now(), stop: Arc::default(), said: Mutex::default() });
        cluster.settle(mesh)?;
        keep_secret(&folder(&cluster.engine).join("config"), cluster.config.kubeconfig(&cluster.authority).as_bytes())?;
        // Os pods chegam pelo endereço da rede deles.
        let inside = TcpListener::bind((cluster.net.host(), cluster.config.port)).context("abrir a API para os pods")?;
        cluster.think(vec![listener, inside], &key)?;
        let c = cluster.clone();
        std::thread::spawn(move || pods::run(&c));
        if let Some(door) = door {
            let c = cluster.clone();
            tls::serve(vec![door], tls::identity(&key, &[], &[NODE])?, cluster.stop.clone(), move |stream, from| {
                let c = c.clone();
                std::thread::spawn(move || c.nodes.as_ref().map(|n| n.attend(&c, stream, from)));
            })?;
        }
        Ok(cluster)
    }

    /// Só a cabeça: a API e quem decide. Os pods deste computador são de outro
    /// `Cluster`, que não para quando o comando muda de servidor.
    fn brain(root: &Path, config: Config, index: u8, world: World, throne: Throne) -> Result<Arc<Cluster>> {
        let engine = Engine::open_at(root)?;
        let (authority, _) = tls::own_authority(&folder(&engine))?;
        let net = Net::new(&config.pods, &config.services)?.only(index);
        let store = Store::open_shared(&world, throne.outbox.clone());
        let nodes = Some(Nodes::open(Shelf::Shared(world.book, throne.outbox.clone()), Block::parse(&config.pods)?, None)?);
        // Nenhum servidor pode ter este nome.
        let name = "(gerente)".into();
        Ok(Arc::new(Cluster { engine, name, nodes, link: None, throne: Some(throne), head: None, store, net, config, authority, meter: Default::default(), since: store::now(), stop: Arc::default(), said: Mutex::default() }))
    }

    /// Completa o que falta, liga quem decide e abre a API nestas portas.
    fn think(self: &Arc<Self>, doors: Vec<TcpListener>, key: &str) -> Result<()> {
        self.furnish();
        if let Some(nodes) = &self.nodes {
            nodes.restore(self);
        }
        let c = self.clone();
        std::thread::spawn(move || control::run(&c));
        let c = self.clone();
        std::thread::spawn(move || hpa::run(&c));
        let mine = [Ipv4Addr::LOCALHOST, self.net.host(), self.net.api()].map(Into::into);
        let identity = tls::identity(key, &mine, &["localhost", "kubernetes", "kubernetes.default", "kubernetes.default.svc", "kubernetes.default.svc.cluster.local"])?;
        let c = self.clone();
        tls::serve(doors, identity, self.stop.clone(), move |stream, _| {
            let c = c.clone();
            std::thread::spawn(move || c.converse(stream));
        })
    }

    /// O que já mudou aqui vale para a maioria dos gerentes? Espera valer.
    fn agreed(&self) -> bool {
        self.throne.as_ref().is_none_or(|t| t.agreed())
    }

    /// Com vários gerentes, nada é respondido antes de valer na maioria.
    fn hold(self: &Arc<Self>) -> Option<Box<dyn Fn() -> bool + Send>> {
        self.throne.as_ref()?;
        let c = self.clone();
        Some(Box::new(move || c.agreed()))
    }

    /// A porta da API, para os pods.
    fn inner_port(&self) -> u16 {
        match (&self.throne, &self.config.share) {
            (Some(_), Some(share)) => share.tunnel,
            _ => self.config.port,
        }
    }

    /// A rede de pé, o túnel ligado e só quem está mesmo rodando como pronto.
    fn settle(&self, mesh: Option<Arc<Mesh>>) -> Result<()> {
        self.net.prepare(self)?;
        if let Some(mesh) = mesh {
            let net = self.engine.get_network(&self.config.network())?;
            mesh.run(rd_engine::runtime::open_tunnel(&net, self.net.host(), self.config.pods.parse()?, mesh::MTU)?, &self.stop);
        }
        // O motor pode ter saído à força: quem não está de pé não está pronto.
        let up: HashSet<String> = self.engine.list_containers(false)?.iter().filter_map(|r| r.config.labels.get(pods::POD_UID).cloned()).collect();
        self.forget_ready(|p| self.has(p) && !up.contains(uid(p)));
        Ok(())
    }

    /// Este pod roda neste servidor?
    fn has(&self, pod: &Value) -> bool {
        text(pod, "/spec/nodeName") == self.name
    }

    /// O que todo cluster já tem quando nasce.
    fn furnish(&self) {
        for ns in ["default", "kube-system", "kube-public"] {
            if self.store.get("Namespace", "", ns).is_none() {
                let _ = api::insert(self, kinds::of("Namespace"), json!({"metadata": {"name": ns}}), false);
            }
        }
        if self.throne.is_none() {
            let mut node = pods::node(self);
            // O que a pessoa marcou no servidor continua valendo.
            for (k, v) in self.store.get("Node", "", NODE).iter().filter_map(|old| old["spec"].as_object()).flatten() {
                if node["spec"].get(k).is_none() {
                    node["spec"][k] = v.clone();
                }
            }
            self.store.keep(kinds::of("Node"), node);
        }
        // As faixas podem ter mudado desde a última vez.
        for s in self.store.list("Service", "").iter().filter(|s| self.net.lost(s)) {
            self.store.change("Service", space(s), name(s), |s| {
                s["spec"]["clusterIP"] = json!("");
                let _ = self.net.assign_again(s, &Value::Null);
            });
        }
        let ports = json!([{"name": "https", "port": 443, "protocol": "TCP", "targetPort": self.inner_port()}]);
        let service = json!({"metadata": {"name": "kubernetes", "namespace": "default"}, "spec": {"clusterIP": self.net.api().to_string(), "ports": ports}});
        if self.store.get("Service", "default", "kubernetes").is_none_or(|s| text(&s, "/spec/clusterIP") != self.net.api().to_string()) {
            self.store.remove("Service", "default", "kubernetes");
            let _ = api::insert(self, kinds::of("Service"), service, false);
        }
        let ends = json!([{"addresses": [{"ip": self.net.host().to_string()}], "ports": [{"name": "https", "port": self.inner_port(), "protocol": "TCP"}]}]);
        self.store.keep(kinds::of("Endpoints"), json!({"metadata": {"name": "kubernetes", "namespace": "default"}, "subsets": ends}));
        for role in rbac::usual_roles() {
            self.store.keep(kinds::of("ClusterRole"), role);
        }
        if self.store.get("IngressClass", "", ingress::CLASS).is_none() {
            self.store.keep(kinds::of("IngressClass"), json!({"metadata": {"name": ingress::CLASS, "annotations": {"ingressclass.kubernetes.io/is-default-class": "true"}}, "spec": {"controller": ingress::CONTROLLER}}));
        }
        let notes = json!({"storageclass.kubernetes.io/is-default-class": "true"});
        self.store.keep(kinds::of("StorageClass"), json!({"metadata": {"name": "local", "annotations": notes}, "provisioner": "openworld.dev/rustdock", "reclaimPolicy": "Delete", "volumeBindingMode": "Immediate", "allowVolumeExpansion": false}));
    }

    /// Os pedidos de uma conexão, um depois do outro.
    fn converse(self: &Arc<Self>, stream: UnixStream) {
        // Parada, sem pedir nada, ela não segura o cluster ligado.
        let wait = Some(Duration::from_secs(2));
        let _ = stream.set_read_timeout(wait);
        let Ok(mut conn) = Conn::new(stream) else { return };
        conn.hold = self.hold();
        loop {
            match std::io::BufRead::fill_buf(&mut conn.reader) {
                Ok([]) => return,
                Ok(_) => {}
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) && !self.stopping() => continue,
                Err(_) => return,
            }
            let _ = conn.reader.get_ref().set_read_timeout(None);
            let Ok(Some(request)) = conn.next_request() else { return };
            if api::answer(self, &request, &mut conn).is_err() || !conn.keep || self.stopping() {
                return;
            }
            let _ = conn.reader.get_ref().set_read_timeout(wait);
        }
    }

    fn stopping(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    fn complain(&self, what: &str) {
        let mut said = self.said.lock().unwrap();
        if *said != what {
            eprintln!("kubernetes: {what}");
            *said = what.into();
        }
    }

    /// Onde ficam os arquivos de um pod.
    fn pod_dir(&self, uid: &str) -> PathBuf {
        folder(&self.engine).join("pods").join(uid)
    }

    /// Onde ficam os segredos e as chaves de um pod.
    fn secret_dir(&self, uid: &str) -> PathBuf {
        memory(&self.engine).join(uid)
    }

    /// Cria e liga um contêiner descrito como na API do Docker.
    fn launch(&self, name: &str, body: &Value) -> std::result::Result<ContainerRecord, Trouble> {
        if text(body, "/Image") == PAUSE {
            ensure_pause(&self.engine).map_err(|e| Trouble("CreateContainerError", crate::output::explain(&e)))?;
        }
        let mut warnings = Vec::new();
        let made = crate::serve::create::options(&self.engine, true, Some(name.into()), None, body, &mut warnings).and_then(|o| Ok(self.engine.create_container(o)?));
        let made = made.map_err(|e| Trouble("CreateContainerError", crate::output::explain(&e)))?;
        if let Err(e) = self.engine.start_container(&made.config.id) {
            let _ = self.engine.remove_container(&made.config.id, true, true);
            return Err(Trouble("RunContainerError", e.to_string()));
        }
        self.engine.get_container(&made.config.id).map_err(|e| Trouble("RunContainerError", e.to_string()))
    }

    /// Anota o que aconteceu com um objeto. O mesmo aviso só soma mais um.
    fn event(&self, about: &Value, kind: &str, reason: &str, message: &str, from: &str, field: String) {
        match &self.link {
            Some(link) => link.event(about, kind, reason, message, from, &field),
            None => self.event_at(&self.name, about, kind, reason, message, from, field),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn event_at(&self, host: &str, about: &Value, kind: &str, reason: &str, message: &str, from: &str, field: String) {
        let ns = Some(space(about)).filter(|n| !n.is_empty()).unwrap_or("default");
        let mark = hex::encode(&Sha256::digest(format!("{}{reason}{message}{field}", uid(about)))[..8]);
        let title = format!("{}.{mark}", name(about));
        let now = store::now();
        if let Some(old) = self.store.get("Event", ns, &title) {
            let last = text(&old, "/lastTimestamp").parse::<chrono::DateTime<chrono::Utc>>();
            if last.is_ok_and(|t| (chrono::Utc::now() - t).num_seconds() < 3) {
                return;
            }
            self.store.change("Event", ns, &title, |e| {
                e["count"] = json!(number(e, "/count").unwrap_or(1) + 1);
                e["lastTimestamp"] = json!(now);
            });
            return;
        }
        let mut who = json!({"kind": about["kind"], "apiVersion": about["apiVersion"], "namespace": space(about), "name": name(about), "uid": uid(about)});
        if !field.is_empty() {
            who["fieldPath"] = json!(field);
        }
        let event = json!({
            "metadata": {"name": title, "namespace": ns}, "involvedObject": who, "reason": reason, "message": message, "type": kind, "count": 1,
            "source": {"component": from, "host": host}, "reportingComponent": from, "reportingInstance": host, "firstTimestamp": now, "lastTimestamp": now, "eventTime": null,
        });
        self.store.create(kinds::of("Event"), event);
    }

    /// Para tudo e leva os contêineres; os objetos ficam para a próxima vez.
    fn shut(self: Arc<Self>) {
        if let Some(head) = &self.head {
            head.close();
        }
        self.stop.store(true, Ordering::SeqCst);
        if let Some(link) = &self.link {
            link.hang_up();
        }
        self.net.close();
        // Os outros terminam o que faziam: ninguém cria mais nada depois.
        let until = Instant::now() + Duration::from_secs(60);
        while Arc::strong_count(&self) > 1 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
        self.net.close();
        let _ = sweep(&self.engine, &self.store.list("Pod", ""));
        // Ninguém mais está de pé, e a próxima vez precisa saber.
        self.forget_ready(|p| self.has(p));
        let _ = self.store.save();
    }

    /// Tira o "pronto" dos pods escolhidos.
    fn forget_ready(&self, fell: impl Fn(&Value) -> bool) {
        for p in self.store.list("Pod", "").iter().filter(|p| fell(p)) {
            self.store.change("Pod", space(p), name(p), |p| {
                for (at, field, value) in [("containerStatuses", "ready", json!(false)), ("conditions", "status", json!("False"))] {
                    for one in p["status"][at].as_array_mut().into_iter().flatten().filter(|c| at != "conditions" || matches!(text(c, "/type"), "Ready" | "ContainersReady")) {
                        one[field] = value.clone();
                    }
                }
            });
        }
    }
}

/// Tira os contêineres e as redes do cluster. O que foi criado e os volumes ficam.
fn sweep(engine: &Engine, pods: &[Value]) -> Result<()> {
    // Cada um tem o tempo que o pod dele pede, até o limite de sempre.
    let waits: HashMap<&str, u64> = pods.iter().map(|p| (uid(p), number(p, "/spec/terminationGracePeriodSeconds").unwrap_or(30).clamp(0, 10) as u64)).collect();
    let patience = |r: &ContainerRecord| r.config.labels.get(pods::POD_UID).and_then(|u| waits.get(u.as_str())).copied().unwrap_or(10);
    let mut all = engine.list_containers(true)?;
    all.retain(|r| r.config.labels.contains_key(KUBE));
    // O roteador e quem segura a rede saem depois de quem usa, e não têm o que terminar.
    let (users, holders): (Vec<_>, Vec<_>) = all.iter().partition(|r| r.config.network.starts_with("container:"));
    for (part, last) in [(users, false), (holders, true)] {
        // Todos juntos: quem demora para sair não atrasa os outros.
        std::thread::scope(|scope| {
            for r in part {
                let wait = if last { 0 } else { patience(r) };
                scope.spawn(move || {
                    let _ = engine.stop_container(&r.config.id, Some(wait));
                    let _ = engine.remove_container(&r.config.id, true, true);
                });
            }
        });
    }
    for n in engine.list_networks()?.iter().filter(|n| n.labels.contains_key(KUBE)) {
        engine.remove_network(&n.name)?;
    }
    Ok(())
}

/// Desliga sem o motor: ele pode ter saído e deixado os pods rodando.
fn sweep_saved(engine: &Engine) -> Result<()> {
    let file = if Config::read(engine).is_some_and(|c| c.join.is_some()) { "mirror.json" } else { "objects.json" };
    let store = Store::open(folder(engine).join(file), engine.store.root().into())?;
    sweep(engine, &store.list("Pod", ""))
}

/// Fica de olho na configuração e liga ou desliga o cluster.
pub fn watch(root: PathBuf) {
    let Ok(engine) = Engine::open_at(&root) else { return };
    let mut running: Option<Arc<Cluster>> = None;
    let mut failed: Option<Config> = None;
    if Config::read(&engine).is_some_and(|c| !c.on) {
        let _ = sweep_saved(&engine);
    }
    State::write(&engine, "off", "");
    loop {
        let wanted = Config::read(&engine).filter(|c| c.on);
        if running.as_ref().map(|c| &c.config) != wanted.as_ref() {
            if let Some(old) = running.take() {
                State::write(&engine, "stopping", "");
                old.shut();
            }
            council::clear(&folder(&engine));
            match &wanted {
                None => State::write(&engine, "off", ""),
                Some(config) if failed.as_ref() != Some(config) => {
                    State::write(&engine, "starting", "");
                    match Cluster::start(&root, config.clone()) {
                        Ok(cluster) => {
                            State::write(&engine, "on", "");
                            running = Some(cluster);
                        }
                        Err(e) => {
                            State::write(&engine, "error", &crate::output::explain(&e));
                            failed = wanted.clone();
                        }
                    }
                }
                Some(_) => {}
            }
            if wanted.is_none() {
                failed = None;
            }
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sleeping_program_is_whole() {
        let p = pause_program();
        assert_eq!((&p[..4], p.len() > 120, u64::from_le_bytes(p[96..104].try_into().unwrap())), (&b"\x7fELF"[..], true, p.len() as u64));
        let tar = tar_of("pause", &p);
        assert_eq!((tar.len() % 512, &tar[257..262]), (0, &b"ustar"[..]));
    }

    #[test]
    fn networks_do_not_mix() {
        assert_eq!(Config::default().network(), "kube");
        let other = Config { pods: "10.245.0.0/16".into(), ..Default::default() };
        assert_eq!(other.network(), "kube-10-245-0-0-16");
        assert!(other.check().is_ok() && Config { services: "10.245.1.0/24".into(), ..other }.check().is_err());
        assert_eq!(suffix().len(), 5);
    }
}
