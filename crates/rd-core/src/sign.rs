//! Assinatura de imagens, no mesmo formato do cosign: quem tem a chave assina
//! o digest, a assinatura mora no registro ao lado da imagem, e quem baixa
//! confere com a chave pública. As regras dizem quais imagens precisam dela.

use std::path::{Path, PathBuf};

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use ring::rand::SystemRandom;
use ring::signature::{EcdsaKeyPair, KeyPair, UnparsedPublicKey, ECDSA_P256_SHA256_ASN1, ECDSA_P256_SHA256_ASN1_SIGNING};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::{Error, Result};
use crate::vault::{write_private, Vault};
use crate::{Digest, Reference};

/// O começo de toda chave pública P-256 em DER; o resto é o ponto.
const SPKI: [u8; 26] = [0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00];
const PURPOSE: &str = "chave que assina imagens";

fn to_pem(kind: &str, der: &[u8]) -> String {
    let text = STANDARD.encode(der);
    let lines: Vec<&str> = text.as_bytes().chunks(64).map(|l| std::str::from_utf8(l).unwrap_or_default()).collect();
    format!("-----BEGIN {kind}-----\n{}\n-----END {kind}-----\n", lines.join("\n"))
}

fn from_pem(kind: &str, text: &str) -> Option<Vec<u8>> {
    let inside = text.split_once(&format!("-----BEGIN {kind}-----"))?.1.split_once(&format!("-----END {kind}-----"))?.0;
    STANDARD.decode(inside.split_whitespace().collect::<String>()).ok()
}

/// A metade que todo mundo pode ter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicKey(Vec<u8>);

impl PublicKey {
    pub fn parse(pem: &str) -> Result<PublicKey> {
        let der = from_pem("PUBLIC KEY", pem).ok_or_else(|| Error::other("isto não é uma chave pública (o arquivo começa com -----BEGIN PUBLIC KEY-----)"))?;
        // `04` é o ponto por extenso, o único jeito que os programas escrevem.
        match der.strip_prefix(&SPKI) {
            Some(point) if point.len() == 65 && point[0] == 4 => Ok(PublicKey(point.into())),
            _ => Err(Error::other("esta chave não é do tipo ECDSA P-256, o que o cosign usa")),
        }
    }

    fn der(&self) -> Vec<u8> {
        [&SPKI, &self.0[..]].concat()
    }

    pub fn pem(&self) -> String {
        to_pem("PUBLIC KEY", &self.der())
    }

    /// Um nome curto para reconhecer a chave.
    pub fn id(&self) -> String {
        Digest::sha256_bytes(&self.der()).hex()[..16].to_string()
    }

    fn holds(&self, payload: &[u8], signature: &[u8]) -> bool {
        UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, &self.0).verify(payload, signature).is_ok()
    }
}

/// A metade que assina.
pub struct PrivateKey(EcdsaKeyPair);

impl PrivateKey {
    fn of(der: &[u8]) -> Result<PrivateKey> {
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, der, &SystemRandom::new()).map(PrivateKey).map_err(|_| Error::other("esta chave não é do tipo ECDSA P-256 em PKCS#8"))
    }

    pub fn parse(pem: &str) -> Result<PrivateKey> {
        if pem.contains("ENCRYPTED") {
            return Err(Error::other("esta chave está fechada com senha; use uma chave sem senha, guardada em lugar seguro"));
        }
        PrivateKey::of(&from_pem("PRIVATE KEY", pem).ok_or_else(|| Error::other("isto não é uma chave particular (o arquivo começa com -----BEGIN PRIVATE KEY-----)"))?)
    }

    /// A deste computador, feita na primeira vez e guardada no cofre.
    pub fn own(root: &Path) -> Result<PrivateKey> {
        let file = folder(root).join("key");
        std::fs::create_dir_all(folder(root)).map_err(|e| Error::io(&file, e))?;
        let vault = Vault::open(root)?;
        crate::store::locked(&folder(root).join("lock"), || {
            if let Some(text) = read(&file)? {
                return PrivateKey::of(&vault.unseal(PURPOSE, text.trim())?);
            }
            let der = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &SystemRandom::new()).map_err(|_| Error::other("não deu para fazer a chave"))?;
            write_private(&file, vault.seal(PURPOSE, der.as_ref())?.as_bytes())?;
            PrivateKey::of(der.as_ref())
        })
    }

    pub fn public(&self) -> PublicKey {
        PublicKey(self.0.public_key().as_ref().into())
    }

    /// Assina esta versão da imagem.
    pub fn sign(&self, name: &str, digest: &Digest) -> Result<Signature> {
        let payload = json!({
            "critical": {"identity": {"docker-reference": name}, "image": {"docker-manifest-digest": digest.encoded()}, "type": "cosign container image signature"},
            "optional": null,
        }).to_string();
        let signature = self.0.sign(&SystemRandom::new(), payload.as_bytes()).map_err(|_| Error::other("não deu para assinar"))?;
        Ok(Signature { signature: STANDARD.encode(signature.as_ref()), payload })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Signature {
    /// O que foi assinado, letra por letra.
    pub payload: String,
    pub signature: String,
}

impl Signature {
    /// Vale para este digest e foi feita por esta chave?
    pub fn holds(&self, digest: &Digest, key: &PublicKey) -> bool {
        // Uma assinatura certa de outra imagem não serve para esta.
        let about = serde_json::from_str::<Value>(&self.payload).is_ok_and(|p| p["critical"]["image"]["docker-manifest-digest"] == digest.encoded().as_str());
        about && STANDARD.decode(&self.signature).is_ok_and(|s| key.holds(self.payload.as_bytes(), &s))
    }
}

/// A primeira destas chaves que assinou este digest.
pub fn signer<'a>(digest: &Digest, signatures: &[Signature], keys: &'a [PublicKey]) -> Option<&'a PublicKey> {
    keys.iter().find(|k| signatures.iter().any(|s| s.holds(digest, k)))
}

fn folder(root: &Path) -> PathBuf {
    root.join("trust")
}

fn read(file: &Path) -> Result<Option<String>> {
    match std::fs::read_to_string(file) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::io(file, e)),
    }
}

/// A chave pública deste computador, se ele já fez uma.
pub fn own_public(root: &Path) -> Option<PublicKey> {
    folder(root).join("key").is_file().then(|| PrivateKey::own(root).ok())?.map(|k| k.public())
}

fn place(root: &Path, digest: &Digest) -> PathBuf {
    folder(root).join("signatures").join(digest.hex())
}

/// As assinaturas desta imagem que já estão aqui. Quem lê confere de novo.
pub fn kept(root: &Path, digest: &Digest) -> Vec<Signature> {
    read(&place(root, digest)).ok().flatten().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

/// Junta estas às que já estavam.
pub fn keep(root: &Path, digest: &Digest, new: &[Signature]) -> Result<()> {
    let mut all = kept(root, digest);
    let before = all.len();
    for one in new {
        if !all.contains(one) {
            all.push(one.clone());
        }
    }
    if all.len() == before {
        return Ok(());
    }
    write_private(&place(root, digest), &serde_json::to_vec(&all)?)
}

/// Quais imagens precisam de assinatura, e de quem.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rule {
    /// `*`, `docker.io/loja/*` ou um repositório só.
    pub images: String,
    /// As chaves que servem, em PEM. Nenhuma quer dizer que não precisa.
    pub keys: Vec<String>,
}

impl Rule {
    pub fn public_keys(&self) -> Result<Vec<PublicKey>> {
        self.keys.iter().map(|k| PublicKey::parse(k)).collect()
    }

    fn fits(&self, name: &str) -> bool {
        match self.images.strip_suffix('*') {
            Some(start) => name.starts_with(start),
            None => self.images == name,
        }
    }
}

/// O jeito único de escrever a regra: `loja/*` é `docker.io/loja/*`.
pub fn canonical(images: &str) -> Result<String> {
    let wrong = || Error::other(format!("não entendi {images}; use *, um começo como loja/* ou ghcr.io/loja/*, ou o nome de uma imagem"));
    if images == "*" || images == "docker.io/*" {
        return Ok(images.into());
    }
    let (name, every) = images.strip_suffix("/*").map_or((images.to_string(), false), |start| (format!("{start}/x"), true));
    if name.contains('*') {
        return Err(wrong());
    }
    // `ghcr.io/*` é um registro inteiro.
    let r = Reference::parse(&name).map_err(|_| wrong())?;
    if r.digest.is_some() || r.tag.as_deref() != Some("latest") || name.ends_with(":latest") {
        return Err(Error::other("a regra vale para o nome sem a versão"));
    }
    Ok(if every { format!("{}*", r.name().strip_suffix('x').ok_or_else(wrong)?) } else { r.name() })
}

/// Sem arquivo não há regra; um arquivo estragado não vira "pode tudo".
pub fn rules(root: &Path) -> Result<Vec<Rule>> {
    let file = folder(root).join("rules.json");
    let Some(text) = read(&file)? else { return Ok(Vec::new()) };
    serde_json::from_str(&text).map_err(|e| Error::Corrupt(format!("as regras de assinatura em {}: {e}", file.display())))
}

pub fn change_rules(root: &Path, change: impl FnOnce(&mut Vec<Rule>) -> Result<()>) -> Result<()> {
    std::fs::create_dir_all(folder(root)).map_err(|e| Error::io(folder(root), e))?;
    crate::store::locked(&folder(root).join("lock"), || {
        let mut all = rules(root)?;
        change(&mut all)?;
        all.sort_by(|a, b| a.images.cmp(&b.images));
        write_private(&folder(root).join("rules.json"), &serde_json::to_vec_pretty(&all)?)
    })
}

/// A regra que vale para esta imagem: a mais exata.
pub fn rule(root: &Path, r: &Reference) -> Result<Option<Rule>> {
    let name = r.name();
    Ok(rules(root)?.into_iter().filter(|rule| rule.fits(&name)).max_by_key(|rule| (!rule.images.ends_with('*'), rule.images.len())))
}

/// O motivo, para quem tentou usar.
pub fn refused(r: &Reference, rule: &Rule) -> Error {
    let ids: Vec<String> = rule.public_keys().unwrap_or_default().iter().map(PublicKey::id).collect();
    Error::other(format!("{} não tem assinatura de quem este computador confia (regra {}, chave {}). Quem cuida do servidor assina com `rustdock trust sign` ou muda a regra com `rustdock trust`", r.display(), rule.images, ids.join(" ou ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> PrivateKey {
        PrivateKey::of(EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &SystemRandom::new()).unwrap().as_ref()).unwrap()
    }

    #[test]
    fn a_signature_is_for_one_image_and_one_key() {
        let (ours, other) = (key(), key());
        let (one, two) = (Digest::sha256_bytes(b"1"), Digest::sha256_bytes(b"2"));
        let good = ours.sign("docker.io/loja/web", &one).unwrap();
        let keys = [other.public(), ours.public()];
        assert_eq!(signer(&one, &[good.clone()], &keys), Some(&ours.public()));
        assert!(!good.holds(&two, &ours.public()) && !good.holds(&one, &other.public()));
        let moved = Signature { payload: good.payload.replace(&one.encoded(), &two.encoded()), ..good.clone() };
        assert!(!moved.holds(&two, &ours.public()));
        for bad in ["", "AAAA", "não"] {
            assert!(!Signature { signature: bad.into(), ..good.clone() }.holds(&one, &ours.public()));
        }
        assert_eq!(PublicKey::parse(&ours.public().pem()).unwrap(), ours.public());
        assert!(PublicKey::parse("").is_err() && PublicKey::parse(&to_pem("PUBLIC KEY", b"oi")).is_err());
    }

    #[test]
    fn the_most_exact_rule_wins() {
        let root = std::env::temp_dir().join(format!("rd-sign-{}", crate::store::random_hex(4)));
        let rule_of = |name: &str| rule(&root, &Reference::parse(name).unwrap()).unwrap().map(|r| r.images);
        assert_eq!(rule_of("alpine"), None);
        change_rules(&root, |all| {
            for images in ["*", "loja/*", "loja/web", "ghcr.io/*"] {
                all.push(Rule { images: canonical(images)?, keys: Vec::new() });
            }
            Ok(())
        }).unwrap();
        for (name, want) in [("alpine", "*"), ("loja/web:2", "docker.io/loja/web"), ("loja/webx", "docker.io/loja/*"), ("lojas/web", "*"), ("ghcr.io/a/b", "ghcr.io/*"), ("ghcr.io.mau.com/a", "*"), ("localhost:5000/loja/web", "*")] {
            assert_eq!(rule_of(name).as_deref(), Some(want), "{name}");
        }
        for bad in ["", "a*b", "*/web", "loja/web:1", "loja/web:latest", "loja*"] {
            assert!(canonical(bad).is_err(), "{bad}");
        }
        // Um arquivo estragado não libera nada.
        std::fs::write(folder(&root).join("rules.json"), "{").unwrap();
        assert!(rule(&root, &Reference::parse("alpine").unwrap()).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
}
