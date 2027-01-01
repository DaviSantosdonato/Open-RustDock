//! O que um comando precisa daqui: que arquivos levar, o que trocar nos
//! argumentos e o que trazer de volta.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{anyhow, bail, Context, Result};
use rd_core::auth::default_home;
use rd_core::store::{random_hex, write_atomic};
use rd_core::Digest;
use rd_engine::build::{is_address, Filter, Local, Secret};
use rd_engine::container::{add_text, pack, tar_to};
use rd_engine::util::human_size;
use serde::{Deserialize, Serialize};

use super::there::{GONE, MARK, PROJECT, VARIABLES};
use super::{Copy, PLACE};
use crate::args::{BuildArgs, Cmd, CommonRunArgs, ComposeArgs, ComposeCmd, CpArgs, FlawsCmd, KubeCmd, SecretCmd, TrustCmd};
use crate::context::Host;
use crate::parse::{self, Source};

/// Algo que o comando deixa na pasta de lá e que vem para cá.
pub struct Brought {
    pub name: String,
    pub to: PathBuf,
    pub is_folder: bool,
}

struct Item {
    path: PathBuf,
    name: String,
    /// O `.dockerignore` da pasta de um build.
    filter: Option<Filter>,
}

pub struct Errand {
    pub args: Vec<String>,
    items: Vec<Item>,
    variables: BTreeMap<String, String>,
    pub brings: Vec<Brought>,
    pub input: Option<PathBuf>,
    pub output: Option<PathBuf>,
    pub copy: Option<Copy>,
    pub agent: bool,
    pub project: Option<Project>,
    name: String,
}

/// Troca o valor de uma opção, escrito junto ou separado. `new` vazio tira a
/// opção inteira.
pub fn swap(args: &mut Vec<String>, flags: &[&str], old: &str, new: Option<&str>) -> Result<()> {
    for i in 0..args.len() {
        for flag in flags {
            if args[i] == *flag && args.get(i + 1).is_some_and(|v| v == old) {
                match new {
                    Some(new) => args[i + 1] = new.into(),
                    None => drop(args.drain(i..=i + 1)),
                }
                return Ok(());
            }
            let glue = if flag.starts_with("--") { "=" } else { "" };
            if args[i].strip_prefix(flag).is_some_and(|r| r.strip_prefix(glue) == Some(old) || r.strip_prefix('=') == Some(old)) {
                match new {
                    Some(new) => args[i] = format!("{flag}{glue}{new}"),
                    None => drop(args.remove(i)),
                }
                return Ok(());
            }
        }
    }
    bail!("não achei onde trocar {old}; escreva a opção separada, assim: {} {old}", flags[0])
}

/// O último argumento igual a este, que é de um valor solto.
pub fn swap_loose(args: &mut [String], old: &str, new: &str) -> Result<()> {
    let found = args.iter_mut().rev().find(|a| *a == old).ok_or_else(|| anyhow!("não entendi o argumento {old}"))?;
    *found = new.into();
    Ok(())
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Uma variável daqui que pode valer lá. As que dizem onde ficam as coisas
/// deste computador só atrapalhariam.
fn variable(name: &str) -> Option<String> {
    let own = ["HOME", "PATH", "USER", "SHELL", "PWD", "TMPDIR", "LD_PRELOAD", "LD_LIBRARY_PATH"].contains(&name.to_ascii_uppercase().as_str());
    std::env::var(name).ok().filter(|_| !own && !name.starts_with("RUSTDOCK"))
}

impl Errand {
    pub fn new(args: Vec<String>) -> Errand {
        Errand {
            args,
            items: Vec::new(),
            variables: BTreeMap::new(),
            brings: Vec::new(),
            input: None,
            output: None,
            copy: None,
            agent: false,
            project: None,
            name: random_hex(8),
        }
    }

    pub fn folder(&self) -> String {
        self.project.as_ref().map_or_else(|| self.name.clone(), |p| p.folder.clone())
    }

    pub fn staged(&self) -> bool {
        self.project.is_some() || !self.items.is_empty() || !self.variables.is_empty()
    }

    /// Leva o arquivo e devolve o caminho que ele vai ter lá.
    fn carry(&mut self, path: &Path) -> Result<String> {
        let real = fs::canonicalize(path).with_context(|| format!("abrir {}", path.display()))?;
        Ok(self.carry_as(&real, path))
    }

    /// Leva `real` com o último nome de `named`.
    fn carry_as(&mut self, real: &Path, named: &Path) -> String {
        let own = named.file_name().or(real.file_name()).map_or_else(|| "pasta".into(), |n| n.to_string_lossy());
        let name = format!("{}/{own}", self.items.len());
        self.items.push(Item { path: real.into(), name: name.clone(), filter: None });
        format!("{PLACE}/{name}")
    }

    fn carry_option(&mut self, flags: &[&str], path: &Path) -> Result<()> {
        let there = self.carry(path)?;
        swap(&mut self.args, flags, &text(path), Some(&there))
    }

    /// O comando grava lá e o resultado vem para `to`.
    fn bring(&mut self, to: &Path, is_folder: bool) -> String {
        let name = format!("volta-{}", self.brings.len());
        self.brings.push(Brought { name: name.clone(), to: to.into(), is_folder });
        format!("{PLACE}/{name}")
    }

    /// `-e NOME`, sem valor, é a variável deste computador.
    fn env(&mut self, list: &[String]) {
        for name in list.iter().filter(|e| !e.contains('=')) {
            self.variables.extend(variable(name).map(|v| (name.clone(), v)));
        }
    }

    pub fn read(&mut self, command: &Cmd) -> Result<()> {
        match command {
            Cmd::Run(a) => self.create(&a.common),
            Cmd::Create(a) => self.create(&a.common),
            Cmd::Exec(a) => {
                self.env(&a.env);
                a.env_file.iter().try_for_each(|f| self.carry_option(&["--env-file"], f))
            }
            Cmd::Build(a) => self.build(a),
            Cmd::Cp(a) => self.cp(a),
            Cmd::Save(a) => self.binary(a.output.as_deref()),
            Cmd::Export(a) => self.binary(a.output.as_deref()),
            Cmd::Load(a) => {
                if let Some(path) = &a.input {
                    swap(&mut self.args, &["--input", "-i"], &text(path), None)?;
                    self.input = Some(path.clone());
                }
                Ok(())
            }
            Cmd::Import(a) => {
                if a.source != "-" && !is_address(&a.source) {
                    let first = self.args.iter().position(|w| *w == a.source).ok_or_else(|| anyhow!("não entendi o argumento {}", a.source))?;
                    self.args[first] = "-".into();
                    self.input = Some(a.source.clone().into());
                }
                Ok(())
            }
            Cmd::Secret(SecretCmd::Create { file, .. }) => {
                // Direto na conexão, sem deixar o valor em um arquivo de lá.
                if file != Path::new("-") {
                    swap_loose(&mut self.args, &text(file), "-")?;
                    self.input = Some(file.clone());
                }
                Ok(())
            }
            Cmd::Flaws(FlawsCmd::Update { de: Some(file), .. }) => self.carry_option(&["--de"], file),
            Cmd::Trust(TrustCmd::Sign { chave: Some(file), .. }) => {
                // A chave que assina também não fica em um arquivo de lá.
                if file != Path::new("-") {
                    swap(&mut self.args, &["--chave"], &text(file), Some("-"))?;
                    self.input = Some(file.clone());
                }
                Ok(())
            }
            Cmd::Trust(TrustCmd::Verify { chaves, .. } | TrustCmd::Require { chaves, .. }) => chaves.iter().filter(|f| **f != Path::new("-")).try_for_each(|f| self.carry_option(&["--chave"], f)),
            Cmd::Compose(a) => self.compose(a),
            Cmd::Kube(KubeCmd::Apply { file, .. } | KubeCmd::Delete { file: Some(file), .. }) if file != "-" && !is_address(file) => {
                self.carry_option(&["--file", "-f"], Path::new(file))
            }
            _ => Ok(()),
        }
    }

    /// `save` e `export`: a saída é um arquivo, e não texto.
    fn binary(&mut self, output: Option<&Path>) -> Result<()> {
        match output {
            Some(path) => {
                swap(&mut self.args, &["--output", "-o"], &text(path), None)?;
                self.output = Some(path.into());
            }
            None if std::io::stdout().is_terminal() => bail!("isto encheria a tela de letras sem sentido; escolha um arquivo com -o ou use > arquivo.tar"),
            None => {}
        }
        Ok(())
    }

    fn create(&mut self, a: &CommonRunArgs) -> Result<()> {
        self.env(&a.env);
        a.env_file.iter().try_for_each(|f| self.carry_option(&["--env-file"], f))?;
        a.label_file.iter().try_for_each(|f| self.carry_option(&["--label-file"], f))?;
        if let Some(path) = &a.cidfile {
            if path.exists() {
                bail!("{} já existe; apague antes ou escolha outro nome", path.display());
            }
            let there = self.bring(path, false);
            swap(&mut self.args, &["--cidfile"], &text(path), Some(&there))?;
        }
        let mounts = a.volume.iter().map(|v| parse::volume(v)).chain(a.mount.iter().map(|m| parse::mount(m)));
        for mount in mounts {
            if let Source::Path(path) = mount?.source {
                if !path.starts_with('/') {
                    bail!("{} é uma pasta deste computador, e o contêiner vai rodar em outro; use uma pasta de lá, começando com /", path);
                }
            }
        }
        Ok(())
    }

    fn cp(&mut self, a: &CpArgs) -> Result<()> {
        use crate::commands::files::{place, Place};
        match (place(&a.source), place(&a.target)) {
            (Place::Here(from), Place::Inside(..)) => {
                let path = Path::new(from);
                let whole = from == "." || from.ends_with("/.") || from.ends_with("\\.");
                // Sem pedir, um link vai como link.
                let follow = whole || a.follow_link || from.ends_with(['/', '\\']) || path.file_name().is_none();
                let real = if follow { fs::canonicalize(path) } else { fs::symlink_metadata(path).map(|_| path.to_path_buf()) };
                let real = real.with_context(|| format!("não existe no computador: {from}"))?;
                let there = self.carry_as(&real, path) + if whole { "/." } else { "" };
                let at = self.args.iter().position(|w| *w == a.source).ok_or_else(|| anyhow!("não entendi o argumento {from}"))?;
                self.args[at] = there;
                Ok(())
            }
            (Place::Inside(..), Place::Here(to)) => {
                swap_loose(&mut self.args, to, "-")?;
                self.copy = Some(Copy { from: a.source.clone(), to: to.into() });
                Ok(())
            }
            (Place::Inside(..), Place::Stream) => self.binary(None),
            _ => Ok(()),
        }
    }

    fn build(&mut self, a: &BuildArgs) -> Result<()> {
        self.env(&a.build_args);
        let mut local = Local::default();
        for text in &a.secrets {
            local.secrets.clear();
            local.add_secret(text)?;
            let new = match local.secrets.pop_first() {
                Some((id, Secret::File(path))) => format!("id={id},src={}", self.carry(&path)?),
                Some((id, Secret::Env(name))) => {
                    self.variables.extend(std::env::var(&name).ok().map(|v| (name.clone(), v)));
                    format!("id={id},env={name}")
                }
                _ => continue,
            };
            swap(&mut self.args, &["--secret"], text, Some(&new))?;
        }
        if let Some(other) = a.ssh.iter().find(|s| s.contains('=')) {
            bail!("--ssh {other}: em outro computador só funciona --ssh default, com as chaves do seu ssh-agent");
        }
        self.agent = !a.ssh.is_empty();
        for pair in &a.build_contexts {
            let Some((name, value)) = pair.split_once('=').filter(|(_, v)| !is_address(v)) else { continue };
            let there = self.carry(Path::new(value))?;
            swap(&mut self.args, &["--build-context"], pair, Some(&format!("{name}={there}")))?;
        }
        if let Some(output) = &a.output {
            local.set_output(output)?;
            let to = local.output.take().unwrap_or_default();
            let there = self.bring(&to, !local.tar);
            let kind = if local.tar { "tar" } else { "local" };
            swap(&mut self.args, &["--output", "-o"], output, Some(&format!("type={kind},dest={there}")))?;
        }
        if let Some(path) = &a.iidfile {
            let there = self.bring(path, false);
            swap(&mut self.args, &["--iidfile"], &text(path), Some(&there))?;
        }
        if is_address(&a.context) {
            return Ok(());
        }
        let context = Path::new(&a.context);
        if !context.is_dir() {
            bail!("{} não é uma pasta", a.context);
        }
        // O Dockerfile vai à parte: pode estar em outra pasta ou no .dockerignore.
        let file = match &a.file {
            Some(f) if *f == Path::new("-") => None,
            Some(f) if f.is_file() => Some(f.clone()),
            Some(f) => Some(context.join(f)),
            None => Some(context.join("Dockerfile")),
        };
        let filter = Filter::load(context, file.as_deref())?;
        if let Some(file) = file {
            let there = self.carry(&file)?;
            let ignore = PathBuf::from(format!("{}.dockerignore", file.display()));
            if ignore.is_file() {
                let name = format!("{}.dockerignore", self.items.last().map_or("", |i| &i.name));
                self.items.push(Item { path: ignore, name, filter: None });
            }
            match &a.file {
                Some(old) => swap(&mut self.args, &["--file", "-f"], &text(old), Some(&there))?,
                None => {
                    let at = self.args.iter().position(|w| w == "build").map_or(1, |i| i + 1);
                    self.args.insert(at, format!("--file={there}"));
                }
            }
        }
        let name = format!("{}/contexto", self.items.len());
        let there = format!("{PLACE}/{name}");
        self.items.push(Item { path: context.into(), name, filter: Some(filter) });
        // Sem dizer a pasta, vale a de agora.
        if swap_loose(&mut self.args, &a.context, &there).is_err() {
            self.args.push(there);
        }
        Ok(())
    }

    fn compose(&mut self, a: &ComposeArgs) -> Result<()> {
        match &a.command {
            ComposeCmd::Watch { .. } => bail!("o compose watch acompanha os arquivos do próprio computador; ele não funciona em outro"),
            ComposeCmd::Ls { .. } | ComposeCmd::Version { .. } => return Ok(()),
            ComposeCmd::Cp { copy, .. } if !matches!((copy.source.as_str(), copy.target.as_str()), ("-", _) | (_, "-")) => {
                bail!("em outro computador, copie com: rustdock cp, usando o nome do contêiner")
            }
            ComposeCmd::Exec { env, .. } | ComposeCmd::Run { env, .. } => self.env(env),
            _ => {}
        }
        for name in ["COMPOSE_PROJECT_NAME", "COMPOSE_PROFILES"] {
            self.variables.extend(variable(name).map(|v| (name.to_string(), v)));
        }
        let place = crate::compose::Where { files: a.file.clone(), name: a.project_name.clone(), env_files: a.env_file.clone(), folder: a.project_directory.clone() };
        // Sem arquivo ainda dá para mexer no que já está no ar, com -p.
        let Some(files) = place.files()? else { return Ok(()) };
        if files.iter().any(|f| f == Path::new("-")) {
            bail!("em outro computador o compose precisa de um arquivo; -f - não funciona");
        }
        let real = |p: &Path| fs::canonicalize(p).with_context(|| format!("abrir {}", p.display()));
        let root = real(&place.dir(&files)?)?;
        let inside = |p: &Path| -> Result<String> {
            let full = real(p)?;
            let rel = full.strip_prefix(&root).map_err(|_| anyhow!("{} está fora da pasta do projeto ({}); só ela vai para o outro computador", p.display(), root.display()))?;
            Ok(text(rel).replace('\\', "/"))
        };
        for file in &a.file {
            swap(&mut self.args, &["--file", "-f"], &text(file), Some(&inside(file)?))?;
        }
        if a.file.is_empty() && variable("COMPOSE_FILE").is_some() {
            let list = files.iter().map(|f| inside(f)).collect::<Result<Vec<_>>>()?;
            self.variables.insert("COMPOSE_FILE".into(), list.join(":"));
        }
        for file in &a.env_file {
            swap(&mut self.args, &["--env-file"], &text(file), Some(&inside(file)?))?;
        }
        if let Some(folder) = &a.project_directory {
            swap(&mut self.args, &["--project-directory"], &text(folder), Some("."))?;
        }
        // As variáveis daqui que os arquivos citam valem mais que as do .env.
        for path in files.iter().chain(&[root.join(".env")]) {
            for name in cited(&fs::read_to_string(path).unwrap_or_default()) {
                self.variables.extend(variable(&name).map(|v| (name, v)));
            }
        }
        self.project = Some(Project::read(&root)?);
        Ok(())
    }

    pub fn tell(&self, host: &Host) {
        if let Some(project) = self.project.as_ref().filter(|p| !p.changed.is_empty()) {
            let size = project.changed.iter().filter_map(|n| project.files.get(n)).map(|f| f.size).sum();
            eprintln!("enviando {} arquivos ({}) para {}", project.changed.len(), human_size(size), host.address);
        }
    }

    pub fn write(&self, to: &mut dyn Write) -> Result<()> {
        let mut tar = tar_to(to);
        let add = |tar: &mut _, path: &Path, name: &str, skip: &dyn Fn(&Path) -> bool| pack(tar, path, Path::new(name), None, skip).with_context(|| format!("levar {}", path.display()));
        if !self.variables.is_empty() {
            add_text(&mut tar, VARIABLES, &serde_json::to_string(&self.variables)?, (0, 0), 0o600)?;
        }
        for item in &self.items {
            let skip = |p: &Path| {
                let Some(filter) = &item.filter else { return false };
                let rel = p.strip_prefix(&item.name).map(|r| text(r).replace('\\', "/")).unwrap_or_default();
                rel != ".dockerignore" && filter.drops(&rel, item.path.join(&rel).is_dir())
            };
            add(&mut tar, &item.path, &item.name, &skip)?;
        }
        if let Some(project) = &self.project {
            add_text(&mut tar, MARK, &project.mark, (0, 0), 0o600)?;
            add_text(&mut tar, GONE, &serde_json::to_string(&project.gone)?, (0, 0), 0o600)?;
            for name in &project.changed {
                add(&mut tar, &project.root.join(name), &format!("{}/{name}", project.name), &|_| true)?;
            }
        }
        tar.into_inner()?.flush()?;
        Ok(())
    }

    /// Chegou: da próxima vez vai só o que mudar.
    pub fn sent(&self, host: &Host) -> Result<()> {
        let Some(project) = &self.project else { return Ok(()) };
        let sent = Sent { mark: project.mark.clone(), files: project.files.clone() };
        Ok(write_atomic(&project.note(host), &serde_json::to_vec(&sent)?)?)
    }
}

/// Os nomes de variáveis em um compose.yaml: `$NOME`, `${NOME...}` e os de
/// `environment:` e `args:` sem valor.
fn cited(text: &str) -> BTreeSet<String> {
    let word = |t: &str| t.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect::<String>();
    let mut names = BTreeSet::new();
    for (at, _) in text.match_indices('$') {
        names.insert(word(text[at + 1..].trim_start_matches('{')));
    }
    for line in text.lines() {
        let line = line.trim();
        let bare = line.strip_prefix("- ").map(str::trim).or(line.strip_suffix(':')).unwrap_or_default().trim_matches(['"', '\'']);
        if word(bare) == bare {
            names.insert(bare.to_string());
        }
    }
    names.retain(|n| n.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_'));
    names
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Seen {
    size: u64,
    /// Milésimos de segundo; pastas ficam com zero.
    changed: u64,
    kind: char,
}

#[derive(Default, Serialize, Deserialize)]
struct Sent {
    mark: String,
    files: BTreeMap<String, Seen>,
}

/// A pasta de um projeto do Compose, que vai inteira na primeira vez.
pub struct Project {
    pub folder: String,
    /// O nome da pasta, que é também o do projeto.
    pub name: String,
    root: PathBuf,
    files: BTreeMap<String, Seen>,
    changed: Vec<String>,
    /// O que já foi e não existe mais aqui.
    gone: Vec<String>,
    mark: String,
}

impl Project {
    fn read(root: &Path) -> Result<Project> {
        let name = root.file_name().map(|n| n.to_string_lossy().into_owned()).ok_or_else(|| anyhow!("o projeto precisa estar em uma pasta, e não na raiz do disco"))?;
        let whose = format!("{} {}", computer(), root.display());
        let folder = format!("{PROJECT}{}", &Digest::sha256_bytes(whose.as_bytes()).hex()[..16]);
        let mut files = BTreeMap::new();
        list(root, "", &mut files)?;
        Ok(Project { folder, name, root: root.into(), files, changed: Vec::new(), gone: Vec::new(), mark: random_hex(8) })
    }

    fn note(&self, host: &Host) -> PathBuf {
        let name = Digest::sha256_bytes(format!("{} {}", host.address, self.folder).as_bytes());
        default_home().join("remoto").join(format!("enviado-{}.json", &name.hex()[..16]))
    }

    /// `mark` é a do último envio que chegou lá.
    pub fn compare(&mut self, host: &Host, mark: &str) {
        let sent: Sent = fs::read(self.note(host)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let old = if sent.mark == mark && !mark.is_empty() { sent.files } else { BTreeMap::new() };
        self.gone = old.keys().filter(|name| !self.files.contains_key(*name)).cloned().collect();
        self.changed = self.files.iter().filter(|(name, seen)| old.get(*name) != Some(seen)).map(|(name, _)| name.clone()).collect();
    }
}

fn computer() -> String {
    std::env::var("COMPUTERNAME").ok().or_else(|| fs::read_to_string("/proc/sys/kernel/hostname").ok()).unwrap_or_default().trim().to_string()
}

fn list(folder: &Path, name: &str, out: &mut BTreeMap<String, Seen>) -> Result<()> {
    for entry in fs::read_dir(folder).with_context(|| format!("abrir {}", folder.display()))? {
        let entry = entry?;
        let own = entry.file_name().into_string().map_err(|n| anyhow!("nome de arquivo estranho: {}", n.to_string_lossy()))?;
        if own == ".git" {
            continue;
        }
        let name = if name.is_empty() { own } else { format!("{name}/{own}") };
        let meta = entry.metadata().with_context(|| format!("abrir {}", entry.path().display()))?;
        if meta.is_dir() {
            out.insert(name.clone(), Seen { size: 0, changed: 0, kind: 'd' });
            list(&entry.path(), &name, out)?;
        } else if meta.is_file() || meta.is_symlink() {
            let time = meta.modified().ok().and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok()).unwrap_or_default();
            out.insert(name, Seen { size: meta.len(), changed: time.as_millis() as u64, kind: if meta.is_file() { 'f' } else { 'l' } });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(text: &str) -> Vec<String> {
        text.split(' ').map(String::from).collect()
    }

    #[test]
    fn swaps_only_the_right_word() {
        for (given, wanted) in [("build -f a b", "build -f X b"), ("build -fa b", "build -fX b"), ("build --file=a a", "build --file=X a"), ("build --file a a", "build --file X a")] {
            let mut args = words(given);
            swap(&mut args, &["--file", "-f"], "a", Some("X")).unwrap();
            assert_eq!(args.join(" "), wanted);
        }
        let mut args = words("load -q -i a.tar");
        swap(&mut args, &["--input", "-i"], "a.tar", None).unwrap();
        assert_eq!(args.join(" "), "load -q");
        assert!(swap(&mut words("load -qi a.tar"), &["--input", "-i"], "a.tar", None).is_err());
        let mut args = words("build -t . .");
        swap_loose(&mut args, ".", "X").unwrap();
        assert_eq!(args.join(" "), "build -t . X");
    }

    #[test]
    fn finds_the_variables_of_a_compose_file() {
        let text = "a: $UM ${DOIS:-x} $$\nenvironment:\n  - TRES\n  - QUATRO=4\n  CINCO:\n  \"SEIS\":\n";
        let names = cited(text);
        for name in ["UM", "DOIS", "TRES", "CINCO"] {
            assert!(names.contains(name), "{name}");
        }
        assert!(!names.contains("QUATRO") && !names.contains(""));
    }
}
