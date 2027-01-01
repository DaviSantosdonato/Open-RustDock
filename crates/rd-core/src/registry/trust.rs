//! Registros com certificado próprio, como o Hub de um time. Cada um vale só
//! para o endereço dele: confiar num não muda nada para os outros.

use std::path::{Path, PathBuf};

use reqwest::blocking::Client;
use reqwest::Certificate;

use super::{client, RegistryClient};
use crate::error::{Error, Result};

/// Onde o Docker também guarda os dele.
const DOCKER: &str = "/etc/docker/certs.d";

/// Um endereço vira o nome de uma pasta: nada que saia dela.
fn folder(root: &Path, registry: &str) -> Option<PathBuf> {
    let good = registry.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '[') && registry.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-:[]".contains(&b));
    good.then(|| root.join(registry))
}

fn own(store: &Path) -> PathBuf {
    store.join("certs.d")
}

/// Passa a confiar neste certificado, só para este registro.
pub fn keep(store: &Path, registry: &str, pem: &[u8]) -> Result<()> {
    let wrong = || Error::other(format!("{registry} não serve como endereço de registro"));
    Certificate::from_pem_bundle(pem).ok().filter(|c| !c.is_empty()).ok_or_else(|| Error::other("isto não é um certificado"))?;
    let file = folder(&own(store), registry).ok_or_else(wrong)?.join("ca.crt");
    if std::fs::read(&file).is_ok_and(|old| old == pem) {
        return Ok(());
    }
    crate::vault::write_private(&file, pem)
}

/// Os certificados em que se confia para este registro.
pub fn known(store: &Path, registry: &str) -> Result<Vec<u8>> {
    let mut all = Vec::new();
    for folder in [own(store), DOCKER.into()].iter().filter_map(|root| folder(root, registry)) {
        let files = std::fs::read_dir(folder).into_iter().flatten().flatten().map(|f| f.path());
        let mut files: Vec<PathBuf> = files.filter(|f| f.extension().is_some_and(|e| e == "crt")).collect();
        files.sort();
        for file in files {
            all.extend(std::fs::read(&file).map_err(|e| Error::io(&file, e))?);
            all.push(b'\n');
        }
    }
    Ok(all)
}

impl RegistryClient {
    /// Por onde falar com este registro. Os certificados são lidos a cada vez,
    /// porque um login pode trazer um novo com o motor já no ar.
    pub(super) fn http(&self, registry: &str) -> Result<Client> {
        let pem = known(self.store.root(), registry)?;
        if pem.is_empty() {
            return Ok(self.http.clone());
        }
        let mut own = self.own.lock().unwrap();
        if let Some((_, http)) = own.get(registry).filter(|(old, _)| *old == pem) {
            return Ok(http.clone());
        }
        let certs = Certificate::from_pem_bundle(&pem).map_err(|e| Error::other(format!("o certificado guardado para {registry} está estragado: {e}")))?;
        let http = client(self.careful, certs)?;
        own.insert(registry.into(), (pem, http.clone()));
        Ok(http)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_folder_of_its_own() {
        let root = Path::new("/x");
        for good in ["10.0.0.5:5443", "hub.loja.com", "[::1]:5443"] {
            assert!(folder(root, good).is_some(), "{good}");
        }
        for bad in ["", "..", "../x", "a/b", "a\\b", ".x"] {
            assert!(folder(root, bad).is_none(), "{bad}");
        }
        assert!(keep(root, "a:1", b"oi").is_err());
    }
}
