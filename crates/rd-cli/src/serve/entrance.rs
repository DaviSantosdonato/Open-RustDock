//! Para quem chega na porta do time sem chave: só o login da empresa, e nada
//! mais. Cada conexão faz um pedido.

use std::collections::HashMap;
use std::io::Read;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde_json::{json, Value};

use super::http::{Conn, Request};
use super::{wrong, Wrong};
use crate::team::company::{ldap, oidc, Entry, Kind, Person};
use crate::team::{record, Role, Team, Who};

/// Mais que isto ninguém precisa mandar para entrar.
pub const MOST_BYTES: u64 = 16 * 1024;
const MEMORY: Duration = Duration::from_secs(5 * 60);

#[derive(Default)]
pub struct Entrance {
    /// Quantas vezes cada um tentou, e desde quando.
    tries: Mutex<HashMap<String, (u32, Instant)>>,
    /// Quem está com o código na mão.
    waiting: Mutex<HashMap<String, oidc::Waiting>>,
}

impl Entrance {
    /// Conta a tentativa antes de conferir: várias juntas não passam.
    fn allow(&self, key: String, most: u32) -> Result<()> {
        let mut tries = self.tries.lock().unwrap();
        tries.retain(|_, (_, since)| since.elapsed() < MEMORY);
        let (count, _) = tries.entry(key).or_insert((0, Instant::now()));
        *count += 1;
        if *count > most || tries.len() > 10_000 {
            return Err(wrong(429, "tentativas demais; espere cinco minutos"));
        }
        Ok(())
    }

    fn enter(&self, team: &Team, who: &mut Who, what: &str, body: &Value) -> Result<(u16, Value)> {
        let company = team.open_company()?.context("o login da empresa está desligado")?;
        let text = |name: &str| body[name].as_str().unwrap_or_default();
        let person = match (what, company.kind) {
            ("start", Kind::Ldap) => return Ok((200, json!({"kind": "ldap"}))),
            ("start", Kind::Oidc) => {
                self.allow(format!("código {}", who.from), 20)?;
                let (waiting, mut shown) = oidc::Provider::open(&company)?.start()?;
                let mut all = self.waiting.lock().unwrap();
                all.retain(|_, w| w.until > Instant::now());
                if all.len() >= 200 {
                    return Err(wrong(429, "há gente demais entrando agora; tente daqui a pouco"));
                }
                let id = rd_core::store::random_hex(32);
                all.insert(id.clone(), waiting);
                (shown["kind"], shown["id"]) = (json!("oidc"), json!(id));
                return Ok((200, shown));
            }
            ("wait", Kind::Oidc) => {
                // Sai da lista enquanto pergunta: a empresa pode demorar.
                let missing = || wrong(404, "o código venceu; comece de novo");
                let mut waiting = self.waiting.lock().unwrap().remove(text("id")).ok_or_else(missing)?;
                match waiting.poll()? {
                    oidc::Step::Done(person) => person,
                    oidc::Step::Wait(seconds) => {
                        self.waiting.lock().unwrap().insert(text("id").into(), waiting);
                        return Ok((202, json!({"wait": seconds})));
                    }
                }
            }
            ("password", Kind::Ldap) => {
                let name = text("user").trim();
                who.name = name.chars().filter(|c| !c.is_control()).take(40).collect();
                let pair = format!("{} {}", who.from, name.to_lowercase());
                self.allow(format!("todos {}", who.from), 30)?;
                self.allow(pair.clone(), 5)?;
                let person = ldap::enter(&company, name, text("password"))?.ok_or_else(|| wrong(401, "usuário ou senha incorretos"))?;
                self.tries.lock().unwrap().remove(&pair);
                person
            }
            _ => return Err(wrong(404, "o login da empresa mudou; comece de novo")),
        };
        self.welcome(team, who, &company, &person).map(|v| (200, v))
    }

    fn welcome(&self, team: &Team, who: &mut Who, company: &crate::team::company::Company, person: &Person) -> Result<Value> {
        who.name = person.name.chars().filter(|c| !c.is_control()).take(40).collect();
        let Entry { key, name, role, team: group } = team.enter(company, person).map_err(|e| wrong(403, e.to_string()))?;
        (who.name, who.role, who.team) = (name.clone(), role, group.clone());
        Ok(json!({"name": name, "role": role.name(), "team": group, "hours": company.hours, "ca": key.ca, "cert": key.cert, "key": key.key}))
    }

    pub fn attend(&self, root: &Path, team: &Team, stream: UnixStream, from: &str) {
        let mut who = Who { name: String::new(), role: Role::Leitor, team: String::new(), from: from.into() };
        let Ok(mut conn) = Conn::of(stream, who.clone()) else { return };
        let Ok(Some(request)) = conn.next_request() else { return };
        let result = self.answer(team, &mut who, &request, &mut conn);
        conn.keep = false;
        let (status, view) = result.unwrap_or_else(|e| {
            let why = crate::output::explain(&e);
            if who.name.is_empty() {
                who.name = "sem nome".into();
            }
            let known = e.downcast_ref::<Wrong>().map(|w| w.0);
            if known != Some(404) {
                record::write(root, &who, "entrar pela empresa", "", if known.is_some() { "negado" } else { "erro" }, &why);
            }
            // O que deu errado entre nós e a empresa só interessa a quem cuida daqui.
            let (status, text) = known.map_or((503, "não deu para entrar pela empresa agora; quem cuida do servidor vê o motivo em rustdock team history".into()), |s| (s, why));
            (status, json!({"message": text}))
        });
        if status == 200 && view["key"].is_string() {
            record::write(root, &who, "entrar pela empresa", "", "ok", "");
        }
        let _ = conn.reply(status, &[("Content-Type", "application/json"), ("Connection", "close"), ("Cache-Control", "no-store")], view.to_string().as_bytes());
    }

    fn answer(&self, team: &Team, who: &mut Who, r: &Request, c: &mut Conn) -> Result<(u16, Value)> {
        match (r.method.as_str(), r.path.as_str()) {
            ("GET", "/login") => Ok((200, json!({"ca": std::fs::read_to_string(team.root.join("ca.pem"))?}))),
            ("POST", "/login/start" | "/login/wait" | "/login/password") => {
                let mut bytes = Vec::new();
                c.take(MOST_BYTES).read_to_end(&mut bytes)?;
                let body = serde_json::from_slice(&bytes).map_err(|_| wrong(400, "pedido inválido"))?;
                self.enter(team, who, r.path.trim_start_matches("/login/"), &body)
            }
            _ => Err(wrong(404, "aqui só entra quem tem uma chave; para pedir uma: rustdock team login SERVIDOR")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stops_who_keeps_guessing() {
        let e = Entrance::default();
        for _ in 0..5 {
            e.allow("a ana".into(), 5).unwrap();
        }
        assert!(e.allow("a ana".into(), 5).is_err() && e.allow("b ana".into(), 5).is_ok());
    }
}
