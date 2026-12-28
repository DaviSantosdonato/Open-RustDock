//! `build`.

use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::{anyhow, Context as _, Result};
use rd_engine::build::{self, BuildEvent, BuildOptions, Context, Local};
use rd_engine::util::{human_size, parse_duration, relative_time, rfc3339};
use rd_engine::Engine;

use crate::args::{BuildArgs, BuilderCmd};
use crate::output::{confirm, short_line, Progress, Table};
use crate::parse;

pub fn show(event: BuildEvent, progress: &mut Progress) {
    match event {
        BuildEvent::Step { number, total, text } => println!("[{number}/{total}] {}", short_line(&text, 200)),
        BuildEvent::StepDone { cached: true, .. } => println!("    ✓ do cache"),
        BuildEvent::StepDone { elapsed_ms, .. } => println!("    ✓ concluído em {:.1} s", elapsed_ms as f64 / 1000.0),
        BuildEvent::Download(event) => progress.event(event),
        BuildEvent::Warning(text) => eprintln!("aviso: {text}"),
        BuildEvent::Fetch(address) => println!("baixando {address}"),
        // Sem `capture` a saída já vai direto à tela.
        BuildEvent::Log(_) => {}
    }
}

pub fn build(engine: &Engine, a: BuildArgs) -> Result<i32> {
    let mut local = Local::default();
    a.secrets.iter().try_for_each(|s| local.add_secret(s))?;
    a.ssh.iter().try_for_each(|s| local.add_agent(s))?;
    a.output.iter().try_for_each(|o| local.set_output(o))?;
    let context = |text: &String| -> Result<(String, Context)> {
        let (name, value) = text.split_once('=').filter(|(n, v)| !n.is_empty() && !v.is_empty()).ok_or_else(|| anyhow!("contexto inválido: {text} (use nome=pasta)"))?;
        Ok((name.into(), Context::read(value)?))
    };
    let output = a.output.clone();
    let options = BuildOptions {
        address: build::is_address(&a.context).then(|| a.context.clone()),
        contexts: a.build_contexts.iter().map(context).collect::<Result<BTreeMap<_, _>>>()?,
        hosts: a.add_hosts.iter().map(|h| parse::host(h)).collect::<Result<_>>()?,
        network: a.network,
        no_cache_for: a.no_cache_filter,
        only_files: output.is_some() && a.tags.is_empty(),
        client: Some(Arc::new(local)),
        build_args: parse::build_args(&a.build_args)?,
        labels: parse::labels(&a.labels)?,
        context: a.context.into(),
        dockerfile: a.file,
        tags: a.tags,
        no_cache: a.no_cache,
        target: a.target,
        pull: a.pull,
        platform: a.platform,
        capture: a.quiet,
        ..Default::default()
    };
    let mut progress = Progress::default();
    // Em silêncio, o que os comandos escreveram só interessa se der errado.
    let mut log = Vec::new();
    let report = build::build(engine, &options, &mut |event| match event {
        BuildEvent::Log(text) => log.extend(text),
        event @ BuildEvent::Warning(_) => show(event, &mut progress),
        _ if a.quiet => {}
        event => show(event, &mut progress),
    })
    .inspect_err(|_| eprint!("{}", String::from_utf8_lossy(&log)))?;

    if let Some(output) = output.filter(|_| !a.quiet || options.only_files) {
        if options.only_files && a.quiet {
            return Ok(0);
        }
        println!("\narquivos entregues: {output}");
        if options.only_files {
            return Ok(0);
        }
    }
    if let Some(file) = &a.iidfile {
        std::fs::write(file, format!("sha256:{}", report.image_id)).with_context(|| format!("gravar {}", file.display()))?;
    }
    if a.quiet {
        println!("sha256:{}", report.image_id);
        return Ok(0);
    }
    println!();
    if report.tags.is_empty() {
        println!("imagem construída: rustdock-build:untagged-{}", report.short_id());
    }
    report.tags.iter().for_each(|tag| println!("imagem construída: {tag}"));
    println!("id: {}", report.short_id());
    println!("manifesto: {}", report.manifest_digest);
    if !report.platforms.is_empty() {
        println!("plataformas: {}", report.platforms.join(", "));
    }
    println!(
        "camadas: {}   tamanho: {}   tempo: {:.1} s   passos do cache: {}",
        report.layers,
        human_size(report.size),
        report.duration_ms as f64 / 1000.0,
        report.cached_steps
    );
    Ok(0)
}

pub fn cache(engine: &Engine, command: BuilderCmd) -> Result<i32> {
    let (older_than, force) = match command {
        BuilderCmd::Du => {
            let all = engine.build_cache();
            let mut table = Table::new(["ID", "TAMANHO", "USADO", "PASSO"], &[1]);
            for c in &all {
                table.row([c.id.chars().take(12).collect(), human_size(c.size), relative_time(&rfc3339(c.used)), short_line(&c.about, 60)]);
            }
            table.print();
            println!("total: {}", human_size(all.iter().map(|c| c.size).sum()));
            return Ok(0);
        }
        BuilderCmd::Prune { older_than, force, .. } => (older_than, force),
    };
    let unused_for = older_than.map(|t| parse_duration(&t).ok_or_else(|| anyhow!("tempo inválido: {t} (use algo como 24h)"))).transpose()?;
    if !force && !confirm("Isto apaga o cache dos builds, e o próximo vai demorar mais. As imagens ficam. Continuar?")? {
        return Ok(0);
    }
    let gone = engine.clear_build_cache(unused_for)?;
    println!("passos removidos: {}", gone.len());
    println!("espaço liberado: {}", human_size(gone.iter().map(|c| c.size).sum()));
    Ok(0)
}
