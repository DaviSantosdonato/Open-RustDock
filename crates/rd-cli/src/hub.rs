//! O Hub próprio: um registro de imagens neste computador, sem conta nem
//! limite. Aqui está o que ele guarda; quem atende fica em `serve/hub.rs`, e
//! o time, pela rede, em `serve/hub/door.rs`.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{anyhow, bail, ensure, Context, Result};
use rd_core::platform::Platform;
use rd_core::registry::signature::{self, signed_by_tag, tag_of};
use rd_core::sign::{self, PublicKey, Signature};
use rd_core::store::{locked, random_hex, write_atomic};
use rd_core::Digest;
use rd_engine::Engine;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};

use crate::args::HubCmd;
use crate::output::{Progress, Table};

pub const PORT: u16 = 5000;
/// A do time, na rede, com criptografia e senha.
pub const NET_PORT: u16 = 5443;

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub on: bool,
    pub port: u16,
    /// Atende também o time, pela rede.
    pub net: bool,
    pub net_port: u16,
    /// Muda a cada pedido para ligar: uma falha antiga é tentada de novo.
    pub asked: String,
}

impl Default for Config {
    fn default() -> Config {
        Config { on: false, port: PORT, net: false, net_port: NET_PORT, asked: String::new() }
    }
}

/// Como ele está, para quem pergunta de fora.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    /// `off`, `on` ou `error`.
    pub state: String,
    pub error: String,
    /// O pedido a que este estado responde.
    pub asked: String,
    /// O motor que cuida dele.
    pub engine: u32,
}

impl State {
    pub fn alive(&self) -> bool {
        serving(self.engine)
    }
}

/// Este processo é um motor que atende?
pub fn serving(pid: u32) -> bool {
    pid > 0 && std::fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|c| c.split(|b| *b == 0).any(|w| w == b"serve"))
}

/// Um manifesto guardado e o que ele usa, com o tamanho de cada parte.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Kept {
    pub kind: String,
    pub size: u64,
    pub parts: BTreeMap<String, u64>,
    /// As versões de uma lista: para outros tipos de computador.
    pub children: Vec<String>,
    /// A imagem de que este fala, se for uma assinatura ou outro anexo.
    pub subject: String,
    pub platform: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Named {
    pub digest: String,
    pub pushed: String,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Repo {
    pub tags: BTreeMap<String, Named>,
    pub manifests: BTreeMap<String, Kept>,
}

impl Repo {
    /// Os manifestos que algum nome alcança, com as versões e os anexos deles.
    fn reached(&self) -> BTreeSet<String> {
        let mut found = BTreeSet::new();
        let mut next: Vec<String> = self.tags.values().map(|t| t.digest.clone()).collect();
        while let Some(digest) = next.pop() {
            let Some(kept) = self.manifests.get(&digest) else { continue };
            next.extend(kept.children.iter().filter(|c| !found.contains(*c)).cloned());
            next.extend(self.manifests.iter().filter(|(d, m)| m.subject == digest && !found.contains(*d)).map(|(d, _)| d.clone()));
            found.insert(digest);
        }
        found
    }

    /// Tira as assinaturas de imagens que já não estão em `alive`.
    fn forget_signatures(&mut self, alive: &BTreeSet<String>) -> Vec<Kept> {
        let lost = |tag: &String| signed_by_tag(tag).is_some_and(|hex| !alive.contains(&format!("sha256:{hex}")));
        let gone: Vec<String> = self.tags.iter().filter(|(tag, _)| lost(tag)).map(|(_, at)| at.digest.clone()).collect();
        self.tags.retain(|tag, _| !lost(tag));
        let reached = self.reached();
        gone.iter().filter(|d| !reached.contains(*d)).filter_map(|d| self.manifests.remove(d).map(|k| with_itself(d, k))).collect()
    }

    /// Tira os manifestos que nenhum nome alcança mais.
    fn forget_loose(&mut self) -> Vec<Kept> {
        let reached = self.reached();
        let gone: Vec<String> = self.manifests.keys().filter(|d| !reached.contains(*d)).cloned().collect();
        gone.iter().filter_map(|d| self.manifests.remove(d).map(|k| with_itself(d, k))).collect()
    }
}

/// O próprio manifesto também ocupa um arquivo.
fn with_itself(digest: &str, mut kept: Kept) -> Kept {
    kept.parts.insert(digest.into(), kept.size);
    kept
}

pub type Index = BTreeMap<String, Repo>;

/// Por que um pedido não serve, no nome que os registros dão a cada motivo.
#[derive(Debug)]
pub struct Refused(pub u16, pub &'static str, pub String);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.2)
    }
}

impl std::error::Error for Refused {}

pub fn refused(status: u16, code: &'static str, why: impl Into<String>) -> anyhow::Error {
    anyhow!(Refused(status, code, why.into()))
}

/// Um nome que cabe em qualquer registro: `loja/web`.
pub fn good_name(name: &str) -> bool {
    let word = |w: &str| {
        let edge = |b: Option<&u8>| b.is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
        edge(w.as_bytes().first()) && edge(w.as_bytes().last()) && w.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b)) && !w.contains("..")
    };
    name.len() <= 255 && name.split('/').all(word)
}

pub fn good_tag(tag: &str) -> bool {
    (1..=128).contains(&tag.len()) && !tag.starts_with(['.', '-']) && tag.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

pub struct Hub {
    root: PathBuf,
    /// As camadas do motor. As que são iguais ficam no disco uma vez só.
    engine: PathBuf,
}

impl Hub {
    pub fn at(store: &Path) -> Hub {
        Hub { root: store.join("hub"), engine: store.join("blobs").join("sha256") }
    }

    pub fn of(engine: &Engine) -> Hub {
        Hub::at(engine.store.root())
    }

    fn read<T: DeserializeOwned + Default>(&self, file: &str) -> Result<T> {
        let path = self.root.join(file);
        match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).with_context(|| format!("{} está estragado", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
            Err(e) => Err(e).with_context(|| format!("ler {}", path.display())),
        }
    }

    pub fn config(&self) -> Config {
        self.read("config.json").unwrap_or_default()
    }

    pub fn state(&self) -> State {
        self.read("state.json").unwrap_or_default()
    }

    pub fn save_state(&self, state: &State) {
        // Quem nunca usou o Hub não ganha uma pasta por isso.
        if self.state() != *state && (self.root.is_dir() || state.state != "off") {
            let _ = serde_json::to_vec(state).map(|bytes| write_atomic(&self.root.join("state.json"), &bytes));
        }
    }

    pub fn index(&self) -> Result<Index> {
        self.read("index.json")
    }

    /// Muda o que está guardado, um de cada vez.
    fn change<T>(&self, act: impl FnOnce(&mut Index) -> Result<T>) -> Result<T> {
        std::fs::create_dir_all(self.blobs())?;
        let mut out = None;
        locked(&self.root.join("index.lock"), || {
            out = Some(self.index().and_then(|mut index| {
                let result = act(&mut index)?;
                write_atomic(&self.root.join("index.json"), &serde_json::to_vec(&index)?)?;
                Ok(result)
            }));
            Ok(())
        })?;
        out.context("nada foi feito")?
    }

    fn blobs(&self) -> PathBuf {
        self.root.join("blobs").join("sha256")
    }

    pub fn uploads(&self) -> PathBuf {
        self.root.join("uploads")
    }

    pub fn blob(&self, digest: &Digest) -> PathBuf {
        self.blobs().join(digest.hex())
    }

    /// Diz se o conteúdo está aqui. O que o motor já tem entra na hora, sem
    /// ocupar mais espaço.
    pub fn has(&self, digest: &Digest) -> bool {
        let place = self.blob(digest);
        place.is_file() || std::fs::create_dir_all(self.blobs()).is_ok() && std::fs::hard_link(self.engine.join(digest.hex()), &place).is_ok()
    }

    /// Põe no lugar um arquivo que já chegou inteiro, se ele for mesmo o esperado.
    pub fn adopt(&self, file: &Path, digest: &Digest) -> Result<()> {
        let mut hashing = rd_core::digest::Hashing::new(std::fs::File::open(file)?);
        std::io::copy(&mut hashing, &mut std::io::sink())?;
        let (_, actual, _) = hashing.finish();
        if actual != *digest {
            let _ = std::fs::remove_file(file);
            return Err(refused(400, "DIGEST_INVALID", format!("chegou {}, e o combinado era {}", actual.encoded(), digest.encoded())));
        }
        std::fs::create_dir_all(self.blobs())?;
        std::fs::File::open(file)?.sync_all()?;
        Ok(std::fs::rename(file, self.blob(digest))?)
    }

    /// Guarda um manifesto, conferindo que tudo o que ele cita está aqui.
    /// `has` diz se quem envia pode usar uma parte que já está aqui.
    pub fn put(&self, name: &str, reference: &str, kind: &str, bytes: &[u8], has: &dyn Fn(&Digest) -> bool) -> Result<(Digest, String)> {
        let digest = Digest::sha256_bytes(bytes);
        if !good_name(name) {
            return Err(refused(400, "NAME_INVALID", "nome inválido; use letras minúsculas, números, ponto, traço e barra"));
        }
        let by_digest = reference.contains(':');
        if by_digest && reference != digest.encoded() {
            return Err(refused(400, "DIGEST_INVALID", "o manifesto não é o que o digest diz"));
        }
        if !by_digest && !good_tag(reference) {
            return Err(refused(400, "TAG_INVALID", "versão inválida; use letras, números, ponto, traço e _"));
        }
        let bad = |why: &str| refused(400, "MANIFEST_INVALID", why);
        let manifest: Value = serde_json::from_slice(bytes).map_err(|_| bad("o manifesto não é JSON"))?;
        let parts = |key: &str| manifest[key].as_array().cloned().unwrap_or_default();
        let mut kept = Kept { kind: kind.into(), size: bytes.len() as u64, subject: manifest["subject"]["digest"].as_str().unwrap_or("").into(), ..Default::default() };
        if manifest["manifests"].is_array() {
            kept.children = parts("manifests").iter().filter_map(|m| m["digest"].as_str().map(String::from)).collect();
        } else if manifest["config"].is_object() && manifest["layers"].is_array() {
            for part in parts("layers").iter().chain([&manifest["config"]]) {
                let at: Digest = part["digest"].as_str().and_then(|d| d.parse().ok()).ok_or_else(|| bad("uma parte está sem digest"))?;
                // Uma camada que mora em outro endereço não vem para cá.
                if part["urls"].as_array().is_some_and(|u| !u.is_empty()) {
                    continue;
                }
                if !has(&at) {
                    return Err(refused(400, "MANIFEST_BLOB_UNKNOWN", format!("falta enviar {}", at.encoded())));
                }
                kept.parts.insert(at.encoded(), part["size"].as_u64().unwrap_or(0));
            }
            kept.platform = manifest["config"]["digest"].as_str().and_then(|d| d.parse().ok()).and_then(|d| self.platform(&d)).unwrap_or_default();
        } else {
            return Err(bad("este tipo de manifesto não é aceito"));
        }
        self.change(|index| {
            let missing = |c: &&String| !index.get(name).is_some_and(|r| r.manifests.contains_key(*c));
            if let Some(child) = kept.children.iter().find(missing) {
                return Err(refused(400, "MANIFEST_BLOB_UNKNOWN", format!("falta enviar {child}")));
            }
            // Uma limpeza pode ter passado entre a conferência e agora.
            if let Some(part) = kept.parts.keys().find(|d| !d.parse().is_ok_and(|d| self.blob(&d).is_file())) {
                return Err(refused(400, "MANIFEST_BLOB_UNKNOWN", format!("falta enviar {part}")));
            }
            write_atomic(&self.blob(&digest), bytes)?;
            let repo = index.entry(name.to_string()).or_default();
            let subject = kept.subject.clone();
            repo.manifests.insert(digest.encoded(), kept);
            if !by_digest {
                repo.tags.insert(reference.into(), Named { digest: digest.encoded(), pushed: chrono::Utc::now().to_rfc3339() });
            }
            Ok((digest.clone(), subject))
        })
    }

    fn platform(&self, config: &Digest) -> Option<String> {
        let path = self.blob(config);
        if std::fs::metadata(&path).ok()?.len() > 4 << 20 {
            return None;
        }
        let config: Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
        Some(format!("{}/{}", config["os"].as_str()?, config["architecture"].as_str()?))
    }

    /// Apaga do disco o que saiu e ninguém mais usa. Devolve os bytes.
    fn sweep(&self, index: &Index, gone: Vec<Kept>) -> u64 {
        let used: BTreeSet<&String> = index.values().flat_map(|r| &r.manifests).flat_map(|(d, m)| m.parts.keys().chain([d])).collect();
        let parts: BTreeSet<String> = gone.into_iter().flat_map(|k| k.parts.into_keys()).filter(|d| !used.contains(d)).collect();
        parts.iter().filter_map(|d| self.erase(&self.blob(&d.parse().ok()?))).sum()
    }

    /// Só conta o que volta mesmo a ficar livre: o motor pode usar também.
    fn erase(&self, file: &Path) -> Option<u64> {
        let size = std::fs::metadata(file).ok()?.len();
        let shared = file.file_name().is_some_and(|n| self.engine.join(n).exists());
        std::fs::remove_file(file).ok()?;
        Some(if shared { 0 } else { size })
    }

    /// Apaga uma versão, pelo nome ou pelo digest, ou a imagem inteira.
    pub fn remove(&self, name: &str, reference: Option<&str>) -> Result<u64> {
        let unknown = || refused(404, "MANIFEST_UNKNOWN", format!("{name}{} não existe no seu Hub", reference.map(|r| format!(":{r}")).unwrap_or_default()));
        self.change(|index| {
            let repo = index.get_mut(name).ok_or_else(unknown)?;
            let mut gone: Vec<Kept> = match reference {
                None => std::mem::take(&mut repo.manifests).into_iter().map(|(d, k)| with_itself(&d, k)).collect(),
                Some(digest) if digest.contains(':') => {
                    let kept = repo.manifests.remove(digest).ok_or_else(unknown)?;
                    repo.tags.retain(|_, t| t.digest != digest);
                    vec![with_itself(digest, kept)]
                }
                Some(tag) => {
                    let named = repo.tags.remove(tag).ok_or_else(unknown)?;
                    // Outras sem nome ficam: só sai o que era desta versão.
                    let others = repo.reached();
                    let mut mine = Repo { tags: [(tag.to_string(), named)].into(), manifests: repo.manifests.clone() }.reached();
                    mine.retain(|d| !others.contains(d));
                    mine.iter().filter_map(|d| repo.manifests.remove(d).map(|k| with_itself(d, k))).collect()
                }
            };
            let alive = repo.manifests.keys().cloned().collect();
            gone.extend(repo.forget_signatures(&alive));
            if repo.manifests.is_empty() || reference.is_none() {
                index.remove(name);
            }
            Ok(self.sweep(index, gone))
        })
    }

    /// Apaga as versões que perderam o nome para uma mais nova e as sobras de
    /// envios que não terminaram.
    pub fn prune(&self) -> Result<u64> {
        self.change(|index| {
            let gone = index.values_mut().flat_map(|repo| {
                let alive = repo.reached();
                repo.forget_signatures(&alive).into_iter().chain(repo.forget_loose()).collect::<Vec<_>>()
            }).collect();
            index.retain(|_, r| !r.manifests.is_empty());
            Ok(self.sweep(index, gone) + self.leftovers(index))
        })
    }

    /// Só as sobras de envios que pararam no meio.
    pub fn tidy(&self) -> Result<u64> {
        self.change(|index| Ok(self.leftovers(index)))
    }

    fn leftovers(&self, index: &Index) -> u64 {
        const DAY: Duration = Duration::from_secs(24 * 3600);
        let used: BTreeSet<&str> = index.values().flat_map(|r| &r.manifests).flat_map(|(d, m)| m.parts.keys().chain([d])).map(|d| d.trim_start_matches("sha256:")).collect();
        let mut freed = 0;
        for file in [self.blobs(), self.uploads()].iter().flat_map(std::fs::read_dir).flatten().flatten() {
            let old = file.metadata().ok().and_then(|m| changed(&m)).and_then(|t| t.elapsed().ok()).is_some_and(|age| age > DAY);
            if old && !used.contains(&*file.file_name().to_string_lossy()) {
                freed += self.erase(&file.path()).unwrap_or(0);
            }
        }
        freed
    }

    /// As chaves em que este computador confia: a dele e as das regras.
    fn known_keys(&self) -> Vec<PublicKey> {
        let Some(store) = self.root.parent() else { return Vec::new() };
        let rules = sign::rules(store).unwrap_or_default();
        sign::own_public(store).into_iter().chain(rules.iter().flat_map(|r| r.public_keys().unwrap_or_default())).collect()
    }

    /// `yes` é assinada por uma dessas chaves; `other`, por alguém que este
    /// computador não conhece, o que não prova nada.
    fn signed(&self, repo: &Repo, digest: &str, keys: &[PublicKey]) -> &'static str {
        let Ok(digest) = digest.parse::<Digest>() else { return "" };
        let Some(at) = repo.tags.get(&tag_of(&digest)) else { return "" };
        let read = |d: &Digest| std::fs::File::open(self.blob(d)).and_then(|f| std::io::read_to_string(f.take(1 << 20))).ok();
        let manifest: Option<Value> = at.digest.parse().ok().and_then(|d| serde_json::from_str(&read(&d)?).ok());
        let layers = manifest.as_ref().and_then(|m| m["layers"].as_array()).map(Vec::as_slice).unwrap_or_default();
        let good = layers.iter().take(50).any(|l| {
            let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
            let payload = text(&l["digest"]).parse().ok().and_then(|d| read(&d));
            payload.is_some_and(|payload| sign::signer(&digest, &[Signature { payload, signature: text(&l["annotations"][signature::MARK]) }], keys).is_some())
        });
        if good { "yes" } else { "other" }
    }

    /// Tudo o que a tela mostra.
    pub fn view(&self) -> Result<Value> {
        let (config, state, index) = (self.config(), self.state(), self.index()?);
        let here = Platform::host().to_string();
        let (mut named, mut loose) = (BTreeMap::new(), BTreeMap::new());
        let mut repos = Vec::new();
        let keys = self.known_keys();
        for (name, repo) in &index {
            let reached = repo.reached();
            for (digest, kept) in &repo.manifests {
                let to = if reached.contains(digest) { &mut named } else { &mut loose };
                to.insert(digest.clone(), kept.size);
                to.extend(kept.parts.iter().map(|(d, n)| (d.clone(), *n)));
            }
            // A assinatura aparece na imagem dela, e não como outra versão.
            let mut tags: Vec<Value> = repo.tags.iter().filter(|(tag, _)| signed_by_tag(tag).is_none()).map(|(tag, at)| {
                let whole = |d: &String| repo.manifests.get(d).map(|k| (k.platform.clone(), k.parts.values().sum::<u64>()));
                let versions: Vec<(String, u64)> = match repo.manifests.get(&at.digest).map(|k| &k.children).filter(|c| !c.is_empty()) {
                    Some(children) => children.iter().filter_map(whole).filter(|(p, _)| !p.contains("unknown")).collect(),
                    None => whole(&at.digest).into_iter().collect(),
                };
                let mine = versions.iter().find(|(p, _)| *p == here).or(versions.first()).map_or(0, |v| v.1);
                json!({"name": tag, "digest": at.digest, "updated": at.pushed, "size": mine, "signed": self.signed(repo, &at.digest, &keys), "platforms": versions.iter().map(|v| &v.0).collect::<Vec<_>>()})
            }).collect();
            tags.sort_by(|a, b| b["updated"].as_str().cmp(&a["updated"].as_str()));
            repos.push(json!({"name": name, "tags": tags}));
        }
        loose.retain(|d, _| !named.contains_key(d));
        let state_now = match (config.on, state.alive()) {
            (false, _) => "off",
            (true, false) => "waiting",
            // O motor ainda não leu o pedido.
            (true, true) if state.asked != config.asked => "starting",
            _ => state.state.as_str(),
        };
        Ok(json!({
            "net": config.net, "net_address": self.net_address(&config), "bridge": self.root.parent().is_some_and(|store| crate::team::arrives(&crate::team::Team::at(store).root)),
            "state": state_now, "error": state.error, "address": format!("localhost:{}", config.port), "repos": repos,
            "size": named.values().sum::<u64>(), "loose": loose.values().sum::<u64>(),
        }))
    }
}

impl Hub {
    /// O endereço que o time usa.
    pub fn net_address(&self, config: &Config) -> String {
        #[cfg(target_os = "linux")]
        let host = self.root.parent().map(crate::team::Team::at).and_then(|team| crate::team::keys::usual_address(&team.root, &team.config().open_too()));
        #[cfg(not(target_os = "linux"))]
        let host: Option<String> = None;
        format!("{}:{}", host.as_deref().unwrap_or("localhost"), config.net_port)
    }
}

/// Quando o arquivo chegou aqui. Uma ligação guarda a data do original.
fn changed(m: &std::fs::Metadata) -> Option<SystemTime> {
    #[cfg(unix)]
    return Some(SystemTime::UNIX_EPOCH + Duration::from_secs(std::os::unix::fs::MetadataExt::ctime(m).try_into().ok()?));
    #[cfg(not(unix))]
    m.modified().ok()
}

/// Espera o motor responder a um pedido.
#[cfg_attr(not(target_os = "linux"), allow(unused_variables))]
pub fn wait_for(engine: &Engine, state: impl Fn() -> State, asked: &str) -> Result<State> {
    let until = Instant::now() + Duration::from_secs(15);
    loop {
        let now = state();
        if now.alive() && now.asked == asked {
            return Ok(now);
        }
        // Quem atendia podia estar de saída.
        #[cfg(target_os = "linux")]
        if !now.alive() {
            rd_engine::runtime::call_attendant(engine)?;
        }
        if Instant::now() > until {
            // Só um motor atende por computador, e ele olha uma pasta de dados só.
            #[cfg(target_os = "linux")]
            if std::os::unix::net::UnixStream::connect(rd_engine::runtime::default_socket()).is_ok() {
                bail!("quem está atendendo neste computador é um motor com outra pasta de dados (RUSTDOCK_HOME); pare aquele antes");
            }
            bail!("o motor não está atendendo; abra o aplicativo ou use `rustdock serve`");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// O que muda ao ligar; nada fica como estava.
#[derive(Default)]
pub struct Wish {
    pub port: Option<u16>,
    pub net: Option<bool>,
    pub net_port: Option<u16>,
}

/// Liga e devolve o endereço.
pub fn turn_on(engine: &Engine, wish: &Wish) -> Result<String> {
    rd_engine::runtime::ensure_supported()?;
    let hub = Hub::of(engine);
    let before = hub.config();
    let (port, net_port) = (wish.port.unwrap_or(before.port), wish.net_port.unwrap_or(before.net_port));
    ensure!(port > 0 && net_port > 0, "0 não é uma porta");
    ensure!(port != net_port, "a porta do time precisa ser outra, diferente da deste computador");
    let config = Config { on: true, port, net: wish.net.unwrap_or(before.net), net_port, asked: random_hex(8) };
    let address = format!("localhost:{port}");
    let state = hub.state();
    if state.alive() && state.state == "on" && (Config { asked: before.asked.clone(), ..config.clone() }) == before {
        return Ok(address);
    }
    write_atomic(&hub.root.join("config.json"), &serde_json::to_vec(&config)?)?;
    #[cfg(target_os = "linux")]
    if !state.alive() {
        rd_engine::runtime::call_attendant(engine)?;
    }
    let now = wait_for(engine, || hub.state(), &config.asked)?;
    if now.state == "error" {
        // Não fica tentando sozinho o que a pessoa já viu que falhou.
        // Se já estava ligado de outro jeito, volta a ele.
        let worked = before.on && (Config { asked: config.asked.clone(), ..before.clone() }) != config;
        write_atomic(&hub.root.join("config.json"), &serde_json::to_vec(&Config { on: worked, asked: random_hex(8), ..before })?)?;
        bail!("{}", now.error);
    }
    Ok(address)
}

pub fn turn_off(engine: &Engine) -> Result<()> {
    let hub = Hub::of(engine);
    let config = hub.config();
    if config.on {
        let config = Config { on: false, asked: random_hex(8), ..config };
        write_atomic(&hub.root.join("config.json"), &serde_json::to_vec(&config)?)?;
        if hub.state().alive() {
            wait_for(engine, || hub.state(), &config.asked)?;
        }
    }
    Ok(())
}

/// O nome completo de uma imagem no Hub deste computador.
fn full(hub: &Hub, name: &str) -> String {
    let address = format!("localhost:{}/", hub.config().port);
    format!("{address}{}", name.strip_prefix(&address).unwrap_or(name))
}

/// Como a imagem se chama no Hub, se a pessoa não escolher.
fn usual_name(image: &str) -> Result<String> {
    let r = rd_core::reference::Reference::parse(image)?;
    let name = r.repository.strip_prefix("library/").unwrap_or(&r.repository);
    Ok(format!("{name}:{}", r.tag.as_deref().unwrap_or("latest")))
}

/// Envia uma imagem daqui para o Hub próprio. Devolve o nome que ela ganhou.
pub fn push(engine: &Engine, image: &str, name: &str, on_event: &mut dyn FnMut(rd_core::registry::ProgressEvent)) -> Result<String> {
    let hub = Hub::of(engine);
    ensure!(hub.config().on, "o seu Hub está desligado; ligue com `rustdock hub on`");
    let name = if name.trim().is_empty() { usual_name(image)? } else { name.trim().to_string() };
    let to = full(&hub, &name);
    engine.push_as(image, &to, on_event)?;
    Ok(to)
}

pub fn run(engine: &Engine, command: HubCmd) -> Result<i32> {
    let hub = Hub::of(engine);
    match command {
        HubCmd::On { porta, rede, local, porta_rede } => {
            let net = if rede { Some(true) } else if local { Some(false) } else { None };
            let address = turn_on(engine, &Wish { port: porta, net, net_port: porta_rede })?;
            if hub.config().net {
                println!("O seu Hub está em {address} neste computador e em {} para o time, com senha.", hub.net_address(&hub.config()));
                println!("Para dar a senha de alguém do time: rustdock team password NOME");
                crate::team::warn_inside_windows(&crate::team::Team::of(engine).root);
            } else {
                println!("O seu Hub está em {address}, só para este computador.");
            }
            println!("Para guardar uma imagem nele: rustdock hub push alpine");
        }
        HubCmd::Off => {
            turn_off(engine)?;
            println!("Hub desligado. As imagens continuam guardadas.");
        }
        HubCmd::Status => {
            let view = hub.view()?;
            let shown = match view["state"].as_str().unwrap_or("") {
                "on" => format!("ligado em {}", view["address"].as_str().unwrap_or("")),
                "off" => "desligado".into(),
                "error" => format!("com problema: {}", view["error"].as_str().unwrap_or("")),
                _ => "ligado, mas o motor não está atendendo".into(),
            };
            println!("Seu Hub: {shown}");
            if view["state"] == "on" && view["net"] == true {
                println!("  Time:    {}, com senha", view["net_address"].as_str().unwrap_or(""));
                #[cfg(target_os = "linux")]
                println!("  Código:  {}", crate::team::keys::own_print(&crate::team::Team::of(engine).root)?);
            }
            println!("  Imagens: {}", view["repos"].as_array().map_or(0, Vec::len));
            println!("  Disco:   {}", rd_engine::util::human_size(view["size"].as_u64().unwrap_or(0)));
            if let Some(loose @ 1..) = view["loose"].as_u64() {
                println!("  Sobras:  {} (saem com `rustdock hub prune`)", rd_engine::util::human_size(loose));
            }
            return Ok(i32::from(view["state"] != "on"));
        }
        HubCmd::Ls => {
            let view = hub.view()?;
            let mut table = Table::new(["IMAGEM", "VERSÃO", "TAMANHO", "ASSINADA", "PLATAFORMAS"], &[2]);
            for (repo, tag) in view["repos"].as_array().into_iter().flatten().flat_map(|r| r["tags"].as_array().into_iter().flatten().map(move |t| (r, t))) {
                let platforms: Vec<&str> = tag["platforms"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                table.row([full(&hub, repo["name"].as_str().unwrap_or("")), tag["name"].as_str().unwrap_or("").into(), rd_engine::util::human_size(tag["size"].as_u64().unwrap_or(0)), match tag["signed"].as_str() { Some("yes") => "sim", Some("other") => "chave desconhecida", _ => "-" }.into(), platforms.join(", ")]);
            }
            table.print();
        }
        HubCmd::Push { image, name } => {
            let mut progress = Progress::default();
            let to = push(engine, &image, name.as_deref().unwrap_or(""), &mut |e| progress.event(e))?;
            drop(progress);
            println!("guardada no seu Hub: {to}");
        }
        HubCmd::Rm { images } => {
            for image in images {
                let name = full(&hub, &image);
                let name = name.split_once('/').map_or("", |n| n.1);
                let (name, reference) = match name.split_once('@') {
                    Some((n, d)) => (n, Some(d)),
                    None => name.rsplit_once(':').map_or((name, None), |(n, t)| (n, Some(t))),
                };
                let freed = hub.remove(name, reference)?;
                println!("{image} apagada do seu Hub ({} liberados)", rd_engine::util::human_size(freed));
            }
        }
        HubCmd::Prune => println!("{} liberados", rd_engine::util::human_size(hub.prune()?)),
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn new() -> (Hub, PathBuf) {
        let root = std::env::temp_dir().join(format!("rd-hub-{}", random_hex(6)));
        std::fs::create_dir_all(root.join("blobs").join("sha256")).unwrap();
        (Hub::at(&root), root)
    }

    /// Põe no motor uma camada e devolve o manifesto que a usa.
    fn image(root: &Path, layer: &str, extra: Value) -> Vec<u8> {
        let put = |text: &str| {
            let d = Digest::sha256_bytes(text.as_bytes());
            std::fs::write(root.join("blobs").join("sha256").join(d.hex()), text).unwrap();
            json!({"digest": d.encoded(), "size": text.len()})
        };
        let mut m = json!({"schemaVersion": 2, "config": put(r#"{"os":"linux","architecture":"amd64"}"#), "layers": [put(layer)]});
        if !extra.is_null() {
            m["subject"] = extra;
        }
        serde_json::to_vec(&m).unwrap()
    }

    fn put(hub: &Hub, name: &str, reference: &str, kind: &str, bytes: &[u8]) -> Result<(Digest, String)> {
        hub.put(name, reference, kind, bytes, &|d| hub.has(d))
    }

    fn files(hub: &Hub) -> usize {
        std::fs::read_dir(hub.blobs()).map_or(0, |d| d.count())
    }

    #[test]
    fn keeps_and_forgets_images() {
        let (hub, root) = new();
        let (one, two) = (image(&root, "um", Value::Null), image(&root, "dois", Value::Null));
        let (first, _) = put(&hub, "loja/web", "1", "k", &one).unwrap();
        put(&hub, "loja/web", "latest", "k", &one).unwrap();
        put(&hub, "loja/web", "2", "k", &two).unwrap();
        // Configuração, duas camadas e dois manifestos.
        assert_eq!(files(&hub), 5);
        let view = hub.view().unwrap();
        assert_eq!((view["repos"][0]["tags"].as_array().unwrap().len(), view["loose"].as_u64()), (3, Some(0)));
        assert_eq!(view["repos"][0]["tags"][0]["platforms"][0], "linux/amd64");

        // Com outro nome ainda, a imagem fica.
        hub.remove("loja/web", Some("1")).unwrap();
        assert_eq!(files(&hub), 5);
        hub.remove("loja/web", Some("latest")).unwrap();
        assert_eq!(files(&hub), 3);
        assert!(hub.remove("loja/web", Some("latest")).is_err());

        // A assinatura não conta como versão e sai junto com a imagem.
        let about = image(&root, "assinatura", Value::Null);
        let at = Digest::sha256_bytes(&two);
        put(&hub, "loja/web", &tag_of(&at), "k", &about).unwrap();
        put(&hub, "loja/web", "3", "k", &one).unwrap();
        let view = hub.view().unwrap();
        let tags = view["repos"][0]["tags"].as_array().unwrap();
        assert!(tags.len() == 2 && tags.iter().any(|t| t["name"] == "2" && t["signed"] == "other") && tags.iter().any(|t| t["name"] == "3" && t["signed"] == ""));
        hub.remove("loja/web", Some("2")).unwrap();
        assert!(!hub.index().unwrap()["loja/web"].tags.contains_key(&tag_of(&at)) && files(&hub) == 3);
        put(&hub, "loja/web", "2", "k", &two).unwrap();
        hub.remove("loja/web", Some("3")).unwrap();

        // Uma versão nova no lugar deixa a antiga sem nome, até limpar.
        put(&hub, "loja/web", "2", "k", &one).unwrap();
        assert!(hub.view().unwrap()["loose"].as_u64().unwrap() > 0 && files(&hub) == 5);
        hub.prune().unwrap();
        assert_eq!((files(&hub), hub.view().unwrap()["loose"].as_u64()), (3, Some(0)));
        assert!(hub.blob(&first).is_file());
        hub.remove("loja/web", None).unwrap();
        assert_eq!((files(&hub), hub.index().unwrap().len()), (0, 0));
        // O que é do motor continua com ele.
        assert_eq!(std::fs::read_dir(root.join("blobs").join("sha256")).unwrap().count(), 4);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn lists_and_attachments_follow_the_image() {
        let (hub, root) = new();
        let one = image(&root, "um", Value::Null);
        let list = |d: &Digest| serde_json::to_vec(&json!({"schemaVersion": 2, "manifests": [{"digest": d.encoded()}]})).unwrap();
        assert!(put(&hub, "x", "1", "k", &list(&Digest::sha256_bytes(&one))).unwrap_err().to_string().contains("falta enviar"));
        let (child, _) = put(&hub, "x", &Digest::sha256_bytes(&one).encoded(), "k", &one).unwrap();
        let (whole, _) = put(&hub, "x", "1", "k", &list(&child)).unwrap();
        let signature = image(&root, "assinatura", json!({"digest": whole.encoded()}));
        let (_, subject) = put(&hub, "x", &Digest::sha256_bytes(&signature).encoded(), "k", &signature).unwrap();
        assert_eq!(subject, whole.encoded());
        assert_eq!(hub.view().unwrap()["loose"].as_u64(), Some(0));
        hub.remove("x", Some("1")).unwrap();
        assert_eq!((files(&hub), hub.index().unwrap().len()), (0, 0));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn refuses_what_is_wrong() {
        let (hub, root) = new();
        let one = image(&root, "um", Value::Null);
        for (name, tag) in [("Loja", "1"), ("../x", "1"), ("a//b", "1"), ("x", ".1"), ("x", "a/b"), ("x", "sha256:00")] {
            assert!(put(&hub, name, tag, "k", &one).is_err(), "{name}:{tag}");
        }
        assert!(put(&hub, "x", "1", "k", b"{}").is_err() && put(&hub, "x", "1", "k", b"oi").is_err());
        let file = root.join("chegou");
        std::fs::write(&file, "trocado").unwrap();
        assert!(hub.adopt(&file, &Digest::sha256_bytes(b"certo")).is_err() && !file.exists());
        assert_eq!((usual_name("alpine").unwrap(), usual_name("ghcr.io/a/b:2").unwrap()), ("alpine:latest".into(), "a/b:2".into()));
        std::fs::remove_dir_all(root).unwrap();
    }
}
