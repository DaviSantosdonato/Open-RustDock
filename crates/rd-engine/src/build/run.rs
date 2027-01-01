//! O `RUN`: roda um comando dentro da etapa, com as montagens pedidas.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::path::PathBuf;

use fs2::FileExt;
use rd_core::error::{Error, Result};
use rd_core::store::random_hex;
use rd_core::Digest;
use sha2::{Digest as _, Sha256};

use super::files::{self, Put, Source};
use super::parse::Instr;
use super::stage::{Point, Stage};
use super::{BuildEvent, Builder};
use crate::runtime::{self, BindMount, Listen, Program, StepNetwork, StepSpec};

/// O Docker entrega estas ao `RUN` mesmo sem `ARG`, e elas não mudam o cache.
pub const PROXY_ARGS: &[&str] =
    &["HTTP_PROXY", "HTTPS_PROXY", "FTP_PROXY", "NO_PROXY", "ALL_PROXY", "http_proxy", "https_proxy", "ftp_proxy", "no_proxy", "all_proxy"];

/// Uma opção `--mount`, já sem variáveis.
struct Options(BTreeMap<String, String>);

impl Options {
    fn read(text: &str) -> Options {
        let parts = text.split(',').filter(|p| !p.is_empty());
        Options(parts.map(|p| p.split_once('=').unwrap_or((p, "true"))).map(|(k, v)| (k.to_ascii_lowercase(), v.into())).collect())
    }

    fn get(&self, names: &[&str]) -> Option<&str> {
        names.iter().find_map(|n| self.0.get(*n)).map(String::as_str)
    }

    fn is_on(&self, names: &[&str]) -> bool {
        self.get(names).is_some_and(|v| v != "false" && v != "0")
    }
}

/// O que aparece no destino de um `--mount`.
enum Content {
    Folder(PathBuf),
    /// Copiado na hora: o que o comando escrever ali não volta para a origem.
    Copy(Source, Put),
    /// Guardada entre builds. O caminho da trava vem junto.
    Cache(PathBuf, PathBuf),
    /// Pedidos na hora de rodar: não entram na imagem nem no cache.
    Secret { id: String, required: bool, owner: (u32, u32), mode: u32 },
    Agent { id: String, required: bool },
}

struct Mount {
    content: Content,
    /// Vazio: só a variável.
    target: String,
    read_only: bool,
    /// A variável que recebe o segredo ou o lugar do agente.
    variable: Option<String>,
}

impl Builder<'_> {
    pub(super) fn run(&mut self, stage: &mut Stage, ins: &Instr) -> Result<bool> {
        ins.only_flags(&["mount", "network", "security"])?;
        let network = ins.flag("network").or(self.opts.network.as_deref()).unwrap_or("default");
        if !matches!(network, "default" | "host" | "none") {
            return Err(ins.fail(format!("--network={network} não existe; use none, host ou default")));
        }
        if network == "host" && self.engine.guest {
            return Err(ins.fail("só um administrador pode construir com a rede do computador"));
        }
        let alone = network == "none";
        // Quem é do time não chega nos programas deste computador por aqui.
        let apart = self.engine.guest && !alone;
        if ins.flag("security").is_some_and(|s| s != "sandbox") {
            return Err(ins.fail("--security=insecure não é aceito"));
        }
        if ins.args.is_empty() {
            return Err(ins.fail("falta o comando"));
        }

        let mut env = stage.args.clone();
        env.extend(stage.config.env().iter().filter_map(|e| e.split_once('=')).map(|(k, v)| (k.into(), v.into())));
        let (workdir, user) = (stage.config.working_dir(), stage.config.user());
        let (argv, script) = command(stage, ins);
        let mut what = format!("RUN {argv:?} {script:?} {env:?} {workdir:?} {user:?}");
        if alone {
            what.push_str(" sem rede");
        }
        let mut mounts = Vec::new();
        for (_, spec) in ins.flags.iter().filter(|(name, _)| name == "mount") {
            let options = Options::read(&super::expand(stage, ins, spec)?);
            what.push_str(&format!(" {:?}", options.0));
            mounts.extend(self.mount(&workdir, ins, &options, &mut what)?);
        }

        let key = self.cache().key(stage, &what);
        if stage.repeat(&self.cache(), &key, &ins.text()) {
            return Ok(true);
        }
        runtime::ensure_supported()?;

        let mut binds = Vec::new();
        let mut locks = Vec::new();
        for mount in mounts {
            let source = match mount.content {
                Content::Folder(dir) => dir,
                Content::Cache(dir, lock) => {
                    locks.push(lock);
                    dir
                }
                Content::Secret { id, required, owner, mode } => {
                    let value = self.opts.client.as_ref().map(|c| c.secret(&id)).transpose()?.flatten();
                    let Some(value) = value else {
                        if required {
                            return Err(ins.fail(format!("falta o segredo '{id}'; use --secret id={id},src=arquivo")));
                        }
                        continue;
                    };
                    if let Some(name) = &mount.variable {
                        env.insert(name.clone(), String::from_utf8_lossy(&value).into_owned());
                    }
                    if mount.target.is_empty() {
                        continue;
                    }
                    let file = self.work.join(random_hex(6));
                    fs::write(&file, value).map_err(|e| Error::io(&file, e))?;
                    files::adjust(&file, owner, mode)?;
                    file
                }
                Content::Agent { id, required } => match self.opts.client.as_ref().map(|c| c.agent(&id)).transpose()?.flatten() {
                    Some(socket) => {
                        env.extend(mount.variable.clone().map(|name| (name, mount.target.clone())));
                        socket
                    }
                    None if required => return Err(ins.fail(format!("falta o agente SSH '{id}'; use --ssh {id}"))),
                    None => continue,
                },
                Content::Copy(source, put) => {
                    let dir = self.new_folder()?;
                    put.place(&source, &dir, if source.is_dir { "/" } else { "/arquivo" })?;
                    if source.is_dir { dir } else { dir.join("arquivo") }
                }
            };
            binds.push(BindMount { source, target: mount.target, read_only: mount.read_only, in_memory: false });
        }
        if let Some(text) = script {
            let source = self.work.join(random_hex(6));
            fs::write(&source, text).map_err(|e| Error::io(&source, e))?;
            files::adjust(&source, (0, 0), 0o755)?;
            binds.push(BindMount { source, target: argv[0].clone(), read_only: true, in_memory: false });
        }
        let own = apart.then(|| self.engine.step_net()).transpose()?;
        // O passo usa a rede do computador, então os nomes também. Vão cópias:
        // o sistema pode trocar os arquivos dele no meio do passo.
        let mut names = match &own {
            Some(own) => vec![("/etc/resolv.conf", Some(runtime::resolvers(&own.net))), ("/etc/hosts", Some("127.0.0.1\tlocalhost\n::1\tlocalhost\n".into()))],
            None => Vec::from(["/etc/resolv.conf", "/etc/hosts"].map(|path| (path, crate::util::read_system_file(path)))),
        };
        let gateway_ip = own.as_ref().and_then(|o| o.net.gateway.clone()).unwrap_or_else(|| "127.0.0.1".into());
        if !self.opts.hosts.is_empty() {
            let text = names[1].1.get_or_insert_default();
            for (name, ip) in self.opts.hosts.iter().filter_map(|h| h.split_once([':', '='])) {
                let gateway = if ip == "host-gateway" { gateway_ip.as_str() } else { ip.trim_matches(['[', ']']) };
                text.push_str(&format!("\n{gateway}\t{name}\n"));
            }
        }
        for (target, text) in names {
            let Some(text) = text else { continue };
            let source = self.work.join(random_hex(6));
            fs::write(&source, text).map_err(|e| Error::io(&source, e))?;
            files::adjust(&source, (0, 0), 0o644)?;
            binds.push(BindMount { target: target.into(), source, read_only: true, in_memory: false });
        }
        // Dois builds não usam o mesmo cache juntos. Na mesma ordem sempre,
        // um não fica esperando o outro para sempre.
        locks.sort();
        locks.dedup();
        let mut held = Vec::new();
        for path in locks {
            let file = File::options().create(true).write(true).truncate(false).open(&path).map_err(|e| Error::io(&path, e))?;
            FileExt::lock_exclusive(&file).map_err(|e| Error::io(&path, e))?;
            held.push(file);
        }

        for name in PROXY_ARGS {
            if let Some(value) = self.opts.build_args.get(*name) {
                env.entry(name.to_string()).or_insert_with(|| value.clone());
            }
        }
        let system = ["/proc", "/dev", "/sys"];
        let mut points: Vec<Point> = system.iter().map(|p| Point { path: p.to_string(), is_dir: true }).collect();
        let in_image = |b: &&BindMount| !system.iter().any(|p| b.target.starts_with(&format!("{p}/")));
        points.extend(binds.iter().filter(in_image).map(|b| Point { path: b.target.clone(), is_dir: b.source.is_dir() }));

        let network = match &own {
            Some(own) => StepNetwork::Own(Box::new(own.net.clone()), own.ends.clone()),
            None if alone => StepNetwork::None,
            None => StepNetwork::Host,
        };
        let (cache, on_event, opts) = (self.cache(), &mut *self.on_event, self.opts);
        stage.change(&cache, &[key], &ins.text(), &points, |root| {
            let guard = crate::runtime::Guard::new(&Default::default())?;
            let program = Program { argv, env, workdir, user, tty: false, guard };
            let step = StepSpec { rootfs: root.into(), mounts: binds, program, network };
            let stopped = || opts.client.as_ref().is_some_and(|c| c.stopped());
            let mut say = |text: &[u8]| on_event(BuildEvent::Log(text.to_vec()));
            let listen = opts.capture.then_some(Listen { say: &mut say, stopped: &stopped });
            match runtime::run_step(&step, listen)? {
                0 => Ok(()),
                _ if stopped() => Err(Error::other("build cancelado")),
                code => Err(ins.fail(format!("o comando terminou com erro {code}: {}", ins.args))),
            }
        })?;
        Ok(false)
    }

    fn mount(&mut self, workdir: &str, ins: &Instr, options: &Options, what: &mut String) -> Result<Option<Mount>> {
        let kind = options.get(&["type"]).unwrap_or("bind");
        let number = |name: &str| match options.get(&[name]).map(str::parse) {
            Some(Err(_)) => Err(ins.fail(format!("{name} precisa ser um número"))),
            Some(Ok(id)) => Ok(id),
            None => Ok(0),
        };
        let given = options.get(&["target", "dst", "destination"]);
        if matches!(kind, "secret" | "ssh") {
            let required = options.is_on(&["required"]);
            let place = |default: String| files::destination(given.unwrap_or(&default), workdir);
            if kind == "ssh" {
                let id = options.get(&["id"]).unwrap_or("default").to_string();
                let target = place(format!("/run/buildkit/ssh_agent.{}", ins.line))?;
                return Ok(Some(Mount { content: Content::Agent { id, required }, target, read_only: false, variable: Some("SSH_AUTH_SOCK".into()) }));
            }
            let from_target = given.and_then(|t| t.rsplit('/').next());
            let id = options.get(&["id"]).or(from_target).filter(|i| !i.is_empty()).ok_or_else(|| ins.fail("o segredo precisa de id="))?.to_string();
            let variable = options.get(&["env"]).map(String::from);
            let target = if variable.is_some() && given.is_none() { String::new() } else { place(format!("/run/secrets/{}", id.rsplit('/').next().unwrap_or(&id)))? };
            let mode = options.get(&["mode"]).map_or(Ok(0o400), files::mode).map_err(|e| ins.fail(e))?;
            let content = Content::Secret { id, required, owner: (number("uid")?, number("gid")?), mode };
            return Ok(Some(Mount { content, target, read_only: true, variable }));
        }
        let target = given.ok_or_else(|| ins.fail("--mount precisa de target="))?;
        let target = files::destination(target, workdir)?.trim_end_matches('/').to_string();
        if target.is_empty() {
            return Err(ins.fail("--mount não pode cobrir a raiz"));
        }
        let from = options.get(&["from"]);
        let path = options.get(&["source", "src"]).unwrap_or("/");

        let mut read_only = options.is_on(&["readonly", "ro"]);
        let content = match kind {
            "tmpfs" => Content::Folder(self.new_folder()?),
            "cache" => {
                let id = options.get(&["id"]).unwrap_or(&target);
                let all = self.cache_dir.join("mounts");
                let name = Digest::sha256_bytes(id.as_bytes()).hex()[..32].to_string();
                let dir = all.join(&name);
                if !dir.exists() {
                    let owner = (number("uid")?, number("gid")?);
                    let new = self.new_folder()?;
                    if from.is_some() {
                        for source in &self.find(ins, from, path)?.1 {
                            Put { keep_owner: true, ..Put::default() }.place(source, &new, "/")?;
                        }
                    }
                    files::adjust(&new, owner, options.get(&["mode"]).map_or(Ok(0o755), files::mode)?)?;
                    fs::create_dir_all(&all).map_err(|e| Error::io(&all, e))?;
                    match fs::rename(&new, &dir) {
                        // Outro build criou a mesma pasta antes.
                        Err(e) if !dir.exists() => return Err(Error::io(&dir, e)),
                        _ => {}
                    }
                }
                Content::Cache(dir, all.join(format!("{name}.lock")))
            }
            "bind" => {
                let (_, mut found) = self.find(ins, from, path)?;
                let (Some(source), true) = (found.pop(), found.is_empty()) else {
                    return Err(ins.fail(format!("'{path}' precisa ser um arquivo ou uma pasta só")));
                };
                let mut hash = Sha256::new();
                source.hash(from.is_some(), &mut hash)?;
                what.push_str(&hex::encode(hash.finalize()));
                read_only = !options.is_on(&["rw", "readwrite"]) && options.get(&["readonly", "ro"]).is_none_or(|v| v != "false");
                Content::Copy(source, Put { keep_owner: from.is_some(), ..Put::default() })
            }
            other => return Err(ins.fail(format!("--mount=type={other} não existe"))),
        };
        Ok(Some(Mount { content, target, read_only, variable: None }))
    }
}

/// O que executar. Um texto que começa com `#!` é um programa completo: vem
/// separado, para virar um arquivo.
fn command(stage: &Stage, ins: &Instr) -> (Vec<String>, Option<String>) {
    if let Some(argv) = ins.json().filter(|a| !a.is_empty()) {
        return (argv, None);
    }
    let mut script = ins.args.clone();
    match &ins.docs[..] {
        [doc] if !ins.args.contains(char::is_whitespace) => {
            if doc.body.starts_with("#!") {
                return (vec![format!("/dev/pipes/{}", doc.name)], Some(doc.body.clone()));
            }
            script = doc.body.clone();
        }
        // O próprio shell da imagem entende o `<<FIM`.
        docs => docs.iter().for_each(|doc| script.push_str(&format!("\n{}{}", doc.body, doc.name))),
    }
    (stage.shell.iter().cloned().chain([script]).collect(), None)
}
