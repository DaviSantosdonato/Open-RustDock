//! Constrói imagens a partir de um Dockerfile.
//!
//! Cada passo mexe numa pasta e a camada é o que mudou nela. O resultado fica
//! no cache pelo resumo de tudo que influi no passo: a configuração que não
//! influi (`CMD`, `LABEL`...) pode mudar sem refazer nada.

mod cache;
mod client;
mod files;
mod parse;
pub mod remote;
mod run;
mod stage;
mod steps;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::Read;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Instant, SystemTime};

use rd_core::error::{Error, Result};
use rd_core::oci::{Descriptor, ImageConfig, ImageIndex, ImageManifest, MEDIA_TYPE_OCI_CONFIG, MEDIA_TYPE_OCI_INDEX, MEDIA_TYPE_OCI_LAYER_GZIP, MEDIA_TYPE_OCI_MANIFEST};
use rd_core::reference::Reference;
use rd_core::registry::ProgressEvent;
use rd_core::store::{publish_folder, random_hex, write_atomic};
use rd_core::{Digest, Platform};
use serde::Serialize;
use sha2::{Digest as _, Sha256};

use crate::image::{PullPolicy, ResolvedImage};
use crate::util::now_rfc3339;
use crate::Engine;
pub use cache::Cached;
pub use files::Filter;
pub use client::{is_address, write_tar, Client, Context, Local, Secret};
use files::{Put, Source};
use parse::{parse, Instr, Lexer};
use stage::{Cache, Stage};
pub(crate) use steps::with_changes;

#[derive(Clone, Debug, Default)]
pub struct BuildOptions {
    /// A pasta de onde o `COPY` tira os arquivos.
    pub context: PathBuf,
    /// O padrão é `Dockerfile` no contexto. `-` lê da entrada padrão.
    pub dockerfile: Option<PathBuf>,
    /// O próprio texto, no lugar do arquivo.
    pub dockerfile_text: Option<String>,
    pub tags: Vec<String>,
    pub build_args: BTreeMap<String, String>,
    pub no_cache: bool,
    pub target: Option<String>,
    /// Confere no registro se a imagem de base tem versão nova.
    pub pull: bool,
    /// Uma ou várias, separadas por vírgula. O padrão é a deste computador.
    pub platform: Option<String>,
    pub labels: BTreeMap<String, String>,
    pub client: Option<Arc<dyn Client>>,
    /// O contexto é um repositório git ou um .tar da internet.
    pub address: Option<String>,
    /// Os arquivos do contexto quem entrega é o `client`, e só se precisar.
    pub remote: bool,
    pub contexts: BTreeMap<String, Context>,
    /// Etapas que não usam o cache.
    pub no_cache_for: Vec<String>,
    /// Não cria imagem.
    pub only_files: bool,
    /// Cria a imagem sem dar nome a ela: quem pediu cuida disso.
    pub nameless: bool,
    /// O que os comandos escrevem vira `BuildEvent::Log`, em vez de ir à tela.
    pub capture: bool,
    /// `nome:ip` a mais no `/etc/hosts` dos comandos.
    pub hosts: Vec<String>,
    /// A rede dos comandos: `none` ou, no padrão, a do computador.
    pub network: Option<String>,
}

impl BuildOptions {
    pub fn new(context: impl Into<PathBuf>) -> Self {
        BuildOptions { context: context.into(), ..Default::default() }
    }
}

#[derive(Clone, Debug)]
pub enum BuildEvent {
    Step { number: usize, total: usize, text: String },
    StepDone { number: usize, cached: bool, elapsed_ms: u128 },
    /// A imagem de base está sendo baixada.
    Download(ProgressEvent),
    Warning(String),
    /// Começou a trazer o contexto deste endereço.
    Fetch(String),
    /// Um pedaço do que o comando escreveu.
    Log(Vec<u8>),
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct BuildReport {
    pub image_id: String,
    pub manifest_digest: String,
    pub tags: Vec<String>,
    /// As plataformas, quando são várias.
    pub platforms: Vec<String>,
    pub layers: usize,
    /// Tamanho compactado.
    pub size: u64,
    pub cached_steps: usize,
    pub duration_ms: u128,
    pub warnings: Vec<String>,
}

impl BuildReport {
    pub fn short_id(&self) -> &str {
        self.image_id.get(..12).unwrap_or(&self.image_id)
    }
}

/// Uma etapa como está escrita: do `FROM` até o próximo.
struct Plan {
    from: Instr,
    base: String,
    name: Option<String>,
    platform: Platform,
    steps: Vec<Instr>,
}

struct Builder<'a> {
    engine: &'a Engine,
    /// `linux/arm64 `, antes de cada passo, quando há várias plataformas.
    prefix: String,
    ours: Option<(SystemTime, SystemTime)>,
    opts: &'a BuildOptions,
    on_event: &'a mut dyn FnMut(BuildEvent),
    context: PathBuf,
    /// O que já veio do contexto remoto: nada, alguns caminhos ou tudo.
    fetched: Option<Option<Vec<String>>>,
    /// Os caminhos do contexto que o Dockerfile cita, se der para saber.
    cited: Option<Vec<String>>,
    filter: Filter,
    work: PathBuf,
    /// Os contextos com nome que vieram de um endereço.
    folders: HashMap<String, PathBuf>,
    cache_dir: PathBuf,
    plans: Vec<Plan>,
    /// Etapas já prontas, na posição delas no arquivo.
    done: Vec<Option<Stage>>,
    /// A etapa de agora não usa o cache.
    fresh: bool,
    images: HashMap<(String, String), ResolvedImage>,
    global_args: BTreeMap<String, String>,
    used_args: BTreeSet<String>,
    warnings: Vec<String>,
    number: usize,
    total: usize,
    cached: usize,
}

/// A pasta de um build, apagada no fim.
struct Work(PathBuf);

impl Drop for Work {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn expand(stage: &Stage, ins: &Instr, text: &str) -> Result<String> {
    let get = |name: &str| stage.var(name);
    Lexer { escape: ins.escape, get: &get }.whole(text).map_err(|e| ins.fail(e))
}

pub fn build(engine: &Engine, opts: &BuildOptions, on_event: &mut dyn FnMut(BuildEvent)) -> Result<BuildReport> {
    let (started, since) = (Instant::now(), SystemTime::now());
    let names = opts.tags.iter().map(|t| image_name(t)).collect::<Result<Vec<_>>>()?;
    // Enquanto isto existir a limpeza não apaga nada que o build usa.
    let _in_use = engine.store.in_use()?;
    let work = Work(engine.store.temp_path("build"));
    fs::create_dir_all(&work.0).map_err(|e| Error::io(&work.0, e))?;
    let context = if let Some(address) = &opts.address {
        let folder = work.0.join("contexto");
        on_event(BuildEvent::Fetch(address.clone()));
        remote::download(engine, address, opts.client.as_deref(), &folder)?;
        folder
    } else if opts.remote {
        PathBuf::new()
    } else {
        fs::canonicalize(&opts.context).map_err(|e| Error::io(&opts.context, e))?
    };
    if !opts.remote && !context.is_dir() {
        return Err(Error::other(format!("{} não é uma pasta", context.display())));
    }
    let (text, path) = read_dockerfile(opts, &context)?;
    let mut platforms = Platform::parse_list(opts.platform.as_deref().unwrap_or_default())?;
    if platforms.is_empty() {
        platforms.push(Platform::host());
    }
    let instructions = parse(&text)?;
    let ignore = path.as_deref().and_then(|p| p.parent()).filter(|_| opts.remote).unwrap_or(&context);
    let filter = Filter::load(ignore, path.as_deref())?;

    let mut report = BuildReport::default();
    let mut made = Vec::new();
    // O que uma plataforma trouxe serve para a próxima.
    let (mut context, mut fetched, mut folders) = (context.clone(), None, HashMap::new());
    let all_files = work.0.join("saida");
    let many = platforms.len() > 1;
    let client = opts.client.as_ref().filter(|c| c.wants_files());
    for (n, platform) in platforms.iter().enumerate() {
        let folder = work.0.join(n.to_string());
        fs::create_dir_all(&folder).map_err(|e| Error::io(&folder, e))?;
        let mut builder = Builder {
            filter: filter.clone(),
            cache_dir: engine.store.root().join("buildcache"),
            engine,
            prefix: if many { format!("{platform} ") } else { String::new() },
            ours: (n > 0).then(|| (since, SystemTime::now())),
            opts,
            on_event: &mut *on_event,
            context,
            fetched,
            cited: None,
            work: folder,
            folders,
            plans: Vec::new(),
            done: Vec::new(),
            fresh: false,
            images: HashMap::new(),
            global_args: platform_args(platform),
            used_args: BTreeSet::new(),
            warnings: Vec::new(),
            number: 0,
            total: 0,
            cached: 0,
        };
        builder.read(instructions.clone(), platform)?;
        let target = builder.target()?;
        let needed = builder.needed(target);
        builder.total = needed.iter().map(|i| builder.plans[*i].steps.len() + 1).sum();
        builder.cited = builder.cited_paths(&needed);
        for index in needed {
            let stage = builder.stage(index)?;
            builder.done[index] = Some(stage);
        }
        let unused: Vec<&String> = opts.build_args.keys().filter(|k| !builder.used_args.contains(*k) && !run::PROXY_ARGS.contains(&k.as_str())).collect();
        if !unused.is_empty() {
            let list = unused.into_iter().cloned().collect::<Vec<_>>().join(", ");
            builder.warn(format!("nenhum ARG do Dockerfile usa: {list}"));
        }
        let mut stage = builder.done[target].take().ok_or_else(|| Error::other("a etapa final não foi feita"))?;
        builder.check()?;
        if let Some(client) = client {
            let root = stage.look(&engine.store)?;
            if many {
                // Uma pasta para cada, como `linux_arm64`.
                let to = all_files.join(platform.to_string().replace('/', "_"));
                fs::create_dir_all(&to).map_err(|e| Error::io(&to, e))?;
                rd_core::layer::copy_tree(&root, &to)?;
            } else {
                client.export(&root)?;
            }
        }
        if !opts.only_files {
            made.push((platform.clone(), builder.finish(stage)?));
        }
        report.cached_steps += builder.cached;
        for warning in std::mem::take(&mut builder.warnings) {
            if !report.warnings.contains(&warning) {
                report.warnings.push(warning);
            }
        }
        (context, fetched, folders) = (builder.context, builder.fetched, builder.folders);
    }
    if let Some(client) = client.filter(|_| many) {
        client.export(&all_files)?;
    }
    if !opts.only_files {
        name_result(engine, opts, made, &names, &mut report)?;
    }
    report.duration_ms = started.elapsed().as_millis();
    Ok(report)
}

fn image_name(text: &str) -> Result<Reference> {
    let name = Reference::parse(text)?;
    match (&name.digest, &name.tag) {
        (Some(_), _) => Err(Error::other(format!("o nome da imagem não pode ter @sha256: {text}"))),
        (None, None) => Ok(name.with_tag("latest")),
        _ => Ok(name),
    }
}

fn read_dockerfile(opts: &BuildOptions, context: &std::path::Path) -> Result<(String, Option<PathBuf>)> {
    if let Some(text) = &opts.dockerfile_text {
        return Ok((text.clone(), None));
    }
    let path = match &opts.dockerfile {
        Some(p) if p.as_os_str() == "-" => {
            let mut text = String::new();
            std::io::stdin().read_to_string(&mut text).map_err(|e| Error::other(format!("não deu para ler a entrada: {e}")))?;
            return Ok((text, None));
        }
        // Um repositório pode trazer links para fora dele.
        file if opts.address.is_some() => rd_core::layer::resolve_in_root(context, file.as_deref().unwrap_or("Dockerfile".as_ref()), true)?,
        Some(p) if p.is_file() => p.clone(),
        Some(p) => context.join(p),
        None => context.join("Dockerfile"),
    };
    let text = fs::read_to_string(&path).map_err(|e| Error::io(&path, e))?;
    Ok((text, Some(path)))
}

/// Os que o Docker já deixa prontos: o `ARG` só precisa citar o nome.
fn platform_args(target: &Platform) -> BTreeMap<String, String> {
    let mut args = BTreeMap::new();
    for (prefix, p) in [("BUILD", &Platform::host()), ("TARGET", target)] {
        args.insert(format!("{prefix}PLATFORM"), p.to_string());
        args.insert(format!("{prefix}OS"), p.os.clone());
        args.insert(format!("{prefix}ARCH"), p.architecture.clone());
        args.insert(format!("{prefix}VARIANT"), p.variant.clone().unwrap_or_default());
    }
    args
}

impl Builder<'_> {
    fn warn(&mut self, text: String) {
        if !self.warnings.contains(&text) {
            self.warnings.push(text.clone());
            (self.on_event)(BuildEvent::Warning(text));
        }
    }

    fn cache(&self) -> Cache {
        Cache { store: self.engine.store.clone(), dir: self.cache_dir.clone(), read: !self.opts.no_cache && !self.fresh, ours: self.ours }
    }

    fn new_folder(&self) -> Result<PathBuf> {
        let dir = self.work.join(random_hex(8));
        fs::create_dir_all(&dir).map_err(|e| Error::io(&dir, e))?;
        Ok(dir)
    }

    /// Separa as etapas. Antes do primeiro `FROM` só pode haver `ARG`.
    fn read(&mut self, list: Vec<Instr>, target: &Platform) -> Result<()> {
        for ins in list {
            if ins.kw == "FROM" {
                let plan = self.read_from(ins, target)?;
                self.plans.push(plan);
                self.done.push(None);
            } else if let Some(plan) = self.plans.last_mut() {
                plan.steps.push(ins);
            } else if ins.kw == "ARG" {
                let args = self.global_args.clone();
                for (name, default) in steps::definitions(&ins, &|n| args.get(n).cloned())? {
                    let given = self.opts.build_args.get(&name).cloned();
                    if given.is_some() {
                        self.used_args.insert(name.clone());
                    }
                    if let Some(value) = given.or(default) {
                        self.global_args.insert(name, value);
                    }
                }
            } else {
                return Err(ins.fail("precisa vir depois do primeiro FROM"));
            }
        }
        if self.plans.is_empty() {
            return Err(Error::other("o Dockerfile não tem nenhum FROM"));
        }
        Ok(())
    }

    fn read_from(&self, ins: Instr, target: &Platform) -> Result<Plan> {
        ins.only_flags(&["platform"])?;
        let get = |name: &str| self.global_args.get(name).cloned();
        let lexer = Lexer { escape: ins.escape, get: &get };
        let words = lexer.words(&ins.args).map_err(|e| ins.fail(e))?;
        let name = match &words[..] {
            [_] => None,
            [_, middle, name] if middle.eq_ignore_ascii_case("AS") => Some(name.to_ascii_lowercase()),
            _ => return Err(ins.fail("use FROM imagem [AS nome]")),
        };
        if words[0].is_empty() {
            return Err(ins.fail("o nome da imagem ficou vazio; confira o ARG"));
        }
        let platform = ins.flag("platform").map(|p| lexer.whole(p)).transpose()?.filter(|p| !p.is_empty());
        let platform = platform.map_or_else(|| Ok(target.clone()), |p| Platform::parse(&p)).map_err(|e| ins.fail(e))?;
        Ok(Plan { base: words[0].clone(), from: ins, name, platform, steps: Vec::new() })
    }

    /// A etapa chamada `key` (nome ou número), entre as anteriores a `before`.
    fn position(&self, key: &str, before: usize) -> Option<usize> {
        if self.opts.contexts.contains_key(key) {
            return None;
        }
        let named = (0..before).rev().find(|i| self.plans[*i].name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(key)));
        named.or_else(|| key.parse().ok().filter(|i| *i < before))
    }

    fn target(&self) -> Result<usize> {
        let Some(key) = &self.opts.target else { return Ok(self.plans.len() - 1) };
        self.position(key, self.plans.len()).ok_or_else(|| {
            let names: Vec<&str> = self.plans.iter().filter_map(|p| p.name.as_deref()).collect();
            Error::other(format!("a etapa '{key}' não existe no Dockerfile (existem: {})", names.join(", ")))
        })
    }

    /// Só as etapas de que `target` depende, em ordem.
    fn needed(&self, target: usize) -> BTreeSet<usize> {
        let (mut needed, mut todo) = (BTreeSet::new(), vec![target]);
        while let Some(i) = todo.pop() {
            if !needed.insert(i) {
                continue;
            }
            let plan = &self.plans[i];
            let named = self.position(&plan.base, i).filter(|_| plan.base.parse::<usize>().is_err());
            todo.extend(named);
            for (flag, value) in plan.steps.iter().flat_map(|s| &s.flags) {
                let from = match flag.as_str() {
                    "from" => Some(value.as_str()),
                    "mount" => value.split(',').find_map(|p| p.strip_prefix("from=")),
                    _ => None,
                };
                todo.extend(from.and_then(|f| self.position(f, i)));
            }
        }
        needed
    }

    /// O que os `COPY` pedem do contexto, para não trazer o resto. Nada se
    /// algum nome só der para saber na hora.
    fn cited_paths(&self, needed: &BTreeSet<usize>) -> Option<Vec<String>> {
        let mut out = Vec::new();
        for ins in needed.iter().flat_map(|i| &self.plans[*i].steps) {
            let mut words = match ins.kw.as_str() {
                "COPY" | "ADD" if ins.flag("from").is_none() => {
                    let mut words = ins.json().unwrap_or_else(|| ins.args.split_whitespace().map(String::from).collect());
                    words.pop();
                    words
                }
                "RUN" => {
                    let mounts = ins.flags.iter().filter(|(name, _)| name == "mount").map(|(_, v)| v.split(',').collect::<Vec<_>>());
                    let ours = mounts.filter(|m| !m.iter().any(|p| p.starts_with("from=") || (p.starts_with("type=") && *p != "type=bind")));
                    ours.map(|m| m.iter().find_map(|p| p.strip_prefix("source=").or(p.strip_prefix("src="))).unwrap_or("/").to_string()).collect()
                }
                _ => continue,
            };
            words.retain(|w| !w.starts_with("<<") && !w.contains("://") && !w.starts_with("git@"));
            for word in words {
                let clean = inside(&word);
                if clean.is_empty() || clean.contains(['$', '"', '\'', '\\']) {
                    return None;
                }
                out.push(clean);
            }
        }
        Some(out)
    }

    /// Traz os arquivos do contexto se ainda não vieram.
    fn bring(&mut self, path: &str) -> Result<()> {
        let Some(client) = self.opts.client.as_ref().filter(|_| self.opts.remote) else { return Ok(()) };
        let path = inside(path);
        let has = |list: &Option<Vec<String>>| list.as_ref().is_none_or(|l| l.contains(&path));
        if self.fetched.as_ref().is_some_and(has) {
            return Ok(());
        }
        let list = if self.fetched.is_none() { self.cited.clone().filter(|l| l.contains(&path)) } else { None };
        self.context = client.files("context", list.as_deref())?;
        self.fetched = Some(list);
        Ok(())
    }

    /// A pasta de um `--build-context`.
    fn folder(&mut self, name: &str) -> Result<Option<PathBuf>> {
        if let Some(folder) = self.folders.get(name) {
            return Ok(Some(folder.clone()));
        }
        if let Some(Context::Address(address)) = self.opts.contexts.get(name) {
            let folder = self.work.join(random_hex(6));
            remote::download(self.engine, address, self.opts.client.as_deref(), &folder)?;
            self.folders.insert(name.into(), folder.clone());
            return Ok(Some(folder));
        }
        match (self.opts.contexts.get(name), &self.opts.client) {
            (Some(Context::Folder(dir)), _) => Ok(Some(dir.clone())),
            (Some(Context::Client), Some(client)) => client.files(name, None).map(Some),
            _ => Ok(None),
        }
    }

    fn check(&self) -> Result<()> {
        match &self.opts.client {
            Some(client) if client.stopped() => Err(Error::other("build cancelado")),
            _ => Ok(()),
        }
    }

    fn begin(&mut self, text: String) -> Instant {
        self.number += 1;
        (self.on_event)(BuildEvent::Step { number: self.number, total: self.total, text: format!("{}{text}", self.prefix) });
        Instant::now()
    }

    fn end(&mut self, start: Instant, cached: bool) {
        self.cached += usize::from(cached);
        (self.on_event)(BuildEvent::StepDone { number: self.number, cached, elapsed_ms: start.elapsed().as_millis() });
    }

    fn stage(&mut self, index: usize) -> Result<Stage> {
        self.check()?;
        let plan = &self.plans[index];
        let number = index.to_string();
        self.fresh = self.opts.no_cache_for.iter().any(|n| Some(n) == plan.name.as_ref() || *n == number);
        let (from, base, platform, mut steps) = (plan.from.clone(), plan.base.clone(), plan.platform.clone(), plan.steps.clone());
        let start = self.begin(from.text());
        let dir = self.work.join(format!("etapa-{index}"));
        let parent = self.position(&base, index).filter(|_| base.parse::<usize>().is_err());
        let mut stage = if let Some(parent) = parent.and_then(|i| self.done[i].as_ref()) {
            parent.fork(dir)
        } else if let Some(folder) = self.folder(&base)? {
            let config = ImageConfig { os: Some(platform.os.clone()), architecture: Some(platform.architecture.clone()), ..Default::default() };
            let mut stage = Stage::new(config, Vec::new(), None, dir);
            let source = Source::folder(&folder)?;
            let mut hash = Sha256::new();
            source.hash(false, &mut hash)?;
            let key = self.cache().key(&stage, &format!("CONTEXT {}", hex::encode(hash.finalize())));
            if !stage.repeat(&self.cache(), &key, &from.text()) {
                stage.change(&self.cache(), &[key], &from.text(), &[], |root| Put::default().place(&source, root, "/"))?;
            }
            stage
        } else if base == "scratch" {
            let config = ImageConfig {
                os: Some(platform.os.clone()),
                architecture: Some(platform.architecture.clone()),
                variant: platform.variant.clone(),
                ..Default::default()
            };
            Stage::new(config, Vec::new(), None, dir)
        } else {
            let image = self.image(&base, &platform).map_err(|e| from.fail(format!("{base}: {e}")))?;
            let layers = image.manifest.layers.iter().cloned().map(as_oci).collect();
            Stage::new(image.config, layers, Some(image.rootfs), dir)
        };
        self.end(start, false);

        // O que a imagem de base deixou para quem viesse depois.
        if let Some(triggers) = stage.config.config.on_build.take() {
            let mut list = parse(&triggers.join("\n")).map_err(|e| from.fail(format!("ONBUILD de {base}: {e}")))?;
            self.total += list.len();
            list.append(&mut steps);
            steps = list;
        }
        for ins in &steps {
            self.check()?;
            let start = self.begin(ins.text());
            let cached = self.step(&mut stage, ins)?;
            self.end(start, cached);
        }
        Ok(stage)
    }

    /// Uma imagem do computador ou do registro, buscada uma vez só por build.
    fn image(&mut self, name: &str, platform: &Platform) -> Result<ResolvedImage> {
        let name = match self.opts.contexts.get(name) {
            Some(Context::Image(other)) => other.as_str(),
            _ => name,
        };
        let key = (name.to_string(), platform.to_string());
        if let Some(image) = self.images.get(&key) {
            return Ok(image.clone());
        }
        let policy = if self.opts.pull { PullPolicy::Always } else { PullPolicy::Missing };
        let registry = Reference::parse(name)?.registry;
        let login = self.opts.client.as_ref().map(|c| c.login(&registry)).transpose()?.flatten();
        let other = login.map(|(user, pass)| self.engine.with_login(&registry, &user, &pass)).transpose()?;
        let on_event = &mut *self.on_event;
        let image = other.as_ref().unwrap_or(self.engine).ensure_image(name, Some(&key.1), policy, Some(&mut |e| on_event(BuildEvent::Download(e))))?;
        self.images.insert(key, image.clone());
        Ok(image)
    }

    fn from_image(&mut self, ins: &Instr, name: &str) -> Result<ResolvedImage> {
        if name.contains('$') {
            return Err(ins.fail("from= não aceita variáveis; dê um nome com FROM imagem AS nome"));
        }
        let platform = Platform::parse(&self.global_args["TARGETPLATFORM"])?;
        self.image(name, &platform).map_err(|e| ins.fail(format!("{name}: {e}")))
    }

    /// Resume os arquivos da etapa ou imagem `from`, sem abrir nada. Uma pasta
    /// do computador só dá para saber olhando.
    fn origin_state(&mut self, ins: &Instr, from: &str) -> Result<Option<String>> {
        if matches!(self.opts.contexts.get(from), Some(Context::Folder(_) | Context::Client | Context::Address(_))) {
            return Ok(None);
        }
        if let Some(stage) = self.position(from, self.plans.len()).and_then(|i| self.done[i].as_ref()) {
            return Ok(Some(stage.state()));
        }
        Ok(Some(self.from_image(ins, from)?.image_id))
    }

    /// Acha arquivos no contexto ou em outra etapa ou imagem.
    fn find(&mut self, ins: &Instr, from: Option<&str>, path: &str) -> Result<(PathBuf, Vec<Source>)> {
        let Some(from) = from else {
            self.bring(path)?;
            let found = files::find(&self.context, path, &self.filter).map_err(|e| ins.fail(e))?;
            return Ok((self.context.clone(), found));
        };
        if let Some(folder) = self.folder(from)? {
            let found = files::find(&folder, path, &Filter::default()).map_err(|e| ins.fail(e))?;
            return Ok((folder, found));
        }
        let root = match self.position(from, self.plans.len()).and_then(|i| self.done[i].as_mut()) {
            Some(stage) => stage.look(&self.engine.store)?,
            None => self.from_image(ins, from)?.rootfs,
        };
        let found = files::find(&root, path, &Filter::default()).map_err(|e| ins.fail(e))?;
        Ok((root, found))
    }

    /// Grava a imagem. Um build igual a outro dá a mesma imagem, com a data
    /// do primeiro.
    fn finish(&self, mut stage: Stage) -> Result<Digest> {
        let store = &self.engine.store;
        if !self.opts.labels.is_empty() {
            stage.config.config.labels.get_or_insert_default().extend(self.opts.labels.clone());
        }
        stage.config.rootfs.fs_type = "layers".into();
        let mut timeless = stage.config.clone();
        timeless.created = None;
        timeless.history.iter_mut().for_each(|h| h.created = None);
        let layers: Vec<&Digest> = stage.layers.iter().map(|l| &l.digest).collect();
        let key = Digest::sha256_bytes(&serde_json::to_vec(&(&timeless, &layers))?);
        let index = self.cache_dir.join("images").join(format!("{}.json", key.hex()));

        let known = fs::read(&index).ok().and_then(|b| serde_json::from_slice::<Digest>(&b).ok());
        let known = known.filter(|d| store.load_image(d).is_ok());
        let digest = match known {
            Some(digest) => digest,
            None => {
                stage.config.created = Some(now_rfc3339());
                let config = serde_json::to_vec(&stage.config)?;
                let manifest = ImageManifest {
                    schema_version: 2,
                    media_type: Some(MEDIA_TYPE_OCI_MANIFEST.into()),
                    config: Descriptor {
                        media_type: MEDIA_TYPE_OCI_CONFIG.into(),
                        digest: store.put_blob_bytes(&config)?,
                        size: config.len() as u64,
                        platform: None,
                        annotations: None,
                        artifact_type: None,
                    },
                    layers: stage.layers.clone(),
                    annotations: None,
                };
                let digest = store.put_blob_bytes(&serde_json::to_vec(&manifest)?)?;
                let _ = write_atomic(&index, &serde_json::to_vec(&digest)?);
                digest
            }
        };
        // A pasta já montada serve para o primeiro contêiner não esperar.
        let ready = store.rootfs_dir().join(store.load_manifest(&digest)?.config.digest.hex());
        if let Some(dir) = stage.ready().filter(|_| !ready.exists()) {
            let _ = publish_folder(dir, &ready);
        }
        Ok(digest)
    }
}

/// Junta as versões, se forem várias, e dá os nomes.
fn name_result(engine: &Engine, opts: &BuildOptions, made: Vec<(Platform, Digest)>, names: &[Reference], report: &mut BuildReport) -> Result<()> {
    let store = &engine.store;
    let digest = if let [(_, digest)] = &made[..] {
        digest.clone()
    } else {
        report.platforms = made.iter().map(|(p, _)| p.to_string()).collect();
        let entry = |(platform, digest): (Platform, Digest)| -> Result<Descriptor> {
            let size = store.read_blob(&digest)?.len() as u64;
            Ok(Descriptor { media_type: MEDIA_TYPE_OCI_MANIFEST.into(), digest, size, platform: Some(platform), annotations: None, artifact_type: None })
        };
        let manifests = made.into_iter().map(entry).collect::<Result<Vec<_>>>()?;
        let index = ImageIndex { schema_version: 2, media_type: Some(MEDIA_TYPE_OCI_INDEX.into()), manifests, annotations: None };
        store.put_blob_bytes(&serde_json::to_vec(&index)?)?
    };
    let manifest = store.load_manifest(&digest)?;
    let id = manifest.config.digest.hex().to_string();
    // Sem nome a limpeza levaria a imagem embora.
    if names.is_empty() && !opts.nameless {
        store.set_name(&Reference::parse(&format!("{}{}", crate::archive::UNNAMED, &id[..12]))?, &digest)?;
    }
    for name in names {
        store.set_name(name, &digest)?;
    }
    report.image_id = id;
    report.manifest_digest = digest.encoded();
    report.tags = names.iter().map(Reference::display).collect();
    report.layers = manifest.layers.len();
    report.size = manifest.config.size + manifest.layers.iter().map(|l| l.size).sum::<u64>();
    Ok(())
}

/// O caminho dentro do contexto, sem a barra da frente. Vazio é tudo.
fn inside(path: &str) -> String {
    crate::util::clean_container_path(&format!("/{path}")).unwrap_or_default().trim_start_matches('/').to_string()
}

/// Camadas no formato do Docker são o mesmo arquivo com outro nome de tipo.
fn as_oci(mut layer: Descriptor) -> Descriptor {
    if layer.media_type.contains("docker") && layer.media_type.ends_with("diff.tar.gzip") {
        layer.media_type = MEDIA_TYPE_OCI_LAYER_GZIP.into();
    }
    layer
}

#[cfg(test)]
mod tests;
