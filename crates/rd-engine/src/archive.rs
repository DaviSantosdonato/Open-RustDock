//! Imagens em arquivo: `save`, `load` e `import`.
//!
//! O arquivo traz os dois índices ao mesmo tempo, o do padrão OCI
//! (`index.json`) e o do Docker (`manifest.json`), como o Docker de hoje faz.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::Path;

use flate2::write::GzEncoder;
use flate2::Compression;
use rd_core::digest::Hashing;
use rd_core::error::{Error, Result};
use rd_core::layer::{decoded, resolve_in_root, LayerDiff};
use rd_core::oci::*;
use rd_core::reference::Reference;
use rd_core::{Digest, Platform};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tar::{Builder, Header};

use crate::container::unpack;
use crate::util::now_rfc3339;
use crate::Engine;

const NAME: &str = "io.containerd.image.name";
/// O nome que o motor dá a uma imagem sem nome, para a limpeza não a levar.
pub(crate) const UNNAMED: &str = "rustdock-build:untagged-";

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct DockerEntry {
    config: String,
    #[serde(default)]
    repo_tags: Option<Vec<String>>,
    layers: Vec<String>,
}

fn descriptor(media_type: &str, digest: Digest, size: u64) -> Descriptor {
    Descriptor { media_type: media_type.into(), digest, size, platform: None, annotations: None, artifact_type: None }
}

pub(crate) fn layer_entry(layer: &LayerDiff) -> Descriptor {
    descriptor(MEDIA_TYPE_OCI_LAYER_GZIP, layer.digest.clone(), layer.size)
}

pub(crate) fn history(by: String, comment: Option<String>, empty_layer: bool) -> HistoryEntry {
    HistoryEntry { created: Some(now_rfc3339()), created_by: Some(by), comment, empty_layer, ..Default::default() }
}

fn failed(e: io::Error) -> Error {
    Error::other(format!("ler o arquivo de imagens: {e}"))
}

/// O sha256 e o tamanho de um arquivo.
fn digest_of(path: &Path) -> Result<(Digest, u64)> {
    let mut file = Hashing::new(File::open(path).map_err(|e| Error::io(path, e))?);
    io::copy(&mut file, &mut io::sink()).map_err(|e| Error::io(path, e))?;
    let (_, digest, size) = file.finish();
    Ok((digest, size))
}

/// O `Header::new_gnu` deixa o dono em branco, e nem todo programa aceita.
fn file_header() -> Header {
    let mut header = Header::new_gnu();
    header.set_mode(0o644);
    header.set_uid(0);
    header.set_gid(0);
    header.set_mtime(0);
    header
}

impl Engine {
    /// Guarda uma imagem nova e devolve o ID. Sem nome, ganha um provisório.
    pub(crate) fn keep_image(&self, mut manifest: ImageManifest, mut config: ImageConfig, names: &[Reference]) -> Result<String> {
        config.created = Some(now_rfc3339());
        // De quem é o contêiner não vai junto com a imagem dele.
        config.config.labels.get_or_insert_default().remove(crate::TEAM);
        let bytes = serde_json::to_vec(&config)?;
        manifest.config = descriptor(MEDIA_TYPE_OCI_CONFIG, self.store.put_blob_bytes(&bytes)?, bytes.len() as u64);
        manifest.media_type = Some(MEDIA_TYPE_OCI_MANIFEST.into());
        let digest = self.store.put_blob_bytes(&serde_json::to_vec(&manifest)?)?;
        self.name_image(&digest, names)
    }

    fn name_image(&self, digest: &Digest, names: &[Reference]) -> Result<String> {
        let id = self.store.load_manifest(digest)?.config.digest.hex().to_string();
        if names.is_empty() && !self.store.names()?.iter().any(|n| n.digest == *digest) {
            self.store.set_name(&Reference::parse(&format!("{UNNAMED}{}", &id[..12]))?, digest)?;
        }
        for name in names {
            self.store.set_name(name, digest)?;
        }
        Ok(id)
    }

    /// Escreve as imagens em um tar que o Docker e outros programas abrem.
    pub fn save_images(&self, keys: &[String], out: impl Write) -> Result<()> {
        let mut images: BTreeMap<String, (Digest, BTreeSet<String>)> = BTreeMap::new();
        for key in keys {
            let (reference, digest) = self.find_image(key)?;
            let asked = Reference::parse(key).is_ok_and(|r| r == reference) && reference.tag.is_some();
            let names = &mut images.entry(digest.encoded()).or_insert_with(|| (digest, BTreeSet::new())).1;
            if asked && !reference.display().starts_with(UNNAMED) {
                names.insert(reference.display());
            }
        }
        self.write_images(images.into_values(), out)
    }

    /// Escreve estas imagens, cada uma com os nomes que vai ter no arquivo.
    pub fn write_images(&self, images: impl IntoIterator<Item = (Digest, BTreeSet<String>)>, out: impl Write) -> Result<()> {
        let mut tar = Builder::new(out);
        let bad = |e: io::Error| Error::other(format!("gravar o arquivo de imagens: {e}"));
        let mut put = |name: &str, bytes: &[u8]| {
            let mut header = file_header();
            header.set_size(bytes.len() as u64);
            tar.append_data(&mut header, name, bytes).map_err(bad)
        };
        let (mut index, mut docker, mut blobs) = (Vec::new(), Vec::new(), BTreeMap::new());
        let path_of = |d: &Digest| format!("blobs/sha256/{}", d.hex());
        for (digest, names) in images {
            let (digest, names) = (&self.store.whole(&digest)?, &names);
            let manifest = self.store.load_manifest(digest)?;
            let size = self.store.read_blob(digest)?.len() as u64;
            blobs.insert(path_of(digest), self.store.blob_path(digest));
            let list = self.store.load_index(digest)?;
            let children = list.as_ref().map(|i| i.manifests.iter().map(|d| d.digest.clone()).collect());
            for one in children.unwrap_or_else(|| vec![digest.clone()]) {
                let version = self.store.load_manifest(&one)?;
                for part in version.layers.iter().chain([&version.config]).map(|d| &d.digest).chain([&one]) {
                    blobs.insert(path_of(part), self.store.blob_path(part));
                }
            }
            let kind = list.map_or_else(|| manifest.media_type_or_default().to_string(), |i| i.media_type.unwrap_or_else(|| MEDIA_TYPE_OCI_INDEX.into()));
            let mut entry = descriptor(&kind, digest.clone(), size);
            if names.is_empty() {
                index.push(entry.clone());
            }
            for name in names {
                let full = Reference::parse(name)?;
                let tag = full.tag.clone().unwrap_or_default();
                entry.annotations = Some([(NAME.to_string(), format!("{}:{tag}", full.name())), ("org.opencontainers.image.ref.name".into(), tag)].into());
                index.push(entry.clone());
            }
            docker.push(DockerEntry {
                config: path_of(&manifest.config.digest),
                repo_tags: Some(names.iter().cloned().collect::<Vec<_>>()).filter(|n| !n.is_empty()),
                layers: manifest.layers.iter().map(|l| path_of(&l.digest)).collect(),
            });
        }
        put("oci-layout", br#"{"imageLayoutVersion":"1.0.0"}"#)?;
        put("index.json", &serde_json::to_vec(&json!({"schemaVersion": 2, "mediaType": MEDIA_TYPE_OCI_INDEX, "manifests": index}))?)?;
        put("manifest.json", &serde_json::to_vec(&docker)?)?;
        for (name, path) in blobs {
            let file = File::open(&path).map_err(|_| Error::other("falta uma parte da imagem no computador; baixe de novo"))?;
            let mut header = file_header();
            header.set_size(file.metadata().map_err(bad)?.len());
            tar.append_data(&mut header, name, file).map_err(bad)?;
        }
        tar.into_inner().and_then(|mut out| out.flush()).map_err(bad)
    }

    /// Lê imagens de um arquivo do `save` daqui, do Docker ou de outro
    /// programa. Devolve o nome de cada uma, ou o ID das que não têm.
    pub fn load_images(&self, from: impl Read) -> Result<Vec<String>> {
        let _busy = self.store.in_use()?;
        let dir = self.store.temp_path("load");
        fs::create_dir_all(&dir).map_err(|e| Error::io(&dir, e))?;
        let done = decoded(from).map_err(failed).and_then(|from| unpack(from, &dir, None, false)).and_then(|()| self.load_folder(&dir));
        let _ = fs::remove_dir_all(&dir);
        done
    }

    fn load_folder(&self, dir: &Path) -> Result<Vec<String>> {
        // O arquivo pode trazer links: eles só valem dentro da própria pasta.
        let inside = |name: &str| resolve_in_root(dir, Path::new(name), true);
        let read = |name: &str| -> Result<Vec<u8>> {
            let path = inside(name)?;
            fs::read(&path).or_else(|_| {
                // Esta parte já pode ter ido para o lugar definitivo.
                let kept = name.strip_prefix("blobs/sha256/").and_then(|hex| Digest::from_hex(hex).ok());
                kept.and_then(|d| self.store.read_blob(&d).ok()).ok_or_else(|| Error::other(format!("falta {name} no arquivo de imagens")))
            })
        };
        let mut found: Vec<(Digest, Vec<Reference>)> = Vec::new();
        if inside("index.json")?.is_file() {
            let index: ImageIndex = serde_json::from_slice(&read("index.json")?)?;
            for entry in &index.manifests {
                let Some(digest) = self.load_oci(entry, &read, &inside, 0)? else { continue };
                let notes = entry.annotations.clone().unwrap_or_default();
                let name = notes.get(NAME).or_else(|| notes.get("org.opencontainers.image.ref.name").filter(|n| n.contains([':', '/'])));
                let name = name.and_then(|n| Reference::parse(n).ok());
                match found.iter_mut().find(|(d, _)| *d == digest) {
                    Some((_, names)) => names.extend(name),
                    None => found.push((digest, name.into_iter().collect())),
                }
            }
        }
        if inside("manifest.json")?.is_file() {
            for entry in serde_json::from_slice::<Vec<DockerEntry>>(&read("manifest.json")?)? {
                let names = entry.repo_tags.iter().flatten().map(|t| Reference::parse(t)).collect::<Result<Vec<_>>>()?;
                let config = Digest::sha256_bytes(&read(&entry.config)?);
                // A mesma imagem do outro índice: só faltam os nomes.
                let has = |d: &Digest| self.store.load_manifest(d).is_ok_and(|m| m.config.digest == config);
                let known = found.iter_mut().find(|(d, _)| self.store.versions(d).is_ok_and(|all| all.iter().any(|(_, one)| has(one))));
                match known {
                    Some((_, list)) => list.extend(names),
                    None => found.push((self.load_docker(&entry, &read, &inside)?, names)),
                }
            }
        }
        if found.is_empty() {
            return Err(Error::other("o arquivo não tem imagens; para um tar de arquivos soltos use `rustdock import`"));
        }
        let mut out = Vec::new();
        for (digest, mut names) in found {
            names.sort_by_key(Reference::display);
            names.dedup();
            // Confere cada camada agora, e não quando for usar.
            let (manifest, config) = self.store.load_image(&digest)?;
            self.store.materialize_rootfs(&manifest, &config)?;
            let id = self.name_image(&digest, &names)?;
            self.event("image", "load", &format!("sha256:{id}"), Default::default());
            out.extend(names.iter().map(Reference::display));
            if names.is_empty() {
                out.push(format!("sha256:{id}"));
            }
        }
        Ok(out)
    }

    /// `None` se é de outro tipo de computador ou não é uma imagem.
    fn load_oci(
        &self,
        entry: &Descriptor,
        read: &dyn Fn(&str) -> Result<Vec<u8>>,
        inside: &dyn Fn(&str) -> Result<std::path::PathBuf>,
        depth: u8,
    ) -> Result<Option<Digest>> {
        let path = |d: &Digest| format!("blobs/sha256/{}", d.hex());
        let bytes = read(&path(&entry.digest))?;
        if Digest::sha256_bytes(&bytes) != entry.digest {
            return Err(Error::other("o arquivo de imagens está estragado"));
        }
        match parse_manifest_or_index(&bytes, Some(&entry.media_type))? {
            ManifestOrIndex::Index(index) if depth < 3 => {
                // Com todas as versões no arquivo, a imagem entra inteira.
                let here = |d: &Descriptor| inside(&path(&d.digest)).is_ok_and(|p| p.is_file()) || self.store.has_blob(&d.digest);
                let real = index.manifests.iter().filter(|d| d.platform.as_ref().is_some_and(|p| p.os != "unknown")).count();
                if real > 1 && index.manifests.iter().all(here) {
                    for entry in &index.manifests {
                        if self.load_oci(entry, read, inside, 3)?.is_none() {
                            return Ok(None);
                        }
                    }
                    return Ok(Some(self.store.put_blob_bytes(&bytes)?));
                }
                let host = Platform::host();
                let fits = |d: &&Descriptor| d.platform.as_ref().is_none_or(|p| host.matches(&p.os, &p.architecture, p.variant.as_deref()));
                for entry in index.manifests.iter().filter(fits).filter(|d| inside(&path(&d.digest)).is_ok_and(|p| p.is_file())) {
                    if let Some(digest) = self.load_oci(entry, read, inside, depth + 1)? {
                        return Ok(Some(digest));
                    }
                }
                Ok(None)
            }
            ManifestOrIndex::Index(_) => Ok(None),
            ManifestOrIndex::Manifest(manifest) => {
                for part in manifest.layers.iter().chain([&manifest.config]) {
                    if self.store.has_blob(&part.digest) {
                        continue;
                    }
                    let file = inside(&path(&part.digest))?;
                    if !file.is_file() || digest_of(&file)?.0 != part.digest {
                        return Err(Error::other(format!("falta a parte {} no arquivo de imagens", part.digest)));
                    }
                    self.store.adopt_blob(&file, &part.digest)?;
                }
                Ok(Some(self.store.put_blob_bytes(&bytes)?))
            }
        }
    }

    /// O formato antigo do Docker, com uma pasta por camada.
    fn load_docker(&self, entry: &DockerEntry, read: &dyn Fn(&str) -> Result<Vec<u8>>, inside: &dyn Fn(&str) -> Result<std::path::PathBuf>) -> Result<Digest> {
        let config = read(&entry.config)?;
        let mut layers = Vec::new();
        for name in &entry.layers {
            let path = inside(name)?;
            let mut head = [0u8; 4];
            let n = File::open(&path).and_then(|mut f| f.read(&mut head)).map_err(|_| Error::other(format!("falta {name} no arquivo de imagens")))?;
            if head[..n].starts_with(&[0x1f, 0x8b]) || head[..n] == [0x28, 0xb5, 0x2f, 0xfd] {
                let (digest, size) = digest_of(&path)?;
                // Duas camadas iguais apontam para o mesmo arquivo.
                let copy = self.store.temp_path("layer");
                fs::copy(&path, &copy).map_err(|e| Error::io(&copy, e))?;
                self.store.adopt_blob(&copy, &digest)?;
                layers.push(descriptor(if head[0] == 0x1f { MEDIA_TYPE_OCI_LAYER_GZIP } else { MEDIA_TYPE_OCI_LAYER_ZSTD }, digest, size));
            } else {
                layers.push(layer_entry(&self.keep_layer(File::open(&path).map_err(|e| Error::io(&path, e))?)?));
            }
        }
        let manifest = ImageManifest {
            schema_version: 2,
            media_type: Some(MEDIA_TYPE_OCI_MANIFEST.into()),
            config: descriptor(MEDIA_TYPE_OCI_CONFIG, self.store.put_blob_bytes(&config)?, config.len() as u64),
            layers,
            annotations: None,
        };
        self.store.put_blob_bytes(&serde_json::to_vec(&manifest)?)
    }

    /// Guarda um tar como camada, compactado.
    fn keep_layer(&self, from: impl Read) -> Result<LayerDiff> {
        let file = self.store.temp_path("layer");
        let made = (|| -> io::Result<LayerDiff> {
            let mut from = Hashing::new(from);
            let mut gzip = GzEncoder::new(Hashing::new(File::create(&file)?), Compression::new(6));
            io::copy(&mut from, &mut gzip)?;
            let (_, diff_id, uncompressed_size) = from.finish();
            let (_, digest, size) = gzip.finish()?.finish();
            Ok(LayerDiff { diff_id, digest, size, uncompressed_size })
        })();
        let kept = made.map_err(failed).and_then(|l| self.store.adopt_blob(&file, &l.digest).map(|()| l));
        let _ = fs::remove_file(&file);
        kept
    }

    /// Faz uma imagem de uma camada só com um tar de arquivos.
    pub fn import_image(&self, from: impl Read, name: Option<&str>, message: Option<String>, changes: &[String]) -> Result<String> {
        let name = name.map(Reference::parse).transpose()?;
        let _busy = self.store.in_use()?;
        let layer = self.keep_layer(decoded(from).map_err(failed)?)?;
        let host = Platform::host();
        let config = ImageConfig {
            os: Some(host.os),
            architecture: Some(host.architecture),
            rootfs: RootFs { fs_type: "layers".into(), diff_ids: vec![layer.diff_id.clone()] },
            history: vec![history("rustdock import".into(), message, false)],
            ..Default::default()
        };
        let config = crate::build::with_changes(config, changes)?;
        let entry = layer_entry(&layer);
        let manifest = ImageManifest { schema_version: 2, media_type: None, config: entry.clone(), layers: vec![entry], annotations: None };
        let id = self.keep_image(manifest, config, name.as_slice())?;
        self.event("image", "import", &format!("sha256:{id}"), Default::default());
        Ok(id)
    }

    /// Remove imagens que ninguém usa: só as sem nome ou, com `all`, todas as
    /// que não têm contêiner. Devolve o que saiu e o espaço liberado.
    pub fn prune_images(&self, all: bool) -> Result<(Vec<String>, u64)> {
        let before = self.store.blobs_size();
        let used = self.images_in_use()?;
        let (mut done, mut seen) = (Vec::new(), BTreeSet::new());
        for name in self.store.names()?.into_iter().filter(|n| self.store.sees(&n.team)) {
            let Ok(manifest) = self.store.load_manifest(&name.digest) else { continue };
            let id = manifest.config.digest.hex().to_string();
            let unnamed = name.reference.tag.is_none() || name.reference.display().starts_with(UNNAMED);
            if used.contains(&id) || !(all || unnamed) || !seen.insert((id.clone(), name.team.clone())) {
                continue;
            }
            if all {
                done.extend(self.remove_image(&id, false).unwrap_or_default());
            } else {
                // Pelo ID sairiam também os outros nomes, que alguém pode querer.
                let last = !self.store.names()?.iter().any(|n| *n != name && self.store.load_manifest(&n.digest).is_ok_and(|m| m.config.digest == manifest.config.digest));
                done.extend(self.untag(&id, &[name], last)?);
            }
        }
        self.store.gc_unused(used)?;
        Ok((done, before.saturating_sub(self.store.blobs_size())))
    }
}
