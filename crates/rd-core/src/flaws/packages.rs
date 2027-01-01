//! Os pacotes instalados em uma imagem aberta, sem rodar nada dela.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

use super::Distro;
use crate::error::{Error, Result};
use crate::layer::resolve_in_root;

/// Uma lista de pacotes de verdade não chega perto disto.
const MOST: u64 = 64 << 20;

/// O que foi compilado junto: um pacote de código vira vários instalados.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Package {
    pub source: String,
    pub version: String,
    pub names: BTreeSet<String>,
}

pub struct Installed {
    pub distro: Distro,
    pub release: String,
    pub packages: Vec<Package>,
}

/// Um arquivo de dentro da imagem; os links nunca saem dela.
fn text(root: &Path, path: &str) -> Result<Option<String>> {
    let place = resolve_in_root(root, Path::new(path), true)?;
    if !fs::symlink_metadata(&place).is_ok_and(|m| m.is_file()) {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    File::open(&place).and_then(|f| f.take(MOST + 1).read_to_end(&mut bytes)).map_err(|e| Error::io(&place, e))?;
    if bytes.len() as u64 > MOST {
        return Err(Error::other(format!("/{path} é grande demais para uma lista de pacotes")));
    }
    Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
}

fn add(all: &mut BTreeMap<(String, String), BTreeSet<String>>, source: &str, version: &str, name: &str) {
    if !name.is_empty() && !version.is_empty() {
        all.entry((source.into(), version.into())).or_default().insert(name.into());
    }
}

/// `P:` nome, `V:` versão, `o:` pacote de código; uma linha vazia separa.
fn apk(text: &str, all: &mut BTreeMap<(String, String), BTreeSet<String>>) {
    for block in text.split("\n\n") {
        let field = |key: &str| block.lines().find_map(|l| l.strip_prefix(key)).unwrap_or("").trim();
        let name = field("P:");
        let source = Some(field("o:")).filter(|s| !s.is_empty()).unwrap_or(name);
        add(all, source, field("V:"), name);
    }
}

fn dpkg(text: &str, all: &mut BTreeMap<(String, String), BTreeSet<String>>) {
    for block in text.split("\n\n") {
        let field = |key: &str| block.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix(':')).unwrap_or("").trim();
        // Removido, mas com a configuração ainda guardada, não conta.
        if !matches!(field("Status").rsplit(' ').next(), Some("installed" | "")) {
            continue;
        }
        let (name, version) = (field("Package"), field("Version"));
        // `Source: glibc (2.36-9)` quando a versão do código é outra.
        let (source, other) = field("Source").split_once('(').map_or((field("Source"), ""), |(s, v)| (s.trim(), v.trim_end_matches(')').trim()));
        add(all, if source.is_empty() { name } else { source }, if other.is_empty() { version } else { other }, name);
    }
}

pub fn installed(root: &Path) -> Result<Installed> {
    let about = match text(root, "etc/os-release")? {
        Some(about) => about,
        None => text(root, "usr/lib/os-release")?.unwrap_or_default(),
    };
    let field = |key: &str| about.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix('=')).unwrap_or("").trim().trim_matches(['"', '\'']);
    let (id, version) = (field("ID"), field("VERSION_ID"));
    let mut all = BTreeMap::new();
    let (distro, release) = match id {
        "alpine" => {
            for place in ["lib/apk/db/installed", "usr/lib/apk/db/installed"] {
                text(root, place)?.iter().for_each(|t| apk(t, &mut all));
            }
            (Distro::Alpine, format!("v{}", version.split('.').take(2).collect::<Vec<_>>().join(".")))
        }
        "debian" => {
            text(root, "var/lib/dpkg/status")?.iter().for_each(|t| dpkg(t, &mut all));
            // As imagens sem shell guardam um arquivo por pacote.
            let folder = resolve_in_root(root, Path::new("var/lib/dpkg/status.d"), true)?;
            for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if !name.ends_with(".md5sums") {
                    text(root, &format!("var/lib/dpkg/status.d/{name}"))?.iter().for_each(|t| dpkg(t, &mut all));
                }
            }
            (Distro::Debian, version.split('.').next().unwrap_or("").to_string())
        }
        "" => return Err(Error::other("esta imagem não diz de qual Linux veio, então não dá para procurar falhas nos pacotes dela")),
        other => return Err(Error::other(format!("ainda não procuro falhas em imagens de {other}; só nas de Alpine e Debian"))),
    };
    // Sem lista não quer dizer sem falhas.
    if all.is_empty() {
        return Err(Error::other("não achei a lista de pacotes desta imagem, então não dá para dizer se ela tem falhas"));
    }
    if version.is_empty() {
        return Err(Error::other(format!("esta imagem usa um {} ainda em teste, que não tem lista de falhas própria", distro.name())));
    }
    let packages = all.into_iter().map(|((source, version), names)| Package { source, version, names }).collect();
    Ok(Installed { distro, release, packages })
}
