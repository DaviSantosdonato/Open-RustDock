//! `update`: troca o programa pela versão publicada, depois de conferir o
//! SHA-256 dela com o `build.json` da mesma publicação.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use rd_engine::util::human_size;
use reqwest::blocking::{Client, Response};
use serde::Deserialize;
use sha2::{Digest, Sha256};

/// De onde vêm as versões: o nome do lugar e o endereço dos arquivos da última.
/// Vale a mais nova das que responderem.
const SOURCES: [(&str, &str); 2] = [
    ("GitHub", "https://github.com/OpenWorld-lab/Open-RustDock/releases/latest/download"),
    ("GitLab", "https://gitlab.com/openworld-lab-group/Open-RustDock/-/releases/permalink/latest/downloads"),
];
const VERSION: &str = env!("CARGO_PKG_VERSION");
const COMMIT: &str = match option_env!("RD_COMMIT") {
    Some(commit) => commit,
    None => "dev",
};

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct BuildInfo {
    version: String,
    commit: String,
    artifacts: BTreeMap<String, Artifact>,
}

#[derive(Debug, Deserialize)]
struct Artifact {
    sha256: String,
    #[serde(default)]
    size: Option<u64>,
}

fn get(client: &Client, source: &str, url: &str) -> Result<Response> {
    let response = client.get(url).send().with_context(|| format!("não deu para falar com o {source}"))?;
    match response.status().as_u16() {
        200..300 => Ok(response),
        404 => bail!("não há versão publicada no {source}"),
        403 | 429 => bail!("o {source} limitou as consultas; tente de novo em alguns minutos"),
        code => bail!("o {source} respondeu com o erro {code}"),
    }
}

/// A versão mais nova entre os lugares que responderam.
fn latest(found: Vec<Result<(usize, BuildInfo)>>) -> Result<(usize, BuildInfo)> {
    let (mut best, mut problems) = (None::<(usize, BuildInfo)>, Vec::new());
    for one in found {
        match one {
            Ok(new) if best.as_ref().is_none_or(|b| number(&new.1.version) > number(&b.1.version)) => best = Some(new),
            Ok(_) => {}
            Err(e) => problems.push(format!("{e:#}")),
        }
    }
    best.ok_or_else(|| anyhow!("não achei uma versão publicada: {}", problems.join("; ")))
}

fn number(version: &str) -> Vec<u64> {
    version.split('.').map(|part| part.parse().unwrap_or(0)).collect()
}

/// O arquivo publicado para este sistema.
fn file_name() -> Result<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => Ok("rustdock.exe"),
        ("linux", "x86_64") => Ok("rustdock-linux-x86_64"),
        ("linux", "aarch64") => Ok("rustdock-linux-aarch64"),
        (os, arch) => bail!("não há programa publicado para {os}/{arch}; compile com `cargo build --release`"),
    }
}

/// Nunca volta para uma versão mais velha. Na mesma versão, compara os commits,
/// porque ela pode ser publicada de novo; quem compilou em casa não tem commit.
fn is_newer(version: &str, commit: &str, published: &BuildInfo) -> bool {
    if number(&published.version) != number(version) {
        return number(&published.version) > number(version);
    }
    if commit == "dev" || published.commit.is_empty() {
        return false;
    }
    let (a, b) = (commit, published.commit.as_str());
    let same = a.len().min(b.len()) >= 7 && (a.starts_with(b) || b.starts_with(a));
    !same
}

pub fn run(only_check: bool) -> Result<i32> {
    let client = Client::builder()
        .user_agent(format!("rustdock-updater/{VERSION}"))
        .connect_timeout(Duration::from_secs(20))
        .build()?;
    let ask = |i: usize| -> Result<(usize, BuildInfo)> {
        let (source, base) = SOURCES[i];
        let info = get(&client, source, &format!("{base}/build.json"))?.json();
        Ok((i, info.with_context(|| format!("o build.json do {source} está errado"))?))
    };
    let (from, info) = latest((0..SOURCES.len()).map(ask).collect())?;
    let (source, base) = SOURCES[from];

    let short = |commit: &str| commit.chars().take(10).collect::<String>();
    println!("versão atual:     {VERSION} (commit {})", short(COMMIT));
    println!("versão publicada: {} (commit {})", info.version, short(&info.commit));
    if !is_newer(VERSION, COMMIT, &info) {
        println!("você já está na versão mais recente");
        return Ok(0);
    }
    if only_check {
        println!("há uma versão nova: rode `rustdock update` para instalar");
        return Ok(0);
    }

    let name = file_name()?;
    let artifact = info.artifacts.get(name).ok_or_else(|| anyhow!("o build.json não tem o SHA-256 de {name}; sem conferir, não instalo"))?;
    let me = std::env::current_exe().context("não deu para achar o programa atual")?;
    clean(&me);
    println!("baixando {name}{}", artifact.size.map(|s| format!(" ({})", human_size(s))).unwrap_or_default());
    let new = beside(&me, "novo");
    let done = download(get(&client, source, &format!("{base}/{name}"))?, &new, &artifact.sha256).and_then(|_| replace(&me, &new));
    if done.is_err() {
        let _ = fs::remove_file(&new);
    }
    done?;
    println!("atualizado para {}; abra o rustdock de novo para usar", info.version);
    Ok(0)
}

fn beside(me: &Path, suffix: &str) -> PathBuf {
    let mut name = me.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{suffix}-{}", std::process::id()));
    me.with_file_name(name)
}

/// No Windows o programa antigo só pode ser apagado depois de fechado.
fn clean(me: &Path) {
    let name = me.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let old = [format!("{name}.antigo-"), format!("{name}.novo-")];
    for entry in me.parent().and_then(|p| fs::read_dir(p).ok()).into_iter().flatten().flatten() {
        if old.iter().any(|o| entry.file_name().to_string_lossy().starts_with(o)) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn download(mut from: impl Read, to: &Path, sha256: &str) -> Result<()> {
    let mut file = File::create(to).with_context(|| format!("não deu para gravar em {}", to.display()))?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let n = from.read(&mut buffer).context("a conexão caiu durante o download")?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
        file.write_all(&buffer[..n]).with_context(|| format!("não deu para gravar em {}", to.display()))?;
    }
    file.sync_all()?;
    let got = hex::encode(hash.finalize());
    if !got.eq_ignore_ascii_case(sha256) {
        bail!("o arquivo baixado não é o publicado (SHA-256 {got}, e não {sha256}); nada foi instalado");
    }
    Ok(())
}

fn replace(me: &Path, new: &Path) -> Result<()> {
    let failed = || format!("não deu para trocar {}", me.display());
    fs::set_permissions(new, fs::metadata(me)?.permissions())?;
    if cfg!(not(windows)) {
        return fs::rename(new, me).with_context(failed);
    }
    // O Windows não deixa cobrir um programa aberto, mas deixa mudar o nome.
    let old = beside(me, "antigo");
    fs::rename(me, &old).with_context(failed)?;
    fs::rename(new, me).with_context(failed).inspect_err(|_| {
        let _ = fs::rename(&old, me);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_commits_and_versions() {
        let full = "1234567890abcdef1234567890abcdef12345678";
        let published = |version: &str, commit: &str| BuildInfo { version: version.into(), commit: commit.into(), ..Default::default() };
        let info = published("0.1.0", full);
        assert!(!is_newer("0.1.0", full, &info) && !is_newer("0.1.0", &full[..10], &info));
        assert!(is_newer("0.1.0", &"f".repeat(40), &info));
        assert!(!is_newer("0.1.0", "dev", &info) && is_newer("0.0.9", "dev", &info));
        let no_commit = published("0.2.0", "");
        assert!(is_newer("0.1.0", full, &no_commit) && !is_newer("0.2.0", full, &no_commit));
        assert!(!is_newer("0.10.0", full, &no_commit), "não volta para uma versão mais velha");
    }

    #[test]
    fn takes_the_newest_of_the_places_that_answered() {
        let at = |i: usize, version: &str| Ok((i, BuildInfo { version: version.into(), ..Default::default() }));
        assert_eq!(latest(vec![at(0, "0.9.0"), at(1, "0.10.0")]).unwrap().0, 1);
        assert_eq!(latest(vec![at(0, "0.2.0"), at(1, "0.2.0")]).unwrap().0, 0);
        assert_eq!(latest(vec![Err(anyhow!("fora do ar")), at(1, "0.1.0")]).unwrap().0, 1);
        assert!(latest(vec![Err(anyhow!("a")), Err(anyhow!("b"))]).unwrap_err().to_string().ends_with("a; b"));
    }

    #[test]
    fn only_installs_the_published_file() {
        let dir = std::env::temp_dir().join(format!("rustdock-update-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let me = dir.join("rustdock");
        fs::write(&me, "velho").unwrap();
        let new = beside(&me, "novo");
        assert!(download(&b"abd"[..], &new, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad").is_err());
        download(&b"abc"[..], &new, "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD").unwrap();
        replace(&me, &new).unwrap();
        assert_eq!(fs::read_to_string(&me).unwrap(), "abc");
        clean(&me);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir_all(&dir).unwrap();
    }
}
