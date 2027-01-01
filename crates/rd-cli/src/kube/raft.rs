//! Como os gerentes combinam o que vale (Raft). Só as contas: quem grava no
//! disco e quem manda as mensagens é o `council`.
//!
//! Uma mudança só vale quando a maioria a gravou, e quem não tem todas as que
//! valem não pode mandar. Por isso, com três gerentes, um pode cair.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};

/// Nunca se repete, nem quando alguém sai e volta.
pub type Id = u32;

/// De quanto em quanto tempo quem manda dá sinal, em milissegundos.
pub const BEAT: u64 = 500;
/// Sem ouvir a maioria por este tempo, quem manda para de mandar.
pub const LEASE: u64 = 2500;
/// E, antes deste, ninguém aceita outro no lugar: nunca há dois ao mesmo tempo.
pub const LOYAL: u64 = 3000;
/// Quantas mudanças vão em uma mensagem.
const BATCH: usize = 500;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Seat {
    pub id: Id,
    /// O número do servidor na rede dos pods.
    pub index: u8,
    pub name: String,
    /// Por onde os outros gerentes chegam nele: `10.0.0.5:6444`.
    pub address: String,
    /// Quem ainda está recebendo a cópia não vota.
    pub voter: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry<T> {
    pub term: u64,
    pub index: u64,
    pub data: Option<T>,
    /// Muda quem são os gerentes.
    pub seats: Option<Vec<Seat>>,
}

/// O que as mudanças, aplicadas em ordem, vão formando.
pub trait Machine<T> {
    fn apply(&mut self, change: &T);
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Message<T, M> {
    /// Posso mandar? Com `trial`, só sonda, sem mudar nada em ninguém.
    Ask { term: u64, last: (u64, u64), trial: bool, at: u64 },
    Vote { term: u64, yes: bool, trial: bool, at: u64 },
    Append { term: u64, before: (u64, u64), entries: Vec<Entry<T>>, commit: u64, at: u64 },
    /// Tudo de uma vez, para quem ficou muito atrás.
    Whole { term: u64, last: (u64, u64), seats: Vec<Seat>, state: M, at: u64 },
    /// `have`: até onde é igual; sem `ok`, um palpite de onde recomeçar.
    Got { term: u64, ok: bool, have: u64, at: u64 },
}

/// O que precisa estar no disco antes de qualquer mensagem sair.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Write<T> {
    Vote(u64, Option<Id>),
    Cut(u64),
    Add(Entry<T>),
    /// Tudo mudou: gravar o estado inteiro de novo.
    Whole,
}

struct Peer {
    next: u64,
    have: u64,
    /// A hora em que saiu a última mensagem que ele respondeu.
    heard: u64,
    sent: u64,
}

enum Role {
    Follower,
    Candidate { trial: bool, since: u64, yes: BTreeSet<Id>, asked: BTreeSet<Id> },
    Leader { peers: BTreeMap<Id, Peer>, first: u64 },
}

/// O que fica no disco.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Saved<T, M> {
    pub term: u64,
    pub vote: Option<Id>,
    pub base: (u64, u64),
    pub seats: Vec<Seat>,
    pub state: M,
    pub log: VecDeque<Entry<T>>,
}

impl<T: Clone, M> Saved<T, M> {
    /// Refaz o que foi gravado, na mesma ordem.
    pub fn redo(&mut self, write: Write<T>) {
        match write {
            Write::Vote(term, vote) => (self.term, self.vote) = (term, vote),
            Write::Cut(from) => self.log.retain(|e| e.index < from),
            Write::Add(e) if e.index > self.base.0 => self.log.push_back(e),
            Write::Add(_) | Write::Whole => {}
        }
    }
}

pub struct Raft<T, M> {
    me: Id,
    d: Saved<T, M>,
    commit: u64,
    role: Role,
    leader: Option<Id>,
    /// Até quando é fiel a quem ouviu por último.
    loyal: u64,
    /// Quando tenta mandar, se ninguém falar antes.
    patience: u64,
    writes: Vec<Write<T>>,
}

impl<T: Clone, M: Clone + Machine<T>> Raft<T, M> {
    /// `dice` é um número sorteado: cada um espera um tempo diferente.
    pub fn new(me: Id, saved: Saved<T, M>, now: u64, dice: u64) -> Self {
        let commit = saved.base.0;
        // Pode ter prometido algo logo antes de cair.
        Raft { me, d: saved, commit, role: Role::Follower, leader: None, loyal: now + LOYAL, patience: now + LOYAL + dice % LOYAL, writes: Vec::new() }
    }

    pub fn writes(&mut self) -> Vec<Write<T>> {
        std::mem::take(&mut self.writes)
    }

    pub fn saved(&self) -> &Saved<T, M> {
        &self.d
    }

    /// O que já vale.
    pub fn state(&self) -> &M {
        &self.d.state
    }

    pub fn term(&self) -> u64 {
        self.d.term
    }

    pub fn commit(&self) -> u64 {
        self.commit
    }

    pub fn leader(&self) -> Option<Id> {
        self.leader
    }

    pub fn log_len(&self) -> usize {
        self.d.log.len()
    }

    fn last(&self) -> (u64, u64) {
        self.d.log.back().map_or(self.d.base, |e| (e.index, e.term))
    }

    fn term_at(&self, index: u64) -> Option<u64> {
        if index == self.d.base.0 {
            return Some(self.d.base.1);
        }
        self.at(index).map(|e| e.term)
    }

    fn at(&self, index: u64) -> Option<&Entry<T>> {
        let first = self.d.log.front()?.index;
        self.d.log.get(usize::try_from(index.checked_sub(first)?).ok()?)
    }

    /// Quem são os gerentes. Vale assim que está escrito, mesmo antes de confirmado.
    pub fn seats(&self) -> &[Seat] {
        self.d.log.iter().rev().find_map(|e| e.seats.as_ref()).unwrap_or(&self.d.seats)
    }

    /// A última mudança de gerentes já foi confirmada?
    pub fn seats_settled(&self) -> bool {
        self.d.log.iter().rev().find(|e| e.seats.is_some()).is_none_or(|e| e.index <= self.commit)
    }

    fn voters(&self) -> Vec<Id> {
        self.seats().iter().filter(|s| s.voter).map(|s| s.id).collect()
    }

    fn most(&self, have: impl Fn(Id) -> bool) -> bool {
        let voters = self.voters();
        voters.iter().filter(|v| have(**v)).count() > voters.len() / 2
    }

    /// Até que hora é certo que ninguém mais manda.
    pub fn lease(&self) -> u64 {
        let Role::Leader { peers, .. } = &self.role else { return 0 };
        let voters = self.voters();
        let mut heard: Vec<u64> = voters.iter().map(|v| if *v == self.me { u64::MAX - LEASE } else { peers.get(v).map_or(0, |p| p.heard) }).collect();
        heard.sort_unstable_by(|a, b| b.cmp(a));
        heard.get(voters.len() / 2).map_or(0, |h| if *h == 0 { 0 } else { h + LEASE })
    }

    /// Manda e já conhece tudo o que valia antes: pode trabalhar.
    pub fn leading(&self, now: u64) -> bool {
        matches!(&self.role, Role::Leader { first, .. } if self.commit >= *first) && now < self.lease()
    }

    fn set_term(&mut self, term: u64, vote: Option<Id>) {
        (self.d.term, self.d.vote) = (term, vote);
        self.writes.push(Write::Vote(term, vote));
    }

    fn follow(&mut self, now: u64, dice: u64) {
        self.role = Role::Follower;
        self.leader = None;
        self.patience = now + LOYAL + dice % LOYAL;
    }

    /// Alguém está em um mandato mais novo.
    fn newer(&mut self, term: u64, now: u64, dice: u64) {
        if term > self.d.term {
            self.set_term(term, None);
            self.follow(now, dice);
        }
    }

    fn run(&mut self, trial: bool, now: u64, dice: u64) {
        if !trial {
            self.set_term(self.d.term + 1, Some(self.me));
        }
        self.leader = None;
        self.patience = now + LOYAL + dice % LOYAL;
        self.role = Role::Candidate { trial, since: now, yes: [self.me].into(), asked: BTreeSet::new() };
        self.count(now, dice);
    }

    fn count(&mut self, now: u64, dice: u64) {
        let Role::Candidate { trial, since, yes, .. } = &self.role else { return };
        if !self.most(|v| yes.contains(&v)) {
            return;
        }
        if *trial {
            return self.run(false, now, dice);
        }
        // Quem votou também prometeu esperar: a hora do pedido já conta.
        let (next, since, yes) = (self.last().0 + 1, *since, yes.clone());
        let peers = self.seats().iter().filter(|s| s.id != self.me).map(|s| (s.id, Peer { next, have: 0, heard: if yes.contains(&s.id) { since } else { 0 }, sent: 0 })).collect();
        self.role = Role::Leader { peers, first: next };
        self.leader = Some(self.me);
        // Uma mudança vazia: confirmá-la confirma tudo o que veio antes.
        self.add(None, None);
    }

    fn add(&mut self, data: Option<T>, seats: Option<Vec<Seat>>) -> u64 {
        let entry = Entry { term: self.d.term, index: self.last().0 + 1, data, seats };
        let index = entry.index;
        self.writes.push(Write::Add(entry.clone()));
        self.d.log.push_back(entry);
        self.confirm();
        index
    }

    /// Avança até onde a maioria já gravou.
    fn confirm(&mut self) {
        let Role::Leader { peers, .. } = &self.role else { return };
        let mut index = self.last().0;
        // Só conta as deste mandato; as de antes vão junto.
        while index > self.commit && self.term_at(index) == Some(self.d.term) {
            if self.most(|v| v == self.me || peers.get(&v).is_some_and(|p| p.have >= index)) {
                return self.apply_to(index);
            }
            index -= 1;
        }
    }

    fn apply_to(&mut self, index: u64) {
        while self.commit < index {
            let Some(data) = self.at(self.commit + 1).map(|e| e.data.clone()) else { return };
            if let Some(data) = data {
                self.d.state.apply(&data);
            }
            self.commit += 1;
        }
    }

    /// Pede uma mudança. `None`: não é este quem manda.
    pub fn propose(&mut self, data: T) -> Option<u64> {
        matches!(self.role, Role::Leader { .. }).then(|| self.add(Some(data), None))
    }

    /// Muda os gerentes, um de cada vez e só depois da mudança anterior.
    pub fn reseat(&mut self, seats: Vec<Seat>) -> bool {
        let Role::Leader { first, .. } = &self.role else { return false };
        let (old, new): (BTreeSet<Id>, BTreeSet<Id>) = (self.voters().into_iter().collect(), seats.iter().filter(|s| s.voter).map(|s| s.id).collect());
        if self.commit < *first || !self.seats_settled() || old.symmetric_difference(&new).count() > 1 || !new.contains(&self.me) {
            return false;
        }
        let next = self.last().0 + 1;
        if let Role::Leader { peers, .. } = &mut self.role {
            peers.retain(|id, _| seats.iter().any(|s| s.id == *id));
            for s in seats.iter().filter(|s| s.id != self.me) {
                peers.entry(s.id).or_insert(Peer { next, have: 0, heard: 0, sent: 0 });
            }
        }
        self.add(None, Some(seats));
        true
    }

    /// Este já tem a cópia de tudo?
    pub fn caught_up(&self, id: Id) -> bool {
        matches!(&self.role, Role::Leader { peers, .. } if peers.get(&id).is_some_and(|p| p.have >= self.commit && p.have > 0))
    }

    /// O tempo passou.
    pub fn tick(&mut self, now: u64, dice: u64) {
        match self.role {
            Role::Leader { .. } if now >= self.lease() => self.follow(now, dice),
            Role::Leader { .. } => {}
            _ if now >= self.patience && self.voters().contains(&self.me) => self.run(true, now, dice),
            _ => {}
        }
    }

    /// O que há para dizer a este agora.
    pub fn next_for(&mut self, to: Id, now: u64) -> Option<Message<T, M>> {
        let (last, term, commit, base) = (self.last(), self.d.term, self.commit, self.d.base);
        let votes = self.voters().contains(&to);
        match &mut self.role {
            Role::Follower => None,
            Role::Candidate { trial, since, asked, .. } => (votes && asked.insert(to)).then(|| Message::Ask { term: if *trial { term + 1 } else { term }, last, trial: *trial, at: *since }),
            Role::Leader { peers, .. } => {
                let p = peers.get_mut(&to)?;
                if p.next > last.0 && p.have > 0 && now < p.sent + BEAT {
                    return None;
                }
                p.sent = now;
                let next = p.next;
                if next <= base.0 {
                    // O estado já aplicado serve em qualquer ponto confirmado.
                    let seats = self.d.log.iter().rev().filter(|e| e.index <= commit).find_map(|e| e.seats.as_ref()).unwrap_or(&self.d.seats).clone();
                    return Some(Message::Whole { term, last: (commit, self.term_at(commit)?), seats, state: self.d.state.clone(), at: now });
                }
                let skip = (next - base.0 - 1) as usize;
                let entries = self.d.log.iter().skip(skip).take(BATCH).cloned().collect();
                Some(Message::Append { term, before: (next - 1, self.term_at(next - 1)?), entries, commit, at: now })
            }
        }
    }

    /// Chegou uma mensagem. Devolve a resposta, se ela pede uma.
    pub fn hear(&mut self, from: Id, message: Message<T, M>, now: u64, dice: u64) -> Option<Message<T, M>> {
        match message {
            Message::Ask { term, last, trial, at } => {
                let fresh = { let mine = self.last(); (last.1, last.0) >= (mine.1, mine.0) };
                // Quem ainda ouve um gerente, ou é ele, não ajuda a trocar.
                let free = now >= self.loyal && !(matches!(self.role, Role::Leader { .. }) && now < self.lease());
                if !free || trial {
                    return Some(Message::Vote { term: self.d.term.max(if free { term } else { 0 }), yes: free && fresh && term > self.d.term, trial, at });
                }
                self.newer(term, now, dice);
                let yes = fresh && term == self.d.term && self.d.vote.is_none_or(|v| v == from);
                if yes {
                    if self.d.vote.is_none() {
                        self.set_term(term, Some(from));
                    }
                    self.loyal = now + LOYAL;
                    self.patience = now + LOYAL + dice % LOYAL;
                }
                Some(Message::Vote { term: self.d.term, yes, trial, at })
            }
            Message::Vote { term, yes, trial, at } => {
                if !yes {
                    if !trial {
                        self.newer(term, now, dice);
                    }
                    return None;
                }
                let wanted = if trial { self.d.term + 1 } else { self.d.term };
                if let Role::Candidate { trial: t, since, yes: all, .. } = &mut self.role {
                    if *t == trial && *since == at && term == wanted {
                        all.insert(from);
                        self.count(now, dice);
                    }
                }
                None
            }
            Message::Append { term, before, entries, commit, at } => {
                if term < self.d.term {
                    return Some(Message::Got { term: self.d.term, ok: false, have: 0, at });
                }
                self.obey(from, term, now, dice);
                let reach = before.0 + entries.len() as u64;
                if before.0 > self.d.base.0 && self.term_at(before.0) != Some(before.1) {
                    let hint = self.last().0.min(before.0 - 1).max(self.commit);
                    return Some(Message::Got { term, ok: false, have: hint, at });
                }
                for e in entries.into_iter().filter(|e| e.index > self.commit) {
                    match self.term_at(e.index) {
                        Some(t) if t == e.term => continue,
                        Some(_) => {
                            self.writes.push(Write::Cut(e.index));
                            self.d.log.retain(|o| o.index < e.index);
                        }
                        None if e.index != self.last().0 + 1 => break,
                        None => {}
                    }
                    self.writes.push(Write::Add(e.clone()));
                    self.d.log.push_back(e);
                }
                let have = reach.min(self.last().0).max(self.commit);
                self.apply_to(commit.min(have));
                Some(Message::Got { term, ok: true, have, at })
            }
            Message::Whole { term, last, seats, state, at } => {
                if term < self.d.term {
                    return Some(Message::Got { term: self.d.term, ok: false, have: 0, at });
                }
                self.obey(from, term, now, dice);
                if last.0 > self.commit {
                    let keep = self.term_at(last.0) == Some(last.1);
                    self.d.log.retain(|e| keep && e.index > last.0);
                    (self.d.base, self.d.seats, self.d.state, self.commit) = (last, seats, state, last.0);
                    self.writes.push(Write::Whole);
                }
                Some(Message::Got { term, ok: true, have: self.commit, at })
            }
            Message::Got { term, ok, have, at } => {
                if term > self.d.term {
                    self.newer(term, now, dice);
                    return None;
                }
                let last = self.last().0;
                let Role::Leader { peers, .. } = &mut self.role else { return None };
                let p = peers.get_mut(&from).filter(|_| term == self.d.term)?;
                p.heard = p.heard.max(at);
                if ok {
                    p.have = p.have.max(have.min(last));
                    p.next = p.have + 1;
                    self.confirm();
                } else {
                    p.next = (have + 1).min(p.next.saturating_sub(1)).max(p.have + 1);
                    p.sent = 0;
                }
                None
            }
        }
    }

    fn obey(&mut self, from: Id, term: u64, now: u64, dice: u64) {
        self.newer(term, now, dice);
        self.role = Role::Follower;
        self.leader = Some(from);
        self.loyal = now + LOYAL;
        self.patience = now + LOYAL + dice % LOYAL;
    }

    /// Junta o que já vale em um estado só e esquece os passos.
    pub fn compact(&mut self) {
        let Some(term) = self.term_at(self.commit).filter(|_| self.commit > self.d.base.0) else { return };
        if let Some(seats) = self.d.log.iter().rev().filter(|e| e.index <= self.commit).find_map(|e| e.seats.clone()) {
            self.d.seats = seats;
        }
        let commit = self.commit;
        self.d.log.retain(|e| e.index > commit);
        self.d.base = (commit, term);
        self.writes.push(Write::Whole);
    }

    /// Alguém que responde ainda está recebendo o que já vale: esquecer os
    /// passos agora o obrigaria a receber tudo de novo.
    pub fn lagging(&self, now: u64) -> bool {
        matches!(&self.role, Role::Leader { peers, .. } if peers.values().any(|p| p.have < self.commit && now < p.heard + LOYAL))
    }

    /// Dá tudo por certo: só para ler o que ficou guardado, com todos parados.
    pub fn settle_all(&mut self) {
        self.apply_to(self.last().0);
    }

    /// Quando este respondeu pela última vez.
    pub fn heard(&self, id: Id) -> u64 {
        match &self.role {
            Role::Leader { peers, .. } => peers.get(&id).map_or(0, |p| p.heard),
            _ => 0,
        }
    }

    /// Deixa de mandar e dá tempo para outro assumir.
    pub fn resign(&mut self, now: u64) {
        if matches!(self.role, Role::Leader { .. }) {
            self.follow(now, 0);
            self.patience = now + 5 * LOYAL;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::rngs::StdRng;
    use rand::{Rng, SeedableRng};

    #[derive(Clone, Debug, Default, PartialEq)]
    struct Sum(Vec<u32>);
    impl Machine<u32> for Sum {
        fn apply(&mut self, n: &u32) {
            self.0.push(*n);
        }
    }

    fn seat(id: Id, voter: bool) -> Seat {
        Seat { id, voter, ..Default::default() }
    }

    fn fresh(seats: Vec<Seat>) -> Saved<u32, Sum> {
        Saved { term: 0, vote: None, base: (0, 0), seats, state: Sum::default(), log: VecDeque::new() }
    }

    struct Node {
        up: Option<Raft<u32, Sum>>,
        disk: Saved<u32, Sum>,
    }

    impl Node {
        /// Grava como o `council`: os passos, ou tudo quando pedem.
        fn store(&mut self) {
            let Some(r) = &mut self.up else { return };
            let all = r.writes();
            if all.iter().any(|w| matches!(w, Write::Whole)) {
                r.compact();
                r.writes();
                self.disk = r.saved().clone();
            } else {
                all.into_iter().for_each(|w| self.disk.redo(w));
            }
        }
    }

    /// Um cluster de mentira, com uma rede que atrasa, perde, repete e corta.
    fn storm(seed: u64) -> (usize, usize) {
        let mut rng = StdRng::seed_from_u64(seed);
        let all: Vec<Id> = (0..rng.gen_range(3..=5)).collect();
        // Começa com um só, e os outros entram pelo caminho.
        let mut nodes: Vec<Node> = all.iter().map(|id| Node { up: None, disk: fresh(if *id == 0 { vec![seat(0, true)] } else { vec![] }) }).collect();
        // E já tinha algo guardado, que os outros precisam receber.
        (nodes[0].disk.base, nodes[0].disk.state) = ((1, 0), Sum(vec![0]));
        let mut wire: Vec<(u64, Id, Id, Message<u32, Sum>)> = Vec::new();
        let (mut truth, mut given, mut counter, mut terms, mut cut): (Vec<u32>, Vec<(usize, u32)>, u32, BTreeMap<u64, Id>, BTreeSet<Id>) = (vec![0], vec![], 0, BTreeMap::new(), BTreeSet::new());
        let (mut now, mut elections) = (0u64, 0);
        for step in 0..14_000u32 {
            now += rng.gen_range(1..30);
            // No fim, a rede sara e todos voltam.
            let calm = step > 12_000;
            for id in &all {
                let n = &mut nodes[*id as usize];
                if n.up.is_none() && (calm || rng.gen_ratio(1, 60)) {
                    // O relógio não para: quem volta não sabe o que prometeu.
                    n.up = Some(Raft::new(*id, n.disk.clone(), now, rng.gen()));
                } else if !calm && rng.gen_ratio(1, 1500) {
                    n.up = None;
                }
            }
            if calm {
                cut.clear();
            } else if rng.gen_ratio(1, 250) {
                cut = all.iter().copied().filter(|_| rng.gen_bool(0.3)).collect();
            }
            for id in &all {
                let n = &mut nodes[*id as usize];
                let Some(r) = &mut n.up else { continue };
                r.tick(now, rng.gen());
                if matches!(r.role, Role::Leader { .. }) {
                    if let Some(other) = terms.insert(r.term(), *id) {
                        assert_eq!(other, *id, "dois no mesmo mandato, semente {seed}");
                    } else {
                        elections += 1;
                    }
                    if !calm && rng.gen_ratio(1, 3000) {
                        r.resign(now);
                    }
                    if rng.gen_ratio(1, 5) {
                        counter += 1;
                        r.propose(counter);
                    }
                    // Entram, viram votantes e saem, um de cada vez.
                    if rng.gen_ratio(1, 40) {
                        let mut seats = r.seats().to_vec();
                        let other = all[rng.gen_range(0..all.len())];
                        match seats.iter().position(|s| s.id == other) {
                            _ if other == *id => {}
                            None => seats.push(seat(other, false)),
                            Some(i) if !seats[i].voter && r.caught_up(other) => seats[i].voter = true,
                            Some(i) if seats.len() > 3 && rng.gen_ratio(1, 4) => drop(seats.remove(i)),
                            _ => {}
                        }
                        if seats != r.seats() {
                            r.reseat(seats);
                        }
                    }
                }
                if rng.gen_ratio(1, 300) {
                    r.compact();
                }
                for to in all.iter().filter(|t| *t != id) {
                    if let Some(m) = r.next_for(*to, now) {
                        wire.push((now + rng.gen_range(1..if calm { 40 } else { 900 }), *id, *to, m));
                    }
                }
                n.store();
            }
            let (due, later): (Vec<_>, Vec<_>) = std::mem::take(&mut wire).into_iter().partition(|w| w.0 <= now);
            wire = later;
            for (_, from, to, m) in due {
                if !calm && (rng.gen_ratio(1, 12) || cut.contains(&from) != cut.contains(&to)) {
                    continue;
                }
                for _ in 0..if rng.gen_ratio(1, 30) { 2 } else { 1 } {
                    let n = &mut nodes[to as usize];
                    let Some(r) = &mut n.up else { continue };
                    let answer = r.hear(from, m.clone(), now, rng.gen());
                    n.store();
                    if let Some(a) = answer {
                        wire.push((now + rng.gen_range(1..if calm { 40 } else { 500 }), to, from, a));
                    }
                }
            }
            // Todos contam a mesma história, e o que foi confirmado não some.
            for n in &nodes {
                let Some(r) = &n.up else { continue };
                let mine = &r.state().0;
                let both = mine.len().min(truth.len());
                assert_eq!(mine[..both], truth[..both], "histórias diferentes, semente {seed}");
                if mine.len() > both {
                    truth.extend_from_slice(&mine[both..]);
                }
            }
            let leading: Vec<&Raft<u32, Sum>> = nodes.iter().filter_map(|n| n.up.as_ref()).filter(|r| r.leading(now)).collect();
            assert!(leading.len() <= 1, "dois mandando ao mesmo tempo, semente {seed}");
            if let Some(r) = leading.first() {
                // Quem manda sabe de tudo o que já valia.
                assert_eq!(r.state().0.len(), truth.len(), "quem manda não sabe de tudo, semente {seed}");
                given.extend(truth.last().map(|n| (truth.len(), *n)));
            }
        }
        assert!(given.iter().all(|(at, n)| truth[*at - 1] == *n), "sumiu algo confirmado, semente {seed}");
        let end: Vec<&Raft<u32, Sum>> = nodes.iter().filter_map(|n| n.up.as_ref()).filter(|r| r.leading(now)).collect();
        assert_eq!(end.len(), 1, "com a rede boa, alguém precisa mandar, semente {seed}");
        for s in end[0].seats() {
            assert!(truth.len() - nodes[s.id as usize].up.as_ref().unwrap().state().0.len() < 60, "o {} ficou para trás, semente {seed}", s.id);
        }
        (truth.len(), elections)
    }

    #[test]
    fn survives_the_storm() {
        let from = std::env::var("RAFT_SEED").ok().and_then(|s| s.parse().ok()).unwrap_or(0);
        let many = std::env::var("RAFT_MANY").ok().and_then(|s| s.parse().ok()).unwrap_or(12u64);
        let (done, elections) = (from..from + many).map(storm).fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
        // A tempestade precisa mesmo ter derrubado quem manda.
        assert!(done > 200 * many as usize && elections > 4 * many as usize, "{done} mudanças, {elections} eleições");
    }

    #[test]
    fn whoever_comes_back_waits_before_voting() {
        let three = || fresh((0..3).map(|i| seat(i, true)).collect());
        let mut r = Raft::new(1, three(), 0, 7);
        r.hear(0, Message::Append { term: 1, before: (0, 0), entries: vec![], commit: 0, at: 9000 }, 9000, 7);
        // Caiu e voltou: pode ter acabado de prometer esperar pelo 0.
        let mut r = Raft::new(1, r.saved().clone(), 9100, 7);
        let ask = |trial| Message::Ask { term: 2, last: (0, 0), trial, at: 1 };
        for trial in [true, false] {
            assert!(matches!(r.hear(2, ask(trial), 9200, 7), Some(Message::Vote { yes: false, .. })));
        }
        assert!(matches!(r.hear(2, ask(false), 9100 + LOYAL, 7), Some(Message::Vote { yes: true, .. })));
    }

    #[test]
    fn an_old_change_is_only_settled_by_a_new_one() {
        let mut saved = fresh((0..3).map(|i| seat(i, true)).collect());
        saved.term = 2;
        saved.log.push_back(Entry { term: 1, index: 1, data: Some(4), seats: None });
        let (mut r, now) = (Raft::new(0, saved, 0, 0), LOYAL);
        r.tick(now, 0);
        for trial in [true, false] {
            r.hear(1, Message::Vote { term: 3, yes: true, trial, at: now }, now, 0);
        }
        // Estar na maioria não basta: outro, de mandato maior, ainda poderia apagá-la.
        r.hear(1, Message::Got { term: 3, ok: true, have: 1, at: now }, now, 0);
        assert_eq!((r.term(), r.commit(), r.leading(now)), (3, 0, false));
        r.hear(1, Message::Got { term: 3, ok: true, have: 2, at: now }, now, 0);
        assert_eq!((r.commit(), r.state().0.as_slice(), r.leading(now)), (2, &[4][..], true));
    }

    #[test]
    fn alone_it_rules_at_once_and_keeps_ruling() {
        let mut r = Raft::new(0, fresh(vec![seat(0, true)]), 0, 7);
        r.tick(LOYAL * 2, 7);
        assert!(r.leading(LOYAL * 2) && r.leading(u64::MAX / 4));
        r.propose(5);
        assert_eq!(r.state().0, [5]);
        // Dois de uma vez, ou tirar quem manda, não pode.
        assert!(!r.reseat(vec![seat(0, true), seat(1, true), seat(2, true)]) && !r.reseat(vec![seat(1, true)]));
        assert!(r.reseat(vec![seat(0, true), seat(1, true)]));
        // Agora são dois: sozinho, nada mais é confirmado.
        r.propose(6);
        assert_eq!((r.state().0.len(), r.leading(LOYAL * 2)), (1, false));
    }
}
