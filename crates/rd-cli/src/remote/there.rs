//! O lado de lá: guarda os arquivos que chegam, roda o comando e devolve o
//! que ele fez.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use rd_core::store::Store;
use rd_engine::container::{pack, tar_to, unpack};

use super::PLACE;
use crate::args::RemoteCmd;

/// As variáveis que vieram de quem pediu.
pub const VARIABLES: &str = "variaveis.json";
/// O último envio do projeto do Compose.
pub const MARK: &str = "marca";
/// O que quem pediu apagou da pasta do projeto desde então.
pub const GONE: &str = "apagados.json";
/// As pastas que ficam começam assim; as outras são provisórias.
pub const PROJECT: &str = "projeto-";

/// Um nome só, sem jeito de sair da pasta.
fn plain(name: &str) -> Result<&str> {
    let good = !name.is_empty() && !matches!(name, "." | "..") && !name.contains(['/', '\\', '\0']);
    good.then_some(name).ok_or_else(|| anyhow!("nome de pasta recusado: {name}"))
}

fn place(folder: &str) -> Result<PathBuf> {
    let store = Store::open_default()?;
    plain(folder)?;
    Ok(if folder.starts_with(PROJECT) { store.root().join("remoto").join(folder) } else { store.tmp_dir().join(format!("remoto-{folder}")) })
}

/// Apaga do projeto o que saiu de lá. Uma pasta só some se ficou vazia: o
/// resto é dos contêineres.
fn forget(at: &Path, names: &[String]) -> Result<()> {
    let inside = fs::read_dir(at)?.filter_map(|e| e.ok()).find(|e| e.path().is_dir());
    let Some(root) = inside.map(|e| e.path()) else { return Ok(()) };
    for name in names.iter().rev() {
        if !Path::new(name).components().all(|c| matches!(c, std::path::Component::Normal(_))) {
            bail!("caminho recusado: {name}");
        }
        let path = root.join(name);
        // Um link no caminho levaria para fora da pasta.
        if path.ancestors().skip(1).take_while(|p| *p != root).any(Path::is_symlink) {
            continue;
        }
        let _ = fs::remove_file(&path).or_else(|_| fs::remove_dir(&path));
    }
    Ok(())
}

/// Apaga a pasta provisória quando o comando acaba.
struct Gone(Option<PathBuf>);

impl Drop for Gone {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            let _ = fs::remove_dir_all(path);
        }
    }
}

pub fn run(command: RemoteCmd, again: impl FnOnce(Vec<String>) -> Result<i32>) -> Result<i32> {
    match command {
        RemoteCmd::Version => println!("rustdock {}", env!("CARGO_PKG_VERSION")),
        RemoteCmd::Mark { folder } => println!("marca {}", fs::read_to_string(place(&folder)?.join(MARK)).unwrap_or_default().trim()),
        RemoteCmd::Receive { folder } => {
            let to = place(&folder)?;
            fs::create_dir_all(&to).with_context(|| format!("criar {}", to.display()))?;
            // Pode haver segredo no meio: só o dono entra.
            #[cfg(unix)]
            fs::set_permissions(&to, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
            if let Err(e) = unpack(io::stdin().lock(), &to, None, false) {
                if !folder.starts_with(PROJECT) {
                    let _ = fs::remove_dir_all(&to);
                }
                return Err(e.into());
            }
            if let Ok(bytes) = fs::read(to.join(GONE)) {
                forget(&to, &serde_json::from_slice::<Vec<String>>(&bytes)?)?;
            }
        }
        RemoteCmd::Run { folder, inside, keep, words } => {
            let at = place(&folder)?;
            let _gone = Gone((!keep && !folder.starts_with(PROJECT)).then(|| at.clone()));
            let file = at.join(VARIABLES);
            if let Ok(bytes) = fs::read(&file) {
                fs::remove_file(&file).with_context(|| format!("apagar {}", file.display()))?;
                for (name, value) in serde_json::from_slice::<BTreeMap<String, String>>(&bytes)? {
                    std::env::set_var(name, value);
                }
            }
            if let Some(inside) = &inside {
                std::env::set_current_dir(at.join(plain(inside)?)).context("abrir a pasta do projeto")?;
            }
            let at = at.to_string_lossy();
            return again(words.iter().map(|w| w.replace(PLACE, &at)).collect());
        }
        RemoteCmd::Send { folder, name } => {
            let path = place(&folder)?.join(plain(&name)?);
            // Uma pasta vai só com o que tem dentro.
            let name = if path.is_dir() { Path::new("") } else { Path::new(&name) };
            let mut tar = tar_to(io::BufWriter::new(io::stdout().lock()));
            pack(&mut tar, &path, name, None, &|_| false).with_context(|| format!("ler {}", path.display()))?;
            tar.into_inner()?.flush()?;
        }
        RemoteCmd::Forget { folder } => {
            if folder.starts_with(PROJECT) {
                bail!("a pasta de um projeto não é provisória");
            }
            let path = place(&folder)?;
            if path.is_dir() {
                fs::remove_dir_all(&path).with_context(|| format!("apagar {}", path.display()))?;
            }
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_never_leave_their_place() {
        for bad in ["", ".", "..", "a/b", "../x", r"a\b"] {
            assert!(plain(bad).is_err(), "{bad}");
        }
        assert_eq!(plain("projeto-1a").unwrap(), "projeto-1a");
    }
}
