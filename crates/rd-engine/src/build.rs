//! Builder de Dockerfile do RustDock: parser próprio, multi-stage, cache
//! incremental, COPY/ADD seguros (`.dockerignore`, tar local no ADD) e RUN
//! executado pelo runtime Linux do próprio motor (`__step`).
//!
//! Subconjunto suportado (o que aparece no dia a dia):
//! `FROM [--platform] ... [AS nome]`, `ARG`, `ENV`, `WORKDIR`, `COPY`
//! (`--from`, `--chown`, `--chmod`, `--link` ignorado), `ADD` local (extrai
//! tar/tar.gz/tgz), `RUN` (shell e exec), `CMD`, `ENTRYPOINT`, `EXPOSE`,
//! `LABEL`, `USER`, `VOLUME`, `SHELL`, `STOPSIGNAL` e `MAINTAINER`.
//! `HEALTHCHECK` e `ONBUILD` são ignorados com aviso; instrução desconhecida é
//! erro com a linha do Dockerfile.
//!
//! Cache: cada passo que gera camada é indexado por `(cadeia de camadas da
//! imagem até aqui, conteúdo normalizado do passo)`. O cache guarda só a
//! referência da camada (blob já no store) — no acerto, a camada é extraída de
//! novo sobre o rootfs da construção, sem cópias inteiras da árvore.

mod dockerfile;
mod fsops;
mod instructions;
mod snapshot;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Instant;

use rd_core::digest::Digest;
use rd_core::error::{Error, Result};
use rd_core::layer::{copy_tree, extract_layer, LayerDiff};
use rd_core::oci::{
    ContainerConfig, Descriptor, HistoryEntry, ImageConfig, ImageManifest, RootFs,
    MEDIA_TYPE_OCI_CONFIG, MEDIA_TYPE_OCI_LAYER_GZIP, MEDIA_TYPE_OCI_MANIFEST,
};
use rd_core::platform::Platform;
use rd_core::reference::Reference;
use rd_core::store::{random_hex, write_atomic};
use serde::{Deserialize, Serialize};
use sha2::{Digest as Sha2Digest, Sha256};

use crate::engine::PullPolicy;
use crate::runtime;
use crate::util::now_rfc3339;
use crate::Engine;

use dockerfile::parse_dockerfile;
use fsops::ContextFilter;

const CACHE_VERSION: &str = "rustdock-build-v4";

// ---------------------------------------------------------------------------
// API pública
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct BuildOptions {
    /// Diretório de contexto do build.
    pub context: PathBuf,
    /// Caminho do Dockerfile (padrão: `<contexto>/Dockerfile`).
    pub dockerfile: Option<PathBuf>,
    /// Tags `-t` (ex.: `minha/app:1.0`). Pode haver várias.
    pub tags: Vec<String>,
    /// `--build-arg NOME=VALOR`.
    pub build_args: BTreeMap<String, String>,
    /// `--no-cache`.
    pub no_cache: bool,
    /// `--target <estágio>`.
    pub target: Option<String>,
    /// `--pull`: sempre consulta o registro para as imagens base.
    pub pull: bool,
    /// `--platform linux/amd64` etc.
    pub platform: Option<String>,
    /// `--label chave=valor` aplicado à imagem final.
    pub labels: BTreeMap<String, String>,
}

impl BuildOptions {
    pub fn new(context: impl Into<PathBuf>) -> Self {
        BuildOptions {
            context: context.into(),
            dockerfile: None,
            tags: Vec::new(),
            build_args: BTreeMap::new(),
            no_cache: false,
            target: None,
            pull: false,
            platform: None,
            labels: BTreeMap::new(),
        }
    }

    pub fn with_tag(mut self, tag: impl Into<String>) -> Self {
        self.tags.push(tag.into());
        self
    }

    pub fn with_build_arg(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.build_args.insert(key.into(), value.into());
        self
    }

    pub fn with_dockerfile(mut self, path: impl Into<PathBuf>) -> Self {
        self.dockerfile = Some(path.into());
        self
    }

    pub fn with_target(mut self, target: impl Into<String>) -> Self {
        self.target = Some(target.into());
        self
    }
}

/// Eventos de progresso emitidos durante o build (a CLI decide como mostrar).
#[derive(Clone, Debug)]
pub enum BuildEvent {
    /// Começou o passo `number` de `total` (a instrução já normalizada).
    Step { number: usize, total: usize, text: String },
    /// O passo veio do cache de build.
    Cached { number: usize },
    /// Passo concluído (tempo em milissegundos).
    StepDone { number: usize, cached: bool, elapsed_ms: u128 },
    /// Aviso (instrução ignorada, cache não gravado etc.).
    Warning(String),
}

#[derive(Clone, Debug, Serialize)]
pub struct BuildReport {
    /// ID da imagem (hex do sha256 do config; a tag local usa os 12 primeiros).
    pub image_id: String,
    pub manifest_digest: String,
    /// Tags aplicadas (canônicas amigáveis, ex.: `minha/app:1.0`).
    pub tags: Vec<String>,
    pub layers: usize,
    /// Soma do config + camadas (bytes comprimidos).
    pub size: u64,
    pub cached_steps: usize,
    pub duration_ms: u128,
    pub warnings: Vec<String>,
}

impl BuildReport {
    /// ID curto no estilo Docker (12 hex).
    pub fn short_id(&self) -> &str {
        let end = self.image_id.len().min(12);
        &self.image_id[..end]
    }
}

// ---------------------------------------------------------------------------
// Estado interno
// ---------------------------------------------------------------------------

pub(crate) struct StageState {
    pub name: Option<String>,
    pub rootfs: PathBuf,
    pub layers: Vec<Descriptor>,
    pub diff_ids: Vec<Digest>,
    /// Hash em cadeia das camadas desta imagem (base + novas).
    pub chain_key: String,
    pub config: ImageConfig,
    pub shell: Vec<String>,
    /// ARGs em escopo no estágio.
    pub args: BTreeMap<String, String>,
}

impl StageState {
    pub(crate) fn workdir(&self) -> String {
        self.config.working_dir()
    }
}

struct BuildCtx<'a> {
    engine: &'a Engine,
    opts: &'a BuildOptions,
    on_event: &'a mut dyn FnMut(BuildEvent),
    context: PathBuf,
    filter: Rc<ContextFilter>,
    work: PathBuf,
    cache_entries: PathBuf,
    cached_steps: usize,
    warnings: Vec<String>,
}

impl Drop for BuildCtx<'_> {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.work);
    }
}

impl<'a> BuildCtx<'a> {
    fn emit(&mut self, ev: BuildEvent) {
        (self.on_event)(ev);
    }

    fn warn(&mut self, msg: impl Into<String>) {
        let msg = msg.into();
        if !self.warnings.contains(&msg) {
            self.warnings.push(msg.clone());
            self.emit(BuildEvent::Warning(msg));
        }
    }

    fn cache_path(&self, stage: &StageState, material: &str) -> (String, PathBuf) {
        let key = sha256_hex(format!("{CACHE_VERSION}\nchain={}\n{material}", stage.chain_key).as_bytes());
        let path = self.cache_entries.join(format!("{key}.json"));
        (key, path)
    }

    /// Tenta restaurar um passo do cache: extrai a camada guardada sobre o
    /// rootfs atual. Devolve a diferença quando o cache estava íntegro.
    fn cache_hit(&mut self, stage: &mut StageState, entry_path: &Path) -> Option<LayerDiff> {
        if self.opts.no_cache {
            return None;
        }
        let bytes = fs::read(entry_path).ok()?;
        let entry: CacheEntry = serde_json::from_slice(&bytes).ok()?;
        if entry.version != CACHE_VERSION {
            return None;
        }
        let diff = entry.diff;
        let blob = self.engine.store.blob_path(&diff.digest);
        match fs::metadata(&blob) {
            Ok(m) if m.len() == diff.size => {}
            _ => return None,
        }
        let file = fs::File::open(&blob).ok()?;
        match extract_layer(file, &stage.rootfs, Some(&diff.diff_id)) {
            Ok(_) => Some(diff),
            Err(e) => {
                self.warn(format!(
                    "camada em cache para '{}' não pôde ser restaurada ({e}); refazendo o passo",
                    entry.created_by
                ));
                None
            }
        }
    }

    fn cache_store(&mut self, entry_path: &Path, created_by: &str, diff: &LayerDiff) {
        if self.opts.no_cache {
            return;
        }
        let entry = CacheEntry {
            version: CACHE_VERSION.to_string(),
            created_at: now_rfc3339(),
            created_by: created_by.to_string(),
            diff: diff.clone(),
        };
        let res = (|| -> Result<()> {
            let bytes = serde_json::to_vec_pretty(&entry)?;
            write_atomic(entry_path, &bytes)
        })();
        if let Err(e) = res {
            self.warn(format!("não deu para gravar o cache de {created_by}: {e}"));
        }
    }

    /// Passo genérico que gera camada por diferença de metadados (RUN, WORKDIR
    /// que cria diretório…). Em caso de cache, a camada guardada é reaplicada
    /// ao rootfs; senão `apply` roda e a diferença vira camada.
    fn metadata_step(
        &mut self,
        stage: &mut StageState,
        key_material: &str,
        created_by: &str,
        apply: impl FnOnce(&mut StageState) -> Result<()>,
    ) -> Result<bool> {
        let (_key, entry_path) = self.cache_path(stage, key_material);
        if let Some(diff) = self.cache_hit(stage, &entry_path) {
            append_layer(stage, &diff, created_by);
            self.cached_steps += 1;
            return Ok(true);
        }
        let before = snapshot::snapshot_tree(&stage.rootfs)?;
        apply(stage)?;
        let after = snapshot::snapshot_tree(&stage.rootfs)?;
        let out = self.work.join(format!("layer-{}.tar.gz", random_hex(6)));
        let diff = snapshot::diff_layer(&before, &after, &stage.rootfs, &out)?;
        let bytes = fs::read(&out).map_err(|e| Error::io(&out, e))?;
        let _ = fs::remove_file(&out);
        let stored = self.engine.store.put_blob_bytes(&bytes)?;
        if stored != diff.digest {
            return Err(Error::Corrupt(format!(
                "camada gerada tem digest {} mas o calculado foi {}",
                stored.encoded(),
                diff.digest.encoded()
            )));
        }
        append_layer(stage, &diff, created_by);
        self.cache_store(&entry_path, created_by, &diff);
        Ok(false)
    }

    /// Passo COPY/ADD: monta o palco, gera a camada a partir dele e extrai a
    /// camada sobre o rootfs (para o rootfs continuar idêntico às camadas).
    fn copy_step(
        &mut self,
        stage: &mut StageState,
        plan: &fsops::CopyPlan,
        key_material: &str,
        created_by: &str,
    ) -> Result<bool> {
        let (_key, entry_path) = self.cache_path(stage, key_material);
        if let Some(diff) = self.cache_hit(stage, &entry_path) {
            append_layer(stage, &diff, created_by);
            self.cached_steps += 1;
            return Ok(true);
        }
        let stage_dir = self.work.join(format!("copy-{}", random_hex(6)));
        fsops::run_copy(plan, &stage_dir)?;
        let out = self.work.join(format!("layer-{}.tar.gz", random_hex(6)));
        let diff = match rd_core::layer::layer_from_stage(&stage_dir, &out) {
            Ok(d) => d,
            Err(e) => {
                let _ = fs::remove_dir_all(&stage_dir);
                let _ = fs::remove_file(&out);
                return Err(e);
            }
        };
        let _ = fs::remove_dir_all(&stage_dir);
        let bytes = fs::read(&out).map_err(|e| Error::io(&out, e))?;
        let _ = fs::remove_file(&out);
        let stored = self.engine.store.put_blob_bytes(&bytes)?;
        if stored != diff.digest {
            return Err(Error::Corrupt(format!(
                "camada gerada tem digest {} mas o calculado foi {}",
                stored.encoded(),
                diff.digest.encoded()
            )));
        }
        // aplica a camada no rootfs da construção (mesmo resultado da extração futura)
        let blob = self.engine.store.blob_path(&diff.digest);
        let file = fs::File::open(&blob).map_err(|e| Error::io(&blob, e))?;
        extract_layer(file, &stage.rootfs, Some(&diff.diff_id))?;
        append_layer(stage, &diff, created_by);
        self.cache_store(&entry_path, created_by, &diff);
        Ok(false)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct CacheEntry {
    version: String,
    created_at: String,
    created_by: String,
    diff: LayerDiff,
}

pub(crate) fn append_layer(stage: &mut StageState, diff: &LayerDiff, created_by: &str) {
    stage.layers.push(Descriptor {
        media_type: MEDIA_TYPE_OCI_LAYER_GZIP.to_string(),
        digest: diff.digest.clone(),
        size: diff.size,
        platform: None,
        annotations: None,
        artifact_type: None,
    });
    stage.diff_ids.push(diff.diff_id.clone());
    stage.chain_key = sha256_hex(format!("{}:{}", stage.chain_key, diff.diff_id.encoded()).as_bytes());
    append_history(stage, created_by, false);
}

pub(crate) fn append_history(stage: &mut StageState, created_by: &str, empty_layer: bool) {
    stage.config.history.push(HistoryEntry {
        created: Some(now_rfc3339()),
        created_by: Some(created_by.to_string()),
        author: None,
        comment: None,
        empty_layer,
    });
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    hex::encode(h.finalize())
}

/// Argumentos automáticos de plataforma disponíveis para `ARG` (padrão BuildKit).
pub(crate) fn auto_args(host: &Platform, target: &Platform) -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    m.insert("BUILDPLATFORM".into(), host.to_string());
    m.insert("BUILDOS".into(), host.os.clone());
    m.insert("BUILDARCH".into(), host.architecture.clone());
    m.insert("BUILDVARIANT".into(), host.variant.clone().unwrap_or_default());
    m.insert("TARGETPLATFORM".into(), target.to_string());
    m.insert("TARGETOS".into(), target.os.clone());
    m.insert("TARGETARCH".into(), target.architecture.clone());
    m.insert("TARGETVARIANT".into(), target.variant.clone().unwrap_or_default());
    m
}

pub(crate) fn set_env_value(cfg: &mut ContainerConfig, key: &str, value: &str) {
    let prefix = format!("{key}=");
    let entry = format!("{key}={value}");
    let mut env = cfg.env.clone().unwrap_or_default();
    if let Some(pos) = env.iter().position(|e| e.starts_with(&prefix)) {
        env[pos] = entry;
    } else {
        env.push(entry);
    }
    cfg.env = Some(env);
}

/// Lookup de variável para expansão nas instruções: ENV tem prioridade sobre ARG.
pub(crate) fn lookup_stage(stage: &StageState) -> impl Fn(&str) -> Option<String> + '_ {
    move |name: &str| {
        for e in stage.config.env() {
            if let Some((k, v)) = e.split_once('=') {
                if k == name {
                    return Some(v.to_string());
                }
            }
        }
        stage.args.get(name).cloned()
    }
}

// ---------------------------------------------------------------------------
// FROM
// ---------------------------------------------------------------------------

fn platform_or_host(target: &Platform, from_platform: Option<&str>, cli_platform: Option<&str>) -> Result<Platform> {
    if let Some(p) = cli_platform {
        return Platform::parse(p);
    }
    if let Some(p) = from_platform {
        if !p.is_empty() {
            return Platform::parse(p);
        }
    }
    Ok(target.clone())
}

fn handle_from(
    ctx: &mut BuildCtx,
    index: usize,
    spec: &dockerfile::FromSpec,
    previous: &[StageState],
    target_platform: &Platform,
) -> Result<StageState> {
    let plat = platform_or_host(target_platform, spec.platform.as_deref(), ctx.opts.platform.as_deref())?;
    let rootfs = ctx.work.join(format!("stage-{index}")).join("rootfs");
    let _ = fs::remove_dir_all(&rootfs);
    fs::create_dir_all(&rootfs).map_err(|e| Error::io(&rootfs, e))?;

    let image = spec.image.trim();
    if image.eq_ignore_ascii_case("scratch") {
        let mut config = ImageConfig::default();
        config.created = Some(now_rfc3339());
        config.os = Some(plat.os.clone());
        config.architecture = Some(plat.architecture.clone());
        config.variant = plat.variant.clone();
        return Ok(StageState {
            name: spec.name.clone(),
            rootfs,
            layers: Vec::new(),
            diff_ids: Vec::new(),
            chain_key: sha256_hex(b"scratch"),
            config,
            shell: vec!["/bin/sh".into(), "-c".into()],
            args: BTreeMap::new(),
        });
    }

    // FROM <estágio anterior> (por nome ou índice)
    let base_stage: Option<&StageState> = previous
        .iter()
        .rev()
        .find(|s| s.name.as_deref().map(|n| n.eq_ignore_ascii_case(image)).unwrap_or(false))
        .or_else(|| image.parse::<usize>().ok().and_then(|i| previous.get(i)));
    if let Some(base) = base_stage {
        copy_tree(&base.rootfs, &rootfs)?;
        let mut config = base.config.clone();
        config.os = Some(plat.os.clone());
        config.architecture = Some(plat.architecture.clone());
        config.variant = plat.variant.clone();
        return Ok(StageState {
            name: spec.name.clone(),
            rootfs,
            layers: base.layers.clone(),
            diff_ids: base.diff_ids.clone(),
            chain_key: base.chain_key.clone(),
            config,
            shell: base.shell.clone(),
            args: BTreeMap::new(),
        });
    }

    // Imagem externa/local (puxa se preciso)
    let policy = if ctx.opts.pull { PullPolicy::Always } else { PullPolicy::Missing };
    let plat_s = plat.to_string();
    let resolved = ctx
        .engine
        .ensure_image(image, Some(&plat_s), policy, None)
        .map_err(|e| Error::other(format!("FROM {image}: {e}")))?;
    copy_tree(&resolved.rootfs, &rootfs)?;
    let mut config = resolved.config.clone();
    config.os = Some(plat.os.clone());
    config.architecture = Some(plat.architecture.clone());
    config.variant = plat.variant.clone();
    let chain_key = sha256_hex(format!("base\n{}\n{}", resolved.manifest_digest.encoded(), resolved.image_id).as_bytes());
    Ok(StageState {
        name: spec.name.clone(),
        rootfs,
        layers: resolved.manifest.layers.clone(),
        diff_ids: resolved.config.rootfs.diff_ids.clone(),
        chain_key,
        config,
        shell: vec!["/bin/sh".into(), "-c".into()],
        args: BTreeMap::new(),
    })
}

// ---------------------------------------------------------------------------
// Finalização: config + manifesto + tags + rootfs em cache
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ImageIndexEntry {
    image_id: String,
    manifest_digest: String,
    size: u64,
}

fn finalize_image(
    engine: &Engine,
    opts: &BuildOptions,
    stage: StageState,
    plat: &Platform,
    cached_steps: usize,
    warnings: Vec<String>,
    duration_ms: u128,
) -> Result<BuildReport> {
    let mut config = stage.config.clone();
    config.os = Some(plat.os.clone());
    config.architecture = Some(plat.architecture.clone());
    config.variant = plat.variant.clone();
    config.rootfs = RootFs { fs_type: "layers".into(), diff_ids: stage.diff_ids.clone() };
    if !opts.labels.is_empty() {
        let labels = config.config.labels.get_or_insert_with(BTreeMap::new);
        for (k, v) in &opts.labels {
            labels.insert(k.clone(), v.clone());
        }
    }
    config.created = None;
    let mut key_cfg = config.clone();
    for h in &mut key_cfg.history {
        h.created = None;
    }
    // Chave de conteúdo (sem timestamps): dois builds idênticos reusam o mesmo
    // config/manifesto — logo, o mesmo image ID e a mesma data de criação.
    let content_key = sha256_hex(
        format!(
            "{CACHE_VERSION}\n{}\n{}",
            stage.chain_key,
            serde_json::to_string(&key_cfg)?
        )
        .as_bytes(),
    );
    let index_dir = engine.store.root().join("buildcache").join("images");
    let index_path = index_dir.join(format!("{content_key}.json"));

    let mut reused: Option<ImageIndexEntry> = None;
    if let Ok(bytes) = fs::read(&index_path) {
        if let Ok(entry) = serde_json::from_slice::<ImageIndexEntry>(&bytes) {
            let cfg_ok = Digest::from_hex(&entry.image_id)
                .map(|d| engine.store.has_blob(&d))
                .unwrap_or(false);
            let man_ok = entry
                .manifest_digest
                .parse::<Digest>()
                .map(|d| engine.store.has_blob(&d))
                .unwrap_or(false);
            if cfg_ok && man_ok {
                reused = Some(entry);
            }
        }
    }

    let (image_id, config_digest, manifest_digest, size) = match reused {
        Some(entry) => {
            let cd = Digest::from_hex(&entry.image_id)?;
            let md: Digest = entry.manifest_digest.parse()?;
            (entry.image_id, cd, md, entry.size)
        }
        None => {
            config.created = Some(now_rfc3339());
            let config_bytes = serde_json::to_vec(&config)?;
            let cd = engine.store.put_blob_bytes(&config_bytes)?;
            let manifest = ImageManifest {
                schema_version: 2,
                media_type: Some(MEDIA_TYPE_OCI_MANIFEST.to_string()),
                config: Descriptor {
                    media_type: MEDIA_TYPE_OCI_CONFIG.to_string(),
                    digest: cd.clone(),
                    size: config_bytes.len() as u64,
                    platform: None,
                    annotations: None,
                    artifact_type: None,
                },
                layers: stage.layers.clone(),
                annotations: None,
            };
            let manifest_bytes = serde_json::to_vec(&manifest)?;
            let md = engine.store.put_blob_bytes(&manifest_bytes)?;
            let total = config_bytes.len() as u64 + stage.layers.iter().map(|l| l.size).sum::<u64>();
            let entry = ImageIndexEntry {
                image_id: cd.hex().to_string(),
                manifest_digest: md.encoded(),
                size: total,
            };
            let _ = fs::create_dir_all(&index_dir);
            if let Ok(bytes) = serde_json::to_vec_pretty(&entry) {
                let _ = write_atomic(&index_path, &bytes);
            }
            (entry.image_id, cd, md, total)
        }
    };

    // Tags pedidas; sem tag, uma tag local sintética (como o `<none>` do Docker,
    // mas visível e alcançável por ID na CLI).
    let mut report_tags: Vec<String> = Vec::new();
    if opts.tags.is_empty() {
        let short = &image_id[..12.min(image_id.len())];
        let r = Reference::parse(&format!("rustdock-build:untagged-{short}"))?;
        let tag = format!("untagged-{short}");
        engine.store.set_tag(&r.name(), &tag, &manifest_digest)?;
    } else {
        for raw in &opts.tags {
            let r = Reference::parse(raw).map_err(|e| Error::other(format!("tag inválida '{raw}': {e}")))?;
            if r.digest.is_some() {
                return Err(Error::other(format!("tag de build não pode ter @digest: {raw}")));
            }
            let tag = r.tag.clone().unwrap_or_else(|| "latest".to_string());
            engine.store.set_tag(&r.name(), &tag, &manifest_digest)?;
            report_tags.push(format!("{}:{tag}", r.short_name()));
        }
    }

    // Rootfs pronto vai para o cache de rootfs da imagem (o primeiro `run` não
    // precisa reextrair camada por camada).
    let cache_dir = engine.store.rootfs_cache_dir(&config_digest);
    if !cache_dir.is_dir() && stage.rootfs.is_dir() {
        fs::create_dir_all(engine.store.rootfs_dir()).ok();
        if fs::rename(&stage.rootfs, &cache_dir).is_err() {
            // outro processo pode ter materializado no meio do caminho
            if !cache_dir.is_dir() {
                let tmp = engine.store.temp_path("rootfs-build");
                let _ = fs::remove_dir_all(&tmp);
                if copy_tree(&stage.rootfs, &tmp).is_ok() {
                    let _ = fs::rename(&tmp, &cache_dir);
                }
            }
        }
    }

    Ok(BuildReport {
        image_id,
        manifest_digest: manifest_digest.encoded(),
        tags: report_tags,
        layers: stage.layers.len(),
        size,
        cached_steps,
        duration_ms,
        warnings,
    })
}

// ---------------------------------------------------------------------------
// Entrada principal
// ---------------------------------------------------------------------------

/// Constrói uma imagem a partir de um Dockerfile.
pub fn build(
    engine: &Engine,
    opts: &BuildOptions,
    on_event: &mut dyn FnMut(BuildEvent),
) -> Result<BuildReport> {
    let started = Instant::now();

    // 1) contexto e Dockerfile
    let context_raw = if opts.context.as_os_str().is_empty() { PathBuf::from(".") } else { opts.context.clone() };
    let context = fs::canonicalize(&context_raw)
        .map_err(|e| Error::other(format!("contexto de build inválido '{}': {e}", context_raw.display())))?;
    if !context.is_dir() {
        return Err(Error::other(format!("o contexto de build não é uma pasta: {}", context.display())));
    }
    let dockerfile_path = match &opts.dockerfile {
        Some(p) if p.is_absolute() => p.clone(),
        Some(p) => {
            let direct = p.clone();
            if direct.is_file() {
                direct
            } else {
                context.join(p)
            }
        }
        None => context.join("Dockerfile"),
    };
    let dockerfile_path = fs::canonicalize(&dockerfile_path)
        .map_err(|e| Error::other(format!("Dockerfile não encontrado ({}): {e}", dockerfile_path.display())))?;
    let text = fs::read_to_string(&dockerfile_path)
        .map_err(|e| Error::other(format!("não deu para ler {}: {e}", dockerfile_path.display())))?;
    let instrs = parse_dockerfile(&text)?;
    let first_from = instrs
        .iter()
        .position(|i| i.kw == "FROM")
        .ok_or_else(|| Error::other("Dockerfile sem nenhuma instrução FROM"))?;

    // 2) plataforma alvo
    let host_platform = Platform::host();
    let target_platform = match &opts.platform {
        Some(p) => Platform::parse(p)?,
        None => host_platform.clone(),
    };

    // 3) estado do build
    let work = engine.store.temp_path("build");
    let _ = fs::remove_dir_all(&work);
    fs::create_dir_all(&work).map_err(|e| Error::io(&work, e))?;
    let cache_entries = engine.store.root().join("buildcache").join("entries");
    let filter = ContextFilter::load(&context, &dockerfile_path)?;
    let mut ctx = BuildCtx {
        engine,
        opts,
        on_event,
        context: context.clone(),
        filter: Rc::new(filter),
        work,
        cache_entries,
        cached_steps: 0,
        warnings: Vec::new(),
    };

    // 4) ARGs globais (antes do primeiro FROM) + argumentos automáticos
    let mut global_args = auto_args(&host_platform, &target_platform);
    let mut consumed: BTreeSet<String> = BTreeSet::new();
    for ins in &instrs[..first_from] {
        if ins.kw != "ARG" {
            return Err(Error::other(format!(
                "Dockerfile linha {}: '{}' antes do primeiro FROM não é permitido (só ARG)",
                ins.line, ins.kw
            )));
        }
        let (name, default) = dockerfile::parse_arg_def(&ins.args, ins.line)?;
        let value = if let Some(v) = opts.build_args.get(&name) {
            consumed.insert(name.clone());
            Some(v.clone())
        } else if let Some(d) = default {
            let lk = |n: &str| global_args.get(n).cloned();
            Some(dockerfile::expand_vars(&d, &lk))
        } else if let Some(prev) = global_args.get(&name) {
            Some(prev.clone())
        } else {
            None
        };
        if let Some(v) = value {
            global_args.insert(name, v);
        }
    }

    // 5) passos (para o progresso)
    let total_steps = instrs
        .iter()
        .enumerate()
        .filter(|(i, ins)| !(*i < first_from && ins.kw == "ARG"))
        .count();

    // 6) executa instruções
    let mut stages: Vec<StageState> = Vec::new();
    let mut current: Option<StageState> = None;
    let mut step_no = 0usize;

    for (idx, ins) in instrs.iter().enumerate() {
        let is_global_arg = idx < first_from && ins.kw == "ARG";
        let step_start = Instant::now();
        if !is_global_arg {
            step_no += 1;
            ctx.emit(BuildEvent::Step { number: step_no, total: total_steps, text: ins.raw.clone() });
        }
        if ins.kw == "FROM" {
            if let Some(prev) = current.take() {
                stages.push(prev);
            }
            let lk = |n: &str| global_args.get(n).cloned();
            let expanded = dockerfile::expand_vars(&ins.args, &lk);
            let spec = dockerfile::parse_from(&expanded, ins.line)?;
            let stage = handle_from(&mut ctx, stages.len(), &spec, &stages, &target_platform)?;
            current = Some(stage);
            if !is_global_arg {
                ctx.emit(BuildEvent::StepDone { number: step_no, cached: false, elapsed_ms: step_start.elapsed().as_millis() });
            }
            continue;
        }
        if is_global_arg {
            // já processado acima
            continue;
        }
        let stage = match current.as_mut() {
            Some(s) => s,
            None => return Err(Error::other(format!("Dockerfile linha {}: instrução sem FROM", ins.line))),
        };
        let cached = instructions::handle(
            &mut ctx,
            stage,
            ins,
            &global_args,
            &mut consumed,
            &target_platform,
            &stages,
        )?;
        if cached {
            ctx.emit(BuildEvent::Cached { number: step_no });
        }
        ctx.emit(BuildEvent::StepDone { number: step_no, cached, elapsed_ms: step_start.elapsed().as_millis() });
    }
    if let Some(last) = current.take() {
        stages.push(last);
    }
    if stages.is_empty() {
        return Err(Error::other("Dockerfile sem nenhum estágio"));
    }

    // 7) avisos de build-args não consumidos
    for k in opts.build_args.keys() {
        if !consumed.contains(k) {
            ctx.warn(format!("build-arg não consumido: {k}"));
        }
    }

    // 8) escolhe o estágio final (--target)
    let final_index = match &opts.target {
        Some(t) => {
            let found = stages
                .iter()
                .position(|s| s.name.as_deref().map(|n| n.eq_ignore_ascii_case(t)).unwrap_or(false))
                .or_else(|| t.parse::<usize>().ok().filter(|i| *i < stages.len()));
            match found {
                Some(i) => i,
                None => {
                    let names: Vec<String> = stages
                        .iter()
                        .enumerate()
                        .filter_map(|(i, s)| s.name.as_ref().map(|n| format!("{n} (índice {i})")))
                        .collect();
                    return Err(Error::other(format!(
                        "--target '{t}' não existe no Dockerfile (estágios: {})",
                        if names.is_empty() { "nenhum nomeado".to_string() } else { names.join(", ") }
                    )));
                }
            }
        }
        None => stages.len() - 1,
    };
    let cached_steps = ctx.cached_steps;
    let warnings = std::mem::take(&mut ctx.warnings);
    let stage = stages.remove(final_index);
    drop(stages);
    let report = finalize_image(
        engine,
        opts,
        stage,
        &target_platform,
        cached_steps,
        warnings,
        started.elapsed().as_millis(),
    )?;
    drop(ctx);
    Ok(report)
}

// Um pequeno helper para o runtime de build: o comando de RUN roda com o
// ambiente da imagem + ARGs em escopo e sinaliza erro em código != 0.
pub(crate) fn run_build_command(
    stage: &StageState,
    argv: Vec<String>,
    args_env: &BTreeMap<String, String>,
) -> Result<i32> {
    runtime::ensure_supported()?;
    let mut env: BTreeMap<String, String> = BTreeMap::new();
    for e in stage.config.env() {
        if let Some((k, v)) = e.split_once('=') {
            env.insert(k.to_string(), v.to_string());
        }
    }
    for (k, v) in args_env {
        env.entry(k.clone()).or_insert_with(|| v.clone());
    }
    // Rede do passo é a do host (namespace de rede não é isolado); para o
    // apt/apk resolver nomes, aponta o /etc/resolv.conf do host por bind.
    let mut mounts: Vec<runtime::BindMount> = Vec::new();
    for (host, target) in [
        ("/etc/resolv.conf", "/etc/resolv.conf"),
        ("/etc/hosts", "/etc/hosts"),
    ] {
        if Path::new(host).exists() && !mounts.iter().any(|m| m.target == target) {
            mounts.push(runtime::BindMount {
                source: PathBuf::from(host),
                target: target.to_string(),
                read_only: true,
            });
        }
    }
    let spec = runtime::StepSpec {
        rootfs: stage.rootfs.clone(),
        argv,
        env,
        workdir: stage.workdir(),
        user: stage.config.user(),
        hostname: "rustdock-build".to_string(),
        tty: false,
        mounts,
        isolate: true,
    };
    let code = runtime::run_step(&spec)?;
    // O runtime cria alvos vazios de bind/estrutura dentro do rootfs (ex.:
    // /dev/null, /etc/resolv.conf, /proc). Remove só o que não existia antes?
    // A limpeza fina é feita em `instructions::clean_runtime_artifacts`.
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_store(name: &str) -> (Engine, PathBuf) {
        let dir = std::env::temp_dir().join(format!("rd-build-{name}-{}", random_hex(6)));
        let engine = Engine::open_at(&dir).unwrap();
        (engine, dir)
    }

    #[test]
    fn scratch_copy_build_and_cache() {
        let (engine, dir) = tmp_store("scratch");
        let ctx = dir.join("ctx");
        fs::create_dir_all(&ctx).unwrap();
        fs::write(ctx.join("hello.txt"), b"ola rustdock\n").unwrap();
        fs::write(
            ctx.join("Dockerfile"),
            "FROM scratch\nCOPY hello.txt /app/hello.txt\nENV SAUDACAO=oi\nCMD [\"/app/hello.txt\"]\n",
        )
        .unwrap();
        let mut opts = BuildOptions::new(&ctx).with_tag("demo:1");
        opts.no_cache = false;
        let mut events = 0usize;
        let mut cb = |_ev: BuildEvent| events += 1;
        let report = build(&engine, &opts, &mut cb).unwrap();
        assert_eq!(report.tags, vec!["demo:1".to_string()]);
        assert_eq!(report.layers, 1);
        assert!(events > 0);
        assert_eq!(report.cached_steps, 0);

        let images = engine.list_images().unwrap();
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].name, "demo");
        assert_eq!(images[0].tag, "1");
        assert_eq!(images[0].layers, 1);

        let r = Reference::parse("demo:1").unwrap();
        let digest = engine.store.resolve(&r).unwrap();
        let (manifest, cfg) = engine.store.load_config_for_manifest(&digest).unwrap();
        assert_eq!(manifest.layers.len(), 1);
        assert_eq!(cfg.config.cmd.as_deref(), Some(&["/app/hello.txt".to_string()][..]));
        assert_eq!(cfg.env(), vec!["SAUDACAO=oi".to_string()]);
        let rootfs = engine.store.materialize_rootfs(&manifest, &cfg).unwrap();
        assert_eq!(fs::read(rootfs.join("app/hello.txt")).unwrap(), b"ola rustdock\n");

        // segunda construção: COPY vem do cache
        let report2 = build(&engine, &opts, &mut |_| {}).unwrap();
        assert_eq!(report2.cached_steps, 1);
        assert_eq!(report2.image_id, report.image_id);

        // mudar o conteúdo invalida o cache
        fs::write(ctx.join("hello.txt"), b"mudou\n").unwrap();
        let report3 = build(&engine, &opts, &mut |_| {}).unwrap();
        assert_eq!(report3.cached_steps, 0);
        assert_ne!(report3.image_id, report.image_id);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn multi_stage_and_dockerignore() {
        let (engine, dir) = tmp_store("multi");
        let ctx = dir.join("ctx");
        fs::create_dir_all(&ctx).unwrap();
        fs::write(ctx.join("app.txt"), b"app").unwrap();
        fs::write(ctx.join("segredo.key"), b"x").unwrap();
        fs::write(ctx.join(".dockerignore"), b"*.key\n").unwrap();
        fs::write(
            ctx.join("Dockerfile"),
            "FROM scratch AS base\nCOPY app.txt /app.txt\nFROM base AS final\nCOPY --from=base /app.txt /copiado.txt\nCOPY . /tudo/\n",
        )
        .unwrap();
        let opts = BuildOptions::new(&ctx).with_tag("multi:test");
        let report = build(&engine, &opts, &mut |_| {}).unwrap();
        assert_eq!(report.layers, 3, "base(1) + --from(1) + contexto(1)");
        let r = Reference::parse("multi:test").unwrap();
        let digest = engine.store.resolve(&r).unwrap();
        let (manifest, cfg) = engine.store.load_config_for_manifest(&digest).unwrap();
        assert_eq!(manifest.layers.len(), 3);
        let rootfs = engine.store.materialize_rootfs(&manifest, &cfg).unwrap();
        assert_eq!(fs::read(rootfs.join("app.txt")).unwrap(), b"app");
        assert_eq!(fs::read(rootfs.join("copiado.txt")).unwrap(), b"app");
        assert!(rootfs.join("tudo/app.txt").is_file());
        assert!(!rootfs.join("tudo/segredo.key").exists(), ".dockerignore deve filtrar");
    }

    #[test]
    fn target_stage_and_build_args() {
        let (engine, dir) = tmp_store("target");
        let ctx = dir.join("ctx");
        fs::create_dir_all(&ctx).unwrap();
        fs::write(ctx.join("a.txt"), b"a").unwrap();
        fs::write(
            ctx.join("Dockerfile"),
            "ARG VERSAO=1.0\nFROM scratch AS um\nARG VERSAO\nENV V=$VERSAO\nCOPY a.txt /um.txt\nFROM scratch AS dois\nCOPY a.txt /dois.txt\n",
        )
        .unwrap();
        let opts = BuildOptions::new(&ctx)
            .with_tag("alvo:um")
            .with_target("um")
            .with_build_arg("VERSAO", "2.0");
        let mut warns = Vec::new();
        let report = build(&engine, &opts, &mut |ev| {
            if let BuildEvent::Warning(w) = ev {
                warns.push(w);
            }
        })
        .unwrap();
        assert!(warns.is_empty(), "{warns:?}");
        let r = Reference::parse("alvo:um").unwrap();
        let (_, cfg) = engine.store.load_config_for_manifest(&engine.store.resolve(&r).unwrap()).unwrap();
        assert_eq!(cfg.env(), vec!["V=2.0".to_string()]);
        assert_eq!(report.layers, 1);
        // tag implícita :latest
        let opts2 = BuildOptions::new(&ctx).with_tag("alvo");
        build(&engine, &opts2, &mut |_| {}).unwrap();
        assert!(engine.store.resolve(&Reference::parse("alvo:latest").unwrap()).is_ok());
    }
}
