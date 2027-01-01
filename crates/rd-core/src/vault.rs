//! O cofre: o que é segredo vai para o disco com AES-256-GCM. A chave fica em
//! outra pasta, então uma cópia dos dados, sozinha, não abre nada.

use std::io::Write;
use std::path::{Path, PathBuf};

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use rand::RngCore;
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM, NONCE_LEN};
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::store::{locked, random_hex};

/// Um formato novo muda este começo.
const MARK: &str = "cofre1:";

pub struct Vault(LessSafeKey);

#[derive(Serialize, Deserialize)]
struct About {
    id: String,
    key: PathBuf,
}

/// Escreve de uma vez um arquivo que já nasce só do dono.
pub fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| Error::io(parent, e))?;
    }
    let tmp = path.with_extension(format!("tmp-{}", random_hex(4)));
    let mut options = std::fs::File::options();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let saved = options.open(&tmp).and_then(|mut f| f.write_all(bytes).and_then(|()| f.sync_all())).and_then(|()| std::fs::rename(&tmp, path));
    saved.map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        Error::io(path, e)
    })
}

fn usual_folder() -> PathBuf {
    if let Some(dir) = std::env::var_os("RUSTDOCK_KEY_DIR").filter(|d| !d.is_empty()) {
        return dir.into();
    }
    #[cfg(unix)]
    if unsafe { libc::geteuid() } == 0 {
        return "/var/lib/rustdock-chaves".into();
    }
    crate::auth::home_dir().join(".rustdock-chaves")
}

fn about(root: &Path) -> Result<Option<About>> {
    let file = root.join("cofre.json");
    match std::fs::read(&file) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::io(&file, e)),
    }
}

fn read_key(path: &Path) -> Result<[u8; 32]> {
    let text = std::fs::read_to_string(path).map_err(|e| Error::other(format!("a chave dos segredos não está em {}: {e}. Traga esse arquivo de volta", path.display())))?;
    hex::decode(text.trim()).ok().and_then(|k| k.try_into().ok()).ok_or_else(|| Error::other(format!("a chave dos segredos em {} está estragada", path.display())))
}

impl Vault {
    /// O cofre desta pasta de dados, feito na primeira vez.
    pub fn open(root: &Path) -> Result<Vault> {
        let about = match about(root)? {
            Some(about) => about,
            None => locked(&root.join("cofre.lock"), || create(root))?,
        };
        let key = UnboundKey::new(&AES_256_GCM, &read_key(&about.key)?).map_err(|_| Error::other("chave dos segredos inválida"))?;
        Ok(Vault(LessSafeKey::new(key)))
    }

    /// Onde está a chave, se já existe uma.
    pub fn key_file(root: &Path) -> Result<Option<PathBuf>> {
        Ok(about(root)?.map(|a| a.key))
    }

    /// Leva a chave para outra pasta.
    pub fn move_key(root: &Path, folder: &Path) -> Result<PathBuf> {
        Vault::open(root)?;
        locked(&root.join("cofre.lock"), || {
            let old = about(root)?.ok_or_else(|| Error::other("ainda não há chave"))?;
            let new = folder.join(format!("{}.chave", old.id));
            if new == old.key {
                return Ok(new);
            }
            write_private(&new, hex::encode(read_key(&old.key)?).as_bytes())?;
            write_private(&root.join("cofre.json"), &serde_json::to_vec(&About { id: old.id, key: new.clone() })?)?;
            std::fs::remove_file(&old.key).map_err(|e| Error::io(&old.key, e))?;
            Ok(new)
        })
    }

    /// `what` diz o que é: um segredo trocado de lugar não abre.
    pub fn seal(&self, what: &str, bytes: &[u8]) -> Result<String> {
        let mut nonce = [0; NONCE_LEN];
        rand::thread_rng().fill_bytes(&mut nonce);
        let mut sealed = bytes.to_vec();
        self.0.seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::from(what), &mut sealed).map_err(|_| Error::other("não deu para fechar o segredo"))?;
        Ok(MARK.to_string() + &STANDARD.encode([&nonce[..], &sealed].concat()))
    }

    pub fn unseal(&self, what: &str, text: &str) -> Result<Vec<u8>> {
        let wrong = || Error::other("o segredo não abre: ele foi mexido, ou a chave é de outro computador");
        let bytes = text.strip_prefix(MARK).and_then(|t| STANDARD.decode(t).ok()).filter(|b| b.len() > NONCE_LEN).ok_or_else(wrong)?;
        let (nonce, sealed) = bytes.split_at(NONCE_LEN);
        let mut sealed = sealed.to_vec();
        let nonce = Nonce::try_assume_unique_for_key(nonce).map_err(|_| wrong())?;
        self.0.open_in_place(nonce, Aad::from(what), &mut sealed).map(|plain| plain.to_vec()).map_err(|_| wrong())
    }
}

fn create(root: &Path) -> Result<About> {
    // Outro programa pode ter feito enquanto este esperava.
    if let Some(about) = about(root)? {
        return Ok(about);
    }
    let id = random_hex(8);
    let about = About { key: std::path::absolute(usual_folder()).map_err(|e| Error::io(root, e))?.join(format!("{id}.chave")), id };
    let mut key = [0; 32];
    rand::thread_rng().fill_bytes(&mut key);
    write_private(&about.key, hex::encode(key).as_bytes())?;
    #[cfg(unix)]
    if let Some(folder) = about.key.parent() {
        let _ = std::fs::set_permissions(folder, std::os::unix::fs::PermissionsExt::from_mode(0o700));
    }
    write_private(&root.join("cofre.json"), &serde_json::to_vec(&about)?)?;
    Ok(about)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_opens_with_the_same_key_and_purpose() {
        let root = std::env::temp_dir().join(format!("cofre-{}", random_hex(4)));
        let keys = root.join("chaves");
        std::fs::create_dir_all(&root).unwrap();
        // A primeira chave já nasce na pasta do teste.
        std::fs::write(root.join("k.chave"), "07".repeat(32)).unwrap();
        std::fs::write(root.join("cofre.json"), serde_json::to_vec(&About { id: "k".into(), key: root.join("k.chave") }).unwrap()).unwrap();
        let vault = Vault::open(&root).unwrap();
        let (one, two) = (vault.seal("a", b"senha").unwrap(), vault.seal("a", b"senha").unwrap());
        assert!(one != two && !one.contains("senha"));
        assert_eq!(vault.unseal("a", &one).unwrap(), b"senha");
        assert!(vault.unseal("b", &one).is_err() && vault.unseal("a", "senha").is_err() && vault.unseal("a", MARK).is_err());
        let mut touched = one.clone().into_bytes();
        touched[MARK.len() + 20] ^= 1;
        assert!(vault.unseal("a", &String::from_utf8(touched).unwrap()).is_err());

        let moved = Vault::move_key(&root, &keys).unwrap();
        assert!(moved.starts_with(&keys) && !root.join("k.chave").exists());
        assert_eq!(Vault::open(&root).unwrap().unseal("a", &one).unwrap(), b"senha");
        // Sem a chave, avisa em vez de fazer outra.
        std::fs::remove_file(&moved).unwrap();
        assert!(Vault::open(&root).is_err() && !moved.exists());
        std::fs::remove_dir_all(root).unwrap();
    }
}
