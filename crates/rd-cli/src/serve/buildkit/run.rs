//! Um pedido do BuildKit feito pelo nosso construtor, com o andamento contado
//! do jeito que o cliente do Docker desenha.

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use rd_core::error::{Error, Result};
use rd_core::registry::ProgressEvent;
use rd_core::store::random_hex;
use rd_core::Digest;
use rd_engine::build::{self, BuildEvent, BuildOptions, Client, Context};
use rd_engine::Engine;
use tokio::net::UnixListener;
use tokio::task::JoinHandle;

use super::grpc::runtime;
use super::session::{Session, Wanted};
use super::wire::{Exporter, Log, Progress, Status, Vertex, Warning};
use super::{lock, stamp, Build};

/// Um passo na tela de quem pediu.
#[derive(Clone)]
struct Step(Vertex);

impl Step {
    fn start(build: &Build, name: &str) -> Step {
        let digest = format!("sha256:{}", Digest::sha256_bytes(format!("{} {name}", build.request.id).as_bytes()).hex());
        let step = Step(Vertex { digest, name: name.into(), started: stamp(SystemTime::now()), ..Default::default() });
        build.say(Status { vertexes: vec![step.0.clone()], ..Default::default() });
        step
    }

    fn end(mut self, build: &Build, cached: bool, error: Option<String>) {
        self.0.completed = stamp(SystemTime::now());
        self.0.cached = cached;
        self.0.error = error.unwrap_or_default();
        build.say(Status { vertexes: vec![self.0], ..Default::default() });
    }

    fn log(&self, build: &Build, text: Vec<u8>) {
        let log = Log { vertex: self.0.digest.clone(), timestamp: stamp(SystemTime::now()), stream: 1, text };
        build.say(Status { logs: vec![log], ..Default::default() });
    }

    fn progress(&self, build: &Build, what: &str, current: u64, total: u64) {
        let now = stamp(SystemTime::now());
        let progress = Progress {
            id: what.into(),
            vertex: self.0.digest.clone(),
            name: what.into(),
            current: current as i64,
            total: total as i64,
            timestamp: now,
            started: self.0.started,
            completed: now.filter(|_| total > 0 && current >= total),
        };
        build.say(Status { progress: vec![progress], ..Default::default() });
    }

    fn warn(&self, build: &Build, text: &str) {
        let warning = Warning { vertex: self.0.digest.clone(), level: 1, short: text.into() };
        build.say(Status { warnings: vec![warning], ..Default::default() });
    }
}

/// Como o resultado volta: pasta ou arquivo .tar, e a posição no pedido.
enum Output {
    Folder(usize),
    Tar(usize),
}

/// Quem pediu, do outro lado da conversa.
struct Remote {
    build: Arc<Build>,
    session: Arc<Session>,
    /// Onde ficam as cópias; apagada no fim.
    work: PathBuf,
    except: Mutex<Vec<String>>,
    fetched: Mutex<HashMap<String, PathBuf>>,
    agents: Mutex<Vec<JoinHandle<()>>>,
    outputs: Vec<Output>,
}

impl std::fmt::Debug for Remote {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Remote")
    }
}

impl Drop for Remote {
    fn drop(&mut self) {
        lock(&self.agents).iter().for_each(JoinHandle::abort);
        let _ = fs::remove_dir_all(&self.work);
    }
}

impl Remote {
    fn folder(&self) -> Result<PathBuf> {
        let path = self.work.join(random_hex(6));
        fs::create_dir_all(&path).map_err(|e| Error::io(&path, e))?;
        Ok(path)
    }

    fn fetch(&self, title: &str, name: &str, wanted: &Wanted) -> Result<PathBuf> {
        let step = Step::start(&self.build, title);
        let folder = self.folder()?;
        let last = Mutex::new((Instant::now(), 0));
        let tell = |bytes| {
            let mut last = lock(&last);
            last.1 = bytes;
            if last.0.elapsed() > Duration::from_millis(150) {
                last.0 = Instant::now();
                step.progress(&self.build, "recebendo os arquivos", bytes, 0);
            }
        };
        let result = runtime().block_on(self.session.fetch(name, wanted, &folder, &tell));
        let bytes = lock(&last).1;
        if bytes > 0 {
            step.progress(&self.build, "recebendo os arquivos", bytes, bytes);
        }
        step.end(&self.build, false, result.as_ref().err().map(|e| e.text.clone()));
        result?;
        Ok(folder)
    }

    /// O Dockerfile e, ao lado dele, o .dockerignore que vale.
    fn definition(&self, file: &str) -> Result<PathBuf> {
        let own = format!("{file}.dockerignore");
        let only = |list: &[&str]| Wanted { only: list.iter().map(ToString::to_string).collect(), except: Vec::new() };
        let folder = self.fetch(&format!("[internal] load build definition from {file}"), "dockerfile", &only(&[file, &own]))?;
        let path = folder.join(file);
        if !path.is_file() {
            return Err(Error::other(format!("não achei o Dockerfile: {file}")));
        }
        let ignore = self.fetch("[internal] load .dockerignore", "context", &only(&[".dockerignore"]))?.join(".dockerignore");
        // Um link, mesmo vindo de quem pediu, poderia apontar para fora.
        let plain = |p: &Path| fs::symlink_metadata(p).is_ok_and(|m| m.is_file());
        let beside = path.with_file_name(".dockerignore");
        if plain(&ignore) {
            fs::copy(&ignore, &beside).map_err(|e| Error::io(&beside, e))?;
        }
        let used = [path.with_file_name(&own), beside].into_iter().find(|p| plain(p));
        let text = used.map(|p| fs::read_to_string(&p).map_err(|e| Error::io(p, e))).transpose()?;
        *lock(&self.except) = ignored(&text.unwrap_or_default());
        Ok(path)
    }
}

/// As linhas do .dockerignore, limpas como o cliente espera.
fn ignored(text: &str) -> Vec<String> {
    let lines = text.trim_start_matches('\u{feff}').lines().filter(|l| !l.starts_with('#')).map(str::trim);
    let clean = |line: &str| {
        let (not, path) = line.strip_prefix('!').map_or(("", line), |p| ("!", p.trim()));
        let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
        (!parts.is_empty()).then(|| format!("{not}{}", parts.join("/")))
    };
    lines.filter_map(clean).collect()
}

impl Client for Remote {
    fn files(&self, name: &str, paths: Option<&[String]>) -> Result<PathBuf> {
        if name == "context" {
            let wanted = Wanted { only: paths.unwrap_or_default().to_vec(), except: lock(&self.except).clone() };
            return self.fetch("[internal] load build context", name, &wanted);
        }
        if let Some(folder) = lock(&self.fetched).get(name) {
            return Ok(folder.clone());
        }
        let folder = self.fetch(&format!("[context {name}] load from client"), name, &Wanted::default())?;
        lock(&self.fetched).insert(name.into(), folder.clone());
        Ok(folder)
    }

    fn secret(&self, id: &str) -> Result<Option<Vec<u8>>> {
        Ok(runtime().block_on(self.session.secret(id))?)
    }

    fn agent(&self, id: &str) -> Result<Option<PathBuf>> {
        let path = self.folder()?.join("agente");
        let session = self.session.clone();
        let (id, socket) = (id.to_string(), path.clone());
        let task = runtime().block_on(async move {
            if !session.has_agent(&id).await {
                return Ok(None);
            }
            let listener = UnixListener::bind(&socket).map_err(|e| Error::io(&socket, e))?;
            Ok::<_, Error>(Some(tokio::spawn(async move { session.forward_agent(id, listener).await })))
        })?;
        Ok(task.map(|task| {
            lock(&self.agents).push(task);
            path
        }))
    }

    fn login(&self, registry: &str) -> Result<Option<(String, String)>> {
        let host = if registry == rd_core::reference::DOCKER_HUB { rd_core::reference::DOCKER_HUB_API } else { registry };
        Ok(runtime().block_on(self.session.login(host))?)
    }

    fn wants_files(&self) -> bool {
        !self.outputs.is_empty()
    }

    fn export(&self, root: &Path) -> Result<()> {
        for output in &self.outputs {
            let title = if matches!(output, Output::Folder(_)) { "exporting to client directory" } else { "exporting to client tarball" };
            let step = Step::start(&self.build, title);
            let result = match output {
                Output::Folder(id) => runtime().block_on(async { self.session.send_folder(*id, root).await }).map_err(Error::from),
                Output::Tar(id) => self.tar(*id, root),
            };
            step.end(&self.build, false, result.as_ref().err().map(ToString::to_string));
            result?;
        }
        Ok(())
    }

    fn stopped(&self) -> bool {
        self.build.stop.load(Ordering::SeqCst)
    }
}

impl Remote {
    fn download(&self, engine: &Engine, address: &str) -> Result<PathBuf> {
        let step = Step::start(&self.build, "[internal] load remote build context");
        let folder = self.folder()?;
        let (file, to) = (folder.join("arquivo"), folder.join("contexto"));
        let result = match address.strip_prefix(UPLOAD) {
            // Um .tar que veio pela entrada do `docker build -`.
            Some(path) => runtime().block_on(self.session.upload(&format!("/{path}"), &file)).map_err(Error::from).and_then(|()| build::remote::open(&file, &to)),
            None => build::remote::download(engine, address, Some(self), &to),
        };
        step.end(&self.build, false, result.as_ref().err().map(ToString::to_string));
        result.map(|()| to)
    }

    fn tar(&self, id: usize, root: &Path) -> Result<()> {
        let path = self.folder()?.join("saida.tar");
        build::write_tar(root, &path)?;
        Ok(runtime().block_on(self.session.send_file(id, &path))?)
    }
}

/// O endereço de faz de conta que o cliente dá ao que veio pela entrada.
const UPLOAD: &str = "http://buildkit-session/";

/// O que fazer com o resultado.
#[derive(Default)]
struct Goal {
    outputs: Vec<Output>,
    /// Imagens em arquivo: a posição no pedido e os nomes delas.
    files: Vec<(usize, Vec<String>)>,
    image: bool,
    names: Vec<String>,
    push: bool,
}

fn goal(build: &Build) -> Result<Goal> {
    let r = &build.request;
    let old = Exporter { kind: r.old_exporter.clone(), attrs: r.old_exporter_attrs.clone() };
    let mut goal = Goal::default();
    let names = |e: &Exporter| e.attrs.get("name").into_iter().flat_map(|n| n.split(',')).filter(|n| !n.is_empty()).map(String::from).collect::<Vec<_>>();
    for (id, exporter) in r.exporters.iter().chain(Some(&old).filter(|_| r.exporters.is_empty())).enumerate() {
        match exporter.kind.as_str() {
            "" => {}
            "local" => goal.outputs.push(Output::Folder(id)),
            "tar" => goal.outputs.push(Output::Tar(id)),
            "oci" | "docker" if exporter.attrs.get("tar").is_some_and(|v| v == "false") => {
                return Err(Error::other(format!("type={} só entrega um arquivo .tar; tire o tar=false", exporter.kind)));
            }
            "oci" | "docker" => goal.files.push((id, names(exporter))),
            "moby" | "image" => {
                goal.image = true;
                goal.names.extend(names(exporter));
                goal.push |= exporter.attrs.get("push").is_some_and(|v| v == "true");
            }
            other => return Err(Error::other(format!("a saída type={other} ainda não funciona; use a imagem com `docker save`"))),
        }
    }
    Ok(goal)
}

/// As opções do `docker build`, que chegam como texto.
fn options(attrs: &HashMap<String, String>) -> Result<(BuildOptions, Vec<String>)> {
    let get = |name: &str| attrs.get(name).filter(|v| !v.is_empty()).cloned();
    let list = |name: &str| get(name).map(|v| v.split(',').map(String::from).collect::<Vec<_>>()).unwrap_or_default();
    if let Some(what) = get("requestid") {
        return Err(Error::other(format!("esta consulta ainda não funciona: {what}")));
    }
    let with = |prefix: &str| attrs.iter().filter_map(|(k, v)| Some((k.strip_prefix(prefix)?.to_string(), v.clone()))).collect();
    let mut options = BuildOptions {
        build_args: with("build-arg:"),
        labels: with("label:"),
        target: get("target"),
        platform: get("platform"),
        pull: get("image-resolve-mode").as_deref() == Some("pull"),
        no_cache: attrs.get("no-cache").is_some_and(String::is_empty),
        no_cache_for: list("no-cache"),
        hosts: list("add-hosts"),
        network: get("force-network-mode").filter(|n| n != "sandbox"),
        remote: get("context").is_none(),
        address: get("context"),
        capture: true,
        ..Default::default()
    };
    for (key, value) in attrs {
        let Some(name) = key.strip_prefix("context:") else { continue };
        let context = match value.split_once(':') {
            // O nome da pasta na conversa é o mesmo do contexto.
            Some(("local", _)) => Context::Client,
            _ => Context::read(value).ok().filter(|c| matches!(c, Context::Image(_) | Context::Address(_))).ok_or_else(|| Error::other(format!("o contexto {name}={value} ainda não funciona")))?,
        };
        options.contexts.insert(name.into(), context);
    }
    let ignored = ["shm-size", "ulimit", "cgroup-parent"].iter().filter(|n| get(n).is_some());
    Ok((options, ignored.map(|n| format!("--{n} não muda nada aqui")).collect()))
}

pub fn run(engine: &Engine, session: Arc<Session>, build: &Arc<Build>, attrs: &HashMap<String, String>) -> anyhow::Result<HashMap<String, String>> {
    if build.request.policy.is_some() || !build.request.policy_session.is_empty() {
        return Err(anyhow::anyhow!("há regras de build (Dockerfile.rego ou --policy), que ainda não sabemos aplicar"));
    }
    let goal = goal(build)?;
    let (mut options, warnings) = options(attrs)?;
    let remote = Arc::new(Remote {
        build: build.clone(),
        session,
        work: engine.store.temp_path("buildkit"),
        except: Mutex::default(),
        fetched: Mutex::default(),
        agents: Mutex::default(),
        outputs: goal.outputs,
    });
    let file = attrs.get("filename").map_or("Dockerfile", |f| f.trim_start_matches("./"));
    match options.address.clone() {
        Some(address) => {
            options.context = remote.download(engine, &address)?;
            options.address = None;
            // O que vem de fora pode trazer links para outro lugar.
            let inside = |name: &str| rd_core::layer::resolve_in_root(&options.context, Path::new(name), true);
            if inside(&format!("{file}.rego"))?.exists() {
                return Err(anyhow::anyhow!("{file}.rego traz regras de build, que ainda não sabemos aplicar"));
            }
            options.dockerfile = Some(inside(file)?);
        }
        None => options.dockerfile = Some(remote.definition(file)?),
    }
    options.client = Some(remote.clone());
    options.only_files = !goal.image && goal.files.is_empty();
    options.nameless = !goal.image;
    // Até tudo ser entregue a limpeza não leva a imagem embora.
    let _in_use = engine.store.in_use()?;
    options.tags = goal.names.clone();

    let mut now: Option<Step> = None;
    let mut last = Instant::now();
    let result = build::build(engine, &options, &mut |event| match event {
        BuildEvent::Fetch(_) => {}
        BuildEvent::Step { number, total, text } => {
            let step = Step::start(build, &format!("[{number}/{total}] {text}"));
            warnings.iter().filter(|_| number == 1).for_each(|w| step.warn(build, w));
            now = Some(step);
        }
        BuildEvent::StepDone { cached, .. } => {
            if let Some(step) = now.take() {
                step.end(build, cached, None);
            }
        }
        BuildEvent::Log(text) => now.iter().for_each(|s| s.log(build, text.clone())),
        BuildEvent::Warning(text) => match &now {
            Some(step) => step.warn(build, &text),
            None => {
                let step = Step::start(build, "[internal] avisos");
                step.warn(build, &text);
                step.end(build, false, None);
            }
        },
        BuildEvent::Download(event) => {
            let (what, done, total) = match event {
                ProgressEvent::Downloading { done, total } => ("baixando a imagem", done, total),
                ProgressEvent::Extracting { done, total } => ("abrindo as camadas", done as u64, total as u64),
                _ => return,
            };
            if done >= total || last.elapsed() > Duration::from_millis(150) {
                last = Instant::now();
                now.iter().for_each(|s| s.progress(build, what, done, total));
            }
        }
    });
    if let (Err(e), Some(step)) = (&result, now.take()) {
        step.end(build, false, Some(e.to_string()));
    }
    let report = result?;

    let mut exported = HashMap::new();
    if goal.image {
        let step = Step::start(build, "exporting to image");
        for name in &report.tags {
            step.log(build, format!("imagem {name}\n").into_bytes());
        }
        step.end(build, false, None);
        if report.platforms.is_empty() {
            exported.insert("containerimage.config.digest".to_string(), format!("sha256:{}", report.image_id));
            exported.insert("containerimage.digest".to_string(), format!("sha256:{}", report.image_id));
        } else {
            exported.insert("containerimage.digest".to_string(), report.manifest_digest.clone());
        }
        exported.insert("image.name".to_string(), goal.names.join(","));
    }
    for (id, names) in &goal.files {
        let step = Step::start(build, "exporting to image file");
        let result = image_file(engine, &remote, *id, &report.manifest_digest, names);
        step.end(build, false, result.as_ref().err().map(ToString::to_string));
        result?;
        exported.entry("containerimage.digest".to_string()).or_insert_with(|| report.manifest_digest.clone());
    }
    for name in report.tags.iter().filter(|_| goal.push) {
        let step = Step::start(build, &format!("pushing {name}"));
        let result = push(engine, &remote, name, &step);
        step.end(build, false, result.as_ref().err().map(ToString::to_string));
        exported.insert("containerimage.digest".to_string(), result?.to_string());
    }
    Ok(exported)
}

/// `type=oci` e `type=docker`: o mesmo arquivo do `save`, que serve aos dois.
fn image_file(engine: &Engine, remote: &Remote, id: usize, digest: &str, names: &[String]) -> Result<()> {
    let full = |name: &String| -> Result<String> {
        let name = rd_core::Reference::parse(name)?;
        Ok(if name.tag.is_none() { name.with_tag("latest") } else { name }.display())
    };
    let names = names.iter().map(full).collect::<Result<BTreeSet<_>>>()?;
    let path = remote.folder()?.join("imagem.tar");
    let file = fs::File::create(&path).map_err(|e| Error::io(&path, e))?;
    engine.write_images([(digest.parse()?, names)], std::io::BufWriter::new(file))?;
    Ok(runtime().block_on(remote.session.send_file(id, &path))?)
}

fn push(engine: &Engine, remote: &Remote, name: &str, step: &Step) -> Result<Digest> {
    let registry = rd_core::Reference::parse(name)?.registry;
    let other = remote.login(&registry)?.map(|(user, pass)| engine.with_login(&registry, &user, &pass)).transpose()?;
    other.as_ref().unwrap_or(engine).push(name, &mut |event| {
        if let ProgressEvent::Uploading { done, total } = event {
            step.progress(&remote.build, "enviando", done, total);
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_docker_sends() {
        let attrs = |all: &[(&str, &str)]| all.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<HashMap<_, _>>();
        let (o, warnings) = options(&attrs(&[
            ("build-arg:A", "1"),
            ("label:b", "2"),
            ("no-cache", ""),
            ("add-hosts", "a=1.2.3.4,b=::1"),
            ("force-network-mode", "sandbox"),
            ("context:base", "docker-image://alpine"),
            ("context:src", "local:src"),
            ("shm-size", "1"),
        ]))
        .unwrap();
        assert!(o.no_cache && o.no_cache_for.is_empty() && o.network.is_none() && warnings.len() == 1);
        assert_eq!((o.build_args["A"].as_str(), o.labels["b"].as_str(), o.hosts.len()), ("1", "2", 2));
        assert!(matches!(&o.contexts["base"], Context::Image(i) if i == "alpine") && matches!(o.contexts["src"], Context::Client));
        let (o, _) = options(&attrs(&[("no-cache", "um,dois")])).unwrap();
        assert!(!o.no_cache && o.no_cache_for == ["um", "dois"]);
        for bad in [("requestid", "x"), ("context:x", "/etc")] {
            assert!(options(&attrs(&[bad])).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn cleans_the_ignore_list() {
        assert_eq!(ignored("\u{feff}# nota\n/a/\n\n ! ./b\n**/*.log\n."), ["a", "!b", "**/*.log"]);
    }
}
