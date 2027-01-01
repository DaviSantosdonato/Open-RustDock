//! O túnel entre os servidores: o que um pod manda para um pod de outro
//! servidor vai por UDP, com AES-256-GCM. A chave vem pela conversa em HTTPS
//! com o gerente, que também diz quem são os vizinhos.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
use ring::hmac;
use serde::{Deserialize, Serialize};

use super::net::Block;

/// O pacote de dentro. O que o túnel põe em volta cabe no que falta para 1500.
pub const MTU: u32 = 1420;
/// Versão, quem manda, sessão e número do pacote.
const HEAD: usize = 20;
const VERSION: u16 = 0x5201;
/// Quantos pacotes podem chegar fora de ordem.
const WINDOW: u64 = 2048;
/// De quanto em quanto tempo dizer que está aqui: abre caminho em roteadores.
const HELLO: Duration = Duration::from_secs(15);

/// Um vizinho, como o gerente o apresenta.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Peer {
    pub index: u8,
    /// Muda a cada vez que ele liga.
    pub session: u64,
    /// Vazio no gerente: cada um sabe por onde chega nele.
    pub address: Option<SocketAddr>,
}

struct Lock {
    key: LessSafeKey,
    session: u64,
}

impl Lock {
    /// Cada sessão de cada servidor tem uma chave só dela, e por isso o número
    /// do pacote nunca se repete com a mesma chave.
    fn new(secret: &[u8], index: u8, session: u64) -> Lock {
        let mark = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, secret), &[b"rustdock-tunel-1".as_slice(), &[index], &session.to_be_bytes()].concat());
        // Uma chave de 32 bytes sempre serve.
        let key = UnboundKey::new(&AES_256_GCM, mark.as_ref()).unwrap_or_else(|_| unreachable!());
        Lock { key: LessSafeKey::new(key), session }
    }
}

fn nonce(count: u64) -> Nonce {
    let mut all = [0; 12];
    all[4..].copy_from_slice(&count.to_be_bytes());
    Nonce::assume_unique_for_key(all)
}

/// Os pacotes já vistos: um repetido não entra duas vezes.
struct Seen {
    top: u64,
    bits: [u64; (WINDOW / 64) as usize],
}

impl Default for Seen {
    fn default() -> Seen {
        Seen { top: 0, bits: [0; (WINDOW / 64) as usize] }
    }
}

impl Seen {
    fn first_time(&mut self, n: u64) -> bool {
        if n + WINDOW <= self.top {
            return false;
        }
        if n > self.top {
            for gone in (self.top + 1..=n).take(WINDOW as usize) {
                self.bits[(gone / 64 % (WINDOW / 64)) as usize] &= !(1 << (gone % 64));
            }
            self.top = n;
        }
        let (word, bit) = (&mut self.bits[(n / 64 % (WINDOW / 64)) as usize], 1 << (n % 64));
        let new = *word & bit == 0;
        *word |= bit;
        new
    }
}

struct Near {
    lock: Lock,
    address: Option<SocketAddr>,
}

#[derive(Default)]
struct Table {
    own: Option<Lock>,
    near: HashMap<u8, Near>,
    /// Para saber o que mudou.
    made_of: (Vec<u8>, Vec<Peer>),
}

pub struct Mesh {
    /// A faixa de todos os pods e qual pedaço é deste servidor.
    span: Block,
    index: u8,
    session: u64,
    sent: AtomicU64,
    table: RwLock<Table>,
    socket: UdpSocket,
}

/// Origem e destino de um pacote IPv4.
fn ends(packet: &[u8]) -> Option<(Ipv4Addr, Ipv4Addr)> {
    let at = |i: usize| packet.get(i..i + 4).map(|b| Ipv4Addr::new(b[0], b[1], b[2], b[3]));
    (packet.len() >= 20 && packet[0] >> 4 == 4).then(|| at(12).zip(at(16)))?
}

/// Espera ter o que ler; de tempos em tempos volta, para ver se é hora de parar.
fn ready(fd: i32) -> bool {
    let mut one = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
    unsafe { libc::poll(&mut one, 1, 500) > 0 }
}

impl Mesh {
    pub fn open(span: Block, index: u8, port: u16) -> io::Result<Mesh> {
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port)).map_err(|e| io::Error::new(e.kind(), format!("a porta {port}/udp, do túnel entre os servidores, não abriu: {e}")))?;
        // Um caminho mais estreito no meio divide o pacote em vez de jogar fora.
        let split = libc::IP_PMTUDISC_DONT;
        unsafe { libc::setsockopt(socket.as_raw_fd(), libc::IPPROTO_IP, libc::IP_MTU_DISCOVER, (&split as *const libc::c_int).cast(), size_of::<libc::c_int>() as libc::socklen_t) };
        let session = u64::from_str_radix(&rd_core::store::random_hex(8), 16).unwrap_or(1).max(1);
        Ok(Mesh { span, index, session, sent: AtomicU64::new(0), table: RwLock::default(), socket })
    }

    pub fn session(&self) -> u64 {
        self.session
    }

    /// A chave e os vizinhos de agora.
    pub fn learn(&self, secret: &[u8], peers: &[Peer]) {
        let mut table = self.table.write().unwrap();
        if table.made_of.0 == secret && table.made_of.1 == peers {
            return;
        }
        let same_key = table.made_of.0 == secret;
        let mut old = std::mem::take(&mut table.near);
        for p in peers.iter().filter(|p| p.index != self.index && p.session != 0) {
            let near = match old.remove(&p.index).filter(|o| same_key && o.lock.session == p.session) {
                // Ele pode ter mudado de endereço e nós já sabermos.
                Some(known) => Near { address: known.address.or(p.address), ..known },
                None => Near { lock: Lock::new(secret, p.index, p.session), address: p.address },
            };
            table.near.insert(p.index, near);
        }
        if !same_key {
            table.own = Some(Lock::new(secret, self.index, self.session));
        }
        table.made_of = (secret.into(), peers.into());
    }

    fn seal(&self, table: &Table, packet: &[u8]) -> Option<Vec<u8>> {
        let count = self.sent.fetch_add(1, Ordering::Relaxed) + 1;
        let mut out = [&VERSION.to_be_bytes()[..], &[0, self.index], &self.session.to_be_bytes(), &count.to_be_bytes()].concat();
        let mut inside = packet.to_vec();
        table.own.as_ref()?.key.seal_in_place_append_tag(nonce(count), Aad::from(&out), &mut inside).ok()?;
        out.extend(inside);
        Some(out)
    }

    /// Abre o que chegou. Devolve quem mandou, o número e o pacote de dentro.
    fn unseal<'a>(&self, table: &Table, wire: &'a mut [u8]) -> Option<(u8, u64, &'a [u8])> {
        let (head, inside) = wire.split_at_mut_checked(HEAD)?;
        let word = |at: usize| u64::from_be_bytes(head[at..at + 8].try_into().unwrap_or_default());
        let (index, session, count) = (head[3], word(4), word(12));
        let near = table.near.get(&index).filter(|n| u16::from_be_bytes([head[0], head[1]]) == VERSION && head[2] == 0 && n.lock.session == session)?;
        let inside = near.lock.key.open_in_place(nonce(count), Aad::from(&*head), inside).ok()?;
        Some((index, count, inside))
    }

    fn hello(&self) {
        let table = self.table.read().unwrap();
        for near in table.near.values() {
            if let (Some(to), Some(wire)) = (near.address, self.seal(&table, &[])) {
                let _ = self.socket.send_to(&wire, to);
            }
        }
    }

    /// Dos nossos pods para os outros servidores.
    fn carry_out(&self, mut tunnel: &File, stop: &AtomicBool) {
        let (mut buffer, mut last) = ([0; 2048], None::<Instant>);
        while !stop.load(Ordering::SeqCst) {
            if last.is_none_or(|l| l.elapsed() > HELLO) {
                self.hello();
                last = Some(Instant::now());
            }
            if !ready(tunnel.as_raw_fd()) {
                continue;
            }
            let Ok(n) = tunnel.read(&mut buffer) else { continue };
            let Some((from, to)) = ends(&buffer[..n]) else { continue };
            // Ninguém daqui fala com o endereço de outro servidor.
            if self.span.piece_of(from) != Some(self.index) {
                continue;
            }
            let table = self.table.read().unwrap();
            let Some(there) = self.span.piece_of(to).and_then(|i| table.near.get(&i)).and_then(|n| n.address) else { continue };
            if let Some(wire) = self.seal(&table, &buffer[..n]) {
                let _ = self.socket.send_to(&wire, there);
            }
        }
    }

    /// Dos outros servidores para os nossos pods.
    fn carry_in(&self, mut tunnel: &File, stop: &AtomicBool) {
        let mut seen: HashMap<(u8, u64), Seen> = HashMap::new();
        let mut buffer = [0; 2048];
        while !stop.load(Ordering::SeqCst) {
            if !ready(self.socket.as_raw_fd()) {
                continue;
            }
            let Ok((n, from)) = self.socket.recv_from(&mut buffer) else { continue };
            let table = self.table.read().unwrap();
            let Some((index, count, inside)) = self.unseal(&table, &mut buffer[..n]) else { continue };
            let near = &table.near[&index];
            let moved = near.address != Some(from);
            let window = seen.entry((index, near.lock.session)).or_default();
            if !window.first_time(count) {
                continue;
            }
            let newest = window.top == count;
            if let Some((source, to)) = ends(inside) {
                // Cada servidor só fala pelos pods dele.
                if self.span.piece_of(source) == Some(index) && self.span.piece_of(to) == Some(self.index) {
                    let _ = tunnel.write(inside);
                }
            }
            drop(table);
            if moved && newest {
                if let Some(near) = self.table.write().unwrap().near.get_mut(&index) {
                    near.address = Some(from);
                }
            }
            if seen.len() > 1000 {
                let table = self.table.read().unwrap();
                seen.retain(|(i, s), _| table.near.get(i).is_some_and(|n| n.lock.session == *s));
            }
        }
    }

    /// Leva e traz até `stop`. O túnel some quando os dois lados param.
    pub fn run(self: &Arc<Self>, tunnel: File, stop: &Arc<AtomicBool>) {
        let tunnel = Arc::new(tunnel);
        let (me, tube, quit) = (self.clone(), tunnel.clone(), stop.clone());
        std::thread::spawn(move || me.carry_out(&tube, &quit));
        let (me, quit) = (self.clone(), stop.clone());
        std::thread::spawn(move || me.carry_in(&tunnel, &quit));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mesh(index: u8) -> Mesh {
        Mesh::open(Block::parse("10.244.0.0/16").unwrap(), index, 0).unwrap()
    }

    #[test]
    fn only_neighbors_open_it() {
        let (a, b, stranger) = (mesh(0), mesh(1), mesh(2));
        let peers: Vec<Peer> = [&a, &b].map(|m| Peer { index: m.index, session: m.session, address: None }).into();
        a.learn(b"chave", &peers);
        b.learn(b"chave", &peers);
        stranger.learn(b"outra", &peers);
        let wire = a.seal(&a.table.read().unwrap(), b"oi").unwrap();
        assert!(!wire.windows(2).any(|w| w == b"oi"));
        assert_eq!(b.unseal(&b.table.read().unwrap(), &mut wire.clone()), Some((0, 1, &b"oi"[..])));
        assert_eq!(stranger.unseal(&stranger.table.read().unwrap(), &mut wire.clone()), None);
        // Mexer em qualquer parte estraga, até no cabeçalho.
        for at in 0..wire.len() {
            let mut bad = wire.clone();
            bad[at] ^= 1;
            assert_eq!(b.unseal(&b.table.read().unwrap(), &mut bad), None, "{at}");
        }
        // Com a chave trocada, quem saiu não entra mais.
        b.learn(b"nova", &peers);
        assert_eq!(b.unseal(&b.table.read().unwrap(), &mut wire.clone()), None);
    }

    #[test]
    fn nothing_enters_twice() {
        let mut s = Seen::default();
        assert!(s.first_time(1) && !s.first_time(1) && s.first_time(3) && s.first_time(2) && !s.first_time(2));
        assert!(s.first_time(5000) && !s.first_time(3) && s.first_time(4999) && !s.first_time(5000) && !s.first_time(5000 - WINDOW));
        assert!(s.first_time(5001) && s.first_time(5000 - WINDOW + 64) && !s.first_time(5000 - WINDOW + 64));
    }

    #[test]
    fn who_the_packet_is_for() {
        let mut p = [0; 20];
        p[0] = 0x45;
        p[12..20].copy_from_slice(&[10, 244, 0, 5, 10, 244, 3, 9]);
        let (from, to) = ends(&p).unwrap();
        let span = Block::parse("10.244.0.0/16").unwrap();
        assert_eq!((span.piece_of(from), span.piece_of(to), span.piece_of([8, 8, 8, 8].into())), (Some(0), Some(3), None));
        assert_eq!(ends(&[0x60; 40]), None);
    }
}
