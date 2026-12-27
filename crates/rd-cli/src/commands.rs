//! Implementação dos subcomandos da CLI.

use std::collections::BTreeSet;
use std::io::{IsTerminal, Write};
use std::path::Path;
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use indicatif::{ProgressBar, ProgressStyle};
use rd_core::platform::Platform;
use rd_core::reference::Reference;
use rd_core::registry::ProgressEvent;
use rd_engine::build::{self, BuildEvent, BuildOptions};
use rd_engine::container::{ContainerRecord, CreateOptions, MountSpec, Status};
use rd_engine::engine::{create_options_from_image, state_view, Engine};
use rd_engine::util::{
    clean_container_path, friendly_time, human_size, parse_bytes, parse_signal, relative_time,
    uptime_between, valid_name,
};

use crate::args::*;
use crate::parse::{
    parse_build_args, parse_key_values, parse_mount_flag, parse_port_spec, parse_volume_spec,
    split_words, MountArg,
};
use crate::table::{one_line, truncate, Table};

pub fn open_engine() -> Result<Engine> {
    Engine::open().map_err(|e| anyhow!("não deu para abrir o armazenamento do RustDock: {e}"))
}

fn short(id: &str) -> &str {
    let end = id.char_indices().nth(12).map(|(i, _)| i).unwrap_or(id.len());
    &id[..end]
}

// ---------------------------------------------------------------------------
// Progresso de pull / push
// ---------------------------------------------------------------------------

struct Progress {
    tty: bool,
    pb: ProgressBar,
    push: bool,
    layer_cached: bool,
    said_extracting: bool,
}

impl Progress {
    fn new(push: bool) -> Self {
        let tty = std::io::stderr().is_terminal();
        let pb = ProgressBar::new(1);
        if tty {
            if let Ok(style) = ProgressStyle::with_template(
                "{spinner:.cyan} {msg} [{wide_bar:.cyan/dim}] {bytes}/{total_bytes}",
            ) {
                pb.set_style(style.progress_chars("█▉░"));
            }
            pb.enable_steady_tick(Duration::from_millis(120));
        }
        Progress {
            tty,
            pb,
            push,
            layer_cached: false,
            said_extracting: false,
        }
    }

    /// Linha de status acima da barra (ou direto no stdout quando não é terminal).
    fn line(&self, msg: impl AsRef<str>) {
        if self.tty {
            self.pb.println(msg.as_ref());
        } else {
            println!("{}", msg.as_ref());
        }
    }

    fn status(&self, msg: impl Into<String>) {
        if self.tty {
            self.pb.set_message(msg.into());
        }
    }

    fn start_bar(&self, len: u64, msg: String) {
        if self.tty {
            self.pb.set_length(len.max(1));
            self.pb.set_position(0);
            self.pb.set_message(msg);
        }
    }

    fn on_event(&mut self, ev: ProgressEvent) {
        match ev {
            ProgressEvent::Resolving { reference } => {
                self.status(format!("consultando {reference}"));
            }
            ProgressEvent::LayerStart {
                index,
                total,
                digest,
                size,
                cached,
            } => {
                self.layer_cached = cached;
                let n = index + 1;
                if cached {
                    self.line(format!("camada {n}/{total} ({digest}) já está no cache local"));
                    self.start_bar(1, format!("camada {n}/{total} em cache"));
                } else {
                    self.start_bar(size, format!("baixando camada {n}/{total} ({digest})"));
                    if !self.tty {
                        self.line(format!("baixando camada {n}/{total} ({digest}, {})", human_size(size)));
                    }
                }
            }
            ProgressEvent::LayerProgress { downloaded, .. } => {
                if self.tty {
                    self.pb.set_position(downloaded.min(self.pb.length().unwrap_or(downloaded)));
                }
            }
            ProgressEvent::LayerDone { index, total, digest } => {
                if !self.layer_cached {
                    self.line(format!("✓ camada {}/{} ({digest}) pronta", index + 1, total));
                }
                if self.tty && !self.push {
                    // a próxima camada (ou a extração) reinicia a barra
                    self.pb.set_position(self.pb.length().unwrap_or(0));
                }
            }
            ProgressEvent::Extracting { done, total } => {
                if !self.said_extracting && !self.tty {
                    self.line("montando o rootfs da imagem...");
                    self.said_extracting = true;
                }
                if self.tty {
                    self.pb.set_length(total.max(1) as u64);
                    self.pb.set_position(done as u64);
                    self.pb.set_message(format!("montando o rootfs ({done}/{total})"));
                }
            }
            ProgressEvent::Uploading {
                digest,
                size,
                index,
                total,
            } => {
                self.line(format!("enviando {index}/{total} ({digest}, {})", human_size(size)));
                self.start_bar(size, format!("enviando {index}/{total} ({digest})"));
                if self.tty {
                    self.pb.set_position(size);
                }
            }
            ProgressEvent::Done => {
                if self.tty {
                    self.pb.finish_and_clear();
                }
            }
        }
    }

    fn finish(&self) {
        self.pb.finish_and_clear();
    }
}

// ---------------------------------------------------------------------------
// run / create
// ---------------------------------------------------------------------------

fn resolve_bind_source(source: &str) -> Result<String> {
    let p = Path::new(source);
    let joined = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| anyhow!("não deu para descobrir a pasta atual: {e}"))?
            .join(p)
    };
    // Se existir, canonicaliza (tira `.`/`..` e symlinks); senão mantém o caminho
    // absoluto montado, e o runtime reclama que a origem não existe.
    let abs = std::fs::canonicalize(&joined).unwrap_or(joined);
    let text = abs.to_string_lossy().into_owned();
    Ok(text.strip_prefix(r"\\?\").unwrap_or(&text).to_string())
}

fn mount_arg_to_spec(engine: &Engine, arg: MountArg) -> Result<MountSpec> {
    match arg {
        MountArg::Bind {
            source,
            target,
            read_only,
        } => Ok(MountSpec {
            kind: "bind".into(),
            source: resolve_bind_source(&source)?,
            target,
            read_only,
        }),
        MountArg::Volume {
            name,
            target,
            read_only,
        } => {
            let meta = engine
                .ensure_volume(name.as_deref(), name.is_none())
                .map_err(|e| anyhow!(e.to_string()))?;
            Ok(MountSpec {
                kind: "volume".into(),
                source: meta.name,
                target,
                read_only,
            })
        }
    }
}

pub(crate) fn prepare_create(engine: &Engine, a: &CommonRunArgs) -> Result<CreateOptions> {
    // 0) sem runtime Linux não há como rodar contêiner; avisa antes de baixar nada.
    if let Err(e) = rd_engine::runtime::ensure_supported() {
        bail!("{e}");
    }
    // 1) valida as flags antes de tocar na rede ou no store
    if let Some(n) = &a.name {
        if !valid_name(n) {
            bail!("nome de contêiner inválido: {n} (use letras, números, _ . - e comece por letra/número)");
        }
    }
    let ports = a
        .publish
        .iter()
        .map(|s| parse_port_spec(s).map_err(|e| anyhow!(e)))
        .collect::<Result<Vec<_>>>()?;
    let labels = parse_key_values(&a.label, "--label").map_err(|e| anyhow!(e))?;
    let memory = a
        .memory
        .as_deref()
        .map(parse_bytes)
        .transpose()
        .map_err(|e| anyhow!(e))?;
    if let Some(c) = a.cpus {
        if !c.is_finite() || c <= 0.0 {
            bail!("--cpus inválido: {c} (use um número maior que zero, ex.: 0.5)");
        }
    }
    if let Some(p) = a.pids_limit {
        if p == 0 {
            bail!("--pids-limit precisa ser maior que zero");
        }
    }
    if let Some(sig) = &a.stop_signal {
        if parse_signal(sig).is_none() {
            bail!("sinal desconhecido em --stop-signal: {sig} (ex.: SIGTERM, SIGINT, 15)");
        }
    }
    if let Some(r) = &a.restart {
        let ok = matches!(r.as_str(), "no" | "on-failure" | "always")
            || r.strip_prefix("on-failure:")
                .map(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
                .unwrap_or(false);
        if !ok {
            bail!("política de reinício inválida: {r} (use no, on-failure[:N] ou always)");
        }
    }
    for f in &a.env_file {
        if !f.is_file() {
            bail!("arquivo de ambiente não encontrado: {}", f.display());
        }
    }
    if let Some(w) = &a.workdir {
        if clean_container_path(w).is_none() {
            bail!("--workdir precisa ser um caminho absoluto dentro do contêiner: {w}");
        }
    }
    if let Some(net) = &a.network {
        engine.get_network(net).map_err(|e| anyhow!(e.to_string()))?;
    }
    let entrypoint = match &a.entrypoint {
        Some(s) => Some(split_words(s).map_err(|e| anyhow!(e))?),
        None => None,
    };

    // 2) montagens: valida alvos duplicados antes de criar volume ou baixar imagem
    let mut mount_args: Vec<MountArg> = Vec::new();
    for v in &a.volume {
        mount_args.push(parse_volume_spec(v).map_err(|e| anyhow!(e))?);
    }
    for m in &a.mount {
        mount_args.push(parse_mount_flag(m).map_err(|e| anyhow!(e))?);
    }
    let mut targets = BTreeSet::new();
    for m in &mount_args {
        if !targets.insert(m.target().to_string()) {
            bail!("o destino {} está montado mais de uma vez", m.target());
        }
    }

    // 3) garante a imagem (baixando conforme a política; com progresso se preciso)
    let resolved = {
        let mut prog = Progress::new(false);
        let res = engine.ensure_image(
            &a.image,
            a.platform.as_deref(),
            a.pull.to_policy(),
            Some(&mut |ev| prog.on_event(ev)),
        );
        prog.finish();
        res.map_err(|e| anyhow!(e.to_string()))?
    };

    // 4) monta as opções (volumes criados só agora, depois da imagem pronta)
    let mut mounts = Vec::with_capacity(mount_args.len());
    for m in mount_args {
        mounts.push(mount_arg_to_spec(engine, m)?);
    }
    let mut opts = create_options_from_image(&a.image, &resolved);
    opts.name = a.name.clone();
    opts.command = a.command.clone();
    opts.entrypoint = entrypoint;
    opts.env = a.env.clone();
    opts.env_files = a.env_file.clone();
    opts.workdir = a.workdir.clone();
    opts.user = a.user.clone();
    opts.hostname = a.hostname.clone();
    opts.tty = a.tty;
    opts.open_stdin = a.interactive;
    opts.mounts = mounts;
    opts.ports = ports;
    opts.network = a.network.clone();
    opts.labels = labels;
    opts.memory = memory;
    opts.cpus = a.cpus;
    opts.pids_limit = a.pids_limit;
    opts.restart = a.restart.clone();
    opts.auto_remove = a.auto_remove;
    opts.stop_signal = a.stop_signal.clone();
    opts.stop_timeout = a.stop_timeout;
    opts.platform = a.platform.clone();
    Ok(opts)
}

fn print_warnings(rec: &ContainerRecord) {
    for w in &rec.state.warnings {
        eprintln!("aviso: {w}");
    }
}

pub fn cmd_create(engine: &Engine, a: &CreateArgs) -> Result<i32> {
    let opts = prepare_create(engine, &a.common)?;
    let rec = engine.create_container(opts).map_err(|e| anyhow!(e.to_string()))?;
    print_warnings(&rec);
    println!("{}", rec.config.id);
    Ok(0)
}

pub fn cmd_run(engine: &Engine, a: &RunArgs) -> Result<i32> {
    let opts = prepare_create(engine, &a.common)?;
    let rec = engine.create_container(opts).map_err(|e| anyhow!(e.to_string()))?;
    print_warnings(&rec);
    let id = rec.config.id.clone();
    if a.detach {
        if let Err(e) = engine.start_container(&id) {
            let _ = engine.remove_container(&id, true, true);
            return Err(anyhow!(e.to_string()));
        }
        println!("{id}");
        return Ok(0);
    }
    match engine.run_foreground(&id) {
        Ok(code) => Ok(code),
        Err(e) => {
            // não chegou a rodar: não deixa o contêiner criado para trás
            let _ = engine.remove_container(&id, true, true);
            Err(anyhow!(e.to_string()))
        }
    }
}

// ---------------------------------------------------------------------------
// Ciclo de vida
// ---------------------------------------------------------------------------

pub fn cmd_start(engine: &Engine, a: &StartArgs) -> Result<i32> {
    let mut last = 0;
    for key in &a.containers {
        if a.attach {
            let id = engine.resolve_container(key).map_err(|e| anyhow!(e.to_string()))?;
            last = engine.run_foreground(&id).map_err(|e| anyhow!(e.to_string()))?;
        } else {
            let id = engine.start_container(key).map_err(|e| anyhow!(e.to_string()))?;
            let name = engine
                .get_container(&id)
                .map(|r| r.config.name)
                .unwrap_or_else(|_| short(&id).to_string());
            println!("{name}");
        }
    }
    Ok(if a.attach { last } else { 0 })
}

fn status_text(c: &ContainerRecord) -> String {
    match c.state.status {
        Status::Created => "criado".to_string(),
        Status::Running => {
            let up = c
                .state
                .started_at
                .as_deref()
                .map(|s| uptime_between(s, None))
                .unwrap_or_else(|| "-".into());
            format!("em execução há {up}")
        }
        Status::Exited => {
            let when = c
                .state
                .finished_at
                .as_deref()
                .or(c.state.started_at.as_deref())
                .map(relative_time)
                .unwrap_or_else(|| relative_time(&c.config.created));
            match c.state.exit_code {
                Some(code) => format!("parado ({code}) {when}"),
                None => format!("parado {when}"),
            }
        }
    }
}

pub fn cmd_ps(engine: &Engine, a: &PsArgs) -> Result<i32> {
    let list = engine.list_containers(a.all).map_err(|e| anyhow!(e.to_string()))?;
    if a.quiet {
        for c in &list {
            println!("{}", c.config.id);
        }
        return Ok(0);
    }
    let mut t = Table::new(&["CONTAINER ID", "IMAGEM", "COMANDO", "CRIADO", "STATUS", "PORTAS", "NOMES"]);
    for c in &list {
        let cmd = format!("\"{}\"", truncate(&one_line(&c.config.argv.join(" ")), 28));
        let ports = c
            .config
            .ports
            .iter()
            .map(|p| p.short())
            .collect::<Vec<_>>()
            .join(", ");
        t.row(vec![
            short(&c.config.id).to_string(),
            truncate(&c.config.image_ref, 24),
            cmd,
            relative_time(&c.config.created),
            status_text(c),
            ports,
            c.config.name.clone(),
        ]);
    }
    t.print();
    Ok(0)
}

pub fn cmd_stop(engine: &Engine, a: &StopArgs) -> Result<i32> {
    for key in &a.containers {
        let name = engine
            .resolve_container(key)
            .and_then(|id| engine.read_record(&id).map(|r| r.config.name))
            .map_err(|e| anyhow!(e.to_string()))?;
        engine.stop_container(key, a.time).map_err(|e| anyhow!(e.to_string()))?;
        println!("{name}");
    }
    Ok(0)
}

pub fn cmd_restart(engine: &Engine, a: &StopArgs) -> Result<i32> {
    for key in &a.containers {
        engine.restart_container(key, a.time).map_err(|e| anyhow!(e.to_string()))?;
        let name = engine
            .get_container(key)
            .map(|r| r.config.name)
            .map_err(|e| anyhow!(e.to_string()))?;
        println!("{name}");
    }
    Ok(0)
}

pub fn cmd_kill(engine: &Engine, a: &KillArgs) -> Result<i32> {
    for key in &a.containers {
        let rec = engine.get_container(key).map_err(|e| anyhow!(e.to_string()))?;
        engine
            .kill_container(key, a.signal.as_deref())
            .map_err(|e| anyhow!(e.to_string()))?;
        println!("{}", rec.config.name);
    }
    Ok(0)
}

pub fn cmd_rm(engine: &Engine, a: &RmArgs) -> Result<i32> {
    for key in &a.containers {
        let name = engine
            .remove_container(key, a.force, a.volumes)
            .map_err(|e| anyhow!(e.to_string()))?;
        println!("{name}");
    }
    Ok(0)
}

pub fn cmd_logs(engine: &Engine, a: &LogsArgs) -> Result<i32> {
    let tail = match a.tail.as_deref() {
        None => None,
        Some("all") => None,
        Some(s) => Some(
            s.parse::<usize>()
                .map_err(|_| anyhow!("--tail inválido: '{s}' (use um número de linhas ou 'all')"))?,
        ),
    };
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    engine
        .container_logs(&a.container, tail, a.follow, &mut |line| {
            let _ = writeln!(out, "{line}");
            let _ = out.flush();
        })
        .map_err(|e| anyhow!(e.to_string()))?;
    Ok(0)
}

pub fn cmd_exec(engine: &Engine, a: &ExecArgs) -> Result<i32> {
    // O exec do motor sempre herda a entrada; `-i` é aceito por compatibilidade.
    let _ = a.interactive;
    let code = engine
        .exec_container(
            &a.container,
            a.command.clone(),
            a.env.clone(),
            a.workdir.clone(),
            a.user.clone(),
            a.tty,
        )
        .map_err(|e| anyhow!(e.to_string()))?;
    Ok(code)
}

pub fn cmd_wait(engine: &Engine, a: &WaitArgs) -> Result<i32> {
    for key in &a.containers {
        let code = engine.wait_container(key).map_err(|e| anyhow!(e.to_string()))?;
        println!("{code}");
    }
    Ok(0)
}

// ---------------------------------------------------------------------------
// build
// ---------------------------------------------------------------------------

pub fn cmd_build(engine: &Engine, a: &BuildArgs) -> Result<i32> {
    let mut opts = BuildOptions::new(&a.context);
    opts.tags = a.tags.clone();
    opts.dockerfile = a.file.clone();
    opts.build_args = parse_build_args(&a.build_args).map_err(|e| anyhow!(e))?;
    opts.no_cache = a.no_cache;
    opts.target = a.target.clone();
    opts.pull = a.pull;
    opts.platform = a.platform.clone();
    opts.labels = parse_key_values(&a.labels, "--label").map_err(|e| anyhow!(e))?;

    // Valida as tags antes de construir (uma tag inválida não deve aparecer só no fim).
    for raw in &opts.tags {
        let r = Reference::parse(raw).map_err(|e| anyhow!("tag inválida '{raw}': {e}"))?;
        if r.digest.is_some() {
            bail!("tag de build não pode ter @digest: {raw}");
        }
    }

    let stdout = std::io::stdout();
    let mut on_event = |ev: BuildEvent| match ev {
        BuildEvent::Step { number, total, text } => {
            let mut out = stdout.lock();
            let _ = writeln!(out, "[{number}/{total}] {}", one_line(&text));
            let _ = out.flush();
        }
        BuildEvent::Cached { .. } => {}
        BuildEvent::StepDone {
            cached, elapsed_ms, ..
        } => {
            if cached {
                println!("    ✓ do cache");
            } else {
                println!("    ✓ concluído em {:.1} s", elapsed_ms as f64 / 1000.0);
            }
        }
        BuildEvent::Warning(msg) => eprintln!("aviso: {msg}"),
    };

    let report = build::build(engine, &opts, &mut on_event).map_err(|e| anyhow!(e.to_string()))?;

    println!();
    if report.tags.is_empty() {
        println!("imagem construída: rustdock-build:untagged-{}", report.short_id());
    } else {
        for tag in &report.tags {
            println!("imagem construída: {tag}");
        }
    }
    println!("id: {}", report.short_id());
    println!("manifesto: {}", report.manifest_digest);
    println!(
        "camadas: {}   tamanho: {}   tempo: {:.1} s   passos do cache: {}",
        report.layers,
        human_size(report.size),
        report.duration_ms as f64 / 1000.0,
        report.cached_steps
    );
    Ok(0)
}

// ---------------------------------------------------------------------------
// Imagens e registro
// ---------------------------------------------------------------------------

pub fn cmd_pull(engine: &Engine, a: &PullArgs) -> Result<i32> {
    let mut prog = Progress::new(false);
    let res = engine.pull(&a.image, a.platform.as_deref(), &mut |ev| prog.on_event(ev));
    prog.finish();
    let pulled = res.map_err(|e| anyhow!(e.to_string()))?;
    let total = pulled.manifest.layers.len();
    println!("imagem baixada: {}", pulled.reference.display());
    println!("id: {}", short(pulled.config_digest.hex()));
    println!("manifesto: {}", pulled.manifest_digest.encoded());
    println!(
        "camadas: {total} ({} baixada(s) agora, {} já estava(m) no cache)",
        pulled.layers_downloaded,
        total.saturating_sub(pulled.layers_downloaded)
    );
    Ok(0)
}

pub fn cmd_push(engine: &Engine, a: &PushArgs) -> Result<i32> {
    let r = Reference::parse(&a.image).map_err(|e| anyhow!(e.to_string()))?;
    if r.tag.is_none() && r.digest.is_none() {
        bail!("informe a tag no destino do push (ex.: usuario/app:1.0)");
    }
    let mut prog = Progress::new(true);
    let res = engine.push(&a.image, &mut |ev| prog.on_event(ev));
    prog.finish();
    let digest = res.map_err(|e| anyhow!(e.to_string()))?;
    println!("imagem enviada: {}", r.display());
    println!("digest: {}", digest.encoded());
    Ok(0)
}

pub fn cmd_images(engine: &Engine, a: &ImagesArgs) -> Result<i32> {
    let list = engine.list_images().map_err(|e| anyhow!(e.to_string()))?;
    if a.quiet {
        let mut seen = BTreeSet::new();
        for s in &list {
            if seen.insert(s.id.clone()) {
                println!("{}", s.id);
            }
        }
        return Ok(0);
    }
    let mut t = Table::new(&["REPOSITÓRIO", "TAG", "ID", "CRIADO", "TAMANHO"]);
    let mut any = false;
    for s in &list {
        any = true;
        t.row(vec![
            s.name.clone(),
            s.tag.clone(),
            short(&s.id).to_string(),
            s.created.as_deref().map(relative_time).unwrap_or_else(|| "-".into()),
            human_size(s.size),
        ]);
    }
    if any {
        t.print();
    } else {
        println!("nenhuma imagem local ainda — use `rustdock pull <imagem>` ou `rustdock build -t nome:tag .`");
    }
    Ok(0)
}

pub fn cmd_rmi(engine: &Engine, a: &RmiArgs) -> Result<i32> {
    for spec in &a.images {
        let messages = engine
            .remove_image(spec, a.force)
            .map_err(|e| anyhow!(e.to_string()))?;
        for m in messages {
            println!("{m}");
        }
    }
    Ok(0)
}

pub fn cmd_tag(engine: &Engine, a: &TagArgs) -> Result<i32> {
    engine
        .tag_image(&a.source, &a.target)
        .map_err(|e| anyhow!(e.to_string()))?;
    Ok(0)
}

pub fn cmd_inspect(engine: &Engine, a: &InspectArgs) -> Result<i32> {
    match engine.inspect_image(&a.target) {
        Ok(v) => {
            println!("{}", serde_json::to_string_pretty(&v)?);
            Ok(0)
        }
        Err(img_err) => match engine.get_container(&a.target) {
            Ok(rec) => {
                println!("{}", serde_json::to_string_pretty(&state_view(&rec))?);
                Ok(0)
            }
            Err(_) => Err(anyhow!(img_err.to_string())),
        },
    }
}

pub fn cmd_history(engine: &Engine, a: &HistoryArgs) -> Result<i32> {
    let rows = engine.image_history(&a.image).map_err(|e| anyhow!(e.to_string()))?;
    let mut t = Table::new(&["CRIADO", "CRIADO POR", "TAMANHO", "COMENTÁRIO"]);
    for r in &rows {
        t.row(vec![
            r.created.as_deref().map(friendly_time).unwrap_or_else(|| "-".into()),
            truncate(&one_line(&r.created_by), 64),
            human_size(r.size.unwrap_or(0)),
            truncate(&one_line(&r.comment), 40),
        ]);
    }
    t.print();
    Ok(0)
}

fn compact_count(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

pub fn cmd_search(engine: &Engine, a: &SearchArgs) -> Result<i32> {
    let results = engine.search(&a.query).map_err(|e| anyhow!(e.to_string()))?;
    if results.is_empty() {
        println!("nenhuma imagem encontrada para '{}'", a.query);
        return Ok(0);
    }
    let mut t = Table::new(&["NOME", "DESCRIÇÃO", "ESTRELAS", "DOWNLOADS", "OFICIAL"]).right(2).right(3);
    for r in &results {
        t.row(vec![
            r.name.clone(),
            truncate(&one_line(&r.description), 60),
            r.stars.to_string(),
            compact_count(r.pulls),
            if r.official { "sim".into() } else { "-".into() },
        ]);
    }
    t.print();
    Ok(0)
}

fn normalize_registry(raw: &str) -> Result<String> {
    let mut s = raw.trim();
    if s.is_empty() {
        bail!("servidor de registro vazio (ex.: docker.io, ghcr.io)");
    }
    for prefix in ["https://", "http://"] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest;
        }
    }
    let s = s.trim_end_matches('/');
    let host = s.split('/').next().unwrap_or("");
    let host = match host {
        "" => bail!("servidor de registro vazio (ex.: docker.io, ghcr.io)"),
        "index.docker.io" | "registry-1.docker.io" | "registry.hub.docker.com" | "hub.docker.com" => "docker.io",
        other => other,
    };
    Ok(host.to_string())
}

fn read_stdin_line() -> Result<String> {
    let mut line = String::new();
    std::io::stdin()
        .read_line(&mut line)
        .map_err(|e| anyhow!("não deu para ler a entrada padrão: {e}"))?;
    Ok(line.trim_end_matches(['\r', '\n']).to_string())
}

pub fn cmd_login(engine: &Engine, a: &LoginArgs) -> Result<i32> {
    let server = normalize_registry(&a.server)?;
    let user = match &a.username {
        Some(u) if !u.trim().is_empty() => u.trim().to_string(),
        _ => {
            if !std::io::stdin().is_terminal() {
                bail!("informe o usuário com -u (a entrada padrão não é um terminal)");
            }
            print!("Usuário: ");
            std::io::stdout().flush().ok();
            let line = read_stdin_line()?;
            if line.trim().is_empty() {
                bail!("usuário vazio");
            }
            line.trim().to_string()
        }
    };
    let password = if let Some(p) = &a.password {
        p.clone()
    } else if a.password_stdin {
        read_stdin_line()?
    } else if std::io::stdin().is_terminal() {
        rpassword::prompt_password("Senha: ").map_err(|e| anyhow!("não deu para ler a senha: {e}"))?
    } else {
        bail!("sem terminal para perguntar a senha: use --password-stdin ou -p");
    };
    if password.is_empty() {
        bail!("senha vazia");
    }
    engine
        .login(&server, &user, &password)
        .map_err(|e| anyhow!("{e}"))?;
    println!("Login efetuado com sucesso em {server} (usuário {user})");
    Ok(0)
}

pub fn cmd_logout(engine: &Engine, a: &LogoutArgs) -> Result<i32> {
    let server = normalize_registry(&a.server)?;
    let removed = engine.logout(&server).map_err(|e| anyhow!(e.to_string()))?;
    if removed {
        println!("Login removido de {server}");
    } else {
        println!("Não havia login salvo para {server}");
    }
    Ok(0)
}

// ---------------------------------------------------------------------------
// Volumes
// ---------------------------------------------------------------------------

pub fn cmd_volume(engine: &Engine, cmd: &VolumeCmd) -> Result<i32> {
    match cmd {
        VolumeCmd::Create { name } => {
            let existed = match name {
                Some(n) => engine.get_volume(n).is_ok(),
                None => false,
            };
            let meta = engine
                .ensure_volume(name.as_deref(), name.is_none())
                .map_err(|e| anyhow!(e.to_string()))?;
            if existed {
                eprintln!("aviso: o volume {} já existia", meta.name);
            }
            println!("{}", meta.name);
            Ok(0)
        }
        VolumeCmd::Ls { quiet } => {
            let list = engine.list_volumes().map_err(|e| anyhow!(e.to_string()))?;
            if *quiet {
                for v in &list {
                    println!("{}", v.name);
                }
                return Ok(0);
            }
            if list.is_empty() {
                println!("nenhum volume ainda — crie com `rustdock volume create <nome>` ou use -v num contêiner");
                return Ok(0);
            }
            let mut t = Table::new(&["NOME", "TAMANHO", "EM USO", "ANÔNIMO", "CRIADO"]).right(1).right(2);
            for v in &list {
                t.row(vec![
                    v.name.clone(),
                    human_size(v.size),
                    v.in_use.to_string(),
                    if v.anonymous { "sim".into() } else { "não".into() },
                    friendly_time(&v.created),
                ]);
            }
            t.print();
            Ok(0)
        }
        VolumeCmd::Inspect { name } => {
            let meta = engine.get_volume(name).map_err(|e| anyhow!(e.to_string()))?;
            let out = serde_json::json!({
                "Name": meta.name,
                "CreatedAt": meta.created,
                "Driver": "local",
                "Mountpoint": engine.volume_data_dir(&meta.name).display().to_string(),
                "Labels": meta.labels,
                "Anonymous": meta.anonymous,
            });
            println!("{}", serde_json::to_string_pretty(&out)?);
            Ok(0)
        }
        VolumeCmd::Rm { force, names } => {
            for name in names {
                engine.remove_volume(name, *force).map_err(|e| anyhow!(e.to_string()))?;
                println!("{name}");
            }
            Ok(0)
        }
        VolumeCmd::Prune { all, force } => {
            let list = engine.list_volumes().map_err(|e| anyhow!(e.to_string()))?;
            let chosen: Vec<_> = list
                .iter()
                .filter(|v| v.in_use == 0 && (*all || v.anonymous))
                .collect();
            if chosen.is_empty() {
                println!("nenhum volume sem uso para remover");
                return Ok(0);
            }
            if !*force {
                println!("volumes sem uso que serão removidos:");
                for v in &chosen {
                    println!("  {} ({}, {})", v.name, human_size(v.size), if v.anonymous { "anônimo" } else { "nomeado" });
                }
                print!("Continuar? [s/N] ");
                std::io::stdout().flush().ok();
                let answer = read_stdin_line().unwrap_or_default();
                if !matches!(answer.trim().to_ascii_lowercase().as_str(), "s" | "sim" | "y" | "yes") {
                    println!("cancelado");
                    return Ok(0);
                }
            }
            let mut removed = 0usize;
            let mut freed = 0u64;
            let mut failures = Vec::new();
            for v in &chosen {
                match engine.remove_volume(&v.name, true) {
                    Ok(()) => {
                        println!("{}", v.name);
                        removed += 1;
                        freed += v.size;
                    }
                    Err(e) => failures.push(format!("{}: {e}", v.name)),
                }
            }
            println!("volumes removidos: {removed}   espaço liberado: {}", human_size(freed));
            if !failures.is_empty() {
                bail!("não deu para remover {} volume(s): {}", failures.len(), failures.join("; "));
            }
            Ok(0)
        }
    }
}

// ---------------------------------------------------------------------------
// Redes
// ---------------------------------------------------------------------------

pub fn cmd_network(engine: &Engine, cmd: &NetworkCmd) -> Result<i32> {
    match cmd {
        NetworkCmd::Create { subnet, name } => {
            let net = engine
                .create_network(name, subnet.as_deref())
                .map_err(|e| anyhow!(e.to_string()))?;
            println!(
                "rede criada: {} (sub-rede {}, gateway {})",
                net.name,
                net.subnet.as_deref().unwrap_or("-"),
                net.gateway.as_deref().unwrap_or("-")
            );
            Ok(0)
        }
        NetworkCmd::Ls { quiet } => {
            let list = engine.list_networks().map_err(|e| anyhow!(e.to_string()))?;
            if *quiet {
                for n in &list {
                    println!("{}", n.name);
                }
                return Ok(0);
            }
            let usage = engine.network_usage().unwrap_or_default();
            let mut t = Table::new(&["NOME", "TIPO", "SUB-REDE", "GATEWAY", "EMBUTIDA", "CONTÊINERES"]).right(5);
            for n in &list {
                t.row(vec![
                    n.name.clone(),
                    n.kind.clone(),
                    n.subnet.clone().unwrap_or_else(|| "-".into()),
                    n.gateway.clone().unwrap_or_else(|| "-".into()),
                    if n.builtin { "sim".into() } else { "não".into() },
                    usage.get(&n.name).copied().unwrap_or(0).to_string(),
                ]);
            }
            t.print();
            Ok(0)
        }
        NetworkCmd::Inspect { name } => {
            let n = engine.get_network(name).map_err(|e| anyhow!(e.to_string()))?;
            let mut v = serde_json::to_value(&n)?;
            if let Some(obj) = v.as_object_mut() {
                obj.insert(
                    "containers".into(),
                    serde_json::json!(engine.network_usage().ok().and_then(|m| m.get(&n.name).copied()).unwrap_or(0)),
                );
            }
            println!("{}", serde_json::to_string_pretty(&v)?);
            Ok(0)
        }
        NetworkCmd::Rm { name } => {
            engine.remove_network(name).map_err(|e| anyhow!(e.to_string()))?;
            println!("{name}");
            Ok(0)
        }
    }
}

// ---------------------------------------------------------------------------
// Sistema
// ---------------------------------------------------------------------------

pub fn cmd_system(engine: &Engine, cmd: &SystemCmd) -> Result<i32> {
    match cmd {
        SystemCmd::Df => {
            let df = engine.df().map_err(|e| anyhow!(e.to_string()))?;
            println!("IMAGENS");
            let mut ti = Table::new(&["REPOSITÓRIO", "TAG", "ID", "TAMANHO", "COMPARTILHADO", "EXCLUSIVO", "CONTÊINERES"]).right(3).right(4).right(5).right(6);
            for i in &df.images {
                ti.row(vec![
                    i.repository.clone(),
                    i.tag.clone(),
                    short(&i.id).to_string(),
                    human_size(i.size),
                    human_size(i.shared),
                    human_size(i.unique),
                    i.containers.to_string(),
                ]);
            }
            ti.print();
            println!();
            println!("CONTÊINERES");
            let mut tc = Table::new(&["NOME", "ID", "TAMANHO"]).right(2);
            for c in &df.containers {
                tc.row(vec![c.name.clone(), c.id.clone(), human_size(c.size)]);
            }
            tc.print();
            println!();
            println!("VOLUMES");
            let mut tv = Table::new(&["NOME", "TAMANHO", "EM USO"]).right(1).right(2);
            for v in &df.volumes {
                tv.row(vec![v.name.clone(), human_size(v.size), v.in_use.to_string()]);
            }
            tv.print();
            println!();
            println!("total em disco: {}", human_size(df.total_bytes));
            Ok(0)
        }
        SystemCmd::Prune { all, volumes, force } => {
            let what = if *volumes {
                "contêineres parados, imagens que nenhum contêiner usa, volumes sem uso e blobs órfãos"
            } else if *all {
                "contêineres parados, imagens que nenhum contêiner usa e blobs órfãos"
            } else {
                "contêineres parados e blobs órfãos (camadas de imagens que não existem mais)"
            };
            if !*force {
                print!("Isto vai remover {what}. Continuar? [s/N] ");
                std::io::stdout().flush().ok();
                let answer = read_stdin_line().unwrap_or_default();
                if !matches!(answer.trim().to_ascii_lowercase().as_str(), "s" | "sim" | "y" | "yes") {
                    println!("cancelado");
                    return Ok(0);
                }
            }
            let r = engine.prune(*all, *volumes).map_err(|e| anyhow!(e.to_string()))?;
            println!("contêineres removidos: {}", r.containers_removed);
            println!("imagens removidas: {}", r.images_removed);
            println!("volumes removidos: {}", r.volumes_removed);
            println!("blobs órfãos removidos: {}", r.blobs_removed);
            println!("espaço liberado: {}", human_size(r.bytes_reclaimed));
            Ok(0)
        }
    }
}

pub fn cmd_info(engine: &Engine) -> Result<i32> {
    let info = engine.info().map_err(|e| anyhow!(e.to_string()))?;
    let rootless = if info.rootless { "sim (sem root; redes bridge e -p exigem root)" } else { "não (root)" };
    println!("{:<14} {} (commit {})", "Versão:", info.version, info.commit);
    println!("{:<14} {}/{}  (kernel {})", "Plataforma:", info.os, info.arch, info.kernel);
    println!("{:<14} {}", "Armazenamento:", info.store);
    println!("{:<14} {}", "Runtime:", info.runtime);
    println!("{:<14} {}", "Rootless:", rootless);
    println!("{:<14} {}", "Cgroups:", info.cgroup);
    println!(
        "{:<14} {} ({} em execução)",
        "Contêineres:", info.containers_total, info.containers_running
    );
    println!("{:<14} {}", "Imagens:", info.images);
    println!("{:<14} {}", "Volumes:", info.volumes);
    println!("{:<14} {}", "Redes:", info.networks);
    Ok(0)
}

pub fn cmd_version() -> Result<i32> {
    let host = Platform::host();
    println!("rustdock {} (commit {})", env!("CARGO_PKG_VERSION"), option_env!("RD_COMMIT").unwrap_or("dev"));
    println!("plataforma: {}/{}", host.os, host.architecture);
    if rd_engine::runtime::is_supported() {
        println!("runtime: Linux nativo (namespaces, cgroups v2, rede própria)");
    } else {
        println!("runtime: indisponível nesta plataforma (use Linux ou WSL2 para rodar contêineres)");
    }
    println!("armazenamento padrão: ~/.rustdock (ou RUSTDOCK_HOME)");
    Ok(0)
}

pub fn cmd_self_test() -> Result<i32> {
    println!("autoteste do Open RustDock {}", env!("CARGO_PKG_VERSION"));
    let engine = open_engine()?;
    let root = engine.store.root().to_path_buf();
    println!("  ✓ armazenamento aberto em {}", root.display());

    // Escrita e leitura de um arquivo temporário dentro do store (e some no fim).
    let probe = engine.store.temp_path("self-test");
    std::fs::write(&probe, b"rustdock-self-test")
        .map_err(|e| anyhow!("não deu para escrever em {}: {e}", probe.display()))?;
    let back = std::fs::read(&probe).map_err(|e| anyhow!("não deu para ler {}: {e}", probe.display()))?;
    let _ = std::fs::remove_file(&probe);
    if back != b"rustdock-self-test" {
        bail!("o arquivo de teste voltou diferente do que foi gravado");
    }
    println!("  ✓ escrita e leitura no armazenamento ok");

    let info = engine.info().map_err(|e| anyhow!(e.to_string()))?;
    let _ = engine.list_containers(true).map_err(|e| anyhow!(e.to_string()))?;
    let _ = engine.list_images().map_err(|e| anyhow!(e.to_string()))?;
    let _ = engine.list_volumes().map_err(|e| anyhow!(e.to_string()))?;
    let _ = engine.list_networks().map_err(|e| anyhow!(e.to_string()))?;
    println!(
        "  ✓ estado lido: {} contêiner(es), {} imagem(ns), {} volume(s), {} rede(s)",
        info.containers_total, info.images, info.volumes, info.networks
    );

    if rd_engine::runtime::is_supported() {
        println!("  ✓ runtime de contêineres disponível (Linux nativo)");
    } else {
        println!("  • runtime de contêineres indisponível nesta plataforma (normal fora do Linux; use WSL2/Linux para rodar contêineres)");
    }
    println!("autoteste OK");
    Ok(0)
}

// ---------------------------------------------------------------------------
// Subcomandos internos
// ---------------------------------------------------------------------------

pub fn cmd_supervise(id: &str) -> Result<i32> {
    rd_engine::runtime::supervise(id).map_err(|e| anyhow!(e.to_string()))
}

pub fn cmd_init(spec: &Path) -> Result<i32> {
    rd_engine::runtime::init_main(spec).map_err(|e| anyhow!(e.to_string()))
}

pub fn cmd_exec_internal(spec: &Path) -> Result<i32> {
    rd_engine::runtime::exec_main(spec).map_err(|e| anyhow!(e.to_string()))
}

pub fn cmd_step(spec: &Path) -> Result<i32> {
    rd_engine::runtime::step_main(spec).map_err(|e| anyhow!(e.to_string()))
}
