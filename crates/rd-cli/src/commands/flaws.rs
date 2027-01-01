//! `flaws`: falhas conhecidas nos pacotes das imagens.

use std::path::Path;

use anyhow::{bail, Result};
use chrono::{DateTime, Utc};
use rd_core::flaws::{self, Distro, Info, Level, Report};
use rd_engine::util::friendly_time;
use rd_engine::Engine;
use serde_json::json;

use crate::args::FlawsCmd;
use crate::output::{Progress, Table};

/// Depois destes dias, a lista pode não saber das falhas novas.
const OLD: i64 = 7;

pub fn old(date: &str) -> Option<i64> {
    let days = (Utc::now() - DateTime::parse_from_rfc3339(date).ok()?.with_timezone(&Utc)).num_days();
    (days >= OLD).then_some(days)
}

/// Troca a lista guardada pela do site ou pela que está em `file`.
pub fn update(engine: &Engine, distro: Distro, file: Option<&Path>) -> Result<Info> {
    let root = engine.store.root();
    if let Some(file) = file {
        return Ok(flaws::keep(root, distro, file)?);
    }
    let to = engine.store.temp_path("falhas");
    let done = engine.registry.fetch(&distro.address(), &to).and_then(|_| flaws::keep(root, distro, &to));
    let _ = std::fs::remove_file(&to);
    Ok(done?)
}

/// `2 críticas, 5 altas e 1 sem nota`
pub fn summary(report: &Report, from: Level) -> String {
    let many = |level: Level, n: usize| if n == 1 || level == Level::Unknown { level.name().to_string() } else { format!("{}s", level.name()) };
    let mut parts: Vec<String> = Level::ALL.iter().filter(|l| **l >= from).map(|l| (*l, report.count(*l))).filter(|(_, n)| *n > 0).map(|(l, n)| format!("{n} {}", many(l, n))).collect();
    let last = parts.pop().unwrap_or_else(|| "nenhuma".into());
    if parts.is_empty() { last } else { format!("{} e {last}", parts.join(", ")) }
}

pub fn run(engine: &Engine, command: FlawsCmd) -> Result<i32> {
    match command {
        FlawsCmd::Update { distros, de } => {
            let distros = if distros.is_empty() { Distro::ALL.to_vec() } else { distros.iter().map(|d| Distro::parse(d)).collect::<rd_core::Result<_>>()? };
            if de.is_some() && distros.len() != 1 {
                bail!("com --de, diga de qual distribuição é o arquivo: alpine ou debian");
            }
            for distro in distros {
                if de.is_none() {
                    eprintln!("Baixando a lista do {} (cerca de {} MB)…", distro.name(), distro.megabytes());
                }
                let info = update(engine, distro, de.as_deref())?;
                println!("{}: {} falhas, lista de {}", distro.name(), info.flaws, friendly_time(&info.date));
            }
        }
        FlawsCmd::Ls => {
            let mut table = Table::new(["LISTA", "FALHAS", "DE", "VERSÕES"], &[1]);
            for distro in Distro::ALL {
                table.row(match flaws::info(engine.store.root(), distro) {
                    Some(i) => [distro.name().into(), i.flaws.to_string(), friendly_time(&i.date), i.releases.join(", ")],
                    None => [distro.name().into(), "-".into(), "não baixada".into(), "-".into()],
                });
            }
            table.print();
        }
        FlawsCmd::Check { image, nivel, corrigidas, reprovar, json } => {
            let from = nivel.as_deref().map(Level::parse).transpose()?.unwrap_or(Level::Low);
            let mut progress = Progress::default();
            let report = engine.flaws(&image, &mut |e| progress.event(e))?;
            drop(progress);
            let shown: Vec<_> = report.flaws.iter().filter(|f| f.level >= from && (!corrigidas || !f.fixed.is_empty())).collect();
            let code = i32::from(reprovar && !shown.is_empty());
            if json {
                println!("{}", serde_json::to_string_pretty(&json!({"image": image, "distro": report.distro, "release": report.release, "packages": report.packages, "date": report.date, "flaws": shown}))?);
                return Ok(code);
            }
            if !shown.is_empty() {
                let mut table = Table::new(["GRAVIDADE", "NOTA", "FALHA", "PACOTE", "VERSÃO", "CONSERTADA EM"], &[1]);
                for f in &shown {
                    let fixed = if f.fixed.is_empty() { "ainda sem conserto" } else { &f.fixed };
                    table.row([f.level.name().into(), f.score.map_or("-".into(), |s| format!("{s:.1}").replace('.', ",")), f.id.clone(), f.package.clone(), f.version.clone(), fixed.into()]);
                }
                table.print();
                println!();
            }
            println!("{image}: {} {}, {} pacotes. Falhas: {}.", report.distro.name(), report.release.trim_start_matches('v'), report.packages, summary(&report, from));
            let hidden = report.flaws.len() - shown.len();
            if hidden > 0 {
                println!("{hidden} ficaram de fora pelos filtros; `--nivel minima` mostra todas.");
            }
            println!("Lista de {}. Só os pacotes do sistema são conferidos, não os programas instalados de outro jeito.", friendly_time(&report.date));
            if let Some(days) = old(&report.date) {
                eprintln!("aviso: a lista é de {days} dias atrás; atualize com `rustdock flaws update {}`", report.distro.name().to_lowercase());
            }
            return Ok(code);
        }
    }
    Ok(0)
}
