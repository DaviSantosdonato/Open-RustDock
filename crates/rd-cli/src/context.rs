//! Contextos: os computadores que este `rustdock` sabe controlar. O padrão é
//! este aqui; os outros são alcançados por SSH.

use std::collections::BTreeMap;
use std::path::PathBuf;

use anyhow::{anyhow, bail, Context as _, Result};
use rd_core::auth::default_home;
use rd_core::store::write_atomic;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::args::ContextCmd;
use crate::output::{each, Table};
use crate::remote;

/// O nome de "este computador", como no Docker.
pub const HERE: &str = "default";

/// Outro computador, com o Open RustDock instalado.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Host {
    /// `ssh://usuário@computador:porta`
    pub address: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// Onde está o `rustdock` de lá, se não estiver no PATH.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
struct Book {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    current: Option<String>,
    #[serde(default)]
    contexts: BTreeMap<String, Host>,
}

fn path() -> PathBuf {
    default_home().join("contexts.json")
}

impl Book {
    fn load() -> Result<Book> {
        match std::fs::read(path()) {
            Ok(bytes) => serde_json::from_slice(&bytes).with_context(|| format!("ler {}", path().display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Book::default()),
            Err(e) => Err(e).with_context(|| format!("ler {}", path().display())),
        }
    }

    fn save(&self) -> Result<()> {
        Ok(write_atomic(&path(), &serde_json::to_vec_pretty(self)?)?)
    }

    fn get(&self, name: &str) -> Result<&Host> {
        self.contexts.get(name).ok_or_else(|| anyhow!("o contexto {name} não existe; veja os que há com: rustdock context ls"))
    }

    fn current(&self) -> &str {
        self.current.as_deref().unwrap_or(HERE)
    }
}

/// `usuário@computador` e a porta. O que vier daqui vira argumento do `ssh`,
/// por isso só passa o que é mesmo um endereço.
pub fn parts(address: &str) -> Result<(String, Option<u16>)> {
    let wrong = |why: &str| anyhow!("endereço inválido: {address} ({why})");
    let rest = address.strip_prefix("ssh://").ok_or_else(|| wrong("use ssh://usuário@computador"))?.trim_end_matches('/');
    if rest.contains('/') {
        return Err(wrong("depois do computador não vai mais nada"));
    }
    let (user, host) = rest.rsplit_once('@').map_or((None, rest), |(u, h)| (Some(u), h));
    if user.is_some_and(|u| u.contains(':')) {
        return Err(wrong("não escreva a senha aqui; o SSH pergunta, ou usa a sua chave"));
    }
    // Um IPv6 vem entre colchetes, por causa dos dois pontos.
    let (host, port) = match host.strip_prefix('[').and_then(|h| h.split_once(']')) {
        Some((host, port)) => (host, port.strip_prefix(':')),
        None => host.split_once(':').map_or((host, None), |(h, p)| (h, Some(p))),
    };
    let port = port.map(|p| p.parse::<u16>().ok().filter(|p| *p > 0).ok_or_else(|| wrong("a porta vai de 1 a 65535"))).transpose()?;
    let good = |t: &str, more: &str| !t.is_empty() && !t.starts_with('-') && t.chars().all(|c| c.is_alphanumeric() || "-_.".contains(c) || more.contains(c));
    if !good(host, ":%") || user.is_some_and(|u| !good(u, "\\+")) {
        return Err(wrong("use ssh://usuário@computador"));
    }
    Ok((user.map_or(host.to_string(), |u| format!("{u}@{host}")), port))
}

/// Para onde vai este comando. Nada é este computador.
pub fn choose(host: Option<String>, context: Option<String>) -> Result<Option<(String, Host)>> {
    let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    let host = host.or_else(|| if context.is_none() { var("RUSTDOCK_HOST") } else { None });
    if let Some(address) = host {
        parts(&address)?;
        return Ok(Some((address.clone(), Host { address, description: String::new(), program: None })));
    }
    let book = Book::load()?;
    let name = context.or_else(|| var("RUSTDOCK_CONTEXT")).unwrap_or_else(|| book.current().to_string());
    if name == HERE {
        return Ok(None);
    }
    let found = book.get(&name)?.clone();
    parts(&found.address)?;
    Ok(Some((name, found)))
}

fn checked_name(name: &str) -> Result<()> {
    let fits = |c: char| c.is_ascii_alphanumeric() || "-_.+".contains(c);
    if name == HERE {
        bail!("{HERE} é este computador; escolha outro nome");
    }
    if !name.starts_with(|c: char| c.is_ascii_alphanumeric()) || !name.chars().all(fits) {
        bail!("nome inválido: {name} (use letras sem acento, números, - _ . +)");
    }
    Ok(())
}

pub fn run(command: ContextCmd, given: Option<String>) -> Result<i32> {
    let mut book = Book::load()?;
    match command {
        ContextCmd::Create { name, host, docker, description, program } => {
            checked_name(&name)?;
            if book.contexts.contains_key(&name) {
                bail!("já existe um contexto chamado {name}; mude com: rustdock context update {name}");
            }
            let address = address(host, docker)?.ok_or_else(|| anyhow!("falta o endereço, como ssh://usuário@computador"))?;
            let new = Host { address, description: description.unwrap_or_default(), program };
            book.contexts.insert(name.clone(), new.clone());
            book.save()?;
            println!("{name}");
            check(&name, &new);
        }
        ContextCmd::Update { name, host, docker, description, program } => {
            let mut new = book.get(&name)?.clone();
            new.address = address(host, docker)?.unwrap_or(new.address);
            new.description = description.unwrap_or(new.description);
            new.program = program.or(new.program);
            book.contexts.insert(name.clone(), new.clone());
            book.save()?;
            println!("{name}");
            check(&name, &new);
        }
        ContextCmd::Use { name } => {
            if name != HERE {
                book.get(&name)?;
            }
            book.current = Some(name.clone()).filter(|n| n != HERE);
            book.save()?;
            println!("{name}");
            if name != HERE {
                eprintln!("agora os comandos valem em {}; para voltar: rustdock context use {HERE}", book.get(&name)?.address);
            }
        }
        ContextCmd::Show => println!("{}", choose(None, given)?.map_or(HERE.to_string(), |(name, _)| name)),
        ContextCmd::Ls { quiet } => {
            let current = choose(None, given)?.map_or(HERE.to_string(), |(name, _)| name);
            let here = Host { address: "-".into(), description: "Este computador".into(), program: None };
            let mut table = Table::new(["NOME", "DESCRIÇÃO", "ENDEREÇO"], &[]);
            for (name, host) in std::iter::once((&HERE.to_string(), &here)).chain(&book.contexts) {
                if quiet {
                    println!("{name}");
                }
                let mark = if *name == current { " *" } else { "" };
                table.row([format!("{name}{mark}"), host.description.clone(), host.address.clone()]);
            }
            if !quiet {
                table.print();
            }
        }
        ContextCmd::Inspect { names } => {
            let names = if names.is_empty() { vec![book.current().to_string()] } else { names };
            let one = |name: &String| -> Result<serde_json::Value> {
                let host = if name == HERE { None } else { Some(book.get(name)?) };
                Ok(json!({
                    "Name": name,
                    "Metadata": {"Description": host.map_or("Este computador", |h| &h.description)},
                    "Endpoints": {"docker": {"Host": host.map(|h| &h.address), "SkipTLSVerify": false}},
                    "Program": host.map(|h| h.program.as_deref().unwrap_or("rustdock")),
                }))
            };
            println!("{}", serde_json::to_string_pretty(&names.iter().map(one).collect::<Result<Vec<_>>>()?)?);
        }
        ContextCmd::Rm { names, force } => {
            return each(&names, |name| {
                book.get(name)?;
                if book.current() == name {
                    if !force {
                        bail!("{name} está em uso; troque antes com `rustdock context use {HERE}`, ou use -f");
                    }
                    book.current = None;
                }
                book.contexts.remove(name);
                book.save()?;
                Ok(name.to_string())
            });
        }
    }
    Ok(0)
}

/// O endereço, escrito direto ou como no Docker: `--docker host=ssh://...`.
fn address(host: Option<String>, docker: Option<String>) -> Result<Option<String>> {
    let docker = docker.map(|text| {
        let found = text.split(',').find_map(|p| p.trim().strip_prefix("host=").map(String::from));
        found.ok_or_else(|| anyhow!("em --docker falta host=, como em: --docker host=ssh://usuário@computador"))
    });
    let address = docker.transpose()?.or(host);
    if let Some(address) = &address {
        parts(address)?;
    }
    Ok(address)
}

/// Guardar já valeu; aqui só avisa se ainda não dá para usar.
fn check(name: &str, host: &Host) {
    match remote::version(host) {
        Ok(version) if version == env!("CARGO_PKG_VERSION") => eprintln!("{} respondeu, com o Open RustDock {version}", host.address),
        Ok(version) => eprintln!("aviso: em {} está o Open RustDock {version} e aqui o {}; atualize para os dois ficarem iguais", host.address, env!("CARGO_PKG_VERSION")),
        Err(e) => eprintln!("aviso: o contexto {name} ficou guardado, mas ainda não responde: {e:#}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_addresses() {
        let good = |t: &str| parts(t).map(|(h, p)| (h, p.unwrap_or(0))).unwrap();
        assert_eq!(good("ssh://ana@casa"), ("ana@casa".into(), 0));
        assert_eq!(good("ssh://ana@casa.local:2222/"), ("ana@casa.local".into(), 2222));
        assert_eq!(good("ssh://[fe80::1%eth0]:22"), ("fe80::1%eth0".into(), 22));
        assert_eq!(good("ssh://servidor"), ("servidor".into(), 0));
        for bad in ["casa", "tcp://casa:2375", "ssh://", "ssh://-oProxyCommand=x", "ssh://a@-x", "ssh://ana:senha@casa", "ssh://casa;ls", "ssh://casa:0", "ssh://casa/x", "ssh://a b@c"] {
            assert!(parts(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn names() {
        assert!(checked_name("casa-2").is_ok());
        for bad in ["default", "", "-x", "a b", "a/b"] {
            assert!(checked_name(bad).is_err(), "{bad}");
        }
    }
}
