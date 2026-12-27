//! `build`.

use anyhow::{Context, Result};
use rd_engine::build::{self, BuildEvent, BuildOptions};
use rd_engine::util::human_size;
use rd_engine::Engine;

use crate::args::BuildArgs;
use crate::output::{short_line, Progress};
use crate::parse;

pub fn show(event: BuildEvent, progress: &mut Progress) {
    match event {
        BuildEvent::Step { number, total, text } => println!("[{number}/{total}] {}", short_line(&text, 200)),
        BuildEvent::StepDone { cached: true, .. } => println!("    ✓ do cache"),
        BuildEvent::StepDone { elapsed_ms, .. } => println!("    ✓ concluído em {:.1} s", elapsed_ms as f64 / 1000.0),
        BuildEvent::Download(event) => progress.event(event),
        BuildEvent::Warning(text) => eprintln!("aviso: {text}"),
        // Sem `capture` a saída já vai direto à tela.
        BuildEvent::Log(_) => {}
    }
}

pub fn build(engine: &Engine, a: BuildArgs) -> Result<i32> {
    let options = BuildOptions {
        build_args: parse::build_args(&a.build_args)?,
        labels: parse::labels(&a.labels)?,
        context: a.context,
        dockerfile: a.file,
        tags: a.tags,
        no_cache: a.no_cache,
        target: a.target,
        pull: a.pull,
        platform: a.platform,
        ..Default::default()
    };
    let mut progress = Progress::default();
    let report = build::build(engine, &options, &mut |event| show(event, &mut progress))?;

    if let Some(file) = &a.iidfile {
        std::fs::write(file, format!("sha256:{}", report.image_id)).with_context(|| format!("gravar {}", file.display()))?;
    }
    println!();
    if report.tags.is_empty() {
        println!("imagem construída: rustdock-build:untagged-{}", report.short_id());
    }
    report.tags.iter().for_each(|tag| println!("imagem construída: {tag}"));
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
