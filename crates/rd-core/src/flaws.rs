//! Falhas conhecidas nos pacotes de uma imagem.
//!
//! A lista pública do OSV é baixada inteira e fica neste computador. A busca
//! acontece aqui: o que há nas imagens não sai da máquina.

mod packages;
mod score;
mod version;
mod zip;

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{Error, Result};
use crate::store::{locked, random_hex};

const LARGEST: u64 = 64 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Distro {
    Alpine,
    Debian,
}

impl Distro {
    pub const ALL: [Distro; 2] = [Distro::Alpine, Distro::Debian];

    pub fn name(self) -> &'static str {
        match self {
            Distro::Alpine => "Alpine",
            Distro::Debian => "Debian",
        }
    }

    pub fn parse(text: &str) -> Result<Distro> {
        Self::ALL.into_iter().find(|d| d.name().eq_ignore_ascii_case(text)).ok_or_else(|| Error::other(format!("não há lista de falhas para '{text}'; use alpine ou debian")))
    }

    /// De onde vem a lista.
    pub fn address(self) -> String {
        format!("https://storage.googleapis.com/osv-vulnerabilities/{}/all.zip", self.name())
    }

    /// O tamanho aproximado do download.
    pub fn megabytes(self) -> u64 {
        match self {
            Distro::Alpine => 10,
            Distro::Debian => 100,
        }
    }

    fn compare(self, a: &str, b: &str) -> std::cmp::Ordering {
        match self {
            Distro::Alpine => version::alpine(a, b),
            Distro::Debian => version::debian(a, b),
        }
    }
}

/// Do mais leve ao mais grave.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    /// A distribuição diz que não chega a ser um problema.
    Minimal,
    Low,
    /// Ainda sem nota: pode ser qualquer coisa.
    Unknown,
    Medium,
    High,
    Critical,
}

impl Level {
    pub const ALL: [Level; 6] = [Level::Critical, Level::High, Level::Medium, Level::Unknown, Level::Low, Level::Minimal];

    pub fn name(self) -> &'static str {
        match self {
            Level::Critical => "crítica",
            Level::High => "alta",
            Level::Medium => "média",
            Level::Unknown => "sem nota",
            Level::Low => "baixa",
            Level::Minimal => "mínima",
        }
    }

    pub fn parse(text: &str) -> Result<Level> {
        let plain = text.to_lowercase().replace('í', "i").replace('é', "e");
        Self::ALL.into_iter().find(|l| l.name().replace('í', "i").replace('é', "e") == plain).ok_or_else(|| Error::other(format!("'{text}' não é uma gravidade; use baixa, media, alta ou critica")))
    }

    fn of(score: f64) -> Level {
        match score {
            s if s >= 9.0 => Level::Critical,
            s if s >= 7.0 => Level::High,
            s if s >= 4.0 => Level::Medium,
            _ => Level::Low,
        }
    }
}

/// De que versão até que versão a falha existe.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Span {
    from: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    fixed: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    last: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Known {
    id: String,
    level: Level,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    score: Option<f64>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    about: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    spans: Vec<Span>,
    /// Só quando a lista diz as versões uma a uma.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    versions: Vec<String>,
}

type List = BTreeMap<String, Vec<Known>>;

/// O que há de uma distribuição neste computador.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Info {
    pub distro: Distro,
    /// Quando a lista mudou pela última vez, e não quando foi baixada.
    pub date: String,
    pub flaws: usize,
    pub releases: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Flaw {
    pub id: String,
    pub level: Level,
    pub score: Option<f64>,
    pub about: String,
    pub package: String,
    pub version: String,
    /// Os pacotes instalados que vieram desse código.
    pub names: Vec<String>,
    /// A versão que conserta; vazia se ainda não há.
    pub fixed: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Report {
    pub distro: Distro,
    pub release: String,
    pub packages: usize,
    pub date: String,
    pub flaws: Vec<Flaw>,
}

impl Report {
    pub fn count(&self, level: Level) -> usize {
        self.flaws.iter().filter(|f| f.level == level).count()
    }
}

fn folder(root: &Path, distro: Distro) -> PathBuf {
    root.join("flaws").join(distro.name().to_lowercase())
}

/// O nome de uma versão vira nome de arquivo, então só passa o que é simples.
fn good_release(release: &str) -> bool {
    !release.is_empty() && release.len() <= 32 && !release.starts_with('.') && release.bytes().all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b))
}

pub fn info(root: &Path, distro: Distro) -> Option<Info> {
    serde_json::from_slice(&fs::read(folder(root, distro).join("info.json")).ok()?).ok()
}

/// O número que todo mundo usa: `DEBIAN-CVE-2024-1` é a CVE-2024-1. Um aviso
/// que só junta CVEs fica de fora, porque cada uma já tem o seu registro.
fn public_id(record: &Value) -> Option<String> {
    let id = record["id"].as_str()?;
    let id = id.strip_prefix("DEBIAN-").or_else(|| id.strip_prefix("ALPINE-")).unwrap_or(id);
    let gathers = !id.starts_with("CVE-") && ["aliases", "upstream", "related"].iter().flat_map(|k| record[*k].as_array().into_iter().flatten()).any(|v| v.as_str().is_some_and(|v| v.contains("CVE-")));
    let good = id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b":_.-".contains(&b));
    (good && !gathers).then(|| id.to_string())
}

fn spans(affected: &Value) -> Vec<Span> {
    let mut all: Vec<Span> = Vec::new();
    for range in affected["ranges"].as_array().into_iter().flatten().filter(|r| r["type"] == "ECOSYSTEM") {
        let mut open = false;
        for event in range["events"].as_array().into_iter().flatten() {
            let value = |key: &str| event[key].as_str().map(String::from);
            if let Some(from) = value("introduced") {
                all.push(Span { from, ..Default::default() });
                open = true;
            } else if let Some(span) = all.last_mut().filter(|_| open) {
                if let Some(fixed) = value("fixed") {
                    (span.fixed, open) = (fixed, false);
                } else if let Some(last) = value("last_affected") {
                    (span.last, open) = (last, false);
                }
            }
        }
    }
    all
}

/// Uma frase curta, sem quebras nem sinais que mexam com o terminal.
fn about(record: &Value) -> String {
    let text = ["summary", "details"].iter().filter_map(|k| record[*k].as_str()).find(|t| !t.trim().is_empty()).unwrap_or("");
    let text: String = text.split_whitespace().collect::<Vec<_>>().join(" ").chars().filter(|c| !c.is_control()).collect();
    if text.chars().count() <= 200 { text } else { text.chars().take(199).collect::<String>() + "…" }
}

fn grade(record: &Value, affected: &Value) -> (Level, Option<f64>) {
    let vectors = [&affected["severity"], &record["severity"]].into_iter().flat_map(|s| s.as_array().into_iter().flatten());
    let score = score::of(vectors.filter_map(|s| Some((s["type"].as_str()?, s["score"].as_str()?))));
    let urgency = affected["ecosystem_specific"]["urgency"].as_str().unwrap_or("").trim_end_matches('*');
    let level = match (urgency, score) {
        ("unimportant", _) => Level::Minimal,
        (_, Some(score)) => Level::of(score),
        ("low", _) => Level::Low,
        ("medium", _) => Level::Medium,
        ("high", _) => Level::High,
        _ => Level::Unknown,
    };
    (level, score)
}

/// Lê a lista baixada e guarda só o que a busca usa. A anterior continua se
/// esta não servir.
pub fn keep(root: &Path, distro: Distro, zip: &Path) -> Result<Info> {
    let mut releases: BTreeMap<String, List> = BTreeMap::new();
    let (mut date, mut count) = (String::new(), 0);
    let prefix = format!("{}:", distro.name());
    zip::each(File::open(zip).map_err(|e| Error::io(zip, e))?, LARGEST, |name, bytes| {
        if !name.ends_with(".json") {
            return Ok(());
        }
        let record: Value = serde_json::from_slice(bytes).map_err(|e| Error::other(format!("a lista de falhas veio estragada em {name}: {e}")))?;
        let modified = record["modified"].as_str().unwrap_or("");
        if modified > date.as_str() {
            date = modified.to_string();
        }
        if record["withdrawn"].is_string() {
            return Ok(());
        }
        let Some(id) = public_id(&record) else { return Ok(()) };
        let about = about(&record);
        let before = count;
        for affected in record["affected"].as_array().into_iter().flatten() {
            let package = &affected["package"];
            let Some(release) = package["ecosystem"].as_str().and_then(|e| e.strip_prefix(&prefix)).filter(|r| good_release(r)) else { continue };
            let Some(name) = package["name"].as_str() else { continue };
            let spans = spans(affected);
            let versions = if spans.is_empty() { affected["versions"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(String::from)).collect() } else { Vec::new() };
            if spans.is_empty() && versions.is_empty() {
                continue;
            }
            let (level, score) = grade(&record, affected);
            releases.entry(release.into()).or_default().entry(name.into()).or_default().push(Known { id: id.clone(), level, score, about: about.clone(), spans, versions });
            count = before + 1;
        }
        Ok(())
    })?;
    if count == 0 {
        return Err(Error::other(format!("este arquivo não traz falhas do {}", distro.name())));
    }
    let info = Info { distro, date, flaws: count, releases: releases.keys().cloned().collect() };
    let place = folder(root, distro);
    let all = root.join("flaws");
    fs::create_dir_all(&all).map_err(|e| Error::io(&all, e))?;
    locked(&all.join("lock"), || {
        let new = all.join(format!("nova-{}", random_hex(6)));
        let write = |name: &str, bytes: Vec<u8>| fs::write(new.join(name), bytes).map_err(|e| Error::io(new.join(name), e));
        let done = fs::create_dir(&new).map_err(|e| Error::io(&new, e)).and_then(|()| {
            for (release, list) in &releases {
                write(&format!("{release}.json"), serde_json::to_vec(list)?)?;
            }
            write("info.json", serde_json::to_vec(&info)?)?;
            if place.exists() {
                fs::remove_dir_all(&place).map_err(|e| Error::io(&place, e))?;
            }
            fs::rename(&new, &place).map_err(|e| Error::io(&place, e))
        });
        if done.is_err() {
            let _ = fs::remove_dir_all(&new);
        }
        done
    })?;
    Ok(info)
}

impl Known {
    /// Se esta versão tem a falha, e em qual ela foi consertada.
    fn hits(&self, distro: Distro, version: &str) -> Option<&str> {
        if self.versions.iter().any(|v| v == version) {
            return Some("");
        }
        let inside = |s: &&Span| {
            (s.from == "0" || distro.compare(version, &s.from).is_ge()) && (s.fixed.is_empty() || distro.compare(version, &s.fixed).is_lt()) && (s.last.is_empty() || distro.compare(version, &s.last).is_le())
        };
        self.spans.iter().find(inside).map(|s| s.fixed.as_str())
    }
}

/// De qual distribuição é a lista que a imagem usa.
pub fn needs(image: &Path) -> Result<Distro> {
    Ok(packages::installed(image)?.distro)
}

/// Procura as falhas da imagem aberta em `image`.
pub fn check(root: &Path, image: &Path) -> Result<Report> {
    let found = packages::installed(image)?;
    let (distro, name) = (found.distro, found.distro.name());
    let Some(info) = info(root, distro) else {
        return Err(Error::other(format!("falta a lista de falhas do {name}; baixe com `rustdock flaws update {}`", name.to_lowercase())));
    };
    let place = folder(root, distro).join(format!("{}.json", found.release));
    if !good_release(&found.release) || !place.is_file() {
        return Err(Error::other(format!("a lista guardada não cobre o {name} {}", found.release.trim_start_matches('v'))));
    }
    let list: List = serde_json::from_slice(&fs::read(&place).map_err(|e| Error::io(&place, e))?)
        .map_err(|_| Error::Corrupt(format!("a lista de falhas do {name}; baixe de novo com `rustdock flaws update {}`", name.to_lowercase())))?;
    let mut flaws = Vec::new();
    for package in &found.packages {
        // O kernel é o do computador: na imagem ficam só os cabeçalhos.
        if package.source == "linux" || package.source == "linux-headers" {
            continue;
        }
        for known in list.get(&package.source).into_iter().flatten() {
            let Some(fixed) = known.hits(distro, &package.version) else { continue };
            flaws.push(Flaw {
                id: known.id.clone(),
                level: known.level,
                score: known.score,
                about: known.about.clone(),
                package: package.source.clone(),
                version: package.version.clone(),
                names: package.names.iter().cloned().collect(),
                fixed: fixed.into(),
            });
        }
    }
    let rank = |f: &Flaw| (std::cmp::Reverse(f.level), std::cmp::Reverse((f.score.unwrap_or(0.0) * 10.0) as u32));
    flaws.sort_by(|a, b| rank(a).cmp(&rank(b)).then_with(|| a.package.cmp(&b.package)).then_with(|| b.id.cmp(&a.id)));
    flaws.dedup_by(|a, b| a.id == b.id && a.package == b.package && a.version == b.version);
    let packages = found.packages.iter().map(|p| p.names.len()).sum();
    Ok(Report { distro, release: found.release, packages, date: info.date, flaws })
}
