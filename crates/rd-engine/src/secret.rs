//! Segredos: senhas e chaves que o contêiner lê em um arquivo. No disco ficam
//! no cofre; no contêiner, só na memória.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::str::FromStr;

use rd_core::error::{Error, Result};
use rd_core::store::{locked, random_hex};
use rd_core::vault::{write_private, Vault};
use serde::{Deserialize, Serialize};

use crate::util::{clean_container_path, now_rfc3339, valid_name};
use crate::Engine;

/// O mesmo limite do Docker.
const BIGGEST: usize = 500 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Secret {
    pub id: String,
    pub name: String,
    pub created: String,
    pub updated: String,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    sealed: String,
}

/// Um segredo dentro de um contêiner.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct SecretUse {
    /// Escolhido na criação: outro segredo com o mesmo nome não entra no lugar.
    pub id: String,
    pub name: String,
    pub target: String,
    pub uid: u32,
    pub gid: u32,
    pub mode: u32,
}

impl SecretUse {
    pub fn new(name: &str) -> SecretUse {
        SecretUse { name: name.into(), target: format!("/run/secrets/{name}"), mode: 0o444, ..Default::default() }
    }

    /// Sem barra na frente, fica em `/run/secrets`.
    pub fn at(mut self, target: &str) -> Result<SecretUse> {
        let path = if target.starts_with('/') { target.to_string() } else { format!("/run/secrets/{target}") };
        self.target = clean_container_path(&path).filter(|p| p != "/").ok_or_else(|| Error::other(format!("destino inválido para o segredo: {target}")))?;
        Ok(self)
    }
}

impl FromStr for SecretUse {
    type Err = Error;

    /// `NOME` ou `source=NOME,target=ARQUIVO,uid=0,gid=0,mode=0400`.
    fn from_str(text: &str) -> Result<SecretUse> {
        let wrong = |why: String| Error::other(format!("--secret {text}: {why}"));
        let fields: Vec<(&str, &str)> = text.split(',').enumerate().map(|(i, f)| f.split_once('=').unwrap_or(if i == 0 { ("source", f) } else { (f, "") })).collect();
        let name = fields.iter().find(|(k, _)| matches!(*k, "source" | "src")).map(|(_, v)| *v).ok_or_else(|| wrong("falta o nome do segredo".into()))?;
        let mut out = SecretUse::new(name);
        for (key, value) in fields {
            let number = || value.parse().map_err(|_| wrong(format!("{key}={value} não é um número")));
            match key {
                "source" | "src" => {}
                "target" | "dst" | "destination" => out = out.at(value)?,
                "uid" => out.uid = number()?,
                "gid" => out.gid = number()?,
                "mode" => out.mode = u32::from_str_radix(value, 8).ok().filter(|m| *m <= 0o777).ok_or_else(|| wrong(format!("{value} não é uma permissão como 0400")))?,
                other => return Err(wrong(format!("não conheço {other}; use source, target, uid, gid ou mode"))),
            }
        }
        Ok(out)
    }
}

impl Engine {
    fn secrets_dir(&self) -> PathBuf {
        self.store.root().join("segredos")
    }

    fn every_secret(&self) -> Vec<Secret> {
        let files = fs::read_dir(self.secrets_dir()).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "json"));
        let mut all: Vec<Secret> = files.filter_map(|p| serde_json::from_slice(&fs::read(p).ok()?).ok()).collect();
        all.sort_by(|a, b| a.name.cmp(&b.name));
        all
    }

    pub fn list_secrets(&self) -> Vec<Secret> {
        self.every_secret().into_iter().filter(|s| self.sees(&s.labels)).collect()
    }

    /// Pelo nome, ou pelo começo do ID.
    pub fn get_secret(&self, key: &str) -> Result<Secret> {
        let mut all = self.list_secrets();
        let at = all.iter().position(|s| s.name == key).or_else(|| {
            let mut found = all.iter().enumerate().filter(|(_, s)| key.len() >= 4 && s.id.starts_with(key));
            found.next().filter(|_| found.next().is_none()).map(|(i, _)| i)
        });
        at.map(|i| all.swap_remove(i)).ok_or_else(|| Error::other(format!("o segredo não existe: {key}")))
    }

    fn save_secret(&self, secret: &Secret) -> Result<()> {
        write_private(&self.secrets_dir().join(format!("{}.json", secret.id)), &serde_json::to_vec_pretty(secret)?)
    }

    fn seal_secret(&self, id: &str, value: &[u8]) -> Result<String> {
        if value.is_empty() || value.len() > BIGGEST {
            return Err(Error::other("segredo inválido: ele precisa ter de 1 byte a 500 KB"));
        }
        Vault::open(self.store.root())?.seal(&format!("segredo {id}"), value)
    }

    fn secrets_lock<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        locked(&self.store.root().join("segredos.lock"), f)
    }

    pub fn create_secret(&self, name: &str, value: &[u8], mut labels: BTreeMap<String, String>) -> Result<Secret> {
        if !valid_name(name) {
            return Err(Error::other(format!("nome de segredo inválido: {name}")));
        }
        self.sign(&mut labels);
        self.secrets_lock(|| {
            if let Some(old) = self.every_secret().iter().find(|s| s.name == name) {
                return Err(Error::other(if self.sees(&old.labels) { format!("já existe um segredo chamado {name}") } else { format!("o nome {name} já existe fora da sua equipe; escolha outro") }));
            }
            let (id, now) = (random_hex(16), now_rfc3339());
            let secret = Secret { sealed: self.seal_secret(&id, value)?, id, name: name.into(), created: now.clone(), updated: now, labels };
            self.save_secret(&secret)?;
            Ok(secret)
        })
    }

    /// Os contêineres veem o valor novo quando ligarem de novo.
    pub fn change_secret(&self, key: &str, value: &[u8]) -> Result<Secret> {
        self.secrets_lock(|| {
            let mut secret = self.get_secret(key)?;
            secret.sealed = self.seal_secret(&secret.id, value)?;
            secret.updated = now_rfc3339();
            self.save_secret(&secret)?;
            Ok(secret)
        })
    }

    pub fn secret_users(&self, secret: &Secret) -> Result<Vec<String>> {
        let uses = |c: &crate::ContainerRecord| c.config.extra.secrets.iter().any(|u| u.id == secret.id);
        Ok(self.every_container(true)?.into_iter().filter(uses).map(|c| c.config.name).collect())
    }

    pub fn remove_secret(&self, key: &str) -> Result<Secret> {
        self.secrets_lock(|| {
            let secret = self.get_secret(key)?;
            let users = self.secret_users(&secret)?;
            if !users.is_empty() {
                return Err(Error::other(format!("o segredo {} está em uso por: {}", secret.name, users.join(", "))));
            }
            let file = self.secrets_dir().join(format!("{}.json", secret.id));
            fs::remove_file(&file).map_err(|e| Error::io(&file, e))?;
            Ok(secret)
        })
    }

    /// O valor. Só para entregar a um contêiner.
    pub(crate) fn open_secret(&self, id: &str) -> Result<Vec<u8>> {
        let secret = self.every_secret().into_iter().find(|s| s.id == id).ok_or_else(|| Error::other(format!("o segredo {id} não existe mais")))?;
        Vault::open(self.store.root())?.unseal(&format!("segredo {id}"), &secret.sealed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_was_asked() {
        let s: SecretUse = "senha".parse().unwrap();
        assert_eq!((s.name.as_str(), s.target.as_str(), s.mode), ("senha", "/run/secrets/senha", 0o444));
        let s: SecretUse = "source=senha,target=/etc/../x/s,uid=5,gid=6,mode=0400".parse().unwrap();
        assert_eq!((s.target.as_str(), s.uid, s.gid, s.mode), ("/x/s", 5, 6, 0o400));
        assert_eq!("senha,target=db".parse::<SecretUse>().unwrap().target, "/run/secrets/db");
        for bad in ["target=x", "s,uid=a", "s,mode=999", "s,mode=4755", "s,voar=1", "s,target=/"] {
            assert!(bad.parse::<SecretUse>().is_err(), "{bad}");
        }
    }
}
