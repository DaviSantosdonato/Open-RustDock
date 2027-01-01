//! Protocolo JSON local usado pelo aplicativo desktop. Não abre portas de rede.
use anyhow::{bail, Result};
use clap::Parser;
use rd_core::registry::ProgressEvent;
use rd_engine::build::BuildEvent;
use rd_engine::container::stats::{total_memory, Sample};
use rd_engine::{state_view, Engine};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, Read, Write};
use std::time::{Duration, Instant};

use crate::commands::flaws;
use crate::compose::{self, Say};
use crate::hub::{self, Hub};
use crate::team::{self, record, Role, Team, Who};

const VERSION: u32 = 1;
/// Cabe o maior texto que a tela deixa editar.
const MAX_REQUEST: u64 = 8 * 1024 * 1024;

#[derive(Debug, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Snapshot {},
    /// Manda o estado agora e a cada mudança, até o aplicativo fechar a entrada.
    Watch {},
    Pull {
        image: String,
    },
    Run {
        image: String,
        #[serde(default)]
        name: String,
        /// Como no terminal: `8080:80`, `CHAVE=valor`, `origem:destino`.
        #[serde(default)]
        ports: Vec<String>,
        #[serde(default)]
        env: Vec<String>,
        #[serde(default)]
        volumes: Vec<String>,
        #[serde(default)]
        network: String,
        #[serde(default)]
        always_on: bool,
        #[serde(default)]
        command: String,
    },
    Start {
        id: String,
    },
    Stop {
        id: String,
    },
    Restart {
        id: String,
    },
    Remove {
        id: String,
    },
    /// As últimas linhas e, enquanto o contêiner roda, cada linha nova.
    Follow {
        id: String,
    },
    Pause {
        id: String,
    },
    Unpause {
        id: String,
    },
    /// Um programa com terminal. Depois do pedido, cada linha da entrada é
    /// `{"keys": "..."}` ou `{"rows": 30, "cols": 100}`; a saída vem crua.
    Terminal {
        id: String,
        rows: u16,
        cols: u16,
    },
    ListFiles {
        id: String,
        path: String,
    },
    ReadFile {
        id: String,
        path: String,
    },
    WriteFile {
        id: String,
        path: String,
        text: String,
    },
    RemoveFile {
        id: String,
        path: String,
    },
    /// Do contêiner para uma pasta do computador.
    CopyOut {
        id: String,
        path: String,
        to: String,
    },
    /// Do computador para uma pasta do contêiner.
    CopyIn {
        id: String,
        from: String,
        to: String,
    },
    Inspect {
        id: String,
    },
    RemoveImage {
        image: String,
    },
    /// Apaga as imagens que nenhum contêiner usa.
    PruneImages {},
    CreateVolume {
        name: String,
    },
    RemoveVolume {
        name: String,
    },
    CreateNetwork {
        name: String,
    },
    RemoveNetwork {
        name: String,
    },
    /// Sobe um projeto: de um arquivo novo ou, sem ele, do arquivo já usado.
    ComposeUp {
        #[serde(default)]
        file: String,
        #[serde(default)]
        project: String,
    },
    ComposeStart {
        project: String,
    },
    ComposeStop {
        project: String,
    },
    ComposeRestart {
        project: String,
    },
    /// Os volumes ficam.
    ComposeDown {
        project: String,
    },
    /// As páginas começam em 1.
    HubSearch {
        text: String,
        page: usize,
    },
    HubOfficial {},
    /// O que é da conta que entrou.
    HubMine {},
    HubDetails {
        name: String,
    },
    HubTags {
        name: String,
        text: String,
        page: usize,
    },
    /// Envia uma imagem daqui para outro registro, com outro nome.
    HubSend {
        image: String,
        to: String,
    },
    Login {
        server: String,
        user: String,
        password: String,
    },
    Logout {
        server: String,
    },
    /// O Hub próprio, neste computador.
    HubOn {
        /// Abre ou fecha para o time; sem dizer, fica como estava.
        #[serde(default)]
        net: Option<bool>,
    },
    HubOff {},
    HubKeep {
        image: String,
        name: String,
    },
    /// As falhas conhecidas de uma imagem. `update` baixa a lista antes.
    Flaws {
        image: String,
        #[serde(default)]
        update: bool,
    },
    HubSign {
        image: String,
    },
    HubRemove {
        name: String,
        tag: String,
    },
    HubPrune {},
    /// Sem dizer, fica como estava: na rede ou só aqui.
    TeamOn {
        #[serde(default)]
        open: Option<bool>,
    },
    TeamOff {},
    /// A pasta é onde fica a chave da pessoa.
    TeamAdd {
        name: String,
        role: Role,
        #[serde(default)]
        team: String,
        folder: String,
    },
    TeamGroup {
        name: String,
        team: String,
    },
    TeamRole {
        name: String,
        role: Role,
    },
    TeamRenew {
        name: String,
        folder: String,
    },
    TeamPassword {
        name: String,
    },
    TeamBlock {
        name: String,
        blocked: bool,
    },
    TeamRemove {
        name: String,
    },
    TeamHistory {},
    KubeOn {},
    KubeOff {},
    /// Apaga tudo do cluster, com os volumes.
    KubeReset {},
    KubeApply {
        file: String,
    },
    KubeDelete {
        kind: String,
        ns: String,
        name: String,
    },
    KubeScale {
        kind: String,
        ns: String,
        name: String,
        replicas: u32,
    },
    /// Troca os pods, um depois do outro.
    KubeRestart {
        kind: String,
        ns: String,
        name: String,
    },
}

fn required(value: &str, field: &str) -> Result<()> {
    if value.trim().is_empty() {
        bail!("{field} vazio");
    }
    Ok(())
}

fn line(value: &Value) -> std::io::Result<()> {
    let mut out = std::io::stdout().lock();
    serde_json::to_writer(&mut out, value)?;
    writeln!(out)?;
    out.flush()
}

/// Avisa o andamento do download, sem inundar o aplicativo de mensagens.
#[derive(Default)]
struct Progress {
    last: Option<Instant>,
}

impl Progress {
    fn sink(mut self) -> impl FnMut(ProgressEvent) {
        move |event| {
            let (text, done) = match event {
                ProgressEvent::Resolving { .. } => ("Procurando a imagem".to_string(), 0.0),
                ProgressEvent::Downloading { done, total } => {
                    let recent = self.last.is_some_and(|t| t.elapsed() < Duration::from_millis(120));
                    if recent && done < total {
                        return;
                    }
                    let mb = |n: u64| n.div_ceil(1_000_000);
                    (format!("Baixando {} de {} MB", mb(done), mb(total)), done as f64 / total.max(1) as f64)
                }
                ProgressEvent::Extracting { .. } => ("Preparando os arquivos".to_string(), 1.0),
                ProgressEvent::Uploading { done, total } => {
                    let recent = self.last.is_some_and(|t| t.elapsed() < Duration::from_millis(120));
                    if recent && done < total {
                        return;
                    }
                    let mb = |n: u64| n.div_ceil(1_000_000);
                    (format!("Enviando {} de {} MB", mb(done), mb(total)), done as f64 / total.max(1) as f64)
                }
                ProgressEvent::Done => return,
            };
            self.last = Some(Instant::now());
            let _ = line(&json!({"version": VERSION, "progress": {"text": text, "done": done}}));
        }
    }
}

/// Faz algo com um projeto, contando o andamento, e junta os avisos no fim.
fn project(message: String, act: impl FnOnce(compose::Tell) -> Result<()>) -> Result<Value> {
    let mut download = Progress::default().sink();
    let mut warnings = Vec::new();
    let note = |text: String, done: Option<f64>| {
        let _ = line(&json!({"version": VERSION, "progress": {"text": text, "done": done}}));
    };
    act(&mut |say| match say {
        Say::Download(event) | Say::Build(BuildEvent::Download(event)) => download(event),
        Say::Build(BuildEvent::Step { number, total, .. }) => {
            note(format!("Construindo: passo {number} de {total}"), Some((number - 1) as f64 / total.max(1) as f64))
        }
        Say::Build(BuildEvent::Fetch(address)) => note(format!("Baixando {address}"), None),
        Say::Build(BuildEvent::StepDone { .. } | BuildEvent::Log(_)) => {}
        Say::Warning(text) | Say::Build(BuildEvent::Warning(text)) => warnings.push(text),
        Say::Doing(text) | Say::Done(text) => {
            let mut letters = text.chars();
            let first = letters.next().into_iter().flat_map(char::to_uppercase);
            note(first.chain(letters).collect(), None)
        }
    })?;
    let warnings: String = warnings.iter().map(|w| format!("\nAviso: {w}")).collect();
    Ok(json!({"message": message + &warnings}))
}

fn project_containers(engine: &Engine, name: &str) -> Result<Vec<rd_engine::ContainerRecord>> {
    required(name, "projeto")?;
    let list = compose::containers(engine, name, &[])?;
    if list.is_empty() {
        bail!("o projeto {name} não tem contêineres");
    }
    Ok(list)
}

#[cfg(target_os = "linux")]
use crate::kube::{command as kube, view::view as cluster};

#[cfg(not(target_os = "linux"))]
mod kube {
    use super::*;
    const WHY: &str = "o Kubernetes precisa do Linux";
    #[derive(Default)]
    pub struct Wish;
    pub fn turn_on(_: &Engine, _: Wish) -> Result<String> {
        bail!(WHY)
    }
    pub fn turn_off(_: &Engine) -> Result<()> {
        bail!(WHY)
    }
    pub fn reset(_: &Engine) -> Result<()> {
        bail!(WHY)
    }
    pub fn apply(_: &Engine, _: &str, _: &str, _: impl FnMut(String)) -> Result<()> {
        bail!(WHY)
    }
    pub fn delete(_: &Engine, _: &str, _: &str, _: &str) -> Result<()> {
        bail!(WHY)
    }
    pub fn change(_: &Engine, _: &str, _: &str, _: &str, _: &Value) -> Result<()> {
        bail!(WHY)
    }
}

#[cfg(not(target_os = "linux"))]
fn cluster(_: &Engine, _: &[rd_engine::ContainerRecord]) -> Value {
    json!({"state": "off", "error": ""})
}

fn snapshot(engine: &Engine) -> Result<Value> {
    let containers = engine.list_containers(true)?;
    let shown = containers.iter().map(|c| {
        let mut v = state_view(c);
        // Os do cluster têm uma página só deles.
        v["kube"] = json!(c.config.labels.contains_key(rd_engine::KUBE));
        v
    });
    Ok(json!({
        "info": engine.info()?,
        "runtime_supported": rd_engine::runtime::is_supported(),
        "containers": shown.collect::<Vec<_>>(),
        "images": engine.list_images()?,
        "volumes": engine.list_volumes()?,
        "networks": engine.list_networks()?,
        "kube": cluster(engine, &containers),
        "hub": Hub::of(engine).view()?,
        "team": Team::of(engine).view()?,
        // Quem entrou no Docker Hub. A senha não sai do motor.
        "account": engine.store.load_auth()?.get(rd_core::reference::DOCKER_HUB).map_or(String::new(), |a| a.0),
    }))
}

/// Conta de tempos em tempos quanto cada contêiner gasta.
fn usage(engine: &Engine) {
    let mut before: HashMap<String, Sample> = HashMap::new();
    let mut last = Value::Null;
    loop {
        let mut now = HashMap::new();
        let mut list = serde_json::Map::new();
        for c in engine.list_containers(false).unwrap_or_default() {
            let Ok(sample) = engine.container_stats(&c.config.id) else { continue };
            let cpu = before.get(&c.config.id).map_or(0.0, |b| sample.cpu_percent(b));
            let (rx, tx) = sample.traffic();
            list.insert(
                c.config.id.clone(),
                json!({
                    "cpu": (cpu * 100.0).round() / 100.0, "memory": sample.memory, "limit": sample.memory_limit, "programs": sample.pids,
                    "received": rx, "sent": tx, "read": sample.read_bytes, "written": sample.write_bytes,
                }),
            );
            now.insert(c.config.id, sample);
        }
        before = now;
        let usage = json!({"containers": list, "cpus": std::thread::available_parallelism().map_or(1, usize::from), "memory": total_memory()});
        if usage != last {
            if line(&json!({"version": VERSION, "ok": true, "usage": usage})).is_err() {
                return;
            }
            last = usage;
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

/// Termina junto com quem nos abriu.
fn while_open() {
    std::thread::spawn(|| {
        let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
        std::process::exit(0);
    });
}

fn follow(engine: &Engine, id: &str) -> Result<Value> {
    while_open();
    engine.container_logs(id, Some(1000), true, &mut |text| {
        if line(&json!({"line": text})).is_err() {
            std::process::exit(0);
        }
    })?;
    Ok(Value::Null)
}

#[cfg(target_os = "linux")]
fn terminal(engine: &Engine, id: &str, rows: u16, cols: u16) -> Result<Value> {
    use crate::serve::exec::{open_terminal, own_session, set_size};
    // O bash, se a imagem tiver.
    const SHELL: &str = "command -v bash >/dev/null 2>&1 && exec bash; exec sh";
    let (mut ours, theirs) = open_terminal()?;
    set_size(&ours, rows.max(2), cols.max(2));
    let mut cmd = std::process::Command::new("/proc/self/exe");
    cmd.env(record::TOLD, "1").args(["exec", "-it", "-e", "TERM=xterm-256color", id, "/bin/sh", "-c", SHELL]).env("RUSTDOCK_HOME", engine.store.root());
    own_session(&mut cmd, true);
    let mut child = cmd.stdin(theirs.try_clone()?).stdout(theirs.try_clone()?).stderr(theirs).spawn()?;
    drop(cmd);
    let mut keys = ours.try_clone()?;
    std::thread::spawn(move || {
        for order in std::io::stdin().lines().map_while(|l| l.ok()) {
            let Ok(order) = serde_json::from_str::<Value>(&order) else { continue };
            if let Some(text) = order["keys"].as_str() {
                let _ = keys.write_all(text.as_bytes());
            }
            if let (Some(rows), Some(cols)) = (order["rows"].as_u64(), order["cols"].as_u64()) {
                set_size(&keys, rows as u16, cols as u16);
            }
        }
        std::process::exit(0);
    });
    let (mut buffer, mut out) = ([0; 16 * 1024], std::io::stdout().lock());
    while let Ok(n @ 1..) = ours.read(&mut buffer) {
        out.write_all(&buffer[..n]).and_then(|()| out.flush())?;
    }
    std::process::exit(child.wait()?.code().unwrap_or(1))
}

#[cfg(not(target_os = "linux"))]
fn terminal(_: &Engine, _: &str, _: u16, _: u16) -> Result<Value> {
    bail!("o terminal do contêiner precisa do Linux")
}

fn copy(engine: &Engine, source: String, target: String) -> Result<()> {
    let cli = crate::args::Cli::try_parse_from(["rustdock", "cp", "--", &source, &target])?;
    let crate::args::Cmd::Cp(args) = cli.command else { bail!("pedido inválido") };
    crate::commands::files::copy(engine, &args).map(drop)
}

fn watch(engine: &Engine) -> Result<Value> {
    std::thread::spawn(|| Engine::open().map(|e| usage(&e)));
    while_open();
    let mut last = Value::Null;
    loop {
        let start = Instant::now();
        // Um arquivo pode estar no meio de uma troca: a próxima volta pega.
        if let Ok(now) = snapshot(engine) {
            if now != last {
                line(&json!({"version": VERSION, "ok": true, "data": now}))?;
                last = now;
            }
        }
        // Medir volumes grandes custa: descansa sempre bem mais do que trabalha.
        std::thread::sleep((start.elapsed() * 20).max(Duration::from_secs(1)));
    }
}

fn execute(request: Request) -> Result<Value> {
    let engine = Engine::open()?;
    Ok(match request {
        Request::Snapshot {} => snapshot(&engine)?,
        Request::Watch {} => return watch(&engine),
        Request::Pull { image } => {
            required(&image, "imagem")?;
            engine.pull(&image, None, &mut Progress::default().sink())?;
            json!({"message": format!("Imagem {image} baixada")})
        }
        Request::Run { image, name, ports, env, volumes, network, always_on, command } => {
            required(&image, "imagem")?;
            // O mesmo caminho do terminal, que confere tudo antes de baixar.
            let mut args = vec!["rustdock".to_string(), "create".into(), "--pull=missing".into()];
            for (flag, value) in [("name", &name), ("network", &network)] {
                if !value.trim().is_empty() {
                    args.push(format!("--{flag}={}", value.trim()));
                }
            }
            for (flag, values) in [("publish", &ports), ("env", &env), ("volume", &volumes)] {
                args.extend(values.iter().filter(|v| !v.trim().is_empty()).map(|v| format!("--{flag}={}", v.trim())));
            }
            if always_on {
                args.push("--restart=always".into());
            }
            args.push("--".into());
            args.push(image.trim().to_string());
            args.extend(crate::parse::words(&command)?);
            let cli = crate::args::Cli::try_parse_from(args)?;
            let crate::args::Cmd::Create(create) = cli.command else { bail!("pedido inválido") };
            let opts = crate::commands::create::prepare(&engine, &create.common, &mut Progress::default().sink())?;
            let id = engine.create_container(opts)?.config.id;
            if let Err(e) = engine.start_container(&id) {
                // Quem clicou em criar não quer um contêiner quebrado na lista.
                let _ = engine.remove_container(&id, true, false);
                bail!("o contêiner não iniciou: {e}");
            }
            json!({"message": "Contêiner iniciado", "id": id})
        }
        Request::Start { id } => {
            required(&id, "contêiner")?;
            engine.start_container(&id)?;
            json!({"message": "Contêiner iniciado"})
        }
        Request::Stop { id } => {
            required(&id, "contêiner")?;
            engine.stop_container(&id, None)?;
            json!({"message": "Contêiner parado"})
        }
        Request::Restart { id } => {
            required(&id, "contêiner")?;
            engine.restart_container(&id, None)?;
            json!({"message": "Contêiner reiniciado"})
        }
        Request::Remove { id } => {
            required(&id, "contêiner")?;
            engine.remove_container(&id, true, false)?;
            json!({"message": "Contêiner removido"})
        }
        Request::Follow { id } => return follow(&engine, &id),
        Request::Terminal { id, rows, cols } => return terminal(&engine, &id, rows, cols),
        Request::Pause { id } => {
            engine.pause_container(&id)?;
            json!({"message": "Contêiner pausado"})
        }
        Request::Unpause { id } => {
            engine.unpause_container(&id)?;
            json!({"message": "Contêiner continua de onde parou"})
        }
        Request::ListFiles { id, path } => {
            let list = engine.list_files(&id, &path)?;
            json!(list.iter().map(|f| json!({"name": f.name, "size": f.size, "mode": f.mode, "mtime": f.mtime, "link": f.link, "folder": f.is_dir()})).collect::<Vec<_>>())
        }
        Request::ReadFile { id, path } => json!({"text": engine.read_text(&id, &path)?}),
        Request::WriteFile { id, path, text } => {
            engine.write_text(&id, &path, &text)?;
            json!({"message": "Arquivo salvo"})
        }
        Request::RemoveFile { id, path } => {
            engine.remove_file(&id, &path)?;
            json!({"message": format!("{path} apagado")})
        }
        Request::CopyOut { id, path, to } => {
            copy(&engine, format!("{id}:{path}"), to)?;
            json!({"message": "Copiado para o computador"})
        }
        Request::CopyIn { id, from, to } => {
            copy(&engine, from, format!("{id}:{to}"))?;
            json!({"message": "Copiado para o contêiner"})
        }
        Request::PruneImages {} => {
            let (gone, bytes) = engine.prune_images(true)?;
            json!({"message": if gone.is_empty() { "Nenhuma imagem sobrando".into() } else { format!("{} liberados", rd_engine::util::human_size(bytes)) }})
        }
        Request::Inspect { id } => {
            required(&id, "contêiner")?;
            json!(engine.get_container(&id)?)
        }
        Request::RemoveImage { image } => {
            required(&image, "imagem")?;
            engine.remove_image(&image, false)?;
            json!({"message": "Imagem removida"})
        }
        Request::CreateVolume { name } => {
            required(&name, "nome")?;
            engine.ensure_volume(Some(&name), false)?;
            json!({"message": "Volume criado"})
        }
        Request::RemoveVolume { name } => {
            required(&name, "nome")?;
            engine.remove_volume(&name, false)?;
            json!({"message": "Volume removido"})
        }
        Request::CreateNetwork { name } => {
            required(&name, "nome")?;
            engine.create_network(&name, Default::default())?;
            json!({"message": "Rede criada"})
        }
        Request::RemoveNetwork { name } => {
            required(&name, "nome")?;
            engine.remove_network(&name)?;
            json!({"message": "Rede removida"})
        }
        Request::ComposeUp { file, project: name } => {
            let files = match file.trim() {
                "" => {
                    let list = project_containers(&engine, &name)?;
                    let files = list[0].config.labels.get(compose::FILES).map_or("", String::as_str);
                    files.split(',').filter(|f| !f.is_empty()).map(Into::into).collect()
                }
                file => vec![file.into()],
            };
            if files.is_empty() {
                bail!("não sei de qual arquivo veio o projeto {name}; abra o arquivo de novo");
            }
            let place = compose::Where { files, name: Some(name).filter(|n| !n.is_empty()), ..Default::default() };
            let file = place.project()?;
            project(format!("Projeto {} no ar", file.name), |tell| compose::up(&engine, &file, &Default::default(), tell).map(drop))?
        }
        Request::ComposeStart { project: name } => {
            let list = project_containers(&engine, &name)?;
            project(format!("Projeto {name} iniciado"), |tell| compose::start(&engine, list, tell))?
        }
        Request::ComposeStop { project: name } => {
            let list = project_containers(&engine, &name)?;
            project(format!("Projeto {name} parado"), |tell| compose::stop(&engine, list, None, tell))?
        }
        Request::ComposeRestart { project: name } => {
            let list = project_containers(&engine, &name)?;
            project(format!("Projeto {name} reiniciado"), |tell| compose::restart(&engine, list, None, tell))?
        }
        Request::HubSearch { text, page } => json!(engine.registry.search(&text, 48, page)?),
        Request::HubOfficial {} => json!(engine.registry.official()?),
        Request::HubMine {} => json!(engine.registry.mine()?.map_or(Vec::new(), |m| m.1)),
        Request::HubDetails { name } => json!(engine.registry.details(&name)?),
        Request::HubTags { name, text, page } => json!(engine.registry.tags(&name, text.trim(), 50, page)?),
        Request::HubSend { image, to } => {
            required(&image, "imagem")?;
            required(&to, "nome")?;
            engine.push_as(&image, to.trim(), &mut Progress::default().sink())?;
            json!({"message": format!("{} enviada", to.trim())})
        }
        Request::Login { server, user, password } => {
            required(&user, "usuário")?;
            required(&password, "senha")?;
            engine.login(&server, user.trim(), &password)?;
            json!({"message": format!("Você entrou como {}", user.trim())})
        }
        Request::Logout { server } => {
            engine.logout(&server)?;
            json!({"message": "Você saiu da conta"})
        }
        Request::HubOn { net } => {
            let address = hub::turn_on(&engine, &hub::Wish { net, ..Default::default() })?;
            let hub = Hub::of(&engine);
            let config = hub.config();
            json!({"message": if config.net { format!("O time já entra no Hub em {}", hub.net_address(&config)) } else { format!("Seu Hub está em {address}, só neste computador") }})
        }
        Request::HubOff {} => {
            hub::turn_off(&engine)?;
            json!({"message": "Hub desligado. As imagens continuam guardadas"})
        }
        Request::HubKeep { image, name } => {
            required(&image, "imagem")?;
            hub::turn_on(&engine, &hub::Wish::default())?;
            json!({"message": format!("Guardada em {}", hub::push(&engine, &image, &name, &mut Progress::default().sink())?)})
        }
        Request::Flaws { image, update } => {
            let needs = rd_core::flaws::needs(&engine.open_image(&image, &mut |_| {})?)?;
            if update {
                flaws::update(&engine, needs, None)?;
            }
            if rd_core::flaws::info(engine.store.root(), needs).is_none() {
                json!({"missing": needs.name(), "megabytes": needs.megabytes()})
            } else {
                let report = engine.flaws(&image, &mut |_| {})?;
                json!({"name": needs.name(), "megabytes": needs.megabytes(), "summary": flaws::summary(&report, rd_core::flaws::Level::Low), "old": flaws::old(&report.date), "report": report})
            }
        }
        Request::HubSign { image } => {
            // Assina-se o que já está aqui; o que outra pessoa guardou vem antes.
            if engine.inspect_image(&image).is_err() {
                engine.pull(&image, None, &mut |_| {})?;
            }
            let key = rd_core::sign::PrivateKey::own(engine.store.root())?;
            engine.sign_image(&image, &key, true)?;
            json!({"message": format!("{} assinada", image.split_once('/').map_or(&*image, |i| i.1))})
        }
        Request::HubRemove { name, tag } => {
            required(&tag, "versão")?;
            Hub::of(&engine).remove(&name, Some(&tag))?;
            json!({"message": format!("{name}:{tag} apagada do seu Hub")})
        }
        Request::HubPrune {} => json!({"message": format!("{} liberados", rd_engine::util::human_size(Hub::of(&engine).prune()?))}),
        Request::TeamOn { open } => {
            let config = team::turn_on(&engine, team::Wish { open, ..Default::default() })?;
            json!({"message": format!("O time já entra pela porta {}", config.port)})
        }
        Request::TeamOff {} => {
            team::turn_off(&engine)?;
            json!({"message": "Entrada desligada. As pessoas continuam guardadas"})
        }
        Request::TeamAdd { name, role, team, folder } => {
            required(&folder, "pasta")?;
            let made = Team::of(&engine).add(name.trim(), role, team.trim(), team::DAYS, folder.as_ref())?;
            json!({"message": key_ready(&made)})
        }
        Request::TeamPassword { name } => {
            let password = Team::of(&engine).new_password(&name)?;
            let hub = Hub::of(&engine);
            #[cfg(target_os = "linux")]
            let print = team::keys::own_print(&Team::of(&engine).root)?;
            #[cfg(not(target_os = "linux"))]
            let print = "";
            json!({"message": format!("{name} já tem senha no Hub"), "name": name, "password": password, "address": hub.net_address(&hub.config()), "print": print})
        }
        Request::TeamRenew { name, folder } => {
            required(&folder, "pasta")?;
            json!({"message": format!("{}. A antiga parou de valer", key_ready(&Team::of(&engine).renew(&name, team::DAYS, folder.as_ref())?))})
        }
        Request::TeamRole { name, role } => {
            Team::of(&engine).set_role(&name, role)?;
            json!({"message": format!("{name} agora é {}", role.name())})
        }
        Request::TeamGroup { name, team } => {
            Team::of(&engine).group(&name, team.trim())?;
            json!({"message": if team.trim().is_empty() { format!("{name} não é mais de nenhuma equipe") } else { format!("{name} agora é da equipe {}", team.trim()) }})
        }
        Request::TeamBlock { name, blocked } => {
            Team::of(&engine).edit(&name, |u| u.blocked = blocked)?;
            json!({"message": if blocked { format!("{name} não entra mais") } else { format!("{name} pode entrar de novo") }})
        }
        Request::TeamRemove { name } => {
            Team::of(&engine).remove(&name)?;
            json!({"message": format!("{name} não faz mais parte do time")})
        }
        Request::TeamHistory {} => json!(record::last(engine.store.root(), 200, |_| true)),
        Request::KubeOn {} => json!({"message": kube::turn_on(&engine, kube::Wish::default())?}),
        Request::KubeOff {} => {
            kube::turn_off(&engine)?;
            json!({"message": "Kubernetes desligado. O que você criou continua guardado"})
        }
        Request::KubeReset {} => {
            kube::reset(&engine)?;
            json!({"message": "O cluster voltou a ser novo"})
        }
        Request::KubeApply { file } => {
            let mut done = 0;
            kube::apply(&engine, &file, "default", |_| done += 1)?;
            json!({"message": if done == 1 { "1 objeto aplicado".to_string() } else { format!("{done} objetos aplicados") }})
        }
        Request::KubeDelete { kind, ns, name } => {
            kube::delete(&engine, &kind, &ns, &name)?;
            json!({"message": format!("{name} removido")})
        }
        Request::KubeScale { kind, ns, name, replicas } => {
            kube::change(&engine, &kind, &ns, &name, &json!({"spec": {"replicas": replicas}}))?;
            json!({"message": format!("{name} com {replicas} {}", if replicas == 1 { "cópia" } else { "cópias" })})
        }
        Request::KubeRestart { kind, ns, name } => {
            let now = chrono::Utc::now().to_rfc3339();
            kube::change(&engine, &kind, &ns, &name, &json!({"spec": {"template": {"metadata": {"annotations": {"kubectl.kubernetes.io/restartedAt": now}}}}}))?;
            json!({"message": format!("Trocando os pods de {name}")})
        }
        Request::ComposeDown { project: name } => {
            project_containers(&engine, &name)?;
            project(format!("Projeto {name} removido"), |tell| compose::down(&engine, &name, &Default::default(), tell))?
        }
    })
}

fn key_ready(folder: &std::path::Path) -> String {
    format!("A chave está na pasta {}, com um LEIA-ME", folder.file_name().unwrap_or_default().to_string_lossy())
}

/// Atende e anota no histórico o que muda alguma coisa.
fn attend(request: Value) -> Result<Value> {
    let told = record::clicked(&request);
    let request = serde_json::from_value(request)?;
    let Some((what, mut on)) = told else { return execute(request) };
    let store = rd_core::auth::default_home();
    // O aplicativo só conhece o ID, que não diz nada a quem lê depois.
    let (id, rest) = on.split_once(':').map_or((on.as_str(), String::new()), |(id, rest)| (id, format!(":{rest}")));
    if let Some(found) = Engine::open().ok().and_then(|e| e.get_container(id).ok()).filter(|c| c.config.id == id) {
        on = found.config.name + &rest;
    }
    let note = |result: &str, why: &str| record::write(&store, &Who::here("aplicativo"), what, &on, result, why);
    if matches!(request, Request::Terminal { .. }) {
        note("começou", "");
        return execute(request);
    }
    let result = execute(request);
    match &result {
        Ok(_) => note("ok", ""),
        Err(e) => note("erro", &crate::output::explain(e)),
    }
    result
}

fn read_request() -> Result<Value> {
    let mut bytes = Vec::new();
    std::io::stdin().lock().take(MAX_REQUEST + 1).read_until(b'\n', &mut bytes)?;
    if bytes.len() as u64 > MAX_REQUEST {
        bail!("requisição grande demais");
    }
    Ok(serde_json::from_slice(&bytes)?)
}

pub fn run() -> Result<i32> {
    let result = read_request().and_then(attend);
    let (response, code) = match result {
        Ok(data) => (json!({"version": VERSION, "ok": true, "data": data}), 0),
        Err(e) => (
            json!({"version": VERSION, "ok": false, "error": crate::output::explain(&e)}),
            1,
        ),
    };
    line(&response)?;
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_unknown_fields_and_actions() {
        assert!(serde_json::from_str::<Request>(r#"{"action":"snapshot","extra":1}"#).is_err());
        assert!(serde_json::from_str::<Request>(r#"{"action":"unknown"}"#).is_err());
        assert!(serde_json::from_str::<Request>(
            r#"{"action":"run","image":"alpine","ports":8080}"#
        )
        .is_err());
    }
    #[test]
    fn accepts_snapshot_and_optional_run_fields() {
        assert!(matches!(
            serde_json::from_str::<Request>(r#"{"action":"snapshot"}"#).unwrap(),
            Request::Snapshot {}
        ));
        assert!(serde_json::from_str::<Request>(r#"{"action":"run","image":"alpine"}"#).is_ok());
    }
}
