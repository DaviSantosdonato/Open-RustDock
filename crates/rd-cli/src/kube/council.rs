//! Vários gerentes em um cluster: todos guardam a mesma coisa e um deles manda.
//! Se ele cai, outro assume em segundos. Aqui ficam o disco, a conversa entre
//! eles e a cabeça do cluster, que só existe em quem manda. Os pods são de
//! outra parte, a de quem entrou no cluster, e não percebem a troca.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::File;
use std::io::{BufRead, Write as _};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, ensure, Context, Result};
use rand::Rng;
use rd_core::vault::Vault;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::api::same;
use super::net::Block;
use super::nodes::Porch;
use super::raft::{Id, Machine, Message, Raft, Saved, Seat, Write};
use super::store::{name, space};
use super::{folder, join, kinds, tls, Cluster, Config, Share, NODE};
use crate::serve::http::{Conn, Request};

const WHAT: &str = "Gerentes do Kubernetes";
/// Um gerente calado por este tempo perde o voto para outro que esteja de pé.
const DEAD: u64 = 60_000;
/// Uma resposta entre gerentes que demora mais que isto não vem mais.
const REPLY: Duration = Duration::from_secs(3);

/// O que este servidor precisa para ser um dos gerentes.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Membership {
    pub id: Id,
    /// A senha da conversa entre os gerentes.
    pub secret: String,
}

/// Uma mudança no que o cluster guarda.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Op {
    version: u64,
    /// Sem valor, o objeto saiu.
    objects: BTreeMap<String, Option<Value>>,
    /// A lista de servidores, quando ela muda.
    book: Option<Value>,
}

/// Tudo o que o cluster guarda.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct World {
    pub version: u64,
    pub objects: BTreeMap<String, Value>,
    pub book: Value,
}

impl Machine<Op> for World {
    fn apply(&mut self, op: &Op) {
        self.version = self.version.max(op.version);
        for (key, object) in &op.objects {
            match object {
                Some(o) => drop(self.objects.insert(key.clone(), o.clone())),
                None => drop(self.objects.remove(key)),
            }
        }
        if let Some(book) = &op.book {
            self.book = book.clone();
        }
    }
}

pub fn key(kind: &str, o: &Value) -> String {
    format!("{kind}\n{}\n{}", space(o), name(o))
}

/// O que mudou e ainda não foi combinado com os outros gerentes.
#[derive(Default)]
pub struct Outbox {
    state: Mutex<(u64, Op)>,
    news: Condvar,
}

impl Outbox {
    pub fn object(&self, key: String, object: Option<&Value>, version: u64) {
        let mut state = self.state.lock().unwrap();
        state.0 += 1;
        state.1.version = version;
        state.1.objects.insert(key, object.cloned());
        self.news.notify_all();
    }

    pub fn book(&self, book: Value) {
        let mut state = self.state.lock().unwrap();
        state.0 += 1;
        state.1.book = Some(book);
        self.news.notify_all();
    }

    fn count(&self) -> u64 {
        self.state.lock().unwrap().0
    }

    fn take(&self, limit: Duration) -> Option<(u64, Op)> {
        let empty = |s: &(u64, Op)| s.1.objects.is_empty() && s.1.book.is_none();
        let (mut state, _) = self.news.wait_timeout_while(self.state.lock().unwrap(), limit, |s| empty(s)).unwrap();
        (!empty(&state)).then(|| (state.0, std::mem::take(&mut state.1)))
    }
}

type Core = Raft<Op, World>;
type Words = Message<Op, World>;
type Record = Saved<Op, World>;

/// O disco, todo cifrado: um retrato e, em outro arquivo, os passos depois dele.
struct Disk {
    dir: PathBuf,
    vault: Vault,
    turn: u64,
    log: File,
    bytes: u64,
    base: u64,
}

#[derive(Serialize, Deserialize)]
struct Cover {
    /// Qual arquivo de passos continua este retrato.
    turn: u64,
    sealed: String,
}

fn log_file(dir: &Path, turn: u64) -> PathBuf {
    dir.join(format!("gerentes-{turn}.passos"))
}

const COVER: &str = "gerentes.json";

/// Anotado por quem saiu do cluster.
const LEFT: &str = "gerentes.saiu";

pub fn left(dir: &Path) -> Result<()> {
    Ok(rd_core::vault::write_private(&dir.join(LEFT), b"")?)
}

/// Quem saiu não guarda nada do cluster, nem a chave dele.
pub fn clear(dir: &Path) {
    if dir.join(LEFT).exists() {
        ["ca.key", "ca.crt", "config", "servidores.json"].iter().for_each(|f| drop(std::fs::remove_file(dir.join(f))));
        forget(dir);
    }
}

/// Apaga só o que os gerentes combinaram.
pub fn forget(dir: &Path) {
    for f in std::fs::read_dir(dir).into_iter().flatten().flatten().filter(|f| f.file_name().to_string_lossy().starts_with("gerentes")) {
        let _ = std::fs::remove_file(f.path());
    }
}

impl Disk {
    /// Um gerente novo, com o que ele já sabe.
    fn found(dir: &Path, root: &Path, saved: &Record) -> Result<Disk> {
        let mut disk = Disk { dir: dir.into(), vault: Vault::open(root)?, turn: 0, log: File::open(dir)?, bytes: 0, base: 0 };
        disk.whole(saved)?;
        Ok(disk)
    }

    fn open(dir: &Path, root: &Path) -> Result<(Record, Disk)> {
        let at = dir.join(COVER);
        let cover: Cover = serde_json::from_slice(&std::fs::read(&at).with_context(|| format!("ler {}", at.display()))?)?;
        let vault = Vault::open(root)?;
        let mut saved: Record = serde_json::from_slice(&vault.unseal(WHAT, &cover.sealed)?)?;
        let path = log_file(dir, cover.turn);
        let bytes = std::fs::read(&path).with_context(|| format!("ler {}", path.display()))?;
        let mut good = 0;
        for line in bytes.split_inclusive(|b| *b == b'\n') {
            let step = line.strip_suffix(b"\n").and_then(|l| std::str::from_utf8(l).ok()).and_then(|l| vault.unseal(WHAT, l).ok());
            let Some(step) = step else {
                // Só o último pode ter ficado pela metade: a luz caiu na hora.
                ensure!(good + line.len() == bytes.len(), "{} está estragado", path.display());
                break;
            };
            serde_json::from_slice::<Vec<Write<Op>>>(&step)?.into_iter().for_each(|w| saved.redo(w));
            good += line.len();
        }
        let log = File::options().append(true).open(&path)?;
        log.set_len(good as u64)?;
        log.sync_all()?;
        Ok((saved, Disk { dir: dir.into(), vault, turn: cover.turn, log, bytes: good as u64, base: cover.sealed.len() as u64 }))
    }

    fn add(&mut self, writes: &[Write<Op>]) -> Result<()> {
        let mut line = self.vault.seal(WHAT, &serde_json::to_vec(writes)?)?.into_bytes();
        line.push(b'\n');
        self.log.write_all(&line)?;
        self.log.sync_data()?;
        self.bytes += line.len() as u64;
        Ok(())
    }

    fn whole(&mut self, saved: &Record) -> Result<()> {
        let (turn, old) = (self.turn + 1, log_file(&self.dir, self.turn));
        let sealed = self.vault.seal(WHAT, &serde_json::to_vec(saved)?)?;
        let mut options = File::options();
        std::os::unix::fs::OpenOptionsExt::mode(options.create(true).write(true).truncate(true), 0o600);
        let log = options.open(log_file(&self.dir, turn))?;
        log.sync_all()?;
        let base = sealed.len() as u64;
        rd_core::vault::write_private(&self.dir.join(COVER), &serde_json::to_vec(&Cover { turn, sealed })?)?;
        // Sem isto, a falta de luz poderia trazer de volta o retrato antigo.
        File::open(&self.dir)?.sync_all()?;
        let _ = std::fs::remove_file(old);
        (self.turn, self.log, self.bytes, self.base) = (turn, log, 0, base);
        Ok(())
    }
}

/// Um relógio que não para nem com o computador dormindo, em milissegundos.
fn clock() -> u64 {
    let mut t: libc::timespec = unsafe { std::mem::zeroed() };
    unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut t) };
    t.tv_sec as u64 * 1000 + t.tv_nsec as u64 / 1_000_000
}

fn dice() -> u64 {
    rand::thread_rng().gen()
}

struct Inner {
    raft: Core,
    disk: Disk,
    /// O disco falhou: até ele voltar, este gerente se cala.
    broken: Option<String>,
}

impl Inner {
    fn flush(&mut self) {
        let writes = self.raft.writes();
        if writes.is_empty() || self.broken.is_some() {
            return;
        }
        let done = if writes.iter().any(|w| matches!(w, Write::Whole)) {
            // O retrato precisa ser do ponto exato do estado.
            self.raft.compact();
            self.raft.writes();
            self.disk.whole(self.raft.saved())
        } else {
            self.disk.add(&writes)
        };
        if let Err(e) = done {
            self.broken = Some(format!("{e:#}"));
        }
    }
}

pub struct Council {
    dir: PathBuf,
    root: PathBuf,
    me: Id,
    secret: String,
    ca: String,
    inner: Mutex<Inner>,
    news: Condvar,
    talking: Mutex<BTreeSet<Id>>,
    stop: Arc<AtomicBool>,
}

/// O que os gerentes sabem uns dos outros.
pub struct Standing {
    pub seat: Seat,
    pub leads: bool,
    /// Respondeu há pouco e tem tudo.
    pub ready: bool,
    dead: bool,
}

impl Council {
    fn open(engine: &rd_engine::Engine, config: &Membership, ca: String, stop: Arc<AtomicBool>) -> Result<Arc<Council>> {
        let (dir, root) = (folder(engine), engine.store.root().to_path_buf());
        let (saved, disk) = Disk::open(&dir, &root)?;
        let raft = Raft::new(config.id, saved, clock(), dice());
        let inner = Mutex::new(Inner { raft, disk, broken: None });
        Ok(Arc::new(Council { dir, root, me: config.id, secret: config.secret.clone(), ca, inner, news: Condvar::new(), talking: Mutex::default(), stop }))
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Mexe na votação. Nada sai daqui antes de estar no disco.
    fn with<T>(&self, work: impl FnOnce(&mut Core, u64) -> T) -> Option<T> {
        let mut inner = self.lock();
        if inner.broken.is_some() {
            return None;
        }
        let out = work(&mut inner.raft, clock());
        inner.flush();
        self.news.notify_all();
        inner.broken.is_none().then_some(out)
    }

    /// O mandato de agora, se é este quem manda, e até onde já vale.
    fn reign(&self) -> (Option<u64>, u64) {
        let inner = self.lock();
        let leads = inner.broken.is_none() && inner.raft.leading(clock());
        (leads.then(|| inner.raft.term()), inner.raft.commit())
    }

    /// Espera uma novidade, por pouco tempo.
    fn wait(&self, limit: Duration) {
        drop(self.news.wait_timeout(self.lock(), limit));
    }

    fn propose(&self, term: u64, op: Op) -> Option<u64> {
        self.with(|r, now| if r.term() == term && r.leading(now) { r.propose(op) } else { None })?
    }

    pub fn seats(&self) -> Vec<Seat> {
        self.lock().raft.seats().to_vec()
    }

    /// Quem manda agora, pelo que este sabe.
    pub fn leader(&self) -> Option<Seat> {
        let inner = self.lock();
        let id = inner.raft.leader().filter(|id| *id != self.me || inner.raft.leading(clock()))?;
        inner.raft.seats().iter().find(|s| s.id == id).cloned()
    }

    pub fn standing(&self) -> Vec<Standing> {
        let (inner, now) = (self.lock(), clock());
        inner.raft.seats().iter().map(|s| {
            let (own, heard) = (s.id == self.me, inner.raft.heard(s.id));
            Standing { seat: s.clone(), leads: own, ready: own || inner.raft.caught_up(s.id) && now < heard + 3000, dead: !own && now > heard + DEAD }
        }).collect()
    }

    fn step_down(&self) {
        self.with(|r, now| r.resign(now));
    }

    fn hear(&self, from: Id, words: Words) -> Option<Option<Words>> {
        self.with(|r, now| r.hear(from, words, now, dice()))
    }

    /// Outro gerente abriu uma conversa: uma pergunta e uma resposta por linha.
    fn attend(&self, r: &Request, conn: &mut Conn) -> Result<()> {
        let from: Id = r.header("x-gerente").parse()?;
        let mut out = conn.take_over(r, "application/json")?;
        out.set_read_timeout(Some(Duration::from_secs(1)))?;
        let (mut line, mut quiet) = (Vec::new(), Instant::now());
        while !self.stop.load(Ordering::SeqCst) && quiet.elapsed() < Duration::from_secs(30) {
            match conn.reader.read_until(b'\n', &mut line) {
                Ok(0) => break,
                Ok(_) if line.ends_with(b"\n") => {
                    let words = serde_json::from_slice(&line)?;
                    let Some(answer) = self.hear(from, words) else { break };
                    let mut bytes = serde_json::to_vec(&answer)?;
                    bytes.push(b'\n');
                    out.write_all(&bytes)?;
                    line.clear();
                    quiet = Instant::now();
                }
                Ok(_) => break,
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
                Err(e) => return Err(e.into()),
            }
        }
        let _ = out.shutdown(Shutdown::Both);
        Ok(())
    }

    /// Leva ao outro o que ele precisa saber, enquanto ele for gerente.
    fn talk(&self, to: Id) {
        let mut wire: Option<(String, join::Wire)> = None;
        while !self.stop.load(Ordering::SeqCst) {
            let Some(seat) = self.seats().into_iter().find(|s| s.id == to) else { return };
            let Some(Some(words)) = self.with_quiet(to) else {
                self.wait(Duration::from_millis(50));
                continue;
            };
            if let Err(_e) = self.exchange(&mut wire, &seat, &words) {
                wire = None;
                self.pause(Duration::from_millis(300));
            }
        }
    }

    /// Como `with`, mas só acorda os outros se havia o que dizer.
    fn with_quiet(&self, to: Id) -> Option<Option<Words>> {
        let mut inner = self.lock();
        if inner.broken.is_some() {
            return None;
        }
        let words = inner.raft.next_for(to, clock());
        inner.flush();
        inner.broken.is_none().then_some(words)
    }

    fn exchange(&self, wire: &mut Option<(String, join::Wire)>, seat: &Seat, words: &Words) -> Result<()> {
        let (_, wire) = match wire.take().filter(|(at, _)| *at == seat.address) {
            Some(open) => wire.insert(open),
            None => {
                let (code, new) = join::speak(&seat.address, &self.ca, &self.secret, "POST", "/council/talk", &format!("X-Gerente: {}\r\n", self.me), &[], REPLY)?;
                ensure!(code == 200, "o outro gerente recusou ({code})");
                wire.insert((seat.address.clone(), new))
            }
        };
        let large = matches!(words, Message::Whole { .. });
        wire.get_ref().sock.set_read_timeout(Some(if large { REPLY * 10 } else { REPLY }))?;
        let mut line = serde_json::to_vec(words)?;
        line.push(b'\n');
        wire.get_mut().write_all(&line)?;
        wire.get_mut().flush()?;
        line.clear();
        ensure!(wire.read_until(b'\n', &mut line)? > 0, "o outro gerente desligou");
        if let Some(answer) = serde_json::from_slice::<Option<Words>>(&line)? {
            self.hear(seat.id, answer);
        }
        Ok(())
    }

    fn pause(&self, time: Duration) {
        let until = Instant::now() + time;
        while Instant::now() < until && !self.stop.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// O relógio da votação. Também abre uma conversa com cada gerente novo.
    fn run(self: &Arc<Self>) {
        let mut retry = Instant::now();
        while !self.stop.load(Ordering::SeqCst) {
            let trouble = {
                let mut inner = self.lock();
                let now = clock();
                let before = inner.raft.leader();
                inner.raft.tick(now, dice());
                let heavy = inner.raft.log_len() > 1000 || inner.disk.bytes > (4 << 20) + 2 * inner.disk.base;
                if heavy && (!inner.raft.lagging(now) || inner.raft.log_len() > 5000) {
                    inner.raft.compact();
                }
                inner.flush();
                if inner.raft.leader() != before {
                    self.news.notify_all();
                }
                inner.broken.clone()
            };
            if let Some(why) = trouble.filter(|_| retry.elapsed() > Duration::from_secs(5)) {
                eprintln!("kubernetes: este gerente parou de votar, porque o disco falhou: {why}");
                retry = Instant::now();
                // O que vale é o que ficou no disco.
                if let Ok((saved, disk)) = Disk::open(&self.dir, &self.root) {
                    *self.lock() = Inner { raft: Raft::new(self.me, saved, clock(), dice()), disk, broken: None };
                }
            }
            for s in self.seats().iter().filter(|s| s.id != self.me) {
                if self.talking.lock().unwrap().insert(s.id) {
                    let (me, id) = (self.clone(), s.id);
                    std::thread::spawn(move || {
                        me.talk(id);
                        me.talking.lock().unwrap().remove(&id);
                    });
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// O que fazer com os lugares de gerente agora.
#[derive(Debug, PartialEq)]
pub enum Plan {
    Keep,
    Seats(Vec<Seat>),
    /// Quem manda está de saída: outro precisa assumir para tirá-lo.
    StepDown,
}

/// Um passo por vez: entra sem voto, ganha voto quando tem a cópia inteira, e
/// quem vota é sempre em número ímpar. Com dois, o segundo é só uma cópia: se
/// os dois votassem, a queda de qualquer um pararia o cluster.
pub fn plan(me: Id, now: &[Standing], wanted: &[Seat]) -> Plan {
    let mut seats: Vec<Seat> = now.iter().map(|s| s.seat.clone()).collect();
    let stays = |id: Id| wanted.iter().any(|w| w.id == id);
    if let Some(new) = wanted.iter().find(|w| seats.iter().all(|s| s.id != w.id)) {
        seats.push(Seat { voter: false, ..new.clone() });
        return Plan::Seats(seats);
    }
    if let Some((s, w)) = seats.iter_mut().find_map(|s| wanted.iter().find(|w| w.id == s.id && (w.address != s.address || w.name != s.name)).map(|w| (s, w))) {
        (s.address, s.name) = (w.address.clone(), w.name.clone());
        return Plan::Seats(seats);
    }
    if let Some(i) = seats.iter().position(|s| !s.voter && !stays(s.id)) {
        seats.remove(i);
        return Plan::Seats(seats);
    }
    let voters: Vec<&Standing> = now.iter().filter(|s| s.seat.voter).collect();
    let fit: Vec<Id> = now.iter().filter(|s| !s.seat.voter && s.ready).map(|s| s.seat.id).collect();
    let even = voters.len() % 2 == 0;
    let bad = |s: &Standing| s.dead || !stays(s.seat.id);
    let mut vote = |id: Id, yes: bool| {
        seats.iter_mut().filter(|s| s.id == id).for_each(|s| s.voter = yes);
        Plan::Seats(std::mem::take(&mut seats))
    };
    if !fit.is_empty() && (even || fit.len() > 1 || voters.iter().any(|s| bad(s))) {
        return vote(fit[0], true);
    }
    let others = || voters.iter().filter(|s| s.seat.id != me);
    let leaves = voters.iter().any(|s| !stays(s.seat.id));
    if !even && !leaves || voters.len() < 2 {
        return Plan::Keep;
    }
    match others().find(|s| !stays(s.seat.id)).or(others().find(|s| s.dead)) {
        Some(s) => vote(s.seat.id, false),
        None if !stays(me) => Plan::StepDown,
        None => others().next().map_or(Plan::Keep, |s| vote(s.seat.id, false)),
    }
}

/// O lugar de quem manda, enquanto manda.
pub struct Throne {
    council: Arc<Council>,
    term: u64,
    pub outbox: Arc<Outbox>,
    sent: Mutex<VecDeque<(u64, u64)>>,
    settled: AtomicU64,
}

impl Throne {
    /// Espera tudo o que já mudou aqui valer na maioria. `false`: não é mais
    /// este quem manda, e ninguém pode ouvir uma resposta dele.
    pub fn agreed(&self) -> bool {
        let (wanted, until) = (self.outbox.count(), Instant::now() + Duration::from_secs(15));
        loop {
            let (term, commit) = self.council.reign();
            if term != Some(self.term) {
                return false;
            }
            {
                let mut sent = self.sent.lock().unwrap();
                while let Some((count, _)) = sent.front().filter(|(_, index)| *index <= commit) {
                    self.settled.fetch_max(*count, Ordering::SeqCst);
                    sent.pop_front();
                }
            }
            if self.settled.load(Ordering::SeqCst) >= wanted {
                return true;
            }
            if Instant::now() > until {
                return false;
            }
            self.council.wait(Duration::from_millis(20));
        }
    }

    /// Leva as mudanças daqui para a votação.
    fn pump(&self, stop: &AtomicBool) {
        while !stop.load(Ordering::SeqCst) {
            let Some((count, op)) = self.outbox.take(Duration::from_millis(200)) else { continue };
            match self.council.propose(self.term, op) {
                Some(index) => self.sent.lock().unwrap().push_back((count, index)),
                None => stop.store(true, Ordering::SeqCst),
            }
            self.council.news.notify_all();
        }
    }

    pub fn seats(&self) -> Vec<Seat> {
        self.council.seats()
    }

    pub fn view(&self) -> Value {
        self.council.standing().iter().map(|s| json!({"name": s.seat.name, "address": s.seat.address, "leads": s.leads, "votes": s.seat.voter, "ready": s.ready})).collect()
    }
}

/// O que um servidor gerente tem a mais que os outros.
pub struct Head {
    pub council: Arc<Council>,
    brain: Mutex<Option<Arc<Cluster>>>,
    porch: Porch,
    stop: Arc<AtomicBool>,
}

/// O endereço da API de quem manda, por dentro do túnel.
fn api_of(span: Block, index: u8, share: &Share) -> SocketAddr {
    (span.piece(index).nth(1), share.tunnel).into()
}

impl Head {
    /// Abre as portas e começa a votar. Quem chama já ligou a rede dos pods.
    pub fn start(engine: &rd_engine::Engine, config: &Config, doors: (TcpListener, TcpListener)) -> Result<Arc<Head>> {
        let (Some(member), Some(share), Some(own)) = (&config.council, &config.share, &config.join) else { bail!("faltam dados para este servidor ser gerente") };
        let (span, dir, stop) = (Block::parse(&config.pods)?, folder(engine), Arc::new(AtomicBool::new(false)));
        let (_, key) = tls::own_authority(&dir)?;
        super::keep_secret(&dir.join("config"), config.kubeconfig(&own.ca).as_bytes())?;
        let council = Council::open(engine, member, own.ca.clone(), stop.clone())?;
        let head = Arc::new(Head { council: council.clone(), brain: Mutex::default(), porch: Porch::default(), stop: stop.clone() });
        let (door, local) = doors;
        let h = head.clone();
        tls::serve(vec![door], tls::identity(&key, &[], &[NODE])?, stop.clone(), move |stream, from| {
            let h = h.clone();
            std::thread::spawn(move || h.welcome(stream, from));
        })?;
        // Sem ninguém mandando, quem pergunta recebe o motivo.
        let excuse = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let sorry = excuse.local_addr()?;
        tls::serve(vec![excuse], tls::identity(&key, &[Ipv4Addr::LOCALHOST.into()], &["localhost"])?, stop.clone(), |stream, _| drop(std::thread::spawn(move || apologize(stream))))?;
        let (h, s) = (head.clone(), share.clone());
        std::thread::spawn(move || h.gate(&local, span, &s, sorry));
        let c = council.clone();
        std::thread::spawn(move || c.run());
        let (h, root, config, index) = (head.clone(), engine.store.root().to_path_buf(), config.clone(), own.index);
        std::thread::spawn(move || h.reign(&root, &config, index, &key));
        Ok(head)
    }

    /// Liga a cabeça do cluster quando este passa a mandar, e desliga quando deixa.
    fn reign(&self, root: &Path, config: &Config, index: u8, key: &str) {
        let (mut term, mut looked) = (0, Instant::now());
        while !self.stop.load(Ordering::SeqCst) {
            let (now, _) = self.council.reign();
            let brain = self.brain.lock().unwrap().clone();
            match (now, brain) {
                (Some(t), None) => match self.crown(root, config, index, key, t) {
                    Ok(new) => (term, *self.brain.lock().unwrap()) = (t, Some(new)),
                    Err(e) => {
                        eprintln!("kubernetes: este gerente não conseguiu assumir: {e:#}");
                        self.council.step_down();
                    }
                },
                (now, Some(old)) if now != Some(term) || old.stopping() => {
                    *self.brain.lock().unwrap() = None;
                    dismiss(old);
                }
                (Some(_), Some(brain)) if looked.elapsed() > Duration::from_millis(500) => {
                    looked = Instant::now();
                    self.tend(&brain);
                }
                _ => {}
            }
            self.porch.sweep();
            self.council.wait(Duration::from_millis(100));
            std::thread::sleep(Duration::from_millis(20));
        }
        let last = self.brain.lock().unwrap().take();
        last.into_iter().for_each(dismiss);
    }

    fn crown(&self, root: &Path, config: &Config, index: u8, key: &str, term: u64) -> Result<Arc<Cluster>> {
        let world = self.council.lock().raft.state().clone();
        let throne = Throne { council: self.council.clone(), term, outbox: Arc::default(), sent: Mutex::default(), settled: AtomicU64::new(0) };
        let share = config.share.clone().unwrap_or(Share { port: 6444, tunnel: 6445 });
        let at = api_of(Block::parse(&config.pods)?, index, &share);
        let until = Instant::now() + Duration::from_secs(20);
        // A rede dos pods pode estar subindo, e a API de quando este mandou da última
        // vez, acabando de fechar.
        let inside = loop {
            match TcpListener::bind(at) {
                Ok(listener) => break listener,
                Err(e) if Instant::now() > until => return Err(anyhow!("abrir a API em {at}: {e}")),
                Err(_) => std::thread::sleep(Duration::from_millis(100)),
            }
        };
        let brain = Cluster::brain(root, Config { join: None, ..config.clone() }, index, world, throne)?;
        let b = brain.clone();
        std::thread::spawn(move || b.throne.as_ref().map(|t| t.pump(&b.stop)));
        brain.think(vec![inside], key)?;
        Ok(brain)
    }

    /// Mantém os lugares de gerente como a lista de servidores pede.
    fn tend(&self, brain: &Cluster) {
        let Some(nodes) = &brain.nodes else { return };
        let (seated, settled) = { let inner = self.council.lock(); (inner.raft.seats().len(), inner.raft.seats_settled()) };
        let wanted = nodes.managers();
        if !settled || seated == 0 {
            return;
        }
        match plan(self.council.me, &self.council.standing(), &wanted) {
            Plan::Keep => {}
            Plan::Seats(seats) => drop(self.council.with(|r, _| r.reseat(seats))),
            Plan::StepDown => self.council.step_down(),
        }
    }

    /// Quem bate na porta dos servidores: outro gerente ou alguém do cluster.
    fn welcome(&self, stream: UnixStream, from: SocketAddr) {
        self.porch.greet(stream, |conn, r, known| {
            if r.path == "/council/talk" {
                let given = r.header("authorization").strip_prefix("Bearer ").unwrap_or("");
                if same(given, &self.council.secret) {
                    known();
                    let _ = self.council.attend(r, conn);
                    return;
                }
            }
            if r.path == "/node/ca" {
                let _ = conn.reply(200, &[("Content-Type", "application/json"), ("Connection", "close")], json!({"ca": self.council.ca}).to_string().as_bytes());
                return;
            }
            let brain = self.brain.lock().unwrap().clone();
            if let Some((c, nodes)) = brain.as_ref().and_then(|c| Some((c, c.nodes.as_ref()?))) {
                return nodes.welcome(c, conn, r, from, known);
            }
            let leader = self.council.leader().filter(|s| s.id != self.council.me).map(|s| s.address).unwrap_or_default();
            let _ = conn.reply(421, &[("Content-Type", "application/json"), ("Connection", "close")], json!({"message": "este gerente não está no comando agora", "leader": leader}).to_string().as_bytes());
        });
    }

    /// A porta do `kubectl` neste computador: leva a quem manda agora.
    fn gate(self: Arc<Self>, local: &TcpListener, span: Block, share: &Share, sorry: SocketAddr) {
        let _ = local.set_nonblocking(true);
        while !self.stop.load(Ordering::SeqCst) {
            let Ok((client, _)) = local.accept() else {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            };
            let (head, share) = (self.clone(), share.clone());
            std::thread::spawn(move || {
                let _ = client.set_nonblocking(false);
                // Durante uma troca, espera o próximo assumir.
                let until = Instant::now() + Duration::from_secs(12);
                let (there, leader) = loop {
                    let leader = head.council.leader();
                    let at = leader.as_ref().map(|s| api_of(span, s.index, &share));
                    if let Some(there) = at.and_then(|at| TcpStream::connect_timeout(&at, Duration::from_secs(1)).ok()) {
                        break (there, leader.map(|s| s.id));
                    }
                    if Instant::now() > until || head.stop.load(Ordering::SeqCst) {
                        let Ok(there) = TcpStream::connect(sorry) else { return };
                        break (there, None);
                    }
                    std::thread::sleep(Duration::from_millis(200));
                };
                let (Ok(one), Ok(two), over) = (client.try_clone(), there.try_clone(), Arc::new(AtomicBool::new(false))) else { return };
                let (h, done) = (head.clone(), over.clone());
                std::thread::spawn(move || {
                    splice(client, there);
                    done.store(true, Ordering::SeqCst);
                });
                // Quem mandava pode ter sumido sem desligar: ninguém fica
                // esperando uma resposta que não vem.
                while leader.is_some() && !over.load(Ordering::SeqCst) {
                    if h.council.leader().is_some_and(|s| Some(s.id) != leader) || h.stop.load(Ordering::SeqCst) {
                        let _ = one.shutdown(Shutdown::Both);
                        let _ = two.shutdown(Shutdown::Both);
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(300));
                }
            });
        }
    }

    pub fn close(&self) {
        self.stop.store(true, Ordering::SeqCst);
        let until = Instant::now() + Duration::from_secs(10);
        while self.brain.lock().unwrap().is_some() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// Liga uma conexão na outra, até as duas acabarem.
fn splice(a: TcpStream, b: TcpStream) {
    let (Ok(mut from), Ok(mut to)) = (a.try_clone(), b.try_clone()) else { return };
    let (_, _) = (a.set_nodelay(true), b.set_nodelay(true));
    let up = std::thread::spawn(move || {
        let _ = std::io::copy(&mut from, &mut to);
        let _ = to.shutdown(Shutdown::Write);
    });
    let (mut from, mut to) = (b, a);
    let _ = std::io::copy(&mut from, &mut to);
    let _ = to.shutdown(Shutdown::Both);
    let _ = from.shutdown(Shutdown::Both);
    let _ = up.join();
}

fn apologize(stream: UnixStream) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let Ok(mut conn) = Conn::new(stream) else { return };
    if let Ok(Some(_)) = conn.next_request() {
        let why = "sem a maioria dos gerentes, o cluster não aceita pedidos; o que já roda continua. Ligue de novo os que pararam";
        let _ = conn.json(503, &json!({"kind": "Status", "apiVersion": "v1", "metadata": {}, "status": "Failure", "message": why, "reason": "ServiceUnavailable", "code": 503}));
    }
}

/// Para uma cabeça que não manda mais. O que ela tentar daqui em diante não vale.
fn dismiss(brain: Arc<Cluster>) {
    brain.stop.store(true, Ordering::SeqCst);
    let until = Instant::now() + Duration::from_secs(5);
    while Arc::strong_count(&brain) > 1 && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// O primeiro gerente, com tudo o que o cluster já tinha.
pub fn found(engine: &rd_engine::Engine, objects: Vec<Value>, version: u64, book: Value, seat: Seat) -> Result<()> {
    let objects = objects.into_iter().filter_map(|o| Some((key(kinds::of_object(&o)?.id, &o), o))).collect();
    // O que já havia conta como o passo 1: quem chega sabe que lhe falta algo.
    write(engine, World { version, objects, book }, (1, 0), vec![seat])
}

/// Um gerente que acabou de ser convidado: quem manda conta o resto a ele.
pub fn arrive(engine: &rd_engine::Engine) -> Result<()> {
    write(engine, World::default(), (0, 0), vec![])
}

fn write(engine: &rd_engine::Engine, state: World, base: (u64, u64), seats: Vec<Seat>) -> Result<()> {
    let dir = folder(engine);
    std::fs::create_dir_all(&dir)?;
    forget(&dir);
    Disk::found(&dir, engine.store.root(), &Saved { term: 0, vote: None, base, seats, state, log: VecDeque::new() })?;
    Ok(())
}

/// O que está guardado aqui, com o motor desligado.
pub fn kept(engine: &rd_engine::Engine) -> Result<World> {
    let (saved, _) = Disk::open(&folder(engine), engine.store.root())?;
    let mut raft: Core = Raft::new(0, saved, 0, 0);
    raft.settle_all();
    Ok(raft.state().clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seat(id: Id, voter: bool) -> Seat {
        Seat { id, index: id as u8, voter, ..Default::default() }
    }

    fn at(id: Id, voter: bool, ready: bool, dead: bool) -> Standing {
        Standing { seat: seat(id, voter), leads: id == 0, ready, dead }
    }

    fn votes(p: Plan) -> Vec<(Id, bool)> {
        match p {
            Plan::Seats(s) => s.iter().map(|s| (s.id, s.voter)).collect(),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn seats_change_one_step_at_a_time() {
        let want = |ids: &[Id]| ids.iter().map(|i| seat(*i, false)).collect::<Vec<_>>();
        // O segundo entra, mas não vota: a queda dele não pode parar o primeiro.
        assert_eq!(votes(plan(0, &[at(0, true, true, false)], &want(&[0, 1]))), [(0, true), (1, false)]);
        assert_eq!(plan(0, &[at(0, true, true, false), at(1, false, true, false)], &want(&[0, 1])), Plan::Keep);
        // Com três, os dois ganham voto, um depois do outro.
        let mut now = [at(0, true, true, false), at(1, false, true, false), at(2, false, true, false)];
        assert_eq!(votes(plan(0, &now, &want(&[0, 1, 2]))), [(0, true), (1, true), (2, false)]);
        now[1].seat.voter = true;
        assert_eq!(votes(plan(0, &now, &want(&[0, 1, 2]))), [(0, true), (1, true), (2, true)]);
        // Quem ainda não tem a cópia espera.
        now[2].ready = false;
        assert_eq!(votes(plan(0, &now, &want(&[0, 1, 2]))), [(0, true), (1, false), (2, false)]);
        // Um morto dá a vez ao quarto; sem quarto, fica como está.
        let mut now = [at(0, true, true, false), at(1, true, false, true), at(2, true, true, false), at(3, false, true, false)];
        assert_eq!(votes(plan(0, &now, &want(&[0, 1, 2, 3])))[3], (3, true));
        now[3].seat.voter = true;
        assert_eq!(votes(plan(0, &now, &want(&[0, 1, 2, 3])))[1], (1, false));
        assert_eq!(plan(0, &now[..3], &want(&[0, 1, 2])), Plan::Keep);
        // Quem sai perde o voto antes do lugar; quem manda passa a vez primeiro.
        let now = [at(0, true, true, false), at(1, true, true, false), at(2, true, true, false)];
        assert_eq!(votes(plan(0, &now, &want(&[0, 1]))), [(0, true), (1, true), (2, false)]);
        assert_eq!(plan(0, &now, &want(&[1, 2])), Plan::StepDown);
        assert_eq!(votes(plan(0, &[at(0, true, true, false), at(2, false, true, false)], &want(&[0]))), [(0, true)]);
        // O único gerente não sai.
        assert_eq!(plan(0, &[at(0, true, true, false)], &want(&[])), Plan::Keep);
    }

    #[test]
    fn the_disk_survives_a_cut() {
        let root = std::env::temp_dir().join(format!("rd-gerentes-{}", rd_core::store::random_hex(6)));
        std::fs::create_dir_all(&root).unwrap();
        std::env::set_var("RUSTDOCK_KEY_DIR", root.join("chaves"));
        let op = |n: u64| Op { version: n, objects: [(format!("Secret\n\n{n}"), Some(json!({"senha": "girafa"})))].into(), book: None };
        let saved = Saved { term: 0, vote: None, base: (0, 0), seats: vec![seat(0, true)], state: World::default(), log: VecDeque::new() };
        let disk = Disk::found(&root, &root, &saved).unwrap();
        let mut inner = Inner { raft: Raft::new(0, saved, 0, 0), disk, broken: None };
        inner.raft.tick(1_000_000, 0);
        for n in 1..=3 {
            inner.raft.propose(op(n));
            inner.flush();
        }
        let file = log_file(&root, inner.disk.turn);
        let bytes = std::fs::read(&file).unwrap();
        let everything = [bytes.clone(), std::fs::read(root.join(COVER)).unwrap()].concat();
        assert!(!everything.windows(6).any(|w| w == b"girafa"), "segredo à mostra no disco");
        // A última linha pela metade some; as outras ficam.
        std::fs::write(&file, &bytes[..bytes.len() - 9]).unwrap();
        let (back, disk) = Disk::open(&root, &root).unwrap();
        assert_eq!((back.log.len(), back.term, back.vote, disk.bytes as usize), (3, 1, Some(0), std::fs::read(&file).unwrap().len()));
        // Um estrago no meio não passa despercebido.
        let mut bad = bytes.clone();
        bad[40] ^= 1;
        std::fs::write(&file, &bad).unwrap();
        assert!(Disk::open(&root, &root).is_err());
        // Um retrato novo leva tudo junto e começa outro arquivo.
        std::fs::write(&file, &bytes).unwrap();
        inner.raft.compact();
        inner.flush();
        assert!(inner.broken.is_none() && !file.exists());
        let (back, _) = Disk::open(&root, &root).unwrap();
        assert_eq!((back.log.len(), back.state.objects.len(), back.state.version, back.base.0), (0, 3, 3, 4));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
