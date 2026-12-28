//! Subir: deixa no ar o que o arquivo pede, mexendo só no que mudou.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::net::{TcpListener, UdpSocket};
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use rd_engine::container::{ContainerRecord, CreateOptions, Health, MountSpec, PortSpec, Status};
use rd_engine::network::NewNetwork;
use rd_engine::engine::create_options_from_image;
use rd_engine::{build, Engine, PullPolicy, ResolvedImage, PROJECT, SERVICE};

use super::model::{Condition, Port, Project, Pull, Service, POST_START};
use super::{before_stop, containers, label, run_hooks, number_of, service_of, Say, Tell, DEPENDS, FILES, FOLDER, HASH, HOOKS, NETWORK, NUMBER, ONE_OFF, VOLUME};
use crate::parse::Source;

#[derive(Default)]
pub struct UpOptions {
    pub services: Vec<String>,
    pub profiles: Vec<String>,
    pub scale: BTreeMap<String, u32>,
    pub build: bool,
    pub no_build: bool,
    pub pull: Option<PullPolicy>,
    pub force_recreate: bool,
    pub no_recreate: bool,
    pub no_deps: bool,
    pub remove_orphans: bool,
    /// Só cria, sem ligar.
    pub no_start: bool,
    /// Espera todos ficarem prontos, e não só os que outros esperam.
    pub wait: bool,
    pub wait_limit: Option<Duration>,
    pub timeout: Option<u64>,
}

struct Up<'a> {
    engine: &'a Engine,
    project: &'a Project,
    tell: Tell<'a>,
}

/// Sobe e devolve os contêineres dos serviços pedidos.
pub fn up(engine: &Engine, project: &Project, o: &UpOptions, tell: Tell) -> Result<Vec<ContainerRecord>> {
    rd_engine::runtime::ensure_supported()?;
    let chosen = project.choose(&o.services, &o.profiles)?;
    if chosen.is_empty() {
        bail!("todos os serviços dependem de um perfil; escolha um com --profile");
    }
    let wanted = if o.no_deps { chosen.iter().cloned().collect() } else { project.with_dependencies(&chosen)? };
    let services = project.order(&wanted)?;
    if let Some(name) = o.scale.keys().find(|n| !wanted.contains(*n)) {
        bail!("--scale {name}: esse serviço não está entre os que vão subir");
    }

    let mut up = Up { engine, project, tell };
    project.warnings.iter().for_each(|w| (up.tell)(Say::Warning(w.clone())));
    up.orphans(o)?;
    let mut images = BTreeMap::new();
    for service in &services {
        images.insert(&service.name, up.image(service, o)?);
    }
    up.networks(&services)?;
    up.volumes(&services)?;

    let mut changed = HashSet::new();
    for service in services {
        if !o.no_start {
            up.wait_dependencies(service, &wanted, o.wait_limit)?;
        }
        let scale = o.scale.get(&service.name).copied().unwrap_or(service.scale);
        if up.service(service, &images[&service.name], scale, &changed, o)? {
            changed.insert(service.name.clone());
        }
    }
    let list = up.on_air(&chosen)?;
    if o.wait {
        list.iter().try_for_each(|c| up.wait_for(c, if c.config.healthcheck.is_some() { Condition::Healthy } else { Condition::Started }, o.wait_limit))?;
    }
    up.on_air(&chosen)
}

pub fn build_all(engine: &Engine, project: &Project, names: &[String], profiles: &[String], no_cache: bool, pull: bool, tell: Tell) -> Result<()> {
    let mut up = Up { engine, project, tell };
    let mut any = false;
    for name in project.choose(names, profiles)? {
        let service = project.service(&name)?;
        if service.build.is_some() {
            any = true;
            up.build(service, no_cache, pull)?;
        } else if !names.is_empty() {
            bail!("o serviço {name} não tem build: no arquivo");
        }
    }
    if !any {
        (up.tell)(Say::Warning("nenhum serviço tem build: no arquivo".into()));
    }
    Ok(())
}

pub fn pull_all(engine: &Engine, project: &Project, names: &[String], profiles: &[String], tell: Tell) -> Result<()> {
    let mut seen = BTreeSet::new();
    for name in project.choose(names, profiles)? {
        let service = project.service(&name)?;
        if service.build.is_some() || !seen.insert(&service.image) {
            continue;
        }
        tell(Say::Doing(format!("baixando {}", service.image)));
        engine.ensure_image(&service.image, service.platform.as_deref(), PullPolicy::Always, Some(&mut |e| tell(Say::Download(e))))?;
        tell(Say::Done(format!("imagem {} pronta", service.image)));
    }
    Ok(())
}

/// Um contêiner avulso de um serviço, sem as portas dele, para rodar um
/// comando. As dependências sobem antes.
pub fn one_off(engine: &Engine, project: &Project, name: &str, deps: bool, change: impl FnOnce(&mut CreateOptions), tell: Tell) -> Result<ContainerRecord> {
    let service = project.service(name)?;
    let needed: Vec<String> = service.depends_on.keys().filter(|d| project.services.contains_key(*d)).cloned().collect();
    if deps && !needed.is_empty() {
        up(engine, project, &UpOptions { services: needed.clone(), ..Default::default() }, tell)?;
    }
    let mut up = Up { engine, project, tell };
    let image = up.image(service, &UpOptions::default())?;
    up.networks(&[service])?;
    up.volumes(&[service])?;
    if deps {
        up.wait_dependencies(service, &needed.into_iter().collect(), None)?;
    }
    let mut options = up.options(service, &image, 0, Vec::new())?;
    options.name = Some(format!("{}-{name}-run-{}", project.name, rd_core::store::random_hex(6)));
    options.ports.clear();
    // Os vizinhos não devem confundir este com o serviço de verdade.
    options.aliases.clear();
    options.labels.insert(ONE_OFF.into(), "True".into());
    change(&mut options);
    let rec = engine.create_container(options)?;
    write_files(engine, service, &rec)?;
    Ok(rec)
}

impl Up<'_> {
    fn done(&mut self, text: String) {
        (self.tell)(Say::Done(text));
    }

    fn on_air(&self, services: &[String]) -> Result<Vec<ContainerRecord>> {
        let mut list = containers(self.engine, &self.project.name, &[])?;
        list.retain(|c| label(c, ONE_OFF) != "True" && services.iter().any(|s| s == service_of(c)));
        Ok(list)
    }

    /// Contêineres de serviços que saíram do arquivo.
    fn orphans(&mut self, o: &UpOptions) -> Result<()> {
        let mut list = containers(self.engine, &self.project.name, &[])?;
        list.retain(|c| label(c, ONE_OFF) != "True" && !self.project.services.contains_key(service_of(c)));
        for c in list {
            if o.remove_orphans {
                self.engine.stop_container(&c.config.id, o.timeout)?;
                self.engine.remove_container(&c.config.id, true, false)?;
                self.done(format!("{} removido, porque saiu do arquivo", c.config.name));
            } else {
                (self.tell)(Say::Warning(format!("{} não está mais no arquivo; use --remove-orphans para remover", c.config.name)));
            }
        }
        Ok(())
    }

    fn image(&mut self, service: &Service, o: &UpOptions) -> Result<ResolvedImage> {
        let policy = match (&o.pull, &service.pull) {
            (Some(policy), _) | (None, Pull::With(policy)) => *policy,
            (None, Pull::Build) => PullPolicy::Never,
        };
        let platform = service.platform.as_deref();
        if service.build.is_some() {
            let here = self.engine.ensure_image(&service.image, platform, PullPolicy::Never, None);
            if o.no_build {
                return here.with_context(|| format!("o serviço {} precisa ser construído", service.name));
            }
            if let (Ok(image), false) = (here, o.build || service.pull == Pull::Build) {
                return Ok(image);
            }
            self.build(service, false, false)?;
            return Ok(self.engine.ensure_image(&service.image, platform, PullPolicy::Never, None)?);
        }
        let tell = &mut *self.tell;
        let image = self.engine.ensure_image(&service.image, platform, policy, Some(&mut |e| tell(Say::Download(e))));
        image.with_context(|| format!("imagem do serviço {}", service.name))
    }

    fn build(&mut self, service: &Service, no_cache: bool, pull: bool) -> Result<()> {
        let Some(options) = &service.build else { return Ok(()) };
        let mut options = options.clone();
        options.no_cache |= no_cache;
        options.pull |= pull;
        options.platform = options.platform.or_else(|| service.platform.clone());
        (self.tell)(Say::Doing(format!("construindo {}", service.name)));
        let tell = &mut *self.tell;
        build::build(self.engine, &options, &mut |e| tell(Say::Build(e))).with_context(|| format!("construir o serviço {}", service.name))?;
        self.done(format!("imagem {} construída", service.image));
        Ok(())
    }

    fn labels(&self, kind: &str, key: &str, own: &BTreeMap<String, String>) -> BTreeMap<String, String> {
        let mut labels = own.clone();
        labels.extend([(PROJECT.to_string(), self.project.name.clone()), (kind.to_string(), key.to_string())]);
        labels
    }

    fn networks(&mut self, services: &[&Service]) -> Result<()> {
        let used: BTreeSet<&String> = services.iter().flat_map(|s| s.networks.keys()).collect();
        for key in used {
            let network = &self.project.networks[key];
            if self.engine.get_network(&network.name).is_ok() {
                continue;
            }
            if network.external {
                bail!("a rede {} não existe; ela está como external, então precisa ser criada antes", network.name);
            }
            self.engine.create_network(&network.name, NewNetwork { labels: self.labels(NETWORK, key, &network.labels), ..network.network.clone() })?;
            self.done(format!("rede {} criada", network.name));
        }
        Ok(())
    }

    fn volumes(&mut self, services: &[&Service]) -> Result<()> {
        let named = |s: &&Service| s.mounts.iter().filter_map(|m| if let Source::Volume(Some(name)) = &m.source { Some(name.clone()) } else { None }).collect::<Vec<_>>();
        let used: BTreeSet<String> = services.iter().flat_map(named).collect();
        for key in used {
            let volume = &self.project.volumes[&key];
            if self.engine.get_volume(&volume.name).is_ok() {
                continue;
            }
            if volume.external {
                bail!("o volume {} não existe; ele está como external, então precisa ser criado antes", volume.name);
            }
            self.engine.ensure_labeled_volume(Some(&volume.name), false, self.labels(VOLUME, &key, &volume.labels))?;
            self.done(format!("volume {} criado", volume.name));
        }
        Ok(())
    }

    fn wait_dependencies(&mut self, service: &Service, wanted: &BTreeSet<String>, limit: Option<Duration>) -> Result<()> {
        for (name, how) in service.depends_on.iter().filter(|(n, d)| wanted.contains(*n) && d.condition != Condition::Started) {
            for c in self.on_air(std::slice::from_ref(name))? {
                match self.wait_for(&c, how.condition, limit) {
                    Err(e) if how.required => return Err(e.context(format!("o serviço {} não subiu", service.name))),
                    Err(e) => (self.tell)(Say::Warning(format!("{e:#}"))),
                    Ok(()) => {}
                }
            }
        }
        Ok(())
    }

    fn wait_for(&mut self, c: &ContainerRecord, condition: Condition, limit: Option<Duration>) -> Result<()> {
        let name = &c.config.name;
        let see = format!("veja o motivo com: rustdock logs {name}");
        if condition == Condition::Healthy && c.config.healthcheck.is_none() {
            bail!("{name} não tem healthcheck, então não dá para saber quando fica pronto");
        }
        let started = Instant::now();
        let mut told = false;
        loop {
            let now = self.engine.get_container(&c.config.id)?;
            let (status, health) = (now.state.status, now.state.health);
            match condition {
                Condition::Started if status == Status::Running => return Ok(()),
                Condition::Healthy if health == Some(Health::Healthy) => {
                    if told {
                        self.done(format!("{name} pronto"));
                    }
                    return Ok(());
                }
                Condition::Healthy if health == Some(Health::Unhealthy) => bail!("{name} está com problema: a verificação de saúde falhou; {see}"),
                Condition::Finished if status == Status::Exited => match now.state.exit_code {
                    Some(0) => return Ok(()),
                    code => bail!("{name} terminou com erro {}; {see}", code.unwrap_or(1)),
                },
                Condition::Started | Condition::Healthy if status == Status::Exited => bail!("{name} parou; {see}"),
                _ => {}
            }
            if limit.is_some_and(|l| started.elapsed() > l) {
                bail!("{name} não ficou pronto a tempo; {see}");
            }
            if !told && started.elapsed() > Duration::from_millis(500) {
                told = true;
                (self.tell)(Say::Doing(format!("esperando {name}")));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Devolve `true` se algum contêiner foi criado de novo.
    fn service(&mut self, service: &Service, image: &ResolvedImage, scale: u32, changed: &HashSet<String>, o: &UpOptions) -> Result<bool> {
        let mut existing = self.on_air(std::slice::from_ref(&service.name))?;
        // Os de número mais alto saem primeiro.
        existing.sort_by_key(|c| std::cmp::Reverse(number_of(c)));
        while existing.len() > scale as usize {
            let c = existing.remove(0);
            before_stop(&c, self.tell);
            self.engine.stop_container(&c.config.id, o.timeout)?;
            self.engine.remove_container(&c.config.id, true, true)?;
            self.done(format!("{} removido", c.config.name));
        }
        let mut recreated = false;
        for c in existing.iter().rev() {
            let name = &c.config.name;
            let same = label(c, HASH) == service.hash && c.config.image_id == image.image_id && !self.is_orphan(service, c)?;
            if o.no_recreate || same && !o.force_recreate {
                let follows = service.depends_on.iter().any(|(d, how)| how.restart && changed.contains(d));
                if follows && c.state.status.is_active() {
                    self.engine.restart_container(&c.config.id, o.timeout)?;
                    self.done(format!("{name} reiniciado"));
                } else if !c.state.status.is_active() {
                    self.start(c, o)?;
                } else {
                    self.done(format!("{name} já está no ar"));
                }
                continue;
            }
            // Conferido e preparado antes de derrubar o que está funcionando.
            let kept = c.config.mounts.iter().filter(|m| m.kind == "volume" && self.engine.get_volume(&m.source).is_ok_and(|v| v.anonymous));
            let mut options = self.options(service, image, number_of(c), kept.cloned().collect())?;
            before_stop(c, self.tell);
            self.engine.stop_container(&c.config.id, o.timeout)?;
            self.engine.remove_container(&c.config.id, true, false)?;
            self.choose_ports(service, &mut options)?;
            self.create(service, options, "recriado", o)?;
            recreated = true;
        }
        let used: HashSet<u32> = existing.iter().map(number_of).collect();
        let missing = scale as usize - existing.len();
        for number in (1..).filter(|n| !used.contains(n)).take(missing) {
            let mut options = self.options(service, image, number, Vec::new())?;
            self.choose_ports(service, &mut options)?;
            self.create(service, options, "criado", o)?;
            recreated = true;
        }
        Ok(recreated)
    }

    fn create(&mut self, service: &Service, options: CreateOptions, how: &str, o: &UpOptions) -> Result<()> {
        let rec = self.engine.create_container(options)?;
        rec.state.warnings.iter().for_each(|w| (self.tell)(Say::Warning(w.clone())));
        write_files(self.engine, service, &rec)?;
        self.start(&rec, o)?;
        self.done(format!("{} {how}", rec.config.name));
        Ok(())
    }

    fn start(&mut self, c: &ContainerRecord, o: &UpOptions) -> Result<()> {
        if o.no_start {
            return Ok(());
        }
        let name = &c.config.name;
        self.engine.start_container(&c.config.id).with_context(|| format!("{name} não iniciou"))?;
        self.done(format!("{name} iniciado"));
        run_hooks(c, POST_START, self.tell)
    }

    /// `service:x` vira o contêiner que está no ar agora.
    fn shared(&self, mode: String) -> Result<String> {
        let Some(name) = mode.strip_prefix("service:") else { return Ok(mode) };
        let list = self.on_air(&[name.to_string()])?;
        let c = list.first().ok_or_else(|| anyhow!("o serviço {name} precisa estar no ar, porque outro divide partes com ele"))?;
        Ok(format!("container:{}", c.config.id))
    }

    /// Divide algo com um contêiner que já foi trocado por outro.
    fn is_orphan(&self, service: &Service, c: &ContainerRecord) -> Result<bool> {
        let x = &c.config.extra;
        for (wanted, now) in [(&service.network_mode, Some(&c.config.network)), (&service.extra.pid_mode, x.pid_mode.as_ref()), (&service.extra.ipc_mode, x.ipc_mode.as_ref())] {
            if let Some(mode) = wanted.as_ref().filter(|m| m.starts_with("service:")) {
                if Some(&self.shared(mode.clone())?) != now {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    fn options(&self, service: &Service, image: &ResolvedImage, number: u32, kept: Vec<MountSpec>) -> Result<CreateOptions> {
        let project = self.project;
        let mut mounts = Vec::new();
        for m in &service.mounts {
            let (kind, source) = match &m.source {
                Source::Memory(options) => ("tmpfs", options.clone()),
                Source::Volume(Some(key)) => ("volume", project.volumes[key].name.clone()),
                // O que ele já guardou continua com ele.
                Source::Volume(None) => match kept.iter().find(|k| k.target == m.target) {
                    Some(old) => ("volume", old.source.clone()),
                    // Com o nome do projeto, um `down -v` feito depois ainda o acha.
                    None => ("volume", self.engine.ensure_labeled_volume(None, true, self.labels(VOLUME, &m.target, &BTreeMap::new()))?.name),
                },
                Source::Path(path) if crate::parse::engine_socket(path)?.is_some() => ("bind", crate::parse::engine_socket(path)?.unwrap_or_default()),
                Source::Path(path) => {
                    if !Path::new(path).exists() {
                        std::fs::create_dir_all(path).with_context(|| format!("criar a pasta {path}"))?;
                    }
                    ("bind", path.clone())
                }
            };
            mounts.push(MountSpec { kind: kind.into(), source, target: m.target.clone(), read_only: m.read_only });
        }
        // Quem empresta é o contêiner que está no ar agora.
        for item in &service.volumes_from {
            let (key, access) = match item.strip_prefix("container:") {
                Some(rest) => rest.split_once(':').unwrap_or((rest, "rw")),
                None => item.split_once(':').unwrap_or((item, "rw")),
            };
            let key = if item.starts_with("container:") { key.to_string() } else { self.shared(format!("service:{key}"))?.replacen("container:", "", 1) };
            for m in crate::commands::create::borrow_volumes(self.engine, &[format!("{key}:{access}")], &service.mounts)? {
                if !mounts.iter().any(|x| x.target == m.target) {
                    mounts.push(m);
                }
            }
        }
        let forgotten: Vec<_> = kept.into_iter().filter(|k| !mounts.iter().any(|m| m.target == k.target)).collect();
        mounts.extend(forgotten);

        let mut networks = service.networks.keys().map(|k| project.networks[k].name.clone());
        let main = service.network_mode.clone().map(|m| self.shared(m)).transpose()?.or_else(|| networks.next());
        let depends: Vec<String> = service
            .depends_on
            .iter()
            .map(|(name, how)| {
                let condition = match how.condition {
                    Condition::Started => "service_started",
                    Condition::Healthy => "service_healthy",
                    Condition::Finished => "service_completed_successfully",
                };
                format!("{name}:{condition}:{}", how.restart)
            })
            .collect();
        let files: Vec<String> = project.files.iter().map(|f| f.display().to_string()).collect();
        let mut labels = service.labels.clone();
        labels.extend(
            [
                (PROJECT, project.name.clone()),
                (SERVICE, service.name.clone()),
                (NUMBER, number.to_string()),
                (ONE_OFF, "False".into()),
                (HASH, service.hash.clone()),
                (DEPENDS, depends.join(",")),
                (FILES, files.join(",")),
                (FOLDER, project.dir.display().to_string()),
            ]
            .map(|(k, v)| (k.to_string(), v)),
        );
        if !service.hooks.is_empty() {
            labels.insert(HOOKS.into(), serde_json::to_string(&service.hooks)?);
        }
        let mut extra = service.extra.clone();
        for mode in [&mut extra.pid_mode, &mut extra.ipc_mode] {
            *mode = mode.take().map(|m| self.shared(m)).transpose()?;
        }
        let aliases: BTreeSet<String> = service.networks.values().flat_map(|j| &j.aliases).cloned().collect();
        Ok(CreateOptions {
            name: Some(service.container_name.clone().unwrap_or_else(|| format!("{}-{}-{number}", project.name, service.name))),
            command: service.command.clone().unwrap_or_default(),
            entrypoint: service.entrypoint.clone(),
            env: service.env.iter().map(|(k, v)| format!("{k}={v}")).collect(),
            workdir: service.workdir.clone(),
            user: service.user.clone(),
            hostname: service.hostname.clone(),
            tty: service.tty,
            open_stdin: service.open_stdin,
            mounts,
            ports: service.ports.iter().map(|p| p.spec.clone()).collect(),
            network: main,
            extra_networks: networks.collect(),
            aliases: aliases.into_iter().collect(),
            fixed: service.networks.iter().map(|(k, j)| (project.networks[k].name.clone(), j.fixed.clone())).collect(),
            extra_hosts: service.extra_hosts.clone(),
            healthcheck: service.health.clone(),
            labels,
            memory: service.memory,
            cpus: service.cpus,
            pids_limit: service.pids_limit,
            restart: service.restart.clone(),
            stop_signal: service.stop_signal.clone(),
            stop_timeout: service.stop_timeout,
            extra,
            platform: service.platform.clone(),
            ..create_options_from_image(&service.image, image)
        })
    }

    /// Portas que o arquivo deixou para o motor escolher.
    fn choose_ports(&self, service: &Service, options: &mut CreateOptions) -> Result<()> {
        let mut taken: HashSet<(u16, String)> = HashSet::new();
        for (port, spec) in service.ports.iter().zip(&mut options.ports) {
            spec.host_port = free_port(port, &taken).ok_or_else(|| anyhow!("não sobrou porta livre para {} do serviço {}", spec.container_port, service.name))?;
            taken.insert((spec.host_port, spec.protocol.clone()));
        }
        Ok(())
    }
}

/// Põe no contêiner, antes de ligar, os segredos que não são arquivos daqui.
fn write_files(engine: &Engine, service: &Service, c: &ContainerRecord) -> Result<()> {
    if service.inner_files.is_empty() {
        return Ok(());
    }
    let mut tar = rd_engine::container::tar_to(Vec::new());
    for file in &service.inner_files {
        rd_engine::container::add_text(&mut tar, file.target.trim_start_matches('/'), &file.text, file.owner, file.mode)?;
    }
    engine.copy_in(&c.config.id, "/", &tar.into_inner()?[..]).with_context(|| format!("os segredos de {}", service.name))
}

pub(crate) fn free_port(port: &Port, taken: &HashSet<(u16, String)>) -> Option<u16> {
    let PortSpec { host_ip, host_port, protocol, .. } = &port.spec;
    if *host_port != 0 && *host_port == port.last {
        // Uma só: se estiver ocupada, o motor diz qual é.
        return Some(*host_port);
    }
    let open = |n: u16| {
        let address = (host_ip.as_str(), n);
        let got = if protocol == "udp" { UdpSocket::bind(address).ok()?.local_addr() } else { TcpListener::bind(address).ok()?.local_addr() };
        got.ok().map(|a| a.port()).filter(|p| !taken.contains(&(*p, protocol.clone())))
    };
    if *host_port == 0 { (0..20).find_map(|_| open(0)) } else { (*host_port..=port.last).find_map(open) }
}
