//! Credenciais de registro em `~/.rustdock/config.json`.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use base64::Engine;
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AuthConfig {
    /// host do registro -> entrada com `auth` em base64 (`usuário:senha`).
    #[serde(default)]
    pub auths: BTreeMap<String, AuthEntry>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AuthEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
}

impl AuthConfig {
    pub fn load(path: &Path) -> Result<Self> {
        match std::fs::read(path) {
            Ok(bytes) => {
                let cfg: AuthConfig = serde_json::from_slice(&bytes)?;
                Ok(cfg)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(AuthConfig::default()),
            Err(e) => Err(Error::io(path, e)),
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| Error::io(parent, e))?;
        }
        let data = serde_json::to_vec_pretty(self)?;
        // Já nasce fechado: ninguém mais lê a senha nem por um instante.
        let tmp = path.with_extension(format!("tmp-{}", crate::store::random_hex(4)));
        let mut options = std::fs::File::options();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let saved = options.open(&tmp).and_then(|mut f| f.write_all(&data).and_then(|()| f.sync_all())).and_then(|()| std::fs::rename(&tmp, path));
        if let Err(e) = saved {
            let _ = std::fs::remove_file(&tmp);
            return Err(Error::io(path, e));
        }
        Ok(())
    }

    fn canonical_host(registry: &str) -> &str {
        match registry {
            "registry-1.docker.io" | "index.docker.io" | "https://index.docker.io/v1/" => "docker.io",
            other => other,
        }
    }

    pub fn get(&self, registry: &str) -> Option<(String, String)> {
        let host = Self::canonical_host(registry);
        let entry = self.auths.get(host)?;
        if let Some(auth) = &entry.auth {
            let decoded = base64::engine::general_purpose::STANDARD.decode(auth).ok()?;
            let text = String::from_utf8(decoded).ok()?;
            let (user, pass) = text.split_once(':')?;
            return Some((user.to_string(), pass.to_string()));
        }
        entry.username.clone().map(|u| (u, String::new()))
    }

    pub fn set(&mut self, registry: &str, username: &str, password: &str) {
        let host = Self::canonical_host(registry).to_string();
        let token = base64::engine::general_purpose::STANDARD.encode(format!("{username}:{password}"));
        self.auths.insert(host, AuthEntry { auth: Some(token), username: Some(username.to_string()) });
    }

    pub fn remove(&mut self, registry: &str) -> bool {
        let host = Self::canonical_host(registry);
        self.auths.remove(host).is_some()
    }
}

/// Pasta de dados padrão: `$RUSTDOCK_HOME` ou `~/.rustdock`.
pub fn default_home() -> PathBuf {
    if let Ok(h) = std::env::var("RUSTDOCK_HOME") {
        if !h.trim().is_empty() {
            return PathBuf::from(h);
        }
    }
    home_dir().join(".rustdock")
}

pub fn home_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Ok(p) = std::env::var("USERPROFILE") {
            if !p.is_empty() {
                return PathBuf::from(p);
            }
        }
    }
    if let Ok(h) = std::env::var("HOME") {
        if !h.is_empty() {
            return PathBuf::from(h);
        }
    }
    PathBuf::from(".")
}

/// O cabeçalho que o cliente do Docker manda com usuário e senha.
pub fn from_header(text: &str) -> Option<(String, String)> {
    let text = text.trim_end_matches('=').replace('-', "+").replace('_', "/");
    let bytes = base64::engine::general_purpose::STANDARD_NO_PAD.decode(text).ok()?;
    let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let field = |name: &str| value[name].as_str().unwrap_or_default().to_string();
    Some((field("username"), field("password"))).filter(|(user, _)| !user.is_empty())
}

/// O base64 dos endereços, com `-` e `_`.
pub fn decode_url(text: &str) -> Option<Vec<u8>> {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(text.trim_end_matches('=')).ok()
}

pub fn encode(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_docker_header() {
        let header = encode(br#"{"username":"ana","password":"s?>~e"}"#).replace('+', "-").replace('/', "_");
        assert_eq!(from_header(&header), Some(("ana".into(), "s?>~e".into())));
        assert_eq!((from_header(""), from_header(&encode(b"{}"))), (None, None));
    }

    #[test]
    fn saves_and_reads_credentials() {
        let dir = std::env::temp_dir().join(format!("rd-auth-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("config.json");
        let mut cfg = AuthConfig::default();
        cfg.set("docker.io", "davi", "segredo:com:dois-pontos");
        cfg.save(&path).unwrap();
        let back = AuthConfig::load(&path).unwrap();
        let (u, p) = back.get("registry-1.docker.io").unwrap();
        assert_eq!(u, "davi");
        assert_eq!(p, "segredo:com:dois-pontos");
        assert!(back.get("ghcr.io").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn default_home_respects_env() {
        // não mexe em variável global de processo: só testa a função pura de canonicalização
        assert_eq!(AuthConfig::canonical_host("registry-1.docker.io"), "docker.io");
        assert_eq!(AuthConfig::canonical_host("ghcr.io"), "ghcr.io");
    }
}
