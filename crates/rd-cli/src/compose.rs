//! Compose: vários contêineres descritos em um arquivo só.
//!
//! Os contêineres levam as mesmas etiquetas que o Docker usa. É por elas, e não
//! por um arquivo de controle, que se sabe o que já está no ar.

mod file;
pub(crate) mod model;
pub(crate) mod up;
mod vars;
pub mod watch;
pub mod yaml;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use rd_core::registry::ProgressEvent;
use rd_engine::build::BuildEvent;
use rd_engine::{ContainerRecord, Engine, PROJECT, SERVICE};
use serde_json::Value;

use model::{Hook, POST_START, PRE_STOP};
pub use model::Project;
pub use up::{one_off, pull_all, build_all, up, UpOptions};

pub const NUMBER: &str = "com.docker.compose.container-number";
pub const ONE_OFF: &str = "com.docker.compose.oneoff";
pub const HASH: &str = "com.docker.compose.config-hash";
pub const DEPENDS: &str = "com.docker.compose.depends_on";
pub const FILES: &str = "com.docker.compose.project.config_files";
pub const FOLDER: &str = "com.docker.compose.project.working_dir";
/// O nome da rede ou do volume no arquivo.
pub const NETWORK: &str = "com.docker.compose.network";
pub const VOLUME: &str = "com.docker.compose.volume";

/// Os comandos de `post_start` e `pre_stop`, para quem ligar ou parar sem ter o
/// arquivo por perto.
pub const HOOKS: &str = "openworld.rustdock.hooks";

/// O que está acontecendo, para o terminal ou o aplicativo mostrarem.
pub enum Say {
    /// Algo ficou pronto.
    Done(String),
    /// Algo que demora começou.
    Doing(String),
    Warning(String),
    Download(ProgressEvent),
    Build(BuildEvent),
}

pub type Tell<'a> = &'a mut dyn FnMut(Say);

/// De onde ler o projeto.
#[derive(Clone, Debug, Default)]
pub struct Where {
    pub files: Vec<PathBuf>,
    pub name: Option<String>,
    pub env_files: Vec<PathBuf>,
    pub folder: Option<PathBuf>,
}

impl Where {
    fn name(&self) -> Option<String> {
        self.name.clone().or_else(|| std::env::var("COMPOSE_PROJECT_NAME").ok()).filter(|n| !n.is_empty())
    }

    pub fn files(&self) -> Result<Option<Vec<PathBuf>>> {
        let here = std::env::current_dir().context("não deu para descobrir a pasta atual")?;
        if !self.files.is_empty() {
            return Ok(Some(self.files.iter().map(|f| if f == Path::new("-") { f.clone() } else { here.join(f) }).collect()));
        }
        if let Ok(list) = std::env::var("COMPOSE_FILE") {
            let separator = if cfg!(windows) { ';' } else { ':' };
            return Ok(Some(list.split(separator).filter(|f| !f.is_empty()).map(|f| here.join(f)).collect()));
        }
        Ok(file::find(&self.folder.as_ref().map_or(here.clone(), |f| here.join(f))))
    }

    /// A pasta do projeto.
    pub fn dir(&self, files: &[PathBuf]) -> Result<PathBuf> {
        let here = std::env::current_dir()?;
        Ok(match &self.folder {
            Some(folder) => here.join(folder),
            None => files[0].parent().filter(|p| !p.as_os_str().is_empty()).map_or(here, Path::to_path_buf),
        })
    }

    /// Lê e confere os arquivos.
    pub fn project(&self) -> Result<Project> {
        let (whole, dir, files, vars) = self.whole()?;
        Project::read(&whole, self.name(), &dir, &files, &vars)
    }

    /// O arquivo já juntado, com as variáveis trocadas.
    pub fn whole(&self) -> Result<(Value, PathBuf, Vec<PathBuf>, vars::Vars)> {
        let files = self.files()?.ok_or_else(|| anyhow!("não achei um compose.yaml nesta pasta nem nas de cima; indique o arquivo com -f"))?;
        let here = std::env::current_dir()?;
        let dir = self.dir(&files)?;
        let dir = std::fs::canonicalize(&dir).map_err(|e| anyhow!("a pasta {} não abriu: {e}", dir.display()))?;
        let dir = PathBuf::from(dir.to_string_lossy().trim_start_matches(r"\\?\"));
        let mut vars = vars::Vars::default();
        let own = dir.join(".env");
        let env_files = if self.env_files.is_empty() && own.is_file() { vec![own] } else { self.env_files.iter().map(|f| here.join(f)).collect() };
        for path in env_files {
            let text = std::fs::read_to_string(&path).with_context(|| format!("não deu para ler {}", path.display()))?;
            vars.read_file(&text).with_context(|| path.display().to_string())?;
        }
        Ok((file::load(&files, &dir, &vars)?, dir, files, vars))
    }

    /// Só o nome do projeto: para o que já está no ar, o arquivo nem precisa
    /// existir mais.
    pub fn running_name(&self) -> Result<String> {
        match self.name() {
            Some(name) => Ok(name),
            None => Ok(self.project()?.name),
        }
    }
}

fn label<'a>(c: &'a ContainerRecord, name: &str) -> &'a str {
    c.config.labels.get(name).map_or("", String::as_str)
}

pub fn service_of(c: &ContainerRecord) -> &str {
    label(c, SERVICE)
}

fn number_of(c: &ContainerRecord) -> u32 {
    label(c, NUMBER).parse().unwrap_or(0)
}

/// Os contêineres do projeto (só destes serviços, se disserem quais), por
/// serviço e número.
pub fn containers(engine: &Engine, project: &str, services: &[String]) -> Result<Vec<ContainerRecord>> {
    let mut list = engine.list_containers(true)?;
    list.retain(|c| label(c, PROJECT) == project && (services.is_empty() || services.iter().any(|s| s == service_of(c))));
    list.sort_by_key(|c| (service_of(c).to_string(), number_of(c), c.config.name.clone()));
    if let Some(missing) = services.iter().find(|s| !list.iter().any(|c| service_of(c) == **s)) {
        bail!("o serviço {missing} não tem contêiner no projeto {project}");
    }
    Ok(list)
}

/// Em grupos que podem ir juntos, primeiro aqueles de que os outros dependem.
fn by_dependency(list: Vec<ContainerRecord>) -> Vec<Vec<ContainerRecord>> {
    let mut needs: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for c in &list {
        let on = label(c, DEPENDS).split(',').filter_map(|d| d.split(':').next()).filter(|d| !d.is_empty()).map(str::to_string);
        needs.entry(service_of(c).to_string()).or_default().extend(on);
    }
    // Um círculo só é possível se alguém mexeu nas etiquetas: aí vão todos juntos.
    let levels = model::levels(needs).unwrap_or_else(|all| vec![all]);
    levels.into_iter().map(|names| list.iter().filter(|c| names.iter().any(|n| n == service_of(c))).cloned().collect()).collect()
}

/// Roda em outro processo, para a saída não se misturar com a deste.
pub(crate) fn run_hook(c: &ContainerRecord, hook: &Hook, tell: Tell) -> Result<()> {
    let mut cmd = std::process::Command::new(std::env::current_exe()?);
    cmd.arg("exec").args(hook.privileged.then_some("--privileged"));
    for (flag, value) in [("--workdir", &hook.workdir), ("--user", &hook.user)] {
        cmd.args(value.iter().flat_map(|v| [flag, v]));
    }
    for (name, value) in &hook.env {
        cmd.arg("--env").arg(format!("{name}={value}"));
    }
    let out = cmd.arg(&c.config.id).args(&hook.command).stdin(std::process::Stdio::null()).output()?;
    for line in [&out.stdout, &out.stderr].iter().flat_map(|o| String::from_utf8_lossy(o).lines().map(str::to_string).collect::<Vec<_>>()) {
        tell(Say::Doing(format!("{}: {line}", c.config.name)));
    }
    if !out.status.success() {
        bail!("{}: o comando {} terminou com erro {}", c.config.name, hook.command.join(" "), out.status.code().unwrap_or(1));
    }
    Ok(())
}

pub(crate) fn run_hooks(c: &ContainerRecord, when: &str, tell: Tell) -> Result<()> {
    let all: BTreeMap<String, Vec<Hook>> = serde_json::from_str(label(c, HOOKS)).unwrap_or_default();
    all.get(when).into_iter().flatten().try_for_each(|h| run_hook(c, h, tell))
}

/// Antes de parar. Se falhar, o contêiner para do mesmo jeito.
pub(crate) fn before_stop(c: &ContainerRecord, tell: Tell) {
    if c.state.status == rd_engine::container::Status::Running {
        if let Err(e) = run_hooks(c, PRE_STOP, tell) {
            tell(Say::Warning(format!("{e:#}")));
        }
    }
}

/// Faz `act` com vários ao mesmo tempo e conta cada um que termina. Devolve o
/// primeiro erro, depois de tentar todos.
fn together(list: &[ContainerRecord], done: &str, tell: Tell, act: impl Fn(&ContainerRecord) -> Result<()> + Sync) -> Result<()> {
    let results = std::thread::scope(|scope| {
        let act = &act;
        let running: Vec<_> = list.iter().map(|c| scope.spawn(move || act(c))).collect();
        running.into_iter().map(|r| r.join().unwrap_or_else(|_| Err(anyhow!("uma tarefa parou no meio")))).collect::<Vec<_>>()
    });
    let mut first = Ok(());
    for (c, result) in list.iter().zip(results) {
        match result {
            Ok(()) => tell(Say::Done(format!("{} {done}", c.config.name))),
            Err(e) if first.is_ok() => first = Err(e.context(c.config.name.clone())),
            Err(e) => tell(Say::Warning(format!("{}: {e:#}", c.config.name))),
        }
    }
    first
}

pub fn start(engine: &Engine, list: Vec<ContainerRecord>, tell: Tell) -> Result<()> {
    by_dependency(list).iter().try_for_each(|g| {
        together(g, "iniciado", tell, |c| Ok(engine.start_container(&c.config.id).map(drop)?))?;
        g.iter().filter(|c| !c.state.status.is_active()).try_for_each(|c| run_hooks(c, POST_START, tell))
    })
}

pub fn stop(engine: &Engine, mut list: Vec<ContainerRecord>, timeout: Option<u64>, tell: Tell) -> Result<()> {
    list.retain(|c| c.state.status.is_active());
    by_dependency(list).iter().rev().try_for_each(|g| {
        g.iter().for_each(|c| before_stop(c, tell));
        together(g, "parado", tell, |c| Ok(engine.stop_container(&c.config.id, timeout)?))
    })
}

pub fn restart(engine: &Engine, list: Vec<ContainerRecord>, timeout: Option<u64>, tell: Tell) -> Result<()> {
    by_dependency(list)
        .iter()
        .try_for_each(|g| {
            g.iter().for_each(|c| before_stop(c, tell));
            together(g, "reiniciado", tell, |c| Ok(engine.restart_container(&c.config.id, timeout).map(drop)?))?;
            g.iter().try_for_each(|c| run_hooks(c, POST_START, tell))
        })
}

#[derive(Default)]
pub struct DownOptions {
    /// Leva junto os dados guardados nos volumes do projeto.
    pub volumes: bool,
    /// As imagens que o projeto construiu; com `all_images`, todas.
    pub built_images: bool,
    pub all_images: bool,
    pub timeout: Option<u64>,
}

pub fn remove(engine: &Engine, list: Vec<ContainerRecord>, volumes: bool, tell: Tell) -> Result<()> {
    by_dependency(list).iter().rev().try_for_each(|group| {
        together(group, "removido", tell, |c| match engine.remove_container(&c.config.id, true, volumes) {
            // Com `--rm` ele já saiu ao parar.
            Err(_) if engine.read_record(&c.config.id).is_err() => Ok(()),
            other => Ok(other.map(drop)?),
        })
    })
}

/// Para e remove tudo que é do projeto.
pub fn down(engine: &Engine, project: &str, o: &DownOptions, tell: Tell) -> Result<()> {
    let list = containers(engine, project, &[])?;
    stop(engine, list.clone(), o.timeout, tell)?;
    remove(engine, list.clone(), o.volumes, tell)?;
    let ours = |labels: &BTreeMap<String, String>| labels.get(PROJECT).is_some_and(|p| p == project);
    let mut found = !list.is_empty();
    for network in engine.list_networks()?.iter().filter(|n| ours(&n.labels)) {
        found = true;
        match engine.remove_network(&network.name) {
            Ok(()) => tell(Say::Done(format!("rede {} removida", network.name))),
            Err(e) => tell(Say::Warning(e.to_string())),
        }
    }
    if o.volumes {
        for volume in engine.list_volumes()?.iter().filter(|v| ours(&v.labels)) {
            found = true;
            engine.remove_volume(&volume.name, false)?;
            tell(Say::Done(format!("volume {} removido", volume.name)));
        }
    }
    if o.built_images || o.all_images {
        let built = |c: &&ContainerRecord| o.all_images || c.config.image_ref.contains(&format!("{project}-{}", service_of(c)));
        let images: BTreeSet<&String> = list.iter().filter(built).map(|c| &c.config.image_ref).collect();
        for image in images {
            match engine.remove_image(image, false) {
                Ok(_) => tell(Say::Done(format!("imagem {image} removida"))),
                Err(e) => tell(Say::Warning(e.to_string())),
            }
        }
    }
    if !found {
        tell(Say::Warning(format!("o projeto {project} não tem nada no ar")));
    }
    Ok(())
}

/// Os projetos que têm contêiner, com os arquivos de cada um.
pub fn projects(engine: &Engine) -> Result<BTreeMap<String, Vec<ContainerRecord>>> {
    let mut out: BTreeMap<String, Vec<ContainerRecord>> = BTreeMap::new();
    for c in engine.list_containers(true)?.into_iter().filter(|c| !label(c, PROJECT).is_empty()) {
        out.entry(label(&c, PROJECT).to_string()).or_default().push(c);
    }
    Ok(out)
}
