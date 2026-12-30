//! A versão publicada: achar, conferir o SHA-256 com o `build.json` da mesma
//! publicação e pôr no lugar do programa. Usado pelo terminal e pelo aplicativo.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use reqwest::blocking::{Client, Response};
use serde::Deserialize;
use sha2::{Digest, Sha256};

/// De onde vêm as versões: o nome do lugar e o endereço dos arquivos da última.
/// Vale a mais nova das que responderem.
const SOURCES: [(&str, &str); 3] = [
    ("GitHub", "https://github.com/OpenWorld-lab/Open-RustDock/releases/latest/download"),
    ("GitLab", "https://gitlab.com/openworld-lab-group/Open-RustDock/-/releases/permalink/latest/downloads"),
    ("GitHub (DaviSantosdonato)", "https://github.com/DaviSantosdonato/Open-RustDock/releases/latest/download"),
];
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const COMMIT: &str = match option_env!("RD_COMMIT") {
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

/// O que está publicado.
pub struct Published {
    pub version: String,
    pub commit: String,
    pub newer: bool,
    source: usize,
    artifacts: BTreeMap<String, Artifact>,
}

fn client() -> Result<Client> {
    Ok(Client::builder().user_agent(format!("rustdock-updater/{VERSION}")).connect_timeout(Duration::from_secs(20)).build()?)
}

/// Pergunta a todos os lugares.
pub fn check() -> Result<Published> {
    let client = client()?;
    let ask = |i: usize| -> Result<(usize, BuildInfo)> {
        let (source, base) = SOURCES[i];
        let info = get(&client, source, &format!("{base}/build.json"))?.json();
        Ok((i, info.with_context(|| format!("o build.json do {source} está errado"))?))
    };
    let (source, info) = latest((0..SOURCES.len()).map(ask).collect())?;
    Ok(Published { newer: is_newer(VERSION, COMMIT, &info), version: info.version, commit: info.commit, source, artifacts: info.artifacts })
}

impl Published {
    fn artifact(&self, name: &str) -> Result<&Artifact> {
        self.artifacts.get(name).ok_or_else(|| anyhow!("o build.json não tem o SHA-256 de {name}; sem conferir, não instalo"))
    }

    pub fn size(&self, name: &str) -> Option<u64> {
        self.artifacts.get(name)?.size
    }

    fn fetch(&self, name: &str, to: &Path) -> Result<()> {
        let (artifact, (source, base)) = (self.artifact(name)?, SOURCES[self.source]);
        download(get(&client()?, source, &format!("{base}/{name}"))?, to, &artifact.sha256)
    }

    /// Baixa o arquivo `name` e troca o programa `me` por ele.
    pub fn install(&self, name: &str, me: &Path) -> Result<()> {
        clean(me);
        let new = beside(me, "novo");
        let done = self.fetch(name, &new).and_then(|()| replace(me, &new));
        if done.is_err() {
            let _ = fs::remove_file(&new);
        }
        done
    }

    /// Baixa um `.tar.gz` e troca os programas que estiverem ao lado de `me`.
    pub fn install_pack(&self, name: &str, me: &Path, programs: &[&str]) -> Result<()> {
        clean(me);
        let pack = pack_beside(me);
        let done = self.fetch(name, &pack).and_then(|()| swap_from_pack(&pack, me, programs));
        let _ = fs::remove_file(&pack);
        if done.is_err() {
            programs.iter().for_each(|p| clean(&me.with_file_name(p)));
        }
        done
    }
}

fn swap_from_pack(pack: &Path, me: &Path, programs: &[&str]) -> Result<()> {
    // Primeiro tira todos: se faltar um, nada muda.
    let mut ready = Vec::new();
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(File::open(pack)?));
    for entry in tar.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        let Some(program) = programs.iter().find(|p| path.file_name().is_some_and(|n| n == **p)).filter(|_| entry.header().entry_type().is_file()) else { continue };
        let at = me.with_file_name(program);
        let new = beside(&at, "novo");
        std::io::copy(&mut entry, &mut File::create(&new)?)?;
        ready.push((at, new));
    }
    let done = if ready.len() == programs.len() {
        ready.iter().try_for_each(|(at, new)| if at.exists() { replace(at, new) } else { Ok(fs::rename(new, at)?) })
    } else {
        Err(anyhow!("o arquivo publicado não tem todos os programas"))
    };
    for (_, new) in ready {
        let _ = fs::remove_file(new);
    }
    done
}

/// Com nome próprio: o programa novo sai dele com o final `novo`.
fn pack_beside(me: &Path) -> PathBuf {
    beside(me, "pacote")
}

fn beside(me: &Path, suffix: &str) -> PathBuf {
    let mut name = me.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{suffix}-{}", std::process::id()));
    me.with_file_name(name)
}

/// No Windows o programa antigo só pode ser apagado depois de fechado.
pub fn clean(me: &Path) {
    let name = me.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let old = ["antigo", "novo", "pacote"].map(|end| format!("{name}.{end}-"));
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

/// Põe um programa no lugar, mesmo que o antigo esteja aberto.
pub fn put(to: &Path, bytes: &[u8]) -> Result<()> {
    let failed = || format!("não deu para gravar em {}", to.display());
    fs::create_dir_all(to.parent().unwrap_or(to)).with_context(failed)?;
    let new = beside(to, "novo");
    let done = fs::write(&new, bytes).with_context(failed).and_then(|()| if to.is_file() { replace(to, &new) } else { fs::rename(&new, to).with_context(failed) });
    if done.is_err() {
        let _ = fs::remove_file(&new);
    }
    done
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
        assert_eq!(latest(vec![Err(anyhow!("fora do ar")), at(1, "0.4.0"), at(2, "0.4.1")]).unwrap().0, 2);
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

    #[test]
    fn a_pack_swaps_every_program_or_none() {
        let dir = std::env::temp_dir().join(format!("rustdock-pack-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(Vec::new(), Default::default()));
        for name in ["open-rustdock/a", "open-rustdock/b", "open-rustdock/LEIA"] {
            let mut h = tar::Header::new_gnu();
            h.set_size(4);
            h.set_mode(0o755);
            tar.append_data(&mut h, name, &b"novo"[..]).unwrap();
        }
        let (pack, me) = (pack_beside(&dir.join("a")), dir.join("a"));
        fs::write(&pack, tar.into_inner().unwrap().finish().unwrap()).unwrap();
        fs::write(&me, "velho").unwrap();
        fs::write(dir.join("b"), "velho").unwrap();
        assert!(swap_from_pack(&pack, &me, &["a", "c"]).is_err());
        assert_eq!(fs::read_to_string(&me).unwrap(), "velho");
        swap_from_pack(&pack, &me, &["a", "b"]).unwrap();
        assert_eq!((fs::read_to_string(&me).unwrap(), fs::read_to_string(dir.join("b")).unwrap()), ("novo".into(), "novo".into()));
        assert!(!dir.join("LEIA").exists());
        fs::remove_dir_all(&dir).unwrap();
    }
}
