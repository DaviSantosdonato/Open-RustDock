//! O acesso do time: outras pessoas usando este motor, cada uma com a sua
//! chave e o seu papel. Quem atende fica em `serve/team.rs`, o que cada papel
//! pode em `serve/permit.rs` e o histórico em `team/record.rs`.

pub mod command;
pub mod company;
#[cfg(target_os = "linux")]
pub mod bridge;
#[cfg(target_os = "linux")]
pub mod keys;
pub mod login;
pub mod record;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{bail, ensure, Context, Result};
use clap::ValueEnum;
use rd_core::store::{locked, random_hex, write_atomic};
use rd_engine::Engine;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};

use crate::hub::{wait_for, State};

/// A porta de sempre do Docker com criptografia.
pub const PORT: u16 = 2376;
pub const DAYS: u32 = 365;
/// Para um build pedido por alguém do time. Diz também a equipe.
pub const GUEST: &str = "RUSTDOCK_GUEST";

pub fn as_guest(team: &str) -> String {
    format!("equipe:{team}")
}

/// A equipe de quem pediu, se não foi um administrador.
pub fn guest() -> Option<String> {
    let text = std::env::var(GUEST).ok().filter(|g| !g.is_empty())?;
    // Sem entender quem é, fica como quem não tem equipe.
    Some(text.strip_prefix("equipe:").unwrap_or_default().into())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// Vê contêineres, imagens e registros, sem mudar nada
    Leitor,
    /// Cria, liga, para e apaga contêineres, sem alcançar o resto do computador
    Operador,
    /// Faz tudo, como quem está na frente do computador
    Administrador,
}

impl Role {
    pub fn name(self) -> &'static str {
        match self {
            Role::Leitor => "leitor",
            Role::Operador => "operador",
            Role::Administrador => "administrador",
        }
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub on: bool,
    pub port: u16,
    /// Atende também quem está em outros computadores.
    pub open: bool,
    /// Outros nomes ou endereços por onde chegam aqui.
    pub names: Vec<String>,
    pub asked: String,
}

impl Config {
    /// Com os endereços da rede, mesmo que a porta do time esteja fechada.
    #[cfg(target_os = "linux")]
    pub fn open_too(self) -> Config {
        Config { open: true, ..self }
    }
}

impl Default for Config {
    fn default() -> Config {
        Config { on: false, port: PORT, open: false, names: Vec::new(), asked: String::new() }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct User {
    pub role: Role,
    /// Só vê o que é da equipe dele; vazio é o que não é de nenhuma.
    #[serde(default)]
    pub team: String,
    #[serde(default)]
    pub blocked: bool,
    pub created: String,
    /// O resumo da chave que vale. A chave mesmo só existe com a pessoa.
    pub key: String,
    /// O último dia da chave, como `2027-01-31`.
    pub until: String,
    /// A hora exata do fim, em segundos, para quem entrou pela empresa.
    #[serde(default)]
    pub ends: i64,
    /// Quem é a pessoa na empresa; vazio é quem foi criado aqui.
    #[serde(default)]
    pub company: String,
    /// O resumo da senha dele no Hub. Vazio é quem não entra lá.
    #[serde(default)]
    pub hub: String,
}

impl User {
    /// O acesso ainda vale? Na dúvida, não.
    fn stands(&self, team: &Team) -> bool {
        let now = chrono::Utc::now();
        let hired = self.company.is_empty() || team.company().is_some_and(|c| self.company.starts_with(&c.mark()));
        let late = self.ends > 0 && now.timestamp() >= self.ends;
        !self.blocked && now.format("%Y-%m-%d").to_string() <= self.until && !late && hired
    }
}

pub type Users = BTreeMap<String, User>;

/// Quem faz um pedido.
#[derive(Clone, Debug, PartialEq)]
pub struct Who {
    /// Vazio é este computador.
    pub name: String,
    pub role: Role,
    pub team: String,
    pub from: String,
}

impl Who {
    /// Quem já está neste computador, com os poderes do root.
    pub fn here(from: &str) -> Who {
        Who { name: String::new(), role: Role::Administrador, team: String::new(), from: from.into() }
    }
}

/// Escreve um arquivo que só o dono lê, em uma pasta só dele.
pub fn keep_secret(file: &Path, bytes: &[u8]) -> Result<()> {
    let dir = file.parent().context("arquivo sem pasta")?;
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        write_atomic(file, bytes)?;
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    write_atomic(file, bytes)?;
    Ok(())
}

/// O resumo que diz de quem é uma chave.
pub fn print(bytes: &[u8]) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(bytes))
}

pub fn good_name(name: &str) -> bool {
    (1..=40).contains(&name.len()) && name.starts_with(|c: char| c.is_ascii_alphanumeric()) && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

/// No WSL, quem traz os outros computadores até aqui é o aplicativo.
pub fn warn_inside_windows(root: &Path) {
    if !std::fs::read_to_string("/proc/version").is_ok_and(|v| v.to_ascii_lowercase().contains("microsoft")) {
        return;
    }
    if arrives(root) {
        println!("No Windows, deixe o aplicativo aberto. Se o Windows perguntar, permita o acesso em redes privadas.");
    } else {
        println!("Aviso: no Windows, os outros computadores só chegam com o aplicativo aberto, usando o motor dele.");
    }
}

/// O aplicativo do Windows está trazendo os outros computadores?
pub fn arrives(root: &Path) -> bool {
    #[cfg(target_os = "linux")]
    return !bridge::ips(root).is_empty();
    #[cfg(not(target_os = "linux"))]
    {
        let _ = root;
        false
    }
}

/// Vira pasta e nome de rede, e lá maiúsculas podem não fazer diferença.
fn good_team(name: &str) -> Result<()> {
    let good = name.is_empty() || good_name(name) && name.len() <= 30 && !name.bytes().any(|b| b.is_ascii_uppercase());
    ensure!(good, "nome de equipe inválido: {name} (use até 30 letras minúsculas sem acento, números, ponto, traço ou _)");
    Ok(())
}

pub struct Team {
    pub root: PathBuf,
}

impl Team {
    pub fn at(store: &Path) -> Team {
        Team { root: store.join("team") }
    }

    pub fn of(engine: &Engine) -> Team {
        Team::at(engine.store.root())
    }

    fn read<T: DeserializeOwned + Default>(&self, file: &str) -> Result<T> {
        let path = self.root.join(file);
        match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).with_context(|| format!("{} está estragado", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
            Err(e) => Err(e).with_context(|| format!("ler {}", path.display())),
        }
    }

    fn write(&self, file: &str, value: &impl Serialize) -> Result<()> {
        keep_secret(&self.root.join(file), &serde_json::to_vec_pretty(value)?)
    }

    pub fn config(&self) -> Config {
        self.read("config.json").unwrap_or_default()
    }

    pub fn state(&self) -> State {
        self.read("state.json").unwrap_or_default()
    }

    pub fn save_state(&self, state: &State) {
        // Quem nunca usou não ganha uma pasta por isso.
        if self.state() != *state && (self.root.join("config.json").exists() || state.state != "off") {
            let _ = self.write("state.json", state);
        }
    }

    pub fn users(&self) -> Result<Users> {
        self.read("users.json")
    }

    fn change<T>(&self, act: impl FnOnce(&mut Users) -> Result<T>) -> Result<T> {
        std::fs::create_dir_all(&self.root)?;
        let mut out = None;
        locked(&self.root.join("users.lock"), || {
            out = Some(self.users().and_then(|mut users| {
                let result = act(&mut users)?;
                self.write("users.json", &users)?;
                Ok(result)
            }));
            Ok(())
        })?;
        out.context("nada foi feito")?
    }

    /// De quem é esta chave, se ela ainda vale. Na dúvida, de ninguém.
    pub fn who(&self, key: &str, from: &str) -> Option<Who> {
        let (name, user) = self.users().ok()?.into_iter().find(|(_, u)| u.key == key)?;
        user.stands(self).then(|| Who { name, role: user.role, team: user.team, from: from.into() })
    }

    /// Quem entra no Hub com este nome e o resumo desta senha.
    pub fn at_hub(&self, name: &str, password: &str, from: &str) -> Option<Who> {
        let user = self.users().ok()?.remove(name)?;
        (!user.hub.is_empty() && user.hub == password && user.stands(self)).then(|| Who { name: name.into(), role: user.role, team: user.team, from: from.into() })
    }

    /// Uma senha nova para o Hub, no lugar da que houver. Só aparece agora:
    /// aqui fica o resumo. É sorteada e longa, então não dá para adivinhar.
    pub fn new_password(&self, name: &str) -> Result<String> {
        let password = format!("rdh_{}", random_hex(20));
        self.edit(name, |u| u.hub = print(password.as_bytes()))?;
        Ok(password)
    }

    /// Cria a pessoa, ou troca a chave de quem já existe, e deixa os arquivos
    /// dela em uma pasta nova dentro de `place`.
    fn give_key(&self, name: &str, new: Option<(Role, &str)>, days: u32, place: &Path) -> Result<PathBuf> {
        ensure!(good_name(name), "nome inválido: {name} (use até 40 letras sem acento, números, ponto, traço ou _)");
        ensure!((1..=3650).contains(&days), "a chave vale de 1 a 3650 dias");
        ensure!(place.is_dir(), "a pasta não existe: {}", place.display());
        let folder = place.join(format!("rustdock-{name}"));
        ensure!(!folder.exists(), "já existe {}; tire de lá ou escolha outra pasta", folder.display());
        let (key, until) = make_key(&self.root, name, days, &folder, &self.config())?;
        let done = self.change(|users| {
            match (users.get_mut(name), new) {
                (Some(_), Some(_)) => bail!("{name} já existe; para mudar o papel: rustdock team role {name} PAPEL"),
                (None, None) => bail!("{name} não existe; veja quem há com: rustdock team ls"),
                (Some(user), None) if !user.company.is_empty() => bail!("{name} entra pela empresa: a chave vem de lá"),
                (Some(user), None) => (user.key, user.until) = (key, until),
                (None, Some((role, team))) => {
                    let created = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
                    users.insert(name.into(), User { role, team: team.into(), blocked: false, created, key, until, ends: 0, company: String::new(), hub: String::new() });
                }
            }
            Ok(())
        });
        if done.is_err() {
            // Uma chave que não vale só confundiria.
            let _ = std::fs::remove_dir_all(&folder);
        }
        done.map(|()| folder)
    }

    pub fn add(&self, name: &str, role: Role, team: &str, days: u32, place: &Path) -> Result<PathBuf> {
        good_team(team)?;
        self.give_key(name, Some((role, team)), days, place)
    }

    pub fn renew(&self, name: &str, days: u32, place: &Path) -> Result<PathBuf> {
        self.give_key(name, None, days, place)
    }

    pub fn edit(&self, name: &str, act: impl FnOnce(&mut User)) -> Result<()> {
        self.change(|users| {
            act(users.get_mut(name).with_context(|| format!("{name} não existe; veja quem há com: rustdock team ls"))?);
            Ok(())
        })
    }

    /// Foi criada aqui? O papel de quem vem da empresa é o dos grupos de lá.
    fn own(&self, name: &str) -> Result<()> {
        let hired = self.users()?.get(name).is_some_and(|u| !u.company.is_empty());
        ensure!(!hired, "{name} entra pela empresa: o papel e a equipe vêm dos grupos de lá");
        Ok(())
    }

    pub fn set_role(&self, name: &str, role: Role) -> Result<()> {
        self.own(name)?;
        self.edit(name, |u| u.role = role)
    }

    /// Vazio tira a pessoa da equipe.
    pub fn group(&self, name: &str, team: &str) -> Result<()> {
        good_team(team)?;
        self.own(name)?;
        self.edit(name, |u| u.team = team.into())
    }

    pub fn remove(&self, name: &str) -> Result<()> {
        self.change(|users| users.remove(name).map(drop).with_context(|| format!("{name} não existe; veja quem há com: rustdock team ls")))
    }

    /// Quando cada um apareceu pela última vez.
    pub fn seen(&self) -> BTreeMap<String, String> {
        self.read("seen.json").unwrap_or_default()
    }

    pub fn note_seen(&self, name: &str) {
        let now = chrono::Utc::now();
        let mut seen = self.seen();
        let fresh = seen.get(name).and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok()).is_some_and(|t| (now.to_utc() - t.to_utc()).num_seconds() < 60);
        if !fresh {
            seen.insert(name.into(), now.to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
            let _ = self.write("seen.json", &seen);
        }
    }

    /// Por onde os outros computadores chegam.
    fn address(&self, config: &Config) -> String {
        #[cfg(target_os = "linux")]
        let host = keys::usual_address(&self.root, config);
        #[cfg(not(target_os = "linux"))]
        let host: Option<String> = None;
        format!("{}:{}", host.as_deref().unwrap_or("localhost"), config.port)
    }

    pub fn view(&self) -> Result<Value> {
        let (config, state, seen) = (self.config(), self.state(), self.seen());
        let now = match (config.on, state.alive()) {
            (false, _) => "off",
            (true, false) => "waiting",
            (true, true) if state.asked != config.asked => "starting",
            _ => state.state.as_str(),
        };
        let users: Vec<Value> = self.users()?.iter().map(|(name, u)| {
            json!({"name": name, "role": u.role, "team": u.team, "blocked": u.blocked, "until": u.until, "created": u.created, "company": !u.company.is_empty(), "hub": !u.hub.is_empty(), "seen": seen.get(name)})
        }).collect();
        Ok(json!({"state": now, "error": state.error, "port": config.port, "open": config.open, "address": self.address(&config), "bridge": arrives(&self.root), "users": users, "history": self.root.parent().map_or(0, record::mark)}))
    }
}

#[cfg(target_os = "linux")]
fn make_key(root: &Path, name: &str, days: u32, folder: &Path, config: &Config) -> Result<(String, String)> {
    keys::for_user(root, name, days, folder, config)
}

#[cfg(not(target_os = "linux"))]
fn make_key(_: &Path, _: &str, _: u32, _: &Path, _: &Config) -> Result<(String, String)> {
    rd_engine::runtime::ensure_supported()?;
    bail!("as chaves são feitas no Linux do motor")
}

/// O que muda ao ligar; nada fica como estava.
#[derive(Default)]
pub struct Wish {
    pub port: Option<u16>,
    pub open: Option<bool>,
    pub names: Vec<String>,
}

pub fn turn_on(engine: &Engine, wish: Wish) -> Result<Config> {
    rd_engine::runtime::ensure_supported()?;
    let team = Team::of(engine);
    let before = team.config();
    let names = if wish.names.is_empty() { before.names.clone() } else { wish.names };
    if let Some(bad) = names.iter().find(|n| n.is_empty() || !n.bytes().all(|b| b.is_ascii_alphanumeric() || b".-:".contains(&b))) {
        bail!("nome inválido: {bad} (use um nome como servidor.local ou um IP)");
    }
    let config = Config { on: true, port: wish.port.unwrap_or(before.port), open: wish.open.unwrap_or(before.open), names, asked: random_hex(8) };
    ensure!(config.port > 0, "0 não é uma porta");
    let state = team.state();
    if state.alive() && state.state == "on" && (Config { asked: before.asked.clone(), ..config.clone() }) == before {
        return Ok(before);
    }
    team.write("config.json", &config)?;
    #[cfg(target_os = "linux")]
    if !state.alive() {
        rd_engine::runtime::call_attendant(engine)?;
    }
    let now = wait_for(engine, || team.state(), &config.asked)?;
    if now.state == "error" {
        team.write("config.json", &Config { on: false, asked: random_hex(8), ..before })?;
        bail!("{}", now.error);
    }
    Ok(config)
}

pub fn turn_off(engine: &Engine) -> Result<()> {
    let team = Team::of(engine);
    let config = team.config();
    if config.on {
        let config = Config { on: false, asked: random_hex(8), ..config };
        team.write("config.json", &config)?;
        if team.state().alive() {
            wait_for(engine, || team.state(), &config.asked)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_valid_key_opens() {
        let root = std::env::temp_dir().join(format!("rd-team-{}", random_hex(6)));
        let team = Team::at(&root);
        let user = |key: &str, until: &str| User { role: Role::Operador, team: "loja".into(), blocked: false, created: String::new(), key: key.into(), until: until.into(), ends: 0, company: String::new(), hub: String::new() };
        team.change(|users| {
            users.insert("ana".into(), user("a", "2999-01-01"));
            users.insert("beto".into(), user("b", "2020-01-01"));
            Ok(())
        }).unwrap();
        assert_eq!(team.who("a", "x"), Some(Who { name: "ana".into(), role: Role::Operador, team: "loja".into(), from: "x".into() }));
        // Vencida, desconhecida, bloqueada e apagada.
        assert!(team.who("b", "").is_none() && team.who("", "").is_none());
        team.edit("ana", |u| u.blocked = true).unwrap();
        assert!(team.who("a", "").is_none());
        team.edit("ana", |u| u.blocked = false).unwrap();
        team.remove("ana").unwrap();
        assert!(team.who("a", "").is_none() && team.remove("ana").is_err());
        // A senha do Hub abre só o Hub, e só com o nome certo.
        team.change(|users| {
            users.insert("ana".into(), user("a", "2999-01-01"));
            Ok(())
        }).unwrap();
        assert!(team.at_hub("ana", "", "").is_none());
        let first = team.new_password("ana").unwrap();
        let second = print(team.new_password("ana").unwrap().as_bytes());
        assert!(team.at_hub("ana", &print(first.as_bytes()), "").is_none() && team.at_hub("beto", &second, "").is_none());
        assert!(team.at_hub("ana", &second, "").is_some() && team.who(&second, "").is_none());
        team.edit("ana", |u| u.blocked = true).unwrap();
        assert!(team.at_hub("ana", &second, "").is_none() && team.new_password("lia").is_err());
        team.remove("ana").unwrap();
        // Da empresa: cai na hora marcada e quando o login dela é desligado.
        let hired = |ends: i64| team.change(|users| {
            users.insert("lia".into(), User { ends, company: "https://e 7".into(), ..user("l", "2999-01-01") });
            Ok(())
        }).unwrap();
        hired(i64::MAX);
        assert!(team.who("l", "").is_none());
        team.set_company(Some(&company::Company { address: "https://e".into(), ..Default::default() })).unwrap();
        assert!(team.who("l", "").is_some() && team.set_role("lia", Role::Administrador).is_err());
        hired(1);
        assert!(team.who("l", "").is_none());
        // Um cadastro estragado não abre a porta para ninguém.
        std::fs::write(root.join("team").join("users.json"), "{").unwrap();
        assert!(team.who("b", "").is_none() && team.users().is_err());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn names() {
        assert!(good_name("ana.maria-2"));
        assert!(good_team("").is_ok() && good_team("loja-2").is_ok() && good_team("Loja").is_err() && good_team("../x").is_err());
        for bad in ["", "..", "-x", "a/b", "ana maria", "joão"] {
            assert!(!good_name(bad), "{bad}");
        }
    }
}
