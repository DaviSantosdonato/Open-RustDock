//! Imagens no computador: achar, baixar, dar nome, inspecionar e remover.

use std::collections::BTreeSet;
use std::path::PathBuf;

use rd_core::error::{Error, Result};
use rd_core::flaws::{self, Report};
use rd_core::oci::{ImageConfig, ImageManifest};
use rd_core::reference::Reference;
use rd_core::sign::{self, PrivateKey, PublicKey};
use rd_core::registry::{ProgressEvent, PulledImage};
use rd_core::store::{ImageSummary, Name};
use rd_core::{Digest, Platform};
use serde::Serialize;
use serde_json::{json, Value};

use crate::Engine;

/// A imagem que o próprio programa faz para o Kubernetes; quem a assina é ele.
const OURS: &str = "docker.io/openworld/pause";

/// Quando baixar a imagem antes de usar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PullPolicy {
    Missing,
    Always,
    Never,
}

/// Uma imagem pronta para virar contêiner.
#[derive(Clone, Debug)]
pub struct ResolvedImage {
    pub reference: Reference,
    pub manifest_digest: Digest,
    pub image_id: String,
    pub manifest: ImageManifest,
    pub config: ImageConfig,
    pub rootfs: PathBuf,
}

#[derive(Clone, Debug, Serialize)]
pub struct HistoryRow {
    pub created: Option<String>,
    pub created_by: String,
    pub comment: String,
    pub empty: bool,
    pub size: Option<u64>,
}

fn short(id: &str) -> &str {
    id.get(..12).unwrap_or(id)
}

fn wanted(platform: Option<&str>) -> Result<Platform> {
    platform.map_or_else(|| Ok(Platform::host()), Platform::parse)
}

impl Engine {
    pub fn list_images(&self) -> Result<Vec<ImageSummary>> {
        self.store.list_images()
    }

    /// Baixa. O que já estiver no computador é aproveitado.
    pub fn pull(&self, image: &str, platform: Option<&str>, on_event: &mut dyn FnMut(ProgressEvent)) -> Result<PulledImage> {
        let pulled = self.registry.pull(&Reference::parse(image)?, &wanted(platform)?, on_event)?;
        self.event("image", "pull", image, [("name".to_string(), image.to_string())].into());
        Ok(pulled)
    }

    pub fn push(&self, image: &str, on_event: &mut dyn FnMut(ProgressEvent)) -> Result<Digest> {
        self.push_as(image, image, on_event)
    }

    /// Envia com outro nome, sem criar esse nome aqui.
    pub fn push_as(&self, image: &str, to: &str, on_event: &mut dyn FnMut(ProgressEvent)) -> Result<Digest> {
        let digest = self.registry.push(&Reference::parse(image)?, &Reference::parse(to)?, on_event)?;
        self.event("image", "push", to, [("name".to_string(), to.to_string())].into());
        Ok(digest)
    }

    /// Os nomes da imagem cujo ID começa com `key`.
    fn names_by_id(&self, key: &str) -> Result<Vec<Name>> {
        let start = key.strip_prefix("sha256:").unwrap_or(key).to_ascii_lowercase();
        if start.len() < 4 || !start.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(Vec::new());
        }
        let (mut found, mut ids) = (Vec::new(), BTreeSet::new());
        for name in self.store.names()? {
            // A imagem que tem várias versões também atende pelo ID de cada uma.
            let Ok(first) = self.store.load_manifest(&name.digest) else { continue };
            if first.config.digest.hex().starts_with(&start) || name.digest.hex().starts_with(&start) {
                ids.insert(first.config.digest);
                found.push(name);
                continue;
            }
            for (_, one) in self.store.versions(&name.digest)? {
                let Ok(manifest) = self.store.load_manifest(&one) else { continue };
                if manifest.config.digest.hex().starts_with(&start) || one.hex().starts_with(&start) {
                    ids.insert(manifest.config.digest);
                    found.push(Name { digest: one, ..name.clone() });
                }
            }
        }
        if ids.len() > 1 {
            return Err(Error::other(format!("mais de uma imagem começa com {key}; escreva mais do ID")));
        }
        Ok(found)
    }

    /// Acha pelo nome ou pelo começo do ID.
    pub(crate) fn find_image(&self, key: &str) -> Result<(Reference, Digest)> {
        self.find_name(key).map(|n| (n.reference, n.digest))
    }

    fn find_name(&self, key: &str) -> Result<Name> {
        if let Some(name) = Reference::parse(key).ok().and_then(|r| self.store.resolve_name(&r).ok()) {
            return Ok(name);
        }
        self.names_by_id(key)?.into_iter().next().ok_or_else(|| Error::ImageNotFound(key.to_string()))
    }

    /// A imagem pronta para uso, baixando se a política mandar.
    pub fn ensure_image(
        &self,
        key: &str,
        platform: Option<&str>,
        policy: PullPolicy,
        on_event: Option<&mut dyn FnMut(ProgressEvent)>,
    ) -> Result<ResolvedImage> {
        let wanted = platform.map(Platform::parse).transpose()?;
        let version = |digest: &Digest| self.store.version(digest, wanted.as_ref());
        let local = match policy {
            PullPolicy::Always => None,
            _ => self.find_image(key).ok(),
        };
        let local = local.map(|(r, d)| version(&d).map(|v| v.map(|v| (r, v)))).transpose()?.flatten();
        let (reference, manifest_digest) = match local {
            Some(found) => found,
            _ if policy == PullPolicy::Never => return Err(Error::ImageNotFound(key.to_string())),
            _ => {
                self.pull(key, platform, on_event.unwrap_or(&mut |_| {}))?;
                let (reference, digest) = self.find_image(key)?;
                (reference, version(&digest)?.unwrap_or(digest))
            }
        };
        self.demand_signature(key, &reference, &manifest_digest)?;
        let (manifest, config) = self.store.load_image(&manifest_digest)?;
        let rootfs = self.store.materialize_rootfs(&manifest, &config)?;
        Ok(ResolvedImage { image_id: manifest.config.digest.hex().to_string(), reference, manifest_digest, manifest, config, rootfs })
    }

    /// Com regra para esta imagem, só passa a que tem assinatura guardada. Vale
    /// também para a que foi feita, importada ou renomeada aqui.
    fn demand_signature(&self, key: &str, reference: &Reference, version: &Digest) -> Result<()> {
        let root = self.store.root();
        if sign::rules(root)?.iter().all(|r| r.keys.is_empty()) {
            return Ok(());
        }
        let named = Reference::parse(key).is_ok_and(|r| self.store.resolve_name(&r).is_ok());
        let (mut names, mut subjects) = (vec![reference.clone()], vec![version.clone()]);
        for name in self.store.names()? {
            if name.digest == *version || self.store.load_index(&name.digest)?.is_some_and(|i| i.manifests.iter().any(|d| d.digest == *version)) {
                subjects.push(name.digest);
                names.push(name.reference);
            }
        }
        // Quem pede pelo ID não escapa da regra de nenhum dos nomes.
        names.truncate(if named { 1 } else { names.len() });
        for name in names {
            let Some(rule) = sign::rule(root, &name)?.filter(|r| !r.keys.is_empty()) else { continue };
            let keys = if name.name() == OURS { vec![PrivateKey::own(root)?.public()] } else { rule.public_keys()? };
            if !subjects.iter().any(|d| sign::signer(d, &sign::kept(root, d), &keys).is_some()) {
                return Err(sign::refused(&name, &rule));
            }
        }
        Ok(())
    }

    /// Assina com esta chave. `there` guarda a assinatura também no registro;
    /// sem ele, ela vale só neste computador e vai junto no próximo envio.
    pub fn sign_image(&self, image: &str, key: &PrivateKey, there: bool) -> Result<Digest> {
        let (reference, here) = self.find_image(image)?;
        let digest = if there {
            let remote = self.registry.digest_there(&reference)?;
            if remote != here && remote != self.store.whole(&here)? {
                return Err(Error::other(format!("a imagem {} do registro não é a que está aqui; baixe ou envie de novo antes de assinar", reference.display())));
            }
            remote
        } else {
            self.store.whole(&here)?
        };
        // Quem já assinou não assina de novo; só leva a assinatura aonde falta.
        let kept = sign::kept(self.store.root(), &digest).into_iter().find(|s| s.holds(&digest, &key.public()));
        let signature = kept.map_or_else(|| key.sign(&reference.name(), &digest), Ok)?;
        if there {
            self.registry.put_signatures(&reference, &digest, std::slice::from_ref(&signature))?;
        }
        sign::keep(self.store.root(), &digest, &[signature])?;
        self.event("image", "sign", &reference.display(), [("name".to_string(), reference.display())].into());
        Ok(digest)
    }

    /// A imagem aberta em uma pasta, só para olhar: nada dela roda.
    pub fn open_image(&self, image: &str, on_event: &mut dyn FnMut(ProgressEvent)) -> Result<PathBuf> {
        let digest = match self.find_image(image) {
            Ok(found) => found.1,
            Err(_) => {
                self.pull(image, None, on_event)?;
                self.find_image(image)?.1
            }
        };
        let version = self.store.version(&digest, None)?.unwrap_or(digest);
        let (manifest, config) = self.store.load_image(&version)?;
        self.store.materialize_rootfs(&manifest, &config)
    }

    /// As falhas conhecidas nos pacotes da imagem.
    pub fn flaws(&self, image: &str, on_event: &mut dyn FnMut(ProgressEvent)) -> Result<Report> {
        flaws::check(self.store.root(), &self.open_image(image, on_event)?)
    }

    /// Quem assinou a imagem, entre estas chaves.
    pub fn signed_by<'a>(&self, image: &str, keys: &'a [PublicKey]) -> Result<(Digest, Option<&'a PublicKey>)> {
        let found = self.find_image(image).ok();
        let (reference, digest) = match found {
            Some((reference, digest)) => (reference, digest),
            None => {
                let reference = Reference::parse(image)?;
                let digest = self.registry.digest_there(&reference)?;
                (reference, digest)
            }
        };
        let whole = self.store.whole(&digest).unwrap_or_else(|_| digest.clone());
        if let Some(key) = sign::signer(&whole, &sign::kept(self.store.root(), &whole), keys) {
            return Ok((whole, Some(key)));
        }
        let key = self.registry.signer(&reference, &digest, None, keys)?;
        Ok((digest, key))
    }

    /// Tira a etiqueta e, se era a última, a imagem. Devolve o que foi feito.
    pub fn remove_image(&self, key: &str, force: bool) -> Result<Vec<String>> {
        let found = self.find_name(key)?;
        let (reference, digest) = (&found.reference, &found.digest);
        let id = self.store.load_manifest(digest)?.config.digest.hex().to_string();
        let ids = self.store.versions(digest)?.iter().map(|(_, d)| Ok(self.store.load_manifest(d)?.config.digest.hex().to_string())).collect::<Result<BTreeSet<_>>>()?;
        let names = self.names_by_id(&id)?;
        let same = |n: &Name| n.reference == *reference && n.team == found.team;
        // Pelo nome sai só aquele nome; pelo ID, a imagem toda.
        let by_name = Reference::parse(key).is_ok_and(|r| r == *reference) && names.iter().any(same);
        // O que é de todos não sai pela mão de uma equipe.
        let (go, stay): (Vec<_>, Vec<_>) = names.into_iter().partition(|n| (!by_name || same(n)) && self.store.sees(&n.team));
        if go.is_empty() {
            return Err(Error::other(format!("só um administrador pode remover {}, que é de todos", reference.display())));
        }

        if stay.is_empty() && !force {
            let users: Vec<String> = self.list_containers(true)?.into_iter().filter(|c| ids.contains(&c.config.image_id)).map(|c| c.config.name).collect();
            if !users.is_empty() {
                return Err(Error::other(format!(
                    "a imagem está em uso por: {} (use -f para remover mesmo assim)",
                    users.join(", ")
                )));
            }
        }
        self.untag(&id, &go, stay.is_empty())
    }

    /// Tira estes nomes da imagem. `last` diz que ninguém mais a vê.
    pub(crate) fn untag(&self, id: &str, names: &[Name], last: bool) -> Result<Vec<String>> {
        let mut done = Vec::new();
        for Name { team, reference, .. } in names {
            if self.store.remove_name(team, reference)? {
                self.event("image", "untag", &format!("sha256:{id}"), [("name".to_string(), reference.display())].into());
                done.push(format!("etiqueta removida: {}", reference.display()));
            }
        }
        if last {
            self.store.gc_unused(self.images_in_use()?)?;
            self.event("image", "delete", &format!("sha256:{id}"), Default::default());
            done.push(format!("imagem removida: {}", short(id)));
        }
        Ok(done)
    }

    /// IDs das imagens que servem de base para algum contêiner.
    pub(crate) fn images_in_use(&self) -> Result<BTreeSet<String>> {
        Ok(self.every_container(true)?.into_iter().map(|c| c.config.image_id).collect())
    }

    pub fn tag_image(&self, source: &str, target: &str) -> Result<()> {
        let (_, digest) = self.find_image(source)?;
        let target = Reference::parse(target)?;
        if target.digest.is_some() {
            return Err(Error::other("o nome novo não pode ter @sha256"));
        }
        self.store.set_name(&target, &digest)?;
        self.event("image", "tag", &digest.encoded(), [("name".to_string(), target.display())].into());
        Ok(())
    }

    /// Tudo sobre a imagem, com os mesmos nomes de campo do Docker.
    pub fn inspect_image(&self, key: &str) -> Result<Value> {
        let (reference, digest) = self.find_image(key)?;
        let (manifest, config) = self.store.load_image(&digest)?;
        let summary = self.store.summarize(&reference, &digest)?;
        let names = self.names_by_id(&summary.id)?;
        let tags: Vec<String> = names.iter().filter(|n| n.reference.tag.is_some()).map(|n| n.reference.display()).collect();
        Ok(json!({
            "Id": format!("sha256:{}", summary.id),
            "RepoTags": tags,
            "RepoDigests": [format!("{}@{digest}", reference.name())],
            "Created": summary.created,
            "Size": summary.size,
            "Architecture": config.architecture,
            "Os": config.os,
            "Variant": config.variant,
            "Author": config.author,
            "Config": config.config,
            "Env": config.env(),
            "Cmd": config.cmd(),
            "Entrypoint": config.entrypoint(),
            "WorkingDir": config.working_dir(),
            "User": config.user(),
            "Labels": config.config.labels.clone().unwrap_or_default(),
            "ExposedPorts": config.config.exposed_ports.clone().unwrap_or_default(),
            "Volumes": config.config.volumes.clone().unwrap_or_default(),
            "RootFS": {"Type": config.rootfs.fs_type, "Layers": config.rootfs.diff_ids},
            "Layers": manifest.layers.iter().map(|l| l.digest.encoded()).collect::<Vec<_>>(),
            "History": config.history,
            "ManifestDigest": digest.encoded(),
            "Platforms": summary.platforms,
        }))
    }

    /// Como a imagem foi feita, do passo mais novo ao mais antigo.
    pub fn image_history(&self, key: &str) -> Result<Vec<HistoryRow>> {
        let (_, digest) = self.find_image(key)?;
        let (manifest, config) = self.store.load_image(&digest)?;
        let mut sizes = manifest.layers.iter().map(|l| l.size);
        let mut rows: Vec<HistoryRow> = config
            .history
            .into_iter()
            .map(|h| HistoryRow {
                size: if h.empty_layer { None } else { sizes.next() },
                created: h.created,
                created_by: h.created_by.unwrap_or_default(),
                comment: h.comment.unwrap_or_default(),
                empty: h.empty_layer,
            })
            .collect();
        rows.reverse();
        Ok(rows)
    }
}
