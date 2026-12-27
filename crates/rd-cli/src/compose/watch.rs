//! Fica de olho nos arquivos do projeto e leva o que mudou para os contêineres.
//!
//! Olha a pasta de tempo em tempo em vez de esperar um aviso do sistema: o
//! Linux do WSL não é avisado do que muda nas pastas do Windows.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{anyhow, bail, Context, Result};
use rd_engine::build::Filter;
use rd_engine::container::{pack, tar_to};
use rd_engine::{ContainerRecord, Engine};

use super::model::{After, Project, Rule, Service};
use super::up::{up, UpOptions};
use super::{containers, run_hook, Say, Tell};

const STEP: Duration = Duration::from_millis(400);

/// Data, tamanho e permissão: mudou um deles, mudou o arquivo.
type Seen = BTreeMap<PathBuf, (Option<SystemTime>, u64, bool)>;

struct Eye<'a> {
    service: &'a Service,
    rule: &'a Rule,
    /// O `.dockerignore` vale a partir da pasta do build.
    docker: Option<(PathBuf, Filter)>,
    ignore: Filter,
    include: Option<Filter>,
    seen: Seen,
}

fn slashes(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

impl<'a> Eye<'a> {
    fn new(service: &'a Service, rule: &'a Rule) -> Result<Eye<'a>> {
        if !rule.path.exists() {
            bail!("services.{}.develop.watch: {} não existe", service.name, rule.path.display());
        }
        let build = service.build.as_ref().filter(|b| b.address.is_none());
        let docker = build.map(|b| Ok::<_, anyhow::Error>((b.context.clone(), Filter::load(&b.context, b.dockerfile.as_deref())?))).transpose()?;
        // O que os editores e o git fazem por conta própria não é mudança.
        let own = ["**/.git", "**/*~", "**/*.swp", "**/*.swx", "**/.#*", "**/#*#", "**/4913", "**/___jb_*"].map(String::from);
        let ignore = Filter::except(&[&own[..], &rule.ignore].concat())?;
        let include = (!rule.include.is_empty()).then(|| Filter::except(&rule.include)).transpose()?;
        let mut eye = Eye { service, rule, docker, ignore, include, seen: Seen::new() };
        eye.seen = eye.look();
        Ok(eye)
    }

    fn skips(&self, full: &Path, rel: &Path) -> bool {
        let text = slashes(rel);
        let docker = self.docker.as_ref().is_some_and(|(root, filter)| full.strip_prefix(root).is_ok_and(|p| filter.ignores(&slashes(p))));
        !text.is_empty() && (docker || self.ignore.ignores(&text))
    }

    fn look(&self) -> Seen {
        let mut out = Seen::new();
        self.walk(&self.rule.path, Path::new(""), &mut out);
        out
    }

    fn walk(&self, full: &Path, rel: &Path, out: &mut Seen) {
        let Ok(meta) = fs::symlink_metadata(full) else { return };
        let skips = self.skips(full, rel);
        if meta.is_dir() {
            // Uma regra com `!` pode querer algo de dentro.
            let deeper = self.ignore.has_exceptions() || self.docker.as_ref().is_some_and(|(_, f)| f.has_exceptions());
            if !skips || deeper {
                for entry in fs::read_dir(full).into_iter().flatten().flatten() {
                    self.walk(&entry.path(), &rel.join(entry.file_name()), out);
                }
            }
        } else if !skips && self.include.as_ref().is_none_or(|f| f.ignores(&slashes(rel))) {
            #[cfg(unix)]
            let runs = std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o111 != 0;
            #[cfg(not(unix))]
            let runs = false;
            out.insert(rel.into(), (meta.modified().ok(), meta.len(), runs));
        }
    }

    /// O que mudou e o que sumiu desde a última vez.
    fn changes(&mut self) -> (Vec<PathBuf>, Vec<PathBuf>) {
        let mut now = self.look();
        if now == self.seen {
            return Default::default();
        }
        // Espera quem está gravando vários arquivos acabar.
        for _ in 0..20 {
            std::thread::sleep(Duration::from_millis(150));
            let next = self.look();
            if std::mem::replace(&mut now, next) == now {
                break;
            }
        }
        let changed = now.iter().filter(|(p, v)| self.seen.get(*p) != Some(v)).map(|(p, _)| p.clone()).collect();
        let gone = self.seen.keys().filter(|p| !now.contains_key(*p)).cloned().collect();
        self.seen = now;
        (changed, gone)
    }

    /// Onde um arquivo daqui fica no contêiner.
    fn inside(&self, rel: &Path) -> Option<String> {
        let target = self.rule.target.as_ref()?;
        let rel = slashes(rel);
        Some(if rel.is_empty() { target.clone() } else { format!("{}/{rel}", target.trim_end_matches('/')) })
    }

    fn copy(&self, engine: &Engine, c: &ContainerRecord, changed: &[PathBuf], gone: &[PathBuf]) -> Result<()> {
        if self.rule.target.is_none() {
            return Ok(());
        }
        let mut tar = tar_to(Vec::new());
        for rel in changed {
            let name = self.inside(rel).unwrap_or_default();
            let from = if rel.as_os_str().is_empty() { self.rule.path.clone() } else { self.rule.path.join(rel) };
            match pack(&mut tar, &from, Path::new(name.trim_start_matches('/')), Some((0, 0)), &|_| false) {
                // Apagado logo depois: a próxima volta cuida dele.
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                other => other.with_context(|| from.display().to_string())?,
            }
        }
        engine.copy_in(&c.config.id, "/", &tar.into_inner()?[..])?;
        for path in gone.iter().filter_map(|rel| self.inside(rel)) {
            // Pode já ter sido apagado lá dentro.
            if engine.stat_file(&c.config.id, &path).is_ok() {
                engine.remove_file(&c.config.id, &path)?;
            }
        }
        Ok(())
    }
}

/// Olha até `stop` dizer que chega. `fresh` recebe os contêineres que
/// começaram de novo, com quantas linhas eles já tinham escrito.
pub fn watch(engine: &Engine, project: &Project, names: &[String], stop: &dyn Fn() -> bool, fresh: &mut dyn FnMut(Vec<(ContainerRecord, usize)>), tell: Tell) -> Result<()> {
    let mut eyes = Vec::new();
    for name in names {
        let service = project.service(name)?;
        for rule in &service.watch {
            eyes.push(Eye::new(service, rule)?);
        }
    }
    if eyes.is_empty() {
        bail!("nenhum serviço tem develop: com watch: no arquivo");
    }
    for eye in eyes.iter().filter(|e| e.rule.initial) {
        let all: Vec<PathBuf> = eye.seen.keys().cloned().collect();
        active(engine, project, &eye.service.name)?.iter().try_for_each(|c| eye.copy(engine, c, &all, &[]))?;
    }
    tell(Say::Done("de olho nos arquivos; mude algo para ver no contêiner".into()));
    while !stop() {
        std::thread::sleep(STEP);
        let hits: Vec<_> = eyes.iter_mut().filter_map(|e| Some((e.changes(), &*e)).filter(|((a, b), _)| !a.is_empty() || !b.is_empty())).map(|(c, e)| (c, e.service, e.rule, e)).collect();
        let mut names: Vec<&String> = hits.iter().map(|(_, s, ..)| &s.name).collect();
        names.dedup();
        for name in names {
            let hits: Vec<_> = hits.iter().filter(|(_, s, ..)| s.name == *name).collect();
            let count: usize = hits.iter().map(|((a, b), ..)| a.len() + b.len()).sum();
            let what = if count == 1 { "1 arquivo mudou".to_string() } else { format!("{count} arquivos mudaram") };
            tell(Say::Doing(format!("{name}: {what}")));
            let done = if hits.iter().any(|(_, _, rule, _)| rule.after == After::Rebuild) {
                let options = UpOptions { services: vec![name.clone()], build: true, no_deps: true, ..Default::default() };
                up(engine, project, &options, tell).map(|list| fresh(list.into_iter().map(|c| (c, 0)).collect()))
            } else {
                active(engine, project, name).and_then(|list| {
                    for c in &list {
                        hits.iter().try_for_each(|((changed, gone), _, _, eye)| eye.copy(engine, c, changed, gone))?;
                    }
                    if hits.iter().any(|(_, _, rule, _)| rule.after == After::Restart) {
                        let count = |c: &ContainerRecord| {
                            let mut n = 0;
                            let _ = engine.container_logs(&c.config.id, None, false, &mut |_| n += 1);
                            n
                        };
                        super::stop(engine, list.clone(), None, tell)?;
                        let before = list.iter().map(|c| (c.clone(), count(c))).collect();
                        super::start(engine, list.clone(), tell)?;
                        fresh(before);
                    }
                    for (_, _, rule, _) in &hits {
                        if let After::Run(hook) = &rule.after {
                            list.iter().try_for_each(|c| run_hook(c, hook, tell))?;
                        }
                    }
                    Ok(())
                })
            };
            // Um erro de quem está escrevendo o código não derruba o resto.
            match done {
                Ok(()) => tell(Say::Done(format!("{name} atualizado"))),
                Err(e) => tell(Say::Warning(format!("{name}: {e:#}"))),
            }
        }
    }
    Ok(())
}

fn active(engine: &Engine, project: &Project, service: &str) -> Result<Vec<ContainerRecord>> {
    let mut list = containers(engine, &project.name, &[service.to_string()])?;
    list.retain(|c| c.state.status.is_active() && super::label(c, super::ONE_OFF) != "True");
    if list.is_empty() {
        return Err(anyhow!("o serviço {service} não está em execução"));
    }
    Ok(list)
}

#[cfg(test)]
mod tests {
    use super::super::{model::Project, vars::Vars, yaml};
    use super::*;

    #[test]
    fn sees_what_matters() {
        let dir = std::env::temp_dir().join(format!("rd-olho-{}", rd_core::store::random_hex(6)));
        fs::create_dir_all(dir.join("src/n")).unwrap();
        for name in ["src/a", "src/n/x", "src/lixo.log"] {
            fs::write(dir.join(name), "1").unwrap();
        }
        fs::write(dir.join(".dockerignore"), "**/*.log\n").unwrap();
        let text = "services: {a: {build: {context: .}, develop: {watch: [{action: sync, path: src, target: /app, ignore: [n/]}]}}}";
        let project = Project::read(&yaml::read(text).unwrap()[0], Some("p".into()), &dir, &[], &Vars::default()).unwrap();
        let service = &project.services["a"];
        let mut eye = Eye::new(service, &service.watch[0]).unwrap();
        assert_eq!(eye.seen.keys().collect::<Vec<_>>(), [Path::new("a")]);
        assert_eq!(eye.inside(Path::new("a")).unwrap(), "/app/a");
        for name in ["src/n/x", "src/lixo.log", "src/b", "src/.b.swp"] {
            fs::write(dir.join(name), "outro").unwrap();
        }
        fs::remove_file(dir.join("src/a")).unwrap();
        assert_eq!(eye.changes(), (vec!["b".into()], vec!["a".into()]));
        assert_eq!(eye.changes(), (vec![], vec![]));
        fs::remove_dir_all(dir).unwrap();
    }
}
