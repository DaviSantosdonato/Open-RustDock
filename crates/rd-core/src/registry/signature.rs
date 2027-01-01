//! Onde a assinatura mora no registro: uma imagem pequena com o nome
//! `sha256-DIGEST.sig`, como o cosign faz. Todo registro aceita.

use std::collections::BTreeMap;

use reqwest::header::ACCEPT;
use reqwest::StatusCode;
use serde_json::json;

use super::transfer::in_parallel;
use super::{checked, RegistryClient};
use crate::error::Result;
use crate::oci::{Descriptor, ImageManifest, ACCEPT_MANIFESTS};
use crate::reference::Reference;
use crate::sign::{self, PublicKey, Signature};
use crate::{Digest, Platform};

const MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";
const PAYLOAD: &str = "application/vnd.dev.cosign.simplesigning.v1+json";
pub const MARK: &str = "dev.cosignproject.cosign/signature";
/// Mais do que isso não é uma lista de assinaturas.
const MOST: usize = 50;
const PAYLOAD_LIMIT: u64 = 64 * 1024;

/// O nome da assinatura de uma imagem, ao lado dela.
pub fn tag_of(digest: &Digest) -> String {
    format!("sha256-{}.sig", digest.hex())
}

/// De qual imagem é a assinatura com este nome.
pub fn signed_by_tag(tag: &str) -> Option<&str> {
    tag.strip_prefix("sha256-")?.strip_suffix(".sig").filter(|hex| hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
}

impl RegistryClient {
    /// O digest que este nome tem agora no registro.
    pub fn digest_there(&self, r: &Reference) -> Result<Digest> {
        let (bytes, _) = self.document(r, &format!("manifests/{}", r.reference_or_tag()), "manifesto")?;
        checked(&bytes, r.digest.as_ref(), "manifesto")
    }

    fn signature_manifest(&self, r: &Reference, digest: &Digest) -> Result<Option<ImageManifest>> {
        let at = r.with_tag(&tag_of(digest));
        let url = self.repo_url(&at, &format!("manifests/{}", tag_of(digest)));
        if self.send(&at, "pull", |c| Ok(c.get(&url).header(ACCEPT, ACCEPT_MANIFESTS)))?.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let (bytes, _) = self.document(&at, &format!("manifests/{}", tag_of(digest)), "assinatura")?;
        Ok(Some(serde_json::from_slice(&bytes)?))
    }

    /// As assinaturas que o registro tem desta imagem. Ninguém conferiu ainda.
    pub fn signatures(&self, r: &Reference, digest: &Digest) -> Result<Vec<Signature>> {
        let Some(manifest) = self.signature_manifest(r, digest)? else { return Ok(Vec::new()) };
        let mut found = Vec::new();
        for layer in manifest.layers.iter().take(MOST).filter(|l| l.size <= PAYLOAD_LIMIT) {
            let Some(signature) = layer.annotations.as_ref().and_then(|a| a.get(MARK)) else { continue };
            let (bytes, _) = self.document(r, &format!("blobs/{}", layer.digest), "assinatura")?;
            checked(&bytes, Some(&layer.digest), "assinatura")?;
            if let Ok(payload) = String::from_utf8(bytes) {
                found.push(Signature { payload, signature: signature.clone() });
            }
        }
        Ok(found)
    }

    /// Põe estas assinaturas ao lado da imagem, junto com as que já há lá.
    pub fn put_signatures(&self, r: &Reference, digest: &Digest, new: &[Signature]) -> Result<()> {
        let _in_use = self.store.in_use()?;
        let mut all = self.signatures(r, digest)?;
        let before = all.len();
        for one in new {
            if !all.contains(one) {
                all.push(one.clone());
            }
        }
        if all.len() == before {
            return Ok(());
        }
        let part = |kind: &str, bytes: &[u8], annotations| {
            Ok(Descriptor { media_type: kind.into(), digest: self.store.put_blob_bytes(bytes)?, size: bytes.len() as u64, platform: None, annotations, artifact_type: None })
        };
        let layers = all.iter().map(|s| part(PAYLOAD, s.payload.as_bytes(), Some(BTreeMap::from([(MARK.to_string(), s.signature.clone())])))).collect::<Result<Vec<_>>>()?;
        const NEVER: &str = "0001-01-01T00:00:00Z";
        let config = json!({
            "architecture": "", "os": "", "created": NEVER, "config": {}, "history": all.iter().map(|_| json!({"created": NEVER})).collect::<Vec<_>>(),
            "rootfs": {"type": "layers", "diff_ids": layers.iter().map(|l| l.digest.encoded()).collect::<Vec<_>>()},
        });
        let config = part("application/vnd.oci.image.config.v1+json", config.to_string().as_bytes(), None)?;
        let manifest = ImageManifest { schema_version: 2, media_type: Some(MANIFEST.into()), config, layers, annotations: None };
        let mut parts: Vec<&Descriptor> = vec![&manifest.config];
        for layer in &manifest.layers {
            if !parts.iter().any(|p| p.digest == layer.digest) {
                parts.push(layer);
            }
        }
        in_parallel(&parts, |part, meter| self.upload(r, part, meter), &mut |_| {})?;
        let at = self.store.put_blob_bytes(&serde_json::to_vec(&manifest)?)?;
        self.put_manifest(r, &tag_of(digest), &at, MANIFEST)
    }

    /// Quem assinou, entre estas chaves. Procura aqui e depois no registro. Uma
    /// imagem para vários tipos de computador vale pela lista ou pela versão.
    pub fn signer<'a>(&self, r: &Reference, named: &Digest, platform: Option<&Platform>, keys: &'a [PublicKey]) -> Result<Option<&'a PublicKey>> {
        let version = self.store.version(named, platform).ok().flatten().filter(|v| v != named);
        let subjects: Vec<Digest> = [named.clone()].into_iter().chain(version).collect();
        for digest in &subjects {
            if let Some(key) = sign::signer(digest, &sign::kept(self.store.root(), digest), keys) {
                return Ok(Some(key));
            }
        }
        for digest in &subjects {
            let there = self.signatures(r, digest)?;
            if let Some(key) = sign::signer(digest, &there, keys) {
                let good: Vec<Signature> = there.into_iter().filter(|s| keys.iter().any(|k| s.holds(digest, k))).collect();
                sign::keep(self.store.root(), digest, &good)?;
                return Ok(Some(key));
            }
        }
        Ok(None)
    }

    /// Antes de baixar as camadas: se há regra, só passa o que foi assinado.
    pub(super) fn demand(&self, r: &Reference, named: &Digest, platform: &Platform) -> Result<()> {
        let Some(rule) = sign::rule(self.store.root(), r)?.filter(|rule| !rule.keys.is_empty()) else { return Ok(()) };
        match self.signer(r, named, Some(platform), &rule.public_keys()?)? {
            Some(_) => Ok(()),
            None => Err(sign::refused(r, &rule)),
        }
    }
}
