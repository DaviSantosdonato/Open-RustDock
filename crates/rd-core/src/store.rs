//! Onde tudo fica guardado, em `~/.rustdock`:
//!
//! ```text
//! config.json                 entradas nos registros
//! repositories.json           nome -> etiqueta -> manifesto
//! equipes/<equipe>/           os nomes e o cache de build só de uma equipe
//! blobs/sha256/<hex>          manifestos, configurações e camadas compactadas
//! rootfs/<id>/                a imagem aberta, base dos contêineres
//! containers/<id>/            cada contêiner
//! volumes/<nome>/_data        volumes
//! tmp/                        no mesmo disco, para trocar de lugar de uma vez
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use fs2::FileExt;
use rand::RngCore;
use serde::Serialize;

use crate::auth::{default_home, AuthConfig};
use crate::digest::Digest;
use crate::error::{Error, Result};
use crate::layer::extract_layer;
use crate::oci::{parse_manifest_or_index, ImageConfig, ImageIndex, ImageManifest, ManifestOrIndex};
use crate::platform::Platform;
use crate::reference::Reference;
use crate::vault::Vault;

type Repositories = BTreeMap<String, BTreeMap<String, Digest>>;

pub fn random_hex(bytes: usize) -> String {
    let mut out = vec![0u8; bytes];
    rand::thread_rng().fill_bytes(&mut out);
    hex::encode(out)
}

/// Identificador de contêiner: 64 letras e números.
pub fn random_id() -> String {
    random_hex(32)
}

#[derive(Clone, Debug)]
pub struct Store {
    root: PathBuf,
    reach: Option<String>,
}

/// Um nome de imagem. Sem equipe, é de todos.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Name {
    pub team: String,
    pub reference: Reference,
    pub digest: Digest,
}

/// Uma linha de `rustdock images`.
#[derive(Clone, Debug, Serialize)]
pub struct ImageSummary {
    /// De que equipe é o nome; vazio é de todos.
    pub team: String,
    /// `docker.io/library/alpine`
    pub repository: String,
    /// `alpine`
    pub name: String,
    /// `<none>` quando foi baixada pelo digest.
    pub tag: String,
    pub manifest_digest: String,
    pub id: String,
    pub size: u64,
    pub created: Option<String>,
    pub platform: Option<String>,
    /// Todas, quando a imagem tem uma versão para cada tipo de computador.
    pub platforms: Vec<String>,
    pub layers: usize,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct GcReport {
    pub blobs_removed: usize,
}

const RESERVE: usize = 256 * 1024;

/// Enquanto existir, a limpeza espera: há imagem sendo baixada ou construída.
pub struct InUse(#[allow(dead_code)] File);

impl Store {
    pub fn open_default() -> Result<Self> {
        Store::open(default_home())
    }

    pub fn open(root: impl Into<PathBuf>) -> Result<Self> {
        let store = Store { root: root.into(), reach: None };
        for dir in [store.blobs_dir(), store.rootfs_dir(), store.containers_dir(), store.volumes_dir(), store.tmp_dir()] {
            fs::create_dir_all(&dir).map_err(|e| Error::io(&dir, e))?;
        }
        store.keep_reserve();
        Ok(store)
    }

    /// O mesmo lugar, visto só por uma equipe. Vazio é quem não tem nenhuma.
    pub fn only(&self, team: &str) -> Store {
        Store { root: self.root.clone(), reach: Some(team.into()) }
    }

    /// Até onde este enxerga: nada é tudo, e vazio é o que não é de ninguém.
    pub fn reach(&self) -> Option<&str> {
        self.reach.as_deref()
    }

    /// Enxerga o que é desta equipe?
    pub fn sees(&self, team: &str) -> bool {
        self.reach().is_none_or(|r| r == team)
    }

    /// A equipe deste, ou vazio.
    pub fn team(&self) -> &str {
        self.reach().unwrap_or_default()
    }

    /// Onde ficam as coisas de uma equipe.
    fn home(&self, team: &str) -> PathBuf {
        if team.is_empty() { self.root.clone() } else { self.root.join("equipes").join(team) }
    }

    /// Os passos prontos de outra equipe contariam o que ela constrói, e quem é
    /// do time poderia deixar algo no cache que o dono do computador usa.
    pub fn build_cache_dir(&self) -> PathBuf {
        let home = if self.reach() == Some("") { self.root.join("equipes/-") } else { self.home(self.team()) };
        home.join("buildcache")
    }

    /// Os que este pode limpar.
    pub fn build_cache_dirs(&self) -> Vec<PathBuf> {
        let mut all = vec![self.build_cache_dir()];
        if self.reach.is_none() {
            all.extend(fs::read_dir(self.root.join("equipes")).into_iter().flatten().flatten().map(|e| e.path().join("buildcache")));
        }
        all
    }

    fn reserve(&self) -> PathBuf {
        self.root.join("reserva")
    }

    /// Um pedaço de disco guardado: com tudo cheio, ainda dá para parar e apagar.
    fn keep_reserve(&self) {
        let path = self.reserve();
        if !path.exists() && fs::write(&path, vec![0; RESERVE]).is_err() {
            let _ = fs::remove_file(&path);
        }
    }

    /// Solta a reserva; `false` se ela já se foi.
    pub fn spend_reserve(&self) -> bool {
        fs::remove_file(self.reserve()).is_ok()
    }

    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn blobs_dir(&self) -> PathBuf {
        self.root.join("blobs").join("sha256")
    }
    pub fn rootfs_dir(&self) -> PathBuf {
        self.root.join("rootfs")
    }
    pub fn containers_dir(&self) -> PathBuf {
        self.root.join("containers")
    }
    pub fn volumes_dir(&self) -> PathBuf {
        self.root.join("volumes")
    }
    pub fn networks_file(&self) -> PathBuf {
        self.root.join("networks.json")
    }
    pub fn tmp_dir(&self) -> PathBuf {
        self.root.join("tmp")
    }

    pub fn temp_path(&self, hint: &str) -> PathBuf {
        self.tmp_dir().join(format!("{hint}-{}", random_hex(8)))
    }

    pub fn load_auth(&self) -> Result<AuthConfig> {
        let mut all = AuthConfig::load(&self.root.join("config.json"))?;
        // Um arquivo de antes do cofre: passa a ser guardado nele.
        let old = all.auths.values().any(|a| a.auth.is_some());
        for (host, entry) in &mut all.auths {
            if let Some(sealed) = entry.sealed.take() {
                let plain = Vault::open(&self.root)?.unseal(&format!("registro {host}"), &sealed)?;
                entry.auth = String::from_utf8(plain).ok();
            }
        }
        if old {
            let _ = self.save_auth(&all);
        }
        Ok(all)
    }

    pub fn save_auth(&self, cfg: &AuthConfig) -> Result<()> {
        let mut closed = cfg.clone();
        for (host, entry) in &mut closed.auths {
            if let Some(plain) = entry.auth.take() {
                entry.sealed = Some(Vault::open(&self.root)?.seal(&format!("registro {host}"), plain.as_bytes())?);
            }
        }
        closed.save(&self.root.join("config.json"))
    }

    // ---------- conteúdo ----------

    pub fn blob_path(&self, digest: &Digest) -> PathBuf {
        self.blobs_dir().join(digest.hex())
    }

    pub fn has_blob(&self, digest: &Digest) -> bool {
        self.blob_path(digest).is_file()
    }

    pub fn put_blob_bytes(&self, bytes: &[u8]) -> Result<Digest> {
        let digest = Digest::sha256_bytes(bytes);
        if self.read_blob(&digest).is_err() {
            write_atomic(&self.blob_path(&digest), bytes)?;
        }
        Ok(digest)
    }

    /// Guarda um arquivo pronto, já no disco do armazenamento, sem copiar.
    pub fn adopt_blob(&self, file: &Path, digest: &Digest) -> Result<()> {
        let to = self.blob_path(digest);
        fs::rename(file, &to).map_err(|e| Error::io(&to, e))
    }

    /// Lê e confere. Só para os pequenos: camadas são lidas aos poucos.
    pub fn read_blob(&self, digest: &Digest) -> Result<Vec<u8>> {
        let bytes = fs::read(self.blob_path(digest)).map_err(|_| Error::Corrupt(format!("falta {digest}")))?;
        let actual = Digest::sha256_bytes(&bytes);
        if actual != *digest {
            return Err(Error::DigestMismatch { what: "arquivo local".into(), expected: digest.encoded(), actual: actual.encoded() });
        }
        Ok(bytes)
    }

    /// A imagem aberta numa pasta só, pronta para servir de base.
    pub fn materialize_rootfs(&self, manifest: &ImageManifest, cfg: &ImageConfig) -> Result<PathBuf> {
        self.open_layers(manifest, cfg, &mut |_, _| {})
    }

    /// Como `materialize_rootfs`, avisando quantas camadas já abriu.
    pub fn open_layers(&self, manifest: &ImageManifest, cfg: &ImageConfig, on_layer: &mut dyn FnMut(usize, usize)) -> Result<PathBuf> {
        let ready = self.rootfs_dir().join(manifest.config.digest.hex());
        if ready.is_dir() {
            return Ok(ready);
        }
        let (layers, ids) = (&manifest.layers, &cfg.rootfs.diff_ids);
        if layers.len() != ids.len() {
            return Err(Error::Corrupt(format!("a imagem diz ter {} camadas e traz {}", ids.len(), layers.len())));
        }
        let tmp = self.temp_path("rootfs");
        let opened = || -> Result<()> {
            fs::create_dir_all(&tmp).map_err(|e| Error::io(&tmp, e))?;
            for (i, (layer, id)) in layers.iter().zip(ids).enumerate() {
                on_layer(i, layers.len());
                let blob = self.blob_path(&layer.digest);
                let file = File::open(&blob).map_err(|_| Error::Corrupt(format!("falta a camada {}; baixe a imagem de novo", layer.digest)))?;
                if let Err(e) = extract_layer(file, &tmp, Some(id)) {
                    // Estragada no disco: sem ela, o próximo download a repõe.
                    if matches!(e, Error::Layer(_) | Error::DigestMismatch { .. }) {
                        let _ = fs::remove_file(&blob);
                    }
                    return Err(e);
                }
            }
            on_layer(layers.len(), layers.len());
            match publish_folder(&tmp, &ready) {
                // Outro processo abriu a mesma imagem antes.
                Err(e) if !ready.is_dir() => Err(Error::io(&ready, e)),
                _ => Ok(()),
            }
        }();
        if tmp.exists() {
            let _ = fs::remove_dir_all(&tmp);
        }
        opened.map(|()| ready)
    }

    // ---------- nomes ----------

    fn load_repositories(&self, team: &str) -> Result<Repositories> {
        let path = self.home(team).join("repositories.json");
        match fs::read(&path) {
            Ok(bytes) if !bytes.is_empty() => serde_json::from_slice(&bytes).map_err(|e| Error::Corrupt(format!("repositories.json: {e}"))),
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(Error::io(&path, e)),
            _ => Ok(Repositories::new()),
        }
    }

    fn change_repositories<T>(&self, team: &str, change: impl FnOnce(&mut Repositories) -> T) -> Result<T> {
        locked(&self.root.join("repositories.lock"), || {
            let mut map = self.load_repositories(team)?;
            let done = change(&mut map);
            map.retain(|_, tags| !tags.is_empty());
            write_atomic(&self.home(team).join("repositories.json"), &serde_json::to_vec_pretty(&map)?)?;
            Ok(done)
        })
    }

    /// Dá o nome `reference` ao manifesto. Quem vem pelo digest fica guardado
    /// com ele no lugar da etiqueta. O de uma equipe não mexe no de mais ninguém.
    pub fn set_name(&self, reference: &Reference, manifest: &Digest) -> Result<()> {
        self.change_repositories(self.team(), |map| {
            map.entry(reference.name()).or_default().insert(reference.reference_or_tag(), manifest.clone());
        })
    }

    /// Diz se o nome existia.
    pub fn remove_name(&self, team: &str, reference: &Reference) -> Result<bool> {
        if !self.sees(team) {
            return Ok(false);
        }
        self.change_repositories(team, |map| map.get_mut(&reference.name()).and_then(|tags| tags.remove(&reference.reference_or_tag())).is_some())
    }

    /// O manifesto que tem esse nome.
    pub fn resolve(&self, reference: &Reference) -> Result<Digest> {
        Ok(self.resolve_name(reference)?.digest)
    }

    /// Uma equipe acha primeiro o dela. Quem vê tudo só acha pelo nome o que é
    /// de todos: uma equipe poderia dar à imagem dela o nome de outra.
    pub fn resolve_name(&self, reference: &Reference) -> Result<Name> {
        let mut teams = vec![self.team()];
        if !self.team().is_empty() {
            teams.push("");
        }
        for team in teams {
            let repositories = self.load_repositories(team)?;
            let Some(tags) = repositories.get(&reference.name()) else { continue };
            let same = |d: &Digest| tags.values().find(|v| *v == d);
            if let Some(digest) = tags.get(&reference.reference_or_tag()).or_else(|| reference.digest.as_ref().and_then(same)) {
                return Ok(Name { team: team.into(), reference: reference.clone(), digest: digest.clone() });
            }
        }
        Err(Error::ImageNotFound(reference.display()))
    }

    /// Os nomes que este enxerga.
    pub fn names(&self) -> Result<Vec<Name>> {
        match self.reach() {
            None => self.every_name(),
            Some("") => self.names_of(""),
            Some(team) => {
                let mut own = self.names_of(team)?;
                let shared = self.names_of("")?;
                own.extend(shared.into_iter().filter(|n| !own.iter().any(|o| o.reference == n.reference)).collect::<Vec<_>>());
                Ok(own)
            }
        }
    }

    /// Os de todo mundo.
    fn every_name(&self) -> Result<Vec<Name>> {
        let mut all = self.names_of("")?;
        for entry in fs::read_dir(self.root.join("equipes")).into_iter().flatten().flatten() {
            all.extend(self.names_of(&entry.file_name().to_string_lossy())?);
        }
        Ok(all)
    }

    fn names_of(&self, team: &str) -> Result<Vec<Name>> {
        let mut out = Vec::new();
        for (repo, tags) in self.load_repositories(team)? {
            let (registry, repository) = repo.split_once('/').unwrap_or(("docker.io", &repo));
            for (tag, manifest) in tags {
                let digest: Option<Digest> = tag.parse().ok();
                let tag = digest.is_none().then_some(tag);
                let reference = Reference { registry: registry.into(), repository: repository.into(), tag, digest };
                out.push(Name { team: team.into(), reference, digest: manifest });
            }
        }
        Ok(out)
    }

    // ---------- imagens ----------

    /// A lista de versões, se for uma imagem para vários tipos de computador.
    pub fn load_index(&self, digest: &Digest) -> Result<Option<ImageIndex>> {
        match parse_manifest_or_index(&self.read_blob(digest)?, None)? {
            ManifestOrIndex::Manifest(_) => Ok(None),
            ManifestOrIndex::Index(index) => Ok(Some(index)),
        }
    }

    /// As versões da imagem que estão no computador. Uma imagem comum só tem ela.
    pub fn versions(&self, digest: &Digest) -> Result<Vec<(Platform, Digest)>> {
        let Some(index) = self.load_index(digest)? else {
            return Ok(vec![(self.load_image(digest)?.1.platform(), digest.clone())]);
        };
        let here = index.manifests.into_iter().filter(|d| self.has_blob(&d.digest));
        Ok(here.filter_map(|d| Some((d.platform.filter(|p| p.os != "unknown")?, d.digest))).collect())
    }

    /// A versão para esta plataforma. Sem dizer qual, a deste computador ou,
    /// se ela não existe, a primeira. Nada se é preciso baixar.
    pub fn version(&self, digest: &Digest, platform: Option<&Platform>) -> Result<Option<Digest>> {
        let all = self.versions(digest)?;
        let host = Platform::host();
        let wanted = platform.unwrap_or(&host);
        if let Some((_, one)) = all.iter().find(|(p, _)| p.same(wanted)) {
            return Ok(Some(one.clone()));
        }
        let exists = self.load_index(digest)?.is_some_and(|i| i.manifests.iter().any(|d| d.platform.as_ref().is_some_and(|p| p.same(wanted))));
        Ok(all.into_iter().next().filter(|_| platform.is_none() && !exists).map(|(_, d)| d))
    }

    /// A imagem só com as versões que estão aqui: a lista de um registro cita
    /// todas, e o comum é ter baixado uma.
    pub fn whole(&self, digest: &Digest) -> Result<Digest> {
        let Some(mut index) = self.load_index(digest)? else { return Ok(digest.clone()) };
        let all = index.manifests.len();
        index.manifests.retain(|d| self.has_blob(&d.digest));
        match &index.manifests[..] {
            [] => Err(Error::Corrupt(format!("nenhuma versão de {digest} está no computador"))),
            [one] => Ok(one.digest.clone()),
            some if some.len() == all => Ok(digest.clone()),
            _ => self.put_blob_bytes(&serde_json::to_vec(&index)?),
        }
    }

    /// O manifesto; numa imagem com várias versões, o da que roda aqui.
    pub fn load_manifest(&self, digest: &Digest) -> Result<ImageManifest> {
        match parse_manifest_or_index(&self.read_blob(digest)?, None)? {
            ManifestOrIndex::Manifest(m) => Ok(m),
            ManifestOrIndex::Index(_) => {
                let first = || Ok::<_, Error>(self.versions(digest)?.into_iter().next().map(|(_, d)| d));
                let one = self.version(digest, None)?.map_or_else(first, |d| Ok(Some(d)))?.ok_or_else(|| Error::Corrupt(format!("nenhuma versão de {digest} está no computador")))?;
                match parse_manifest_or_index(&self.read_blob(&one)?, None)? {
                    ManifestOrIndex::Manifest(m) => Ok(m),
                    ManifestOrIndex::Index(_) => Err(Error::UnsupportedImageFormat("lista de imagens dentro de outra".into())),
                }
            }
        }
    }

    pub fn load_image(&self, manifest: &Digest) -> Result<(ImageManifest, ImageConfig)> {
        let manifest = self.load_manifest(manifest)?;
        let config = serde_json::from_slice(&self.read_blob(&manifest.config.digest)?)?;
        Ok((manifest, config))
    }

    pub fn list_images(&self) -> Result<Vec<ImageSummary>> {
        let names = self.names()?;
        let mut out: Vec<_> = names.iter().filter_map(|n| Some(ImageSummary { team: n.team.clone(), ..self.summarize(&n.reference, &n.digest).ok()? })).collect();
        out.sort_by(|a, b| (&a.name, &a.tag).cmp(&(&b.name, &b.tag)));
        Ok(out)
    }

    pub fn summarize(&self, reference: &Reference, digest: &Digest) -> Result<ImageSummary> {
        let (manifest, cfg) = self.load_image(digest)?;
        Ok(ImageSummary {
            team: String::new(),
            repository: reference.name(),
            name: reference.short_name(),
            tag: reference.tag.clone().unwrap_or_else(|| "<none>".into()),
            manifest_digest: digest.encoded(),
            id: manifest.config.digest.hex().to_string(),
            size: manifest.config.size + manifest.layers.iter().map(|l| l.size).sum::<u64>(),
            platform: cfg.os.zip(cfg.architecture).map(|(os, arch)| format!("{os}/{arch}")),
            platforms: self.versions(digest)?.iter().map(|(p, _)| p.to_string()).collect(),
            created: cfg.created.or_else(|| cfg.history.into_iter().rev().find_map(|h| h.created)),
            layers: manifest.layers.len(),
        })
    }

    // ---------- limpeza ----------

    pub fn in_use(&self) -> Result<InUse> {
        let file = self.gc_lock()?;
        FileExt::lock_shared(&file).map_err(|e| Error::io(&self.root, e))?;
        Ok(InUse(file))
    }

    /// A trava de quem vai apagar coisas de build. Nada se há um em andamento.
    pub fn idle(&self) -> Result<Option<InUse>> {
        let file = self.gc_lock()?;
        Ok(file.try_lock_exclusive().is_ok().then_some(InUse(file)))
    }

    fn gc_lock(&self) -> Result<File> {
        let path = self.root.join("gc.lock");
        File::options().create(true).write(true).truncate(false).open(&path).map_err(|e| Error::io(&path, e))
    }

    /// Apaga o que nenhum nome usa mais, menos a base das imagens em `in_use`.
    /// Com um download ou build em andamento não faz nada: fica para a próxima.
    pub fn gc_unused(&self, in_use: BTreeSet<String>) -> Result<GcReport> {
        let lock = self.gc_lock()?;
        if lock.try_lock_exclusive().is_err() {
            return Ok(GcReport::default());
        }
        let (mut blobs, mut rootfs) = (BTreeSet::new(), in_use);
        for digest in self.every_name()?.into_iter().map(|n| n.digest) {
            blobs.insert(digest.hex().to_string());
            // Um manifesto que não abre não diz o que usa: melhor não apagar nada.
            let children = self.load_index(&digest)?.map(|i| i.manifests.into_iter().map(|d| d.digest).filter(|d| self.has_blob(d)).collect());
            for one in children.unwrap_or_else(|| vec![digest]) {
                let manifest = self.load_manifest(&one)?;
                blobs.insert(one.hex().to_string());
                blobs.extend(manifest.layers.iter().chain([&manifest.config]).map(|d| d.digest.hex().to_string()));
                rootfs.insert(manifest.config.digest.hex().to_string());
            }
        }
        let blobs_removed = keep_only(&self.blobs_dir(), |name, _| blobs.contains(name));
        keep_only(&self.rootfs_dir(), |name, _| rootfs.contains(name));
        // Sobras de quando o computador desligou no meio.
        let day = Duration::from_secs(24 * 3600);
        keep_only(&self.tmp_dir(), |_, age| age < day);
        Ok(GcReport { blobs_removed })
    }

    /// Tudo o que as imagens ocupam.
    pub fn blobs_size(&self) -> u64 {
        Store::dir_size(&self.blobs_dir()) + Store::dir_size(&self.rootfs_dir())
    }

    /// Bytes de um arquivo ou de uma pasta inteira, sem seguir links.
    pub fn dir_size(path: &Path) -> u64 {
        match fs::symlink_metadata(path) {
            Ok(m) if m.is_file() => m.len(),
            Ok(m) if m.is_dir() => fs::read_dir(path).into_iter().flatten().flatten().map(|e| Store::dir_size(&e.path())).sum(),
            _ => 0,
        }
    }
}

/// Apaga da pasta o que `keep` recusar e conta quantos saíram.
fn keep_only(dir: &Path, keep: impl Fn(&str, Duration) -> bool) -> usize {
    let mut removed = 0;
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let modified = entry.metadata().and_then(|m| m.modified()).unwrap_or_else(|_| SystemTime::now());
        if keep(&entry.file_name().to_string_lossy(), modified.elapsed().unwrap_or_default()) {
            continue;
        }
        let path = entry.path();
        let is_dir = entry.file_type().is_ok_and(|t| t.is_dir());
        removed += usize::from(if is_dir { fs::remove_dir_all(path) } else { fs::remove_file(path) }.is_ok());
    }
    removed
}

/// Roda `f` com a trava do arquivo `path`. Vale entre processos diferentes.
pub fn locked<T>(path: &Path, f: impl FnOnce() -> Result<T>) -> Result<T> {
    let file = File::options().create(true).write(true).truncate(false).open(path).map_err(|e| Error::io(path, e))?;
    file.lock_exclusive().map_err(|e| Error::io(path, e))?;
    let result = f();
    let _ = fs2::FileExt::unlock(&file);
    result
}

/// Põe uma pasta pronta no lugar dela. Antes o disco confirma tudo: se a luz
/// caísse logo depois, ela ficaria valendo com arquivos vazios.
pub fn publish_folder(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        if unsafe { libc::syncfs(File::open(from)?.as_raw_fd()) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    fs::rename(from, to)
}

/// Escreve um arquivo de forma atômica (temporário + rename).
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| Error::io(parent, e))?;
    }
    let tmp = path.with_file_name(format!(
        ".{}.tmp-{}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("file"),
        random_hex(4)
    ));
    {
        let mut f = File::create(&tmp).map_err(|e| Error::io(&tmp, e))?;
        let saved = f.write_all(bytes).and_then(|()| match f.sync_all() {
            // Há discos de rede que não sabem confirmar.
            Err(e) if matches!(e.raw_os_error(), Some(libc::EINVAL | libc::ENOSYS)) => Ok(()),
            other => other,
        });
        if let Err(e) = saved {
            let _ = fs::remove_file(&tmp);
            return Err(Error::io(path, e));
        }
    }
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        Error::io(path, e)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_store() -> Store {
        Store::open(std::env::temp_dir().join(format!("rd-store-{}", random_hex(6)))).unwrap()
    }

    fn image(store: &Store, id: &str) -> Digest {
        let config = store.put_blob_bytes(format!(r#"{{"author":"{id}"}}"#).as_bytes()).unwrap();
        let manifest = format!(r#"{{"schemaVersion":2,"config":{{"mediaType":"x","digest":"{config}","size":1}},"layers":[]}}"#);
        store.put_blob_bytes(manifest.as_bytes()).unwrap()
    }

    #[test]
    fn content_is_checked_and_repaired() {
        let store = tmp_store();
        let d = store.put_blob_bytes(b"ola").unwrap();
        fs::write(store.blob_path(&d), b"estragado").unwrap();
        assert!(store.read_blob(&d).is_err());
        store.put_blob_bytes(b"ola").unwrap();
        assert_eq!(store.read_blob(&d).unwrap(), b"ola");
        let _ = fs::remove_dir_all(store.root());
    }

    #[test]
    fn an_image_with_two_versions() {
        let store = tmp_store();
        let entry = |id: &str, platform: &str| {
            let digest = image(&store, id);
            let platform = Platform::parse(platform).unwrap();
            format!(r#"{{"mediaType":"m","digest":"{digest}","size":1,"platform":{}}}"#, serde_json::to_string(&platform).unwrap())
        };
        let list = [entry("riscv", "linux/riscv64"), entry("daqui", &Platform::host().to_string()), entry("prova", "unknown/unknown")];
        let index = store.put_blob_bytes(format!(r#"{{"schemaVersion":2,"manifests":[{}]}}"#, list.join(",")).as_bytes()).unwrap();
        store.set_name(&Reference::parse("x:1").unwrap(), &index).unwrap();
        assert_eq!(store.gc_unused(BTreeSet::new()).unwrap().blobs_removed, 0);
        assert_eq!(store.load_image(&index).unwrap().1.author.as_deref(), Some("daqui"));
        assert_eq!(store.list_images().unwrap()[0].platforms.len(), 2);
        let other = store.version(&index, Some(&Platform::new("linux", "riscv64", None))).unwrap().unwrap();
        assert_eq!(store.load_image(&other).unwrap().1.author.as_deref(), Some("riscv"));
        assert!(store.version(&index, Some(&Platform::new("linux", "s390x", None))).unwrap().is_none());
        let _ = fs::remove_dir_all(store.root());
    }

    #[test]
    fn names_and_cleaning() {
        let store = tmp_store();
        let (a, b, loose) = (image(&store, "a"), image(&store, "b"), image(&store, "solta"));
        let tagged = Reference::parse("x:1").unwrap();
        let other = Digest::sha256_bytes(b"lista");
        let pinned = Reference::parse(&format!("x@{other}")).unwrap();
        store.set_name(&tagged, &a).unwrap();
        store.set_name(&pinned, &b).unwrap();
        assert_eq!((store.resolve(&tagged).unwrap(), store.resolve(&pinned).unwrap()), (a.clone(), b));
        assert_eq!(store.resolve(&Reference::parse(&format!("x@{a}")).unwrap()).unwrap(), a);
        assert_eq!(store.names().unwrap().len(), 2);
        assert_eq!(store.list_images().unwrap().iter().filter(|s| s.tag == "<none>").count(), 1);

        fs::create_dir(store.rootfs_dir().join("usada")).unwrap();
        let busy = store.in_use().unwrap();
        assert_eq!(store.gc_unused(BTreeSet::new()).unwrap().blobs_removed, 0);
        drop(busy);
        assert_eq!(store.gc_unused(BTreeSet::from(["usada".into()])).unwrap().blobs_removed, 2);
        assert!(!store.has_blob(&loose) && store.rootfs_dir().join("usada").exists());
        assert!(store.remove_name("", &tagged).unwrap() && !store.remove_name("", &tagged).unwrap());
        assert!(store.resolve(&tagged).is_err());
        let _ = fs::remove_dir_all(store.root());
    }
}
