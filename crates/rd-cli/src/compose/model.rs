//! O projeto conferido: serviços, redes e volumes prontos para o motor.
//!
//! Campo desconhecido é erro, com o nome dele. Campo do Docker que ainda não
//! funciona aqui vira aviso: nada é ignorado em silêncio.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Display;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use rd_engine::secret::SecretUse;
use rd_engine::build::{is_address, BuildOptions, Context as BuildContext, Local, Secret};
use rd_engine::network::{sort_options, Fixed, NewNetwork, Pool};
use rd_engine::container::{valid_restart, Extra, HealthOptions, PortSpec};
use rd_engine::util::{clean_container_path, parse_bytes, parse_duration, parse_signal, valid_name};
use rd_engine::PullPolicy;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use super::vars::{dotenv, Vars};
use crate::parse::{self, memory_options, Joined, Mount, Source};

pub struct Project {
    pub name: String,
    pub dir: PathBuf,
    pub files: Vec<PathBuf>,
    pub services: BTreeMap<String, Service>,
    /// Pelo nome usado no arquivo.
    pub networks: BTreeMap<String, Shared>,
    pub volumes: BTreeMap<String, Shared>,
    pub warnings: Vec<String>,
}

/// Uma rede ou um volume.
#[derive(Clone, Debug, PartialEq)]
pub struct Shared {
    /// Como se chama no motor.
    pub name: String,
    /// Já existe e não é nosso para criar ou apagar.
    pub external: bool,
    /// Só para redes, com os rótulos do arquivo.
    pub network: NewNetwork,
    pub labels: BTreeMap<String, String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Condition {
    Started,
    Healthy,
    Finished,
}

#[derive(Clone, Debug)]
pub struct Dependency {
    pub condition: Condition,
    /// Recriou aquele, reinicia este.
    pub restart: bool,
    pub required: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Port {
    /// Com a porta do computador zerada, o motor escolhe uma livre.
    pub spec: PortSpec,
    /// Outras portas do computador que servem, em `8000-8010:80`.
    pub last: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pull {
    With(PullPolicy),
    Build,
}

#[derive(Debug)]
pub struct Service {
    pub name: String,
    pub image: String,
    pub build: Option<BuildOptions>,
    pub pull: Pull,
    pub container_name: Option<String>,
    pub scale: u32,
    pub profiles: BTreeSet<String>,
    pub depends_on: BTreeMap<String, Dependency>,
    /// `host` ou `none` no lugar das redes.
    pub network_mode: Option<String>,
    /// Redes do arquivo, com os apelidos nelas.
    pub networks: BTreeMap<String, Joined>,
    pub ports: Vec<Port>,
    pub mounts: Vec<Mount>,
    pub command: Option<Vec<String>>,
    pub entrypoint: Option<Vec<String>>,
    pub env: BTreeMap<String, String>,
    pub labels: BTreeMap<String, String>,
    pub extra_hosts: Vec<String>,
    pub health: HealthOptions,
    pub workdir: Option<String>,
    pub user: Option<String>,
    pub hostname: Option<String>,
    pub tty: bool,
    pub open_stdin: bool,
    pub memory: Option<u64>,
    pub cpus: Option<f64>,
    pub pids_limit: Option<u64>,
    pub restart: Option<String>,
    pub stop_signal: Option<String>,
    pub stop_timeout: Option<u64>,
    pub platform: Option<String>,
    /// Aqui `pid_mode` e `ipc_mode` também podem ser `service:<nome>`.
    pub extra: Extra,
    /// `serviço[:ro]` ou `container:nome[:ro]` de quem usar os volumes.
    pub volumes_from: Vec<String>,
    /// Segredos e configurações escritos no projeto, que entram no contêiner.
    pub inner_files: Vec<InnerFile>,
    /// O que rodar depois de iniciar e antes de parar.
    pub hooks: BTreeMap<String, Vec<Hook>>,
    pub watch: Vec<Rule>,
    /// Mostra o que ele escreve no `up`.
    pub attach: bool,
    /// Resumo de tudo que influi no contêiner: mudou, precisa recriar.
    pub hash: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct InnerFile {
    pub target: String,
    pub text: String,
    pub owner: (u64, u64),
    pub mode: u32,
}

/// Um comando que roda em um contêiner ligado.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Hook {
    pub command: Vec<String>,
    pub user: Option<String>,
    pub workdir: Option<String>,
    pub privileged: bool,
    pub env: BTreeMap<String, String>,
}

/// O que fazer quando um arquivo do projeto muda, com o `watch`.
#[derive(Clone, Debug, PartialEq)]
pub struct Rule {
    pub path: PathBuf,
    /// Onde os arquivos vão no contêiner. Sem ele, nada é copiado.
    pub target: Option<String>,
    pub ignore: Vec<String>,
    pub include: Vec<String>,
    pub after: After,
    /// Copia tudo logo no começo.
    pub initial: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum After {
    Nothing,
    Restart,
    Rebuild,
    Run(Hook),
}

/// De onde vem um `secrets:` ou um `configs:`.
enum Given {
    File(PathBuf),
    Text(String),
    /// Guardado no Open RustDock, com este nome.
    Kept(String),
    /// Não dá para usar, e o motivo.
    Bad(String),
}

/// Um valor e o lugar dele no arquivo, para o erro dizer onde é.
struct At<'a> {
    path: String,
    value: &'a Value,
}

impl<'a> At<'a> {
    fn wrong(&self, why: impl Display) -> anyhow::Error {
        anyhow!("{}: {why}", self.path)
    }

    /// `None` se não estiver escrito ou estiver vazio.
    fn get(&self, name: &str) -> Option<At<'a>> {
        let value = self.value.get(name).filter(|v| !v.is_null())?;
        Some(At { path: format!("{}.{name}", self.path), value })
    }

    fn map(&self) -> Result<impl Iterator<Item = (&'a String, At<'a>)>> {
        let map = self.value.as_object().ok_or_else(|| self.wrong("aqui vai um bloco com nomes e valores"))?;
        let path = self.path.clone();
        Ok(map.iter().map(move |(k, value)| (k, At { path: format!("{path}.{k}"), value })))
    }

    fn list(&self) -> Result<impl Iterator<Item = At<'a>>> {
        let list = self.value.as_array().ok_or_else(|| self.wrong("aqui vai uma lista"))?;
        let path = self.path.clone();
        Ok(list.iter().enumerate().map(move |(i, value)| At { path: format!("{path}[{i}]"), value }))
    }

    fn text(&self) -> Result<String> {
        match self.value {
            Value::String(s) => Ok(s.clone()),
            Value::Number(n) => Ok(n.to_string()),
            Value::Bool(b) => Ok(b.to_string()),
            _ => Err(self.wrong("aqui vai um texto")),
        }
    }

    fn yes(&self) -> Result<bool> {
        match self.text()?.as_str() {
            "true" => Ok(true),
            "false" => Ok(false),
            other => Err(self.wrong(format!("'{other}' não é true nem false"))),
        }
    }

    fn number<T: std::str::FromStr>(&self) -> Result<T> {
        let text = self.text()?;
        text.parse().map_err(|_| self.wrong(format!("'{text}' não é um número que sirva aqui")))
    }

    fn time(&self) -> Result<Duration> {
        let text = self.text()?;
        parse_duration(&text).ok_or_else(|| self.wrong(format!("'{text}' não é um tempo; escreva algo como 30s ou 1m30s")))
    }

    fn size(&self) -> Result<u64> {
        parse_bytes(&self.text()?).map_err(|e| self.wrong(e))
    }

    /// Lista de palavras, ou uma linha separada como no terminal.
    fn words(&self) -> Result<Vec<String>> {
        match self.value {
            Value::Array(_) => self.list()?.map(|i| i.text()).collect(),
            _ => parse::words(&self.text()?).with_context(|| self.path.clone()),
        }
    }

    fn texts(&self) -> Result<Vec<String>> {
        self.list()?.map(|i| i.text()).collect()
    }

    /// Uma lista, ou um texto sozinho no lugar dela.
    fn some_texts(&self) -> Result<Vec<String>> {
        if self.value.is_string() { Ok(vec![self.text()?]) } else { self.texts() }
    }

    fn one<T>(&self, name: &str, read: impl FnOnce(&At<'a>) -> Result<T>) -> Result<Option<T>> {
        self.get(name).map(|at| read(&at)).transpose()
    }

    fn labels(&self, name: &str) -> Result<BTreeMap<String, String>> {
        let Some(at) = self.get(name) else { return Ok(BTreeMap::new()) };
        if at.value.is_array() {
            return parse::labels(&at.texts()?).with_context(|| at.path.clone());
        }
        at.map()?.map(|(k, v)| Ok((k.clone(), if v.value.is_null() { String::new() } else { v.text()? }))).collect()
    }

    /// Recusa o que não existe e avisa do que ainda não funciona.
    fn only(&self, works: &[&str], later: &[&str], warnings: &mut Vec<String>) -> Result<()> {
        for (name, at) in self.map()? {
            let name = name.as_str();
            if name.starts_with("x-") || works.contains(&name) || at.value.is_null() {
                continue;
            }
            if !later.contains(&name) {
                return Err(self.wrong(format!("o campo '{name}' não existe; confira a escrita")));
            }
            // Desligado é como não estar escrito.
            let off = matches!(at.value, Value::Bool(false)) || SAME.iter().any(|(n, v)| *n == name && at.value == *v) || at.value.as_array().is_some_and(Vec::is_empty);
            if !off {
                warnings.push(format!("{} ainda não funciona no Open RustDock e foi ignorado", at.path));
            }
        }
        Ok(())
    }
}

const TOP: &[&str] = &["name", "version", "services", "networks", "volumes", "secrets", "configs"];
const SERVICE: &[&str] = &[
    "annotations", "attach", "build", "cap_add", "cap_drop", "command", "configs", "container_name", "cpu_shares", "cpus", "cpuset",
    "cpu_period", "cpu_quota", "depends_on", "deploy", "develop", "devices", "dns", "dns_opt", "dns_search", "entrypoint", "group_add", "ipc", "label_file",
    "mem_reservation", "memswap_limit", "oom_score_adj", "pid", "privileged", "read_only", "security_opt", "shm_size", "sysctls", "ulimits",
    "env_file", "environment", "expose", "extra_hosts", "healthcheck", "hostname", "image", "init", "labels", "links", "logging", "mac_address", "mem_limit",
    "network_mode", "networks", "pids_limit", "platform", "ports", "post_start", "pre_stop", "profiles", "pull_policy", "restart", "scale", "secrets",
    "stdin_open", "stop_grace_period", "stop_signal", "tmpfs", "tty", "user", "volumes", "volumes_from", "working_dir",
];
const SERVICE_LATER: &[&str] = &[
    "blkio_config", "cgroup", "cgroup_parent", "cpu_count", "cpu_percent", "cpu_rt_period", "cpu_rt_runtime",
    "credential_spec", "device_cgroup_rules", "domainname", "external_links", "gpus", "isolation",
    "mem_swappiness", "models", "oom_kill_disable", "provider", "runtime", "storage_opt", "use_api_socket", "userns_mode", "uts",
];
/// O jeito que já é aqui: pedir isso não muda nada.
const SAME: &[(&str, &str)] = &[("userns_mode", "host"), ("cgroup", "private"), ("runtime", "runc"), ("isolation", "default")];

pub const POST_START: &str = "post_start";
pub const PRE_STOP: &str = "pre_stop";

/// Transforma o nome da pasta em um nome de projeto.
pub fn project_name(text: &str) -> String {
    let clean: String = text.to_lowercase().chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')).collect();
    clean.trim_start_matches(['-', '_']).to_string()
}

impl Project {
    pub fn read(file: &Value, name: Option<String>, dir: &Path, files: &[PathBuf], vars: &Vars) -> Result<Project> {
        let mut warnings = Vec::new();
        let top = At { path: "arquivo".into(), value: file };
        top.only(TOP, &["models"], &mut warnings)?;
        let folder = || dir.file_name().map(|n| project_name(&n.to_string_lossy()));
        let name = name.or(top.one("name", At::text)?).or_else(folder).unwrap_or_default();
        if name.is_empty() || name != project_name(&name) {
            bail!("nome de projeto inválido: '{name}' (use letras minúsculas, números, - e _; escolha um com -p)");
        }

        let root = |name: &str| file.get(name).filter(|v| !v.is_null()).map(|value| At { path: name.into(), value });
        let mut networks = shared(root("networks"), &name, &["ipam", "enable_ipv4", "enable_ipv6", "internal", "attachable", "driver_opts"], &[], &mut warnings)?;
        let volumes = shared(root("volumes"), &name, &[], &["driver_opts"], &mut warnings)?;
        let files_of = |kind: &str| -> Result<BTreeMap<String, Given>> {
            let Some(at) = root(kind) else { return Ok(BTreeMap::new()) };
            at.map()?
                .map(|(k, v)| {
                    let part = |name: &str| v.one(name, At::text);
                    let given = match (part("file")?, part("environment")?, part("content")?) {
                        (Some(path), None, None) => Given::File(local(&path, dir)),
                        (None, Some(name), None) => vars.get(&name).map_or_else(|| Given::Bad(format!("a variável {name} não tem valor")), Given::Text),
                        (None, None, Some(text)) => Given::Text(text),
                        (None, None, None) if v.one("external", |e| if e.value.is_object() { Ok(true) } else { e.yes() })?.unwrap_or(false) => match kind {
                            "secrets" => Given::Kept(part("name")?.unwrap_or_else(|| k.clone())),
                            _ => Given::Bad("external só funciona em secrets:; use file:, environment: ou content:".into()),
                        },
                        _ => return Err(v.wrong("use um destes: file:, environment: ou content:")),
                    };
                    Ok((k.clone(), given))
                })
                .collect()
        };
        let (secrets, configs) = (files_of("secrets")?, files_of("configs")?);

        let services = root("services").ok_or_else(|| anyhow!("o arquivo não tem services: com os contêineres do projeto"))?;
        let mut reader = Reader { project: &name, dir, vars, secrets, configs, links: BTreeSet::new(), warnings };
        let mut read = BTreeMap::new();
        for (name, at) in services.map()? {
            read.insert(name.clone(), reader.service(name, &at)?);
        }
        let mut services = read;
        // O apelido de um link vira um nome a mais de quem ele aponta.
        for (to, alias) in std::mem::take(&mut reader.links) {
            if let Some(service) = services.get_mut(&to) {
                service.networks.values_mut().filter(|n| !n.aliases.contains(&alias)).for_each(|n| n.aliases.push(alias.clone()));
                service.hash = hex::encode(Sha256::digest(format!("{} {alias}", service.hash)));
            }
        }
        let mut warnings = reader.warnings;
        if services.is_empty() {
            bail!("o arquivo não tem nenhum serviço");
        }

        for service in services.values() {
            let at = format!("services.{}", service.name);
            if let Some((missing, _)) = service.depends_on.iter().find(|(d, how)| how.required && !services.contains_key(*d)) {
                bail!("{at}.depends_on: o serviço {missing} não existe");
            }
            for network in service.networks.keys() {
                if network == "default" {
                    let own = || Shared { name: format!("{name}_default"), external: false, network: NewNetwork::default(), labels: BTreeMap::new() };
                    networks.entry(network.clone()).or_insert_with(own);
                } else if !networks.contains_key(network) {
                    bail!("{at}.networks: a rede {network} não está em networks: no fim do arquivo");
                }
            }
            for mount in &service.mounts {
                if let Source::Volume(Some(volume)) = &mount.source {
                    if !volumes.contains_key(volume) {
                        bail!("{at}.volumes: o volume {volume} não está em volumes: no fim do arquivo");
                    }
                }
            }
        }
        warnings.extend(vars.missing().into_iter().map(|v| format!("a variável {v} não tem valor e ficou vazia")));
        let project = Project { name, dir: dir.into(), files: files.into(), services, networks, volumes, warnings };
        project.order(&project.services.keys().cloned().collect())?;
        Ok(project)
    }

    /// Estes serviços e tudo de que eles precisam.
    pub fn with_dependencies(&self, chosen: &[String]) -> Result<BTreeSet<String>> {
        let mut all = BTreeSet::new();
        let mut pending = chosen.to_vec();
        while let Some(name) = pending.pop() {
            let service = self.service(&name)?;
            if all.insert(name) {
                pending.extend(service.depends_on.iter().filter(|(d, how)| how.required || self.services.contains_key(*d)).map(|(d, _)| d.clone()));
            }
        }
        Ok(all)
    }

    pub fn service(&self, name: &str) -> Result<&Service> {
        self.services.get(name).ok_or_else(|| anyhow!("o serviço {name} não existe neste projeto"))
    }

    /// Os pedidos ou, sem pedido, os que não dependem de perfil.
    pub fn choose(&self, names: &[String], profiles: &[String]) -> Result<Vec<String>> {
        if !names.is_empty() {
            return names.iter().map(|n| Ok(self.service(n)?.name.clone())).collect();
        }
        let on = |s: &&Service| s.profiles.is_empty() || profiles.iter().any(|p| p == "*" || s.profiles.contains(p));
        Ok(self.services.values().filter(on).map(|s| s.name.clone()).collect())
    }

    /// Cada serviço depois daqueles de que depende.
    pub fn order(&self, among: &BTreeSet<String>) -> Result<Vec<&Service>> {
        let needs = |name: &String| self.services[name].depends_on.keys().cloned().collect();
        let levels = levels(among.iter().map(|n| (n.clone(), needs(n))).collect());
        let levels = levels.map_err(|names| anyhow!("estes serviços dependem uns dos outros em círculo: {}", names.join(", ")))?;
        Ok(levels.into_iter().flatten().map(|n| &self.services[&n]).collect())
    }
}

/// Grupos que podem ir juntos: cada um só precisa dos anteriores. `Err` com os
/// que sobraram, se formarem um círculo.
pub fn levels(mut needs: BTreeMap<String, BTreeSet<String>>) -> Result<Vec<Vec<String>>, Vec<String>> {
    let mut out = Vec::new();
    while !needs.is_empty() {
        let ready: Vec<String> = needs.iter().filter(|(_, n)| !n.iter().any(|d| needs.contains_key(d))).map(|(k, _)| k.clone()).collect();
        if ready.is_empty() {
            return Err(needs.into_keys().collect());
        }
        ready.iter().for_each(|r| drop(needs.remove(r)));
        out.push(ready);
    }
    Ok(out)
}

fn shared(root: Option<At>, project: &str, works: &[&str], later: &[&str], warnings: &mut Vec<String>) -> Result<BTreeMap<String, Shared>> {
    let mut out = BTreeMap::new();
    for (key, at) in root.iter().map(At::map).collect::<Result<Vec<_>>>()?.into_iter().flatten() {
        let mut one = Shared { name: format!("{project}_{key}"), external: false, network: NewNetwork::default(), labels: BTreeMap::new() };
        if !at.value.is_null() {
            at.only(&[&["name", "external", "driver", "labels"], works].concat(), later, warnings)?;
            // Já houve um tempo em que o nome vinha dentro de external.
            let external = at.get("external");
            let old_name = external.as_ref().map(|e| e.one("name", At::text)).transpose()?.flatten();
            one.external = external.map(|e| if e.value.is_object() { Ok(true) } else { e.yes() }).transpose()?.unwrap_or(false);
            one.name = at.one("name", At::text)?.or(old_name).unwrap_or(if one.external { key.clone() } else { one.name });
            one.labels = at.labels("labels")?;
            if let Some(driver) = at.get("driver") {
                let name = driver.text()?;
                if !one.external && !matches!(name.as_str(), "bridge" | "local" | "default") {
                    return Err(driver.wrong(format!("o tipo {name} ainda não funciona")));
                }
            }
            let yes = |name: &str| at.one(name, At::yes).map(|v| v.unwrap_or(false));
            (one.network.internal, one.network.ipv6) = (yes("internal")?, yes("enable_ipv6")?);
            if works.contains(&"driver_opts") {
                let (options, ignored) = sort_options(at.labels("driver_opts")?);
                one.network.options = options;
                warnings.extend(ignored.iter().map(|o| format!("{}: a opção {o} ainda não funciona", one.name)));
            }
            if at.one("enable_ipv4", At::yes)? == Some(false) {
                return Err(at.wrong("rede só com IPv6 ainda não funciona"));
            }
            for config in at.get("ipam").and_then(|i| i.get("config")).iter().map(At::list).collect::<Result<Vec<_>>>()?.into_iter().flatten() {
                let part = |name: &str| config.one(name, At::text);
                let pool = Pool { subnet: part("subnet")?, gateway: part("gateway")?, pool: part("ip_range")?, reserved: config.labels("aux_addresses")? };
                one.network.pools.push(pool);
            }
        }
        if !valid_name(&one.name) {
            return Err(at.wrong(format!("nome inválido: {}", one.name)));
        }
        out.insert(key.clone(), one);
    }
    Ok(out)
}

/// Um caminho do arquivo, a partir da pasta do projeto.
pub(super) fn local(path: &str, dir: &Path) -> PathBuf {
    if let Some(rest) = path.strip_prefix('~').filter(|r| r.is_empty() || r.starts_with(['/', '\\'])) {
        if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
            return Path::new(&home).join(rest.trim_start_matches(['/', '\\']));
        }
    }
    // `C:\pasta` escrito no arquivo, com o motor rodando no Linux do WSL.
    if let (true, [drive, b':', b'\\' | b'/', ..]) = (cfg!(unix), path.as_bytes()) {
        if drive.is_ascii_alphabetic() {
            return format!("/mnt/{}{}", (*drive as char).to_ascii_lowercase(), path[2..].replace('\\', "/")).into();
        }
    }
    let path = if cfg!(unix) { path.replace('\\', "/") } else { path.to_string() };
    // Sem o `.` do meio: `/projeto/./dados` e `/projeto/dados` são um só.
    dir.join(path).components().collect()
}

struct Reader<'a> {
    project: &'a str,
    dir: &'a Path,
    vars: &'a Vars,
    secrets: BTreeMap<String, Given>,
    configs: BTreeMap<String, Given>,
    /// Serviço e apelido.
    links: BTreeSet<(String, String)>,
    warnings: Vec<String>,
}

impl Reader<'_> {
    fn service(&mut self, name: &str, at: &At) -> Result<Service> {
        if !valid_name(name) {
            bail!("nome de serviço inválido: {name}");
        }
        at.only(SERVICE, SERVICE_LATER, &mut self.warnings)?;

        let build = at.get("build").map(|b| self.build(&b)).transpose()?;
        let image = match at.one("image", At::text)? {
            Some(image) => image,
            None if build.is_some() => format!("{}-{name}", self.project),
            None => bail!("{}: falta dizer a image: ou o build:", at.path),
        };
        let build = build.map(|b| BuildOptions { tags: [vec![image.clone()], b.tags].concat(), ..b });

        let limits = at.get("deploy").and_then(|d| d.get("resources")).and_then(|r| r.get("limits"));
        let limit = |name: &str| limits.as_ref().and_then(|l| l.get(name));
        let (networks, network_mode) = self.networks(name, at)?;
        let (mounts, inner_files, secrets) = self.mounts(at)?;
        let mut hooks = BTreeMap::new();
        for when in [POST_START, PRE_STOP] {
            let list = at.get(when).iter().map(At::list).collect::<Result<Vec<_>>>()?.into_iter().flatten().map(|h| self.hook(&h)).collect::<Result<Vec<_>>>()?;
            if !list.is_empty() {
                hooks.insert(when.to_string(), list);
            }
        }
        let quota = at.one("cpu_quota", At::number::<f64>)?.filter(|q| *q > 0.0);
        let period = at.one("cpu_period", At::number::<f64>)?.filter(|p| *p > 0.0).unwrap_or(100_000.0);
        let mut service = Service {
            name: name.into(),
            image,
            pull: at.one("pull_policy", pull_policy)?.unwrap_or(Pull::With(PullPolicy::Missing)),
            container_name: at.one("container_name", At::text)?,
            scale: at.get("scale").or_else(|| at.get("deploy")?.get("replicas")).map(|s| s.number()).transpose()?.unwrap_or(1),
            profiles: at.one("profiles", At::texts)?.unwrap_or_default().into_iter().collect(),
            depends_on: at.one("depends_on", depends_on)?.unwrap_or_default(),
            network_mode,
            networks,
            ports: at.one("ports", ports)?.unwrap_or_default(),
            mounts,
            inner_files,
            hooks,
            volumes_from: at.one("volumes_from", At::texts)?.unwrap_or_default(),
            watch: self.watch(at)?,
            attach: at.one("attach", At::yes)?.unwrap_or(true),
            command: at.one("command", At::words)?.filter(|c| !c.is_empty()),
            entrypoint: at.one("entrypoint", At::words)?,
            env: self.env(at)?,
            labels: self.labels(at)?,
            extra_hosts: at.one("extra_hosts", extra_hosts)?.unwrap_or_default(),
            health: at.one("healthcheck", |h| health(h, &mut self.warnings))?.unwrap_or_default(),
            workdir: at.one("working_dir", At::text)?,
            user: at.one("user", At::text)?,
            hostname: at.one("hostname", At::text)?,
            tty: at.one("tty", At::yes)?.unwrap_or(false),
            open_stdin: at.one("stdin_open", At::yes)?.unwrap_or(false),
            memory: at.get("mem_limit").or_else(|| limit("memory")).map(|m| m.size()).transpose()?,
            cpus: at.get("cpus").or_else(|| limit("cpus")).map(|c| c.number()).transpose()?.or(quota.map(|q| q / period)),
            pids_limit: at.get("pids_limit").or_else(|| limit("pids")).map(|p| p.number::<i64>()).transpose()?.and_then(|n| u64::try_from(n).ok()).filter(|n| *n > 0),
            restart: restart(at)?,
            stop_signal: at.one("stop_signal", At::text)?,
            stop_timeout: at.one("stop_grace_period", At::time)?.map(|t| t.as_secs_f64().ceil() as u64),
            platform: at.one("platform", At::text)?,
            build,
            extra: Extra { secrets, ..self.extra(at)? },
            hash: String::new(),
        };
        for link in at.one("links", At::texts)?.into_iter().flatten() {
            let (to, alias) = link.split_once(':').unwrap_or((&link, &link));
            if alias != to {
                self.links.insert((to.into(), alias.into()));
            }
            service.depends_on.entry(to.into()).or_insert(Dependency { condition: Condition::Started, restart: false, required: true });
        }
        for mode in [&service.network_mode, &service.extra.pid_mode, &service.extra.ipc_mode] {
            if let Some(other) = mode.as_ref().and_then(|m| m.strip_prefix("service:")) {
                service.depends_on.entry(other.into()).or_insert(Dependency { condition: Condition::Started, restart: true, required: true });
            }
        }
        for from in service.volumes_from.iter().filter(|f| !f.starts_with("container:")) {
            let to = from.split(':').next().unwrap_or(from);
            service.depends_on.entry(to.into()).or_insert(Dependency { condition: Condition::Started, restart: false, required: true });
        }
        if service.scale > 1 && service.container_name.is_some() {
            bail!("{}: com container_name só dá para ter um contêiner; tire o nome ou o scale", at.path);
        }
        if let Some(name) = service.container_name.as_ref().filter(|n| !valid_name(n)) {
            bail!("{}.container_name: nome inválido: {name}", at.path);
        }
        if service.cpus.is_some_and(|c| !c.is_finite() || c <= 0.0) {
            bail!("{}.cpus: precisa ser maior que zero", at.path);
        }
        if let Some(signal) = service.stop_signal.as_ref().filter(|s| parse_signal(s).is_none()) {
            bail!("{}.stop_signal: sinal desconhecido: {signal}", at.path);
        }
        if let Some(dir) = service.workdir.as_ref().filter(|w| clean_container_path(w).is_none()) {
            bail!("{}.working_dir: precisa começar com /: {dir}", at.path);
        }
        service.hash = hash(at, &service);
        Ok(service)
    }

    fn labels(&self, at: &At) -> Result<BTreeMap<String, String>> {
        let mut out = BTreeMap::new();
        for file in at.one("label_file", At::some_texts)?.into_iter().flatten() {
            out.extend(parse::label_file(&local(&file, self.dir))?);
        }
        out.extend(at.labels("labels")?);
        Ok(out)
    }

    /// As opções de segurança e os ajustes finos.
    fn extra(&mut self, at: &At) -> Result<Extra> {
        let texts = |name: &str| at.one(name, At::texts).map(Option::unwrap_or_default);
        let yes = |name: &str| at.one(name, At::yes).map(|v| v.unwrap_or(false));
        let mut extra = Extra {
            privileged: yes("privileged")?,
            cap_add: texts("cap_add")?,
            cap_drop: texts("cap_drop")?,
            read_only: yes("read_only")?,
            init: yes("init")?,
            dns: at.one("dns", At::some_texts)?.unwrap_or_default(),
            dns_search: at.one("dns_search", At::some_texts)?.unwrap_or_default(),
            dns_options: texts("dns_opt")?,
            group_add: texts("group_add")?,
            sysctls: at.labels("sysctls")?,
            shm_size: at.one("shm_size", At::size)?,
            oom_score_adj: at.one("oom_score_adj", At::number)?,
            pid_mode: at.one("pid", At::text)?,
            ipc_mode: at.one("ipc", At::text)?,
            cpuset: at.one("cpuset", At::text)?,
            cpu_shares: at.one("cpu_shares", At::number)?,
            memory_swap: at.one("memswap_limit", |s| parse::swap(&s.text()?).map_err(|e| s.wrong(e)))?,
            memory_reservation: at.one("mem_reservation", At::size)?,
            ..Default::default()
        };
        for item in at.get("devices").iter().map(At::list).collect::<Result<Vec<_>>>()?.into_iter().flatten() {
            let text = match item.value.is_object() {
                true => {
                    let source = item.one("source", At::text)?.ok_or_else(|| item.wrong("falta source:"))?;
                    let target = item.one("target", At::text)?.unwrap_or_else(|| source.clone());
                    format!("{source}:{target}:{}", item.one("permissions", At::text)?.unwrap_or_else(|| "rwm".into()))
                }
                false => item.text()?,
            };
            extra.devices.push(text.parse().map_err(|e| item.wrong(e))?);
        }
        for (name, limit) in at.get("ulimits").iter().map(At::map).collect::<Result<Vec<_>>>()?.into_iter().flatten() {
            let value = match limit.value.is_object() {
                true => format!("{}:{}", limit.one("soft", At::text)?.unwrap_or_default(), limit.one("hard", At::text)?.unwrap_or_default()),
                false => limit.text()?,
            };
            extra.ulimits.push(format!("{name}={value}").parse().map_err(|e| limit.wrong(e))?);
        }
        if let Some(logging) = at.get("logging") {
            logging.only(&["driver", "options"], &[], &mut self.warnings)?;
            let driver = logging.one("driver", At::text)?.unwrap_or_default();
            let ignored = extra.set_logging(&driver, &logging.labels("options")?).map_err(|e| logging.wrong(e))?;
            self.warnings.extend(ignored.into_iter().map(|w| format!("{}: {w}", logging.path)));
        }
        let warnings = parse::security(&texts("security_opt")?, self.dir, &mut extra).with_context(|| format!("{}.security_opt", at.path))?;
        self.warnings.extend(warnings);
        // `service:` só vira um contêiner na hora de subir.
        let shape = |m: &Option<String>| m.clone().filter(|m| !m.starts_with("service:"));
        Extra { pid_mode: shape(&extra.pid_mode), ipc_mode: shape(&extra.ipc_mode), ..extra.clone() }.check(false).map_err(|e| at.wrong(e))?;
        Ok(extra)
    }

    fn hook(&mut self, at: &At) -> Result<Hook> {
        at.only(&["command", "user", "privileged", "working_dir", "environment"], &[], &mut self.warnings)?;
        let command = at.one("command", At::words)?.filter(|c| !c.is_empty()).ok_or_else(|| at.wrong("falta command:"))?;
        Ok(Hook {
            command,
            user: at.one("user", At::text)?,
            workdir: at.one("working_dir", At::text)?,
            privileged: at.one("privileged", At::yes)?.unwrap_or(false),
            env: at.labels("environment")?,
        })
    }

    fn watch(&mut self, at: &At) -> Result<Vec<Rule>> {
        let Some(develop) = at.get("develop") else { return Ok(Vec::new()) };
        develop.only(&["watch"], &[], &mut self.warnings)?;
        let mut rules = Vec::new();
        for item in develop.get("watch").iter().map(At::list).collect::<Result<Vec<_>>>()?.into_iter().flatten() {
            item.only(&["action", "path", "target", "ignore", "include", "exec", "initial_sync"], &[], &mut self.warnings)?;
            let action = item.one("action", At::text)?.ok_or_else(|| item.wrong("falta action:"))?;
            let (sync, after) = match action.as_str() {
                "sync" => (true, After::Nothing),
                "sync+restart" => (true, After::Restart),
                "sync+exec" => (true, After::Run(self.hook(&item.get("exec").ok_or_else(|| item.wrong("falta exec:"))?)?)),
                "restart" => (false, After::Restart),
                "rebuild" => (false, After::Rebuild),
                other => return Err(item.wrong(format!("a ação {other} não existe; use sync, sync+restart, sync+exec, restart ou rebuild"))),
            };
            if after == After::Rebuild && at.get("build").is_none() {
                return Err(item.wrong("rebuild precisa de um build: no serviço"));
            }
            let target = match (item.one("target", At::text)?, sync) {
                (Some(text), true) => Some(clean_container_path(&text).ok_or_else(|| item.wrong("o target: precisa começar com /"))?),
                (None, true) => return Err(item.wrong("falta target:")),
                _ => None,
            };
            rules.push(Rule {
                path: local(&item.one("path", At::text)?.ok_or_else(|| item.wrong("falta path:"))?, self.dir),
                target,
                ignore: item.one("ignore", At::some_texts)?.unwrap_or_default(),
                include: item.one("include", At::some_texts)?.unwrap_or_default(),
                after,
                initial: item.one("initial_sync", At::yes)?.unwrap_or(false),
            });
        }
        Ok(rules)
    }

    fn build(&mut self, at: &At) -> Result<BuildOptions> {
        at.only(
            &["additional_contexts", "args", "context", "dockerfile", "dockerfile_inline", "extra_hosts", "labels", "network", "no_cache", "platforms",
                "pull", "secrets", "ssh", "tags", "target"],
            &["cache_from", "cache_to", "entitlements", "isolation", "privileged", "provenance", "sbom", "shm_size", "ulimits"],
            &mut self.warnings,
        )?;
        let context = at.one("context", At::text)?.unwrap_or_else(|| ".".into());
        let address = is_address(&context).then(|| context.clone());
        let context = local(&context, self.dir);
        let file = at.one("dockerfile", At::text)?;
        let text = at.one("dockerfile_inline", At::text)?;
        if file.is_some() && text.is_some() {
            bail!("{}: use dockerfile ou dockerfile_inline, não os dois", at.path);
        }
        let mut contexts = BTreeMap::new();
        for (name, value) in at.labels("additional_contexts")? {
            let value = if is_address(&value) { value } else { local(&value, self.dir).to_string_lossy().into_owned() };
            let context = BuildContext::read(&value).with_context(|| format!("{}.additional_contexts.{name}", at.path))?;
            contexts.insert(name, context);
        }
        let mut client = Local::default();
        for item in at.get("secrets").iter().map(At::list).collect::<Result<Vec<_>>>()?.into_iter().flatten() {
            let name = if item.value.is_object() { item.one("source", At::text)? } else { Some(item.text()?) };
            let name = name.ok_or_else(|| item.wrong("falta source:"))?;
            let secret = match self.secrets.get(&name).ok_or_else(|| item.wrong(format!("{name} não está em secrets: no fim do arquivo")))? {
                Given::File(path) => Secret::File(path.clone()),
                Given::Text(text) => Secret::Text(text.clone()),
                Given::Kept(_) => return Err(item.wrong("um segredo external só vai para o contêiner, não para o build; use file: ou environment:")),
                Given::Bad(why) => return Err(item.wrong(format!("{name}: {why}"))),
            };
            client.secrets.insert(name, secret);
        }
        for agent in at.one("ssh", At::some_texts)?.into_iter().flatten() {
            client.add_agent(&agent).with_context(|| format!("{}.ssh", at.path))?;
        }
        let mut args = BTreeMap::new();
        for (name, value) in at.get("args").iter().map(At::map).collect::<Result<Vec<_>>>()?.into_iter().flatten() {
            let value = if value.value.is_null() { self.vars.get(name) } else { Some(value.text()?) };
            args.extend(value.map(|v| (name.clone(), v)));
        }
        let platforms = at.one("platforms", At::texts)?.unwrap_or_default();
        Ok(BuildOptions {
            dockerfile: file.map(|f| if address.is_some() { f.into() } else { local(&f, &context) }),
            dockerfile_text: text,
            address,
            contexts,
            hosts: at.one("extra_hosts", extra_hosts)?.unwrap_or_default(),
            network: at.one("network", At::text)?,
            client: Some(Arc::new(client)),
            context,
            build_args: args,
            target: at.one("target", At::text)?,
            labels: at.labels("labels")?,
            no_cache: at.one("no_cache", At::yes)?.unwrap_or(false),
            pull: at.one("pull", At::yes)?.unwrap_or(false),
            platform: Some(platforms.join(",")).filter(|p| !p.is_empty()),
            tags: at.one("tags", At::texts)?.unwrap_or_default(),
            ..Default::default()
        })
    }

    fn networks(&mut self, service: &str, at: &At) -> Result<(BTreeMap<String, Joined>, Option<String>)> {
        if let Some(mode) = at.get("network_mode") {
            if at.get("networks").is_some() {
                return Err(mode.wrong("não dá para usar junto com networks"));
            }
            return match mode.text()?.as_str() {
                text if matches!(text, "host" | "none" | "bridge") || text.starts_with("service:") || text.starts_with("container:") => Ok((BTreeMap::new(), Some(text.into()))),
                other => Err(mode.wrong(format!("'{other}' não existe; use host, none, bridge, service:<nome> ou networks"))),
            };
        }
        let own = || Joined { aliases: vec![service.to_string()], ..Joined::default() };
        let mut out = BTreeMap::new();
        for (name, network) in at.get("networks").iter().map(At::map).collect::<Result<Vec<_>>>()?.into_iter().flatten() {
            let mut joined = own();
            if !network.value.is_null() {
                let later = ["link_local_ips", "driver_opts", "gw_priority", "interface_name"];
                network.only(&["aliases", "priority", "ipv4_address", "ipv6_address", "mac_address"], &later, &mut self.warnings)?;
                joined.aliases.extend(network.one("aliases", At::texts)?.unwrap_or_default());
                let part = |name: &str| network.one(name, At::text);
                let (ip, ip6, mac) = (part("ipv4_address")?, part("ipv6_address")?, part("mac_address")?);
                joined.fixed = Fixed::read(ip.as_deref(), ip6.as_deref(), mac.as_deref()).map_err(|e| network.wrong(e))?;
            }
            out.insert(name.clone(), joined);
        }
        if out.is_empty() {
            out.insert("default".into(), own());
        }
        // O endereço físico do serviço vale para a primeira rede.
        if let (Some(mac), Some(first)) = (at.get("mac_address"), out.values_mut().next()) {
            first.fixed.mac = Fixed::read(None, None, Some(&mac.text()?)).map_err(|e| mac.wrong(e))?.mac;
        }
        Ok((out, None))
    }

    fn env(&self, at: &At) -> Result<BTreeMap<String, String>> {
        let mut out = BTreeMap::new();
        for file in at.get("env_file").iter().map(At::list).collect::<Result<Vec<_>>>()?.into_iter().flatten() {
            let (path, required) = match file.value.is_object() {
                true => (file.one("path", At::text)?.ok_or_else(|| file.wrong("falta path:"))?, file.one("required", At::yes)?.unwrap_or(true)),
                false => (file.text()?, true),
            };
            let path = local(&path, self.dir);
            if !required && !path.exists() {
                continue;
            }
            let text = std::fs::read_to_string(&path).map_err(|e| file.wrong(format!("não deu para ler {}: {e}", path.display())))?;
            let pairs = dotenv(&text, self.vars).with_context(|| path.display().to_string())?;
            out.extend(pairs.into_iter().filter_map(|(k, v)| Some((k, v?))));
        }
        for (name, value) in at.get("environment").iter().map(At::map).collect::<Result<Vec<_>>>()?.into_iter().flatten() {
            if !value.value.is_null() {
                out.insert(name.clone(), value.text()?);
            } else if let Some(outer) = self.vars.get(name) {
                out.insert(name.clone(), outer);
            }
        }
        Ok(out)
    }

    fn mounts(&mut self, at: &At) -> Result<(Vec<Mount>, Vec<InnerFile>, Vec<SecretUse>)> {
        let (mut out, mut inner, mut kept): (Vec<Mount>, Vec<InnerFile>, Vec<SecretUse>) = Default::default();
        for item in at.get("volumes").iter().map(At::list).collect::<Result<Vec<_>>>()?.into_iter().flatten() {
            out.push(if item.value.is_object() { self.long_mount(&item)? } else { self.short_mount(&item)? });
        }
        for item in at.one("tmpfs", At::some_texts)?.into_iter().flatten() {
            out.push(parse::tmpfs(&item).with_context(|| format!("{}.tmpfs", at.path))?);
        }
        for (kind, known, base) in [("secrets", &self.secrets, "/run/secrets/"), ("configs", &self.configs, "/")] {
            for item in at.get(kind).iter().map(At::list).collect::<Result<Vec<_>>>()?.into_iter().flatten() {
                let name = if item.value.is_object() { item.one("source", At::text)? } else { Some(item.text()?) };
                let name = name.ok_or_else(|| item.wrong("falta source:"))?;
                let given = known.get(&name).ok_or_else(|| item.wrong(format!("{name} não está em {kind}: no fim do arquivo")))?;
                let target = item.one("target", At::text)?.unwrap_or_else(|| name.clone());
                let target = if target.starts_with('/') { target } else { format!("{base}{target}") };
                let target = clean_container_path(&target).ok_or_else(|| item.wrong("destino inválido"))?;
                let number = |name: &str| item.one(name, At::number::<u64>).map(Option::unwrap_or_default);
                // `0440` chega aqui como 440, mas é escrito em base 8.
                let mode = || item.one("mode", |m| {
                    let text = m.text()?;
                    let octal = text.chars().all(|c| ('0'..='7').contains(&c));
                    u32::from_str_radix(&text, if octal { 8 } else { 10 }).map_err(|_| m.wrong(format!("'{text}' não é uma permissão")))
                }).map(|m| m.unwrap_or(0o444));
                match given {
                    Given::Kept(known) => {
                        kept.push(SecretUse { uid: number("uid")? as u32, gid: number("gid")? as u32, mode: mode()?, ..SecretUse::new(known).at(&target).map_err(|e| item.wrong(e))? });
                    }
                    Given::File(path) if !path.is_file() => return Err(item.wrong(format!("o arquivo {} não existe", path.display()))),
                    Given::File(path) => out.push(Mount { source: Source::Path(path.to_string_lossy().into()), target, read_only: true }),
                    Given::Text(text) => {
                        inner.push(InnerFile { target, text: text.clone(), owner: (number("uid")?, number("gid")?), mode: mode()? });
                    }
                    Given::Bad(why) => return Err(item.wrong(format!("{name}: {why}"))),
                }
            }
        }
        for (i, mount) in out.iter().enumerate() {
            if out[..i].iter().any(|m| m.target == mount.target) {
                bail!("{}.volumes: o destino {} está montado mais de uma vez", at.path, mount.target);
            }
        }
        Ok((out, inner, kept))
    }

    fn short_mount(&self, at: &At) -> Result<Mount> {
        let mut mount = parse::volume(&at.text()?).with_context(|| at.path.clone())?;
        if let Source::Path(path) = &mount.source {
            let path = local(path, self.dir);
            // Nesta escrita, a pasta que falta é criada na hora de subir.
            mount.source = Source::Path(path.to_string_lossy().into());
        }
        Ok(mount)
    }

    fn long_mount(&mut self, at: &At) -> Result<Mount> {
        at.only(&["type", "source", "target", "read_only", "bind", "volume", "tmpfs", "consistency"], &[], &mut self.warnings)?;
        let target = at.one("target", At::text)?.and_then(|t| clean_container_path(&t)).ok_or_else(|| at.wrong("falta um target: que comece com /"))?;
        let source = at.one("source", At::text)?;
        let source = match at.one("type", At::text)?.as_deref() {
            Some("bind") => {
                let path = local(&source.ok_or_else(|| at.wrong("falta source:"))?, self.dir);
                let create = at.get("bind").and_then(|b| b.get("create_host_path")).map(|c| c.yes()).transpose()?.unwrap_or(true);
                if !create && !path.exists() {
                    return Err(at.wrong(format!("{} não existe", path.display())));
                }
                Source::Path(path.to_string_lossy().into())
            }
            Some("volume") => {
                if at.get("volume").is_some_and(|v| v.get("subpath").is_some()) {
                    return Err(at.wrong("subpath ainda não funciona"));
                }
                Source::Volume(source)
            }
            Some("tmpfs") => {
                let option = |name: &str| at.get("tmpfs").and_then(|t| t.get(name));
                Source::Memory(memory_options(option("size").map(|s| s.size()).transpose()?, option("mode").map(|m| m.number()).transpose()?))
            }
            Some(other) => return Err(at.wrong(format!("type: {other} ainda não funciona; use bind, volume ou tmpfs"))),
            None => return Err(at.wrong("falta type:")),
        };
        Ok(Mount { source, target, read_only: at.one("read_only", At::yes)?.unwrap_or(false) })
    }
}

fn pull_policy(at: &At) -> Result<Pull> {
    Ok(match at.text()?.as_str() {
        "missing" | "if_not_present" => Pull::With(PullPolicy::Missing),
        "always" => Pull::With(PullPolicy::Always),
        "never" => Pull::With(PullPolicy::Never),
        "build" => Pull::Build,
        other => return Err(at.wrong(format!("'{other}' não existe; use missing, always, never ou build"))),
    })
}

fn restart(at: &At) -> Result<Option<String>> {
    let Some(policy) = at.get("restart") else {
        let Some(policy) = at.get("deploy").and_then(|d| d.get("restart_policy")) else { return Ok(None) };
        let attempts = policy.one("max_attempts", At::number::<u32>)?;
        return Ok(Some(match policy.one("condition", At::text)?.as_deref() {
            Some("none") => "no".into(),
            Some("on-failure") => attempts.map_or("on-failure".into(), |n| format!("on-failure:{n}")),
            _ => "always".into(),
        }));
    };
    // `restart: no` sem aspas pode chegar como falso.
    let text = if policy.value == &Value::Bool(false) { "no".to_string() } else { policy.text()? };
    if !valid_restart(&text) {
        return Err(policy.wrong(format!("'{text}' não existe; use no, on-failure[:N], always ou unless-stopped")));
    }
    Ok(Some(text))
}

fn depends_on(at: &At) -> Result<BTreeMap<String, Dependency>> {
    at.map()?
        .map(|(name, d)| {
            let condition = match d.one("condition", At::text)?.as_deref() {
                None | Some("service_started") => Condition::Started,
                Some("service_healthy") => Condition::Healthy,
                Some("service_completed_successfully") => Condition::Finished,
                Some(other) => return Err(d.wrong(format!("a condição {other} não existe"))),
            };
            let flag = |name: &str, default: bool| Ok::<_, anyhow::Error>(d.one(name, At::yes)?.unwrap_or(default));
            Ok((name.clone(), Dependency { condition, restart: flag("restart", false)?, required: flag("required", true)? }))
        })
        .collect()
}

fn extra_hosts(at: &At) -> Result<Vec<String>> {
    let pairs: Vec<(String, String)> = match at.value {
        Value::Object(_) => at.map()?.map(|(k, v)| Ok((k.clone(), v.text()?))).collect::<Result<_>>()?,
        _ => {
            let split = |t: String| t.split_once(['=', ':']).map(|(a, b)| (a.to_string(), b.to_string())).ok_or_else(|| at.wrong(format!("'{t}' precisa ser nome=endereço")));
            at.texts()?.into_iter().map(split).collect::<Result<_>>()?
        }
    };
    pairs
        .into_iter()
        .map(|(name, ip)| match ip == "host-gateway" || ip.parse::<std::net::IpAddr>().is_ok() {
            true if !name.contains(char::is_whitespace) => Ok(format!("{name}:{ip}")),
            _ => Err(at.wrong(format!("{name}: '{ip}' não é um endereço"))),
        })
        .collect()
}

fn health(at: &At, warnings: &mut Vec<String>) -> Result<HealthOptions> {
    at.only(&["test", "interval", "timeout", "start_period", "start_interval", "retries", "disable"], &[], warnings)?;
    let test = match at.get("test") {
        Some(t) if t.value.is_array() => {
            let test = t.texts()?;
            match test.first().map(String::as_str) {
                Some("NONE") if test.len() == 1 => {}
                Some("CMD" | "CMD-SHELL") if test.len() > 1 => {}
                _ => return Err(t.wrong("a lista começa com CMD, CMD-SHELL ou NONE")),
            }
            Some(test)
        }
        Some(t) => Some(vec!["CMD-SHELL".into(), t.text()?]),
        None => None,
    };
    let off = at.one("disable", At::yes)?.unwrap_or(false);
    Ok(HealthOptions {
        test: if off { Some(vec!["NONE".into()]) } else { test },
        interval: at.one("interval", At::time)?.filter(|t| !t.is_zero()),
        timeout: at.one("timeout", At::time)?.filter(|t| !t.is_zero()),
        start_period: at.one("start_period", At::time)?,
        retries: at.one("retries", At::number)?,
    })
}

fn ports(at: &At) -> Result<Vec<Port>> {
    let mut out = Vec::new();
    for item in at.list()? {
        if item.value.is_object() {
            let text = |name: &str| item.one(name, At::text);
            let target = text("target")?.ok_or_else(|| item.wrong("falta target:"))?;
            let ip = text("host_ip")?.map_or(String::new(), |ip| format!("{ip}:"));
            let published = text("published")?.map_or(String::new(), |p| format!("{p}:"));
            let ip = if published.is_empty() && !ip.is_empty() { format!("{ip}:") } else { ip };
            let protocol = text("protocol")?.unwrap_or_else(|| "tcp".into());
            out.extend(port(&format!("{ip}{published}{target}/{protocol}")).map_err(|e| item.wrong(e))?);
        } else {
            out.extend(port(&item.text()?).map_err(|e| item.wrong(e))?);
        }
    }
    Ok(out)
}

/// `80`, `8080:80`, `127.0.0.1::80`, `3000-3005:3000-3005`, `8000-8010:80`.
pub(crate) fn port(text: &str) -> Result<Vec<Port>> {
    let (rest, protocol) = text.rsplit_once('/').unwrap_or((text, "tcp"));
    let (ip, host, container) = match rest.rsplitn(3, ':').collect::<Vec<_>>()[..] {
        [container] => ("0.0.0.0", "", container),
        [container, host] => ("0.0.0.0", host, container),
        [container, host, ip] => (ip, host, container),
        _ => bail!("porta inválida: {text}"),
    };
    let range = |text: &str| -> Result<(u16, u16)> {
        let (first, last) = text.split_once('-').unwrap_or((text, text));
        let number = |n: &str| n.parse::<u16>().ok().filter(|n| *n > 0).ok_or_else(|| anyhow!("porta inválida: {text} (use algo como 8080:80)"));
        let (first, last) = (number(first)?, number(last)?);
        if first > last {
            bail!("porta inválida: {text} está de trás para a frente");
        }
        Ok((first, last))
    };
    let (first, last) = range(container)?;
    let outside = if host.is_empty() { None } else { Some(range(host)?) };
    let count = last - first;
    if outside.is_some_and(|(a, b)| b - a != count && count != 0) {
        bail!("as duas faixas de {text} precisam ter o mesmo tamanho");
    }
    (0..=count)
        .map(|i| {
            let (host, last) = match outside {
                None => (0, 0),
                Some((a, b)) if count == 0 => (a, b),
                Some((a, _)) => (a + i, a + i),
            };
            // O resto da conferência é a mesma do `run -p`.
            let mut spec = parse::port(&format!("{ip}:{}:{}/{protocol}", host.max(1), first + i))?;
            spec.host_port = host;
            Ok(Port { spec, last })
        })
        .collect()
}

/// O que não muda o contêiner fica de fora.
fn hash(at: &At, service: &Service) -> String {
    let mut fields: Map<String, Value> = at.value.as_object().cloned().unwrap_or_default();
    for name in ["build", "depends_on", "scale", "profiles", "pull_policy", "deploy", "env_file", "environment", "develop", "links", "attach", "include"] {
        fields.remove(name);
    }
    let whole = format!(
        "{} {:?} {:?} {:?} {:?} {:?} {:?}{}",
        Value::Object(fields),
        service.env,
        service.mounts,
        service.memory,
        service.cpus,
        service.pids_limit,
        service.restart,
        // Só aparece quando há: os projetos de antes não mudam de resumo.
        if service.inner_files.is_empty() { String::new() } else { format!(" {:?}", service.inner_files) },
    );
    hex::encode(Sha256::digest(whole))
}

#[cfg(test)]
mod tests {
    use super::super::{file, yaml};
    use super::*;

    fn read(text: &str) -> Result<Project> {
        let dir = std::env::temp_dir().join(format!("RD Projeto_{}", rd_core::store::random_hex(4)));
        std::fs::create_dir_all(&dir)?;
        let path = dir.join("compose.yaml");
        std::fs::write(&path, text)?;
        std::fs::write(dir.join("x.env"), "A=arquivo\nB=arquivo\n")?;
        let vars = Vars::default();
        let done = file::load(&[path.clone()], &dir, &vars).and_then(|f| Project::read(&f, None, &dir, &[path], &vars));
        std::fs::remove_dir_all(&dir)?;
        done
    }

    fn one(service: &str) -> Result<Service> {
        let body: String = service.lines().map(|l| format!("    {l}\n")).collect();
        let mut project = read(&format!("services:\n  web:\n    image: i\n{body}volumes: {{dados: }}\nnetworks: {{r: }}\n"))?;
        Ok(project.services.remove("web").unwrap())
    }

    #[test]
    fn a_whole_project() {
        let p = read(
            "services:\n  web:\n    build: ./site\n    ports: ['8080:80', 443]\n    depends_on: {db: {condition: service_healthy}}\n    networks: {frente: {aliases: [www]}, default: }\n    env_file: x.env\n    environment: {B: 1, C: }\n  db:\n    image: postgres:17\n    volumes: ['dados:/var/lib', './x:/x:ro', '/so']\n    healthcheck: {test: pg_isready, interval: 1m30s, retries: 5}\n    profiles: [banco]\nvolumes: {dados: }\nnetworks:\n  frente: {name: outro, external: true}\n",
        )
        .unwrap();
        assert!(p.name.starts_with("rdprojeto_"), "{}", p.name);
        let (web, db) = (&p.services["web"], &p.services["db"]);
        assert_eq!(web.image, format!("{}-web", p.name));
        assert!(web.build.as_ref().unwrap().context.ends_with("site"));
        assert_eq!(web.env, BTreeMap::from([("A".into(), "arquivo".into()), ("B".into(), "1".into())]));
        assert_eq!(web.networks["frente"].aliases, ["web", "www"]);
        assert_eq!((web.ports[0].spec.host_port, web.ports[1].spec.host_port, web.ports[1].spec.container_port), (8080, 0, 443));
        assert_eq!(db.health.test.as_ref().unwrap(), &["CMD-SHELL", "pg_isready"]);
        assert_eq!(db.health.interval, Some(Duration::from_secs(90)));
        assert_eq!(p.volumes["dados"].name, format!("{}_dados", p.name));
        assert!(p.networks["frente"].external && p.networks["frente"].name == "outro" && p.networks["default"].name.ends_with("_default"));
        assert_eq!(p.choose(&[], &[]).unwrap(), ["web"]);
        assert_eq!(p.choose(&[], &["banco".into()]).unwrap().len(), 2);
        let all = p.with_dependencies(&["web".into()]).unwrap();
        assert_eq!(p.order(&all).unwrap().iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["db", "web"]);
    }

    #[test]
    fn says_what_is_wrong() {
        for (text, want) in [
            ("services: {a: {image: x, port: [1]}}", "'port' não existe"),
            ("services: {a: {}}", "image"),
            ("services: {a: {image: x, depends_on: [b]}}", "b não existe"),
            ("services: {a: {image: x, depends_on: [b]}, b: {image: x, depends_on: [a]}}", "círculo"),
            ("services: {a: {image: x, networks: [r]}}", "a rede r"),
            ("services: {a: {image: x, volumes: ['v:/v']}}", "o volume v"),
            ("services: {a: {image: x, volumes: ['/v', '/v']}}", "mais de uma vez"),
            ("services: {a: {image: x, ports: ['0:80']}}", "porta inválida"),
            ("services: {a: {image: x, ports: ['1-3:1-2']}}", "mesmo tamanho"),
            ("services: {a: {image: x, restart: sempre}}", "sempre"),
            ("services: {a: {image: x, environment: {A: [1]}}}", "services.a.environment.A"),
            ("services: {a: {image: x, scale: 2, container_name: b}}", "container_name"),
            ("services: {a: {image: x, network_mode: 'service:b'}}", "b não existe"),
            ("services: {a: {image: x, network_mode: voar}}", "'voar' não existe"),
            ("services: {a: {image: x, cap_add: [VOAR]}}", "VOAR"),
            ("services: {a: {image: x, devices: ['sda']}}", "services.a.devices[0]"),
            ("services: {}", "nenhum serviço"),
            ("nada: 1", "'nada' não existe"),
            ("a: b: c", "YAML"),
        ] {
            let error = format!("{:#}", read(text).err().unwrap_or_else(|| panic!("passou: {text}")));
            assert!(error.contains(want), "{text}: {error}");
        }
        let p = read("services: {a: {image: x, gpus: all, isolation: null, oom_kill_disable: false, x-meu: 1}}").unwrap();
        assert_eq!(p.warnings.len(), 1, "{:?}", p.warnings);
    }

    #[test]
    fn port_forms() {
        let show = |t: &str| port(t).map(|l| l.iter().map(|p| format!("{}:{}-{}:{}/{}", p.spec.host_ip, p.spec.host_port, p.last, p.spec.container_port, p.spec.protocol)).collect::<Vec<_>>());
        assert_eq!(show("127.0.0.1::80").unwrap(), ["127.0.0.1:0-0:80/tcp"]);
        assert_eq!(show("81-82:91-92/udp").unwrap(), ["0.0.0.0:81-81:91/udp", "0.0.0.0:82-82:92/udp"]);
        assert_eq!(show("8000-8010:80").unwrap(), ["0.0.0.0:8000-8010:80/tcp"]);
        let long = one("ports:\n  - {target: 80, published: '8080', host_ip: 127.0.0.1}\n  - {target: 53, protocol: udp}").unwrap();
        assert_eq!((long.ports[0].spec.short(), long.ports[1].spec.host_port), ("127.0.0.1:8080->80/tcp".into(), 0));
    }

    #[test]
    fn service_fields() {
        let s = one("command: echo 'a b'\nentrypoint: []\nstop_grace_period: 1m\nmem_limit: 64m\ndeploy: {replicas: 3, resources: {limits: {cpus: '0.5'}}}\nextra_hosts: ['h=1.2.3.4', 'g:host-gateway']\ntmpfs: /t:size=1m\nvolumes:\n  - {type: volume, source: dados, target: /d, read_only: true}\nrestart: \"no\"").unwrap();
        assert_eq!((s.command.unwrap(), s.entrypoint.unwrap().len()), (vec!["echo".to_string(), "a b".into()], 0));
        assert_eq!((s.stop_timeout, s.memory, s.scale, s.cpus), (Some(60), Some(64 << 20), 3, Some(0.5)));
        assert_eq!(s.extra_hosts, ["h:1.2.3.4", "g:host-gateway"]);
        assert_eq!(s.mounts[0], Mount { source: Source::Volume(Some("dados".into())), target: "/d".into(), read_only: true });
        assert_eq!(s.mounts[1].source, Source::Memory("mode=1777,size=1048576".into()));
        assert_eq!(s.restart.as_deref(), Some("no"));
    }

    #[test]
    fn what_came_later() {
        let p = read("services:\n  a:\n    image: x\n    links: ['b:bd']\n    volumes_from: ['b:ro']\n    cpu_quota: 50000\n    userns_mode: host\n    logging: {driver: json-file, options: {max-size: 1m, max-file: '3'}}\n    post_start: [{command: echo oi, user: root}]\n    secrets: [{source: s, mode: 0400}]\n    configs: [{source: c, target: /etc/c}]\n    develop: {watch: [{action: sync, path: ., target: /app, ignore: [n/]}]}\n  b: {image: x, attach: false}\nsecrets: {s: {environment: PATH}}\nconfigs: {c: {content: 'a: 1'}}\n").unwrap();
        assert!(p.warnings.is_empty(), "{:?}", p.warnings);
        let (a, b) = (&p.services["a"], &p.services["b"]);
        assert_eq!(b.networks["default"].aliases, ["b", "bd"]);
        assert!(a.depends_on.contains_key("b") && a.attach && !b.attach);
        assert_eq!((a.cpus, a.extra.log_size, a.extra.log_files), (Some(0.5), Some(1 << 20), Some(3)));
        assert_eq!(a.hooks[POST_START][0].command, ["echo", "oi"]);
        assert_eq!((a.inner_files[0].mode, a.inner_files[1].target.as_str(), a.inner_files[1].text.as_str()), (0o400, "/etc/c", "a: 1"));
        assert_eq!((a.watch[0].target.as_deref(), &a.watch[0].after), (Some("/app"), &After::Nothing));
        for (text, want) in [
            ("services: {a: {image: x, develop: {watch: [{action: rebuild, path: .}]}}}", "precisa de um build"),
            ("services: {a: {image: x, configs: [s]}}\nconfigs: {s: {external: true}}", "só funciona em secrets"),
            ("services: {a: {image: x, secrets: [s]}}\nsecrets: {s: {environment: NAO_EXISTE_9}}", "não tem valor"),
        ] {
            let error = format!("{:#}", read(text).err().unwrap_or_else(|| panic!("passou: {text}")));
            assert!(error.contains(want), "{text}: {error}");
        }
    }

    #[test]
    fn fine_tuning() {
        let e = one("privileged: true\nread_only: true\ncap_add: [NET_ADMIN]\ndevices: ['/dev/fuse:/dev/x:rw', {source: /dev/null, permissions: r}]\nulimits: {nofile: {soft: 1, hard: 2}, nproc: 9}\nsysctls: {net.core.somaxconn: 5}\nshm_size: 1m\ndns: 1.1.1.1\nipc: 'container:b'\nsecurity_opt: ['no-new-privileges:true']\nmemswap_limit: -1").unwrap().extra;
        assert!(e.privileged && e.read_only && e.no_new_privileges);
        assert_eq!((e.devices[0].container.as_str(), e.devices[1].access.as_str()), ("/dev/x", "r"));
        assert_eq!((e.ulimits.len(), e.sysctls["net.core.somaxconn"].as_str(), e.shm_size, e.memory_swap), (2, "5", Some(1 << 20), Some(-1)));
        assert_eq!((e.dns[0].as_str(), e.ipc_mode.as_deref()), ("1.1.1.1", Some("container:b")));
    }

    #[test]
    fn the_hash_follows_what_matters() {
        let hash = |t: &str| one(t).unwrap().hash;
        let base = hash("environment: [A=1]");
        assert_eq!(base, hash("environment: {A: 1}\nscale: 2\nprofiles: [x]"));
        assert_ne!(base, hash("environment: {A: 2}"));
        assert_ne!(base, hash("environment: [A=1]\ntty: true"));
        assert!(yaml::write(&Value::Null).contains('~'));
    }
}
