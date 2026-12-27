//! Camadas: a imagem é uma pilha de arquivos tar, cada um com o que mudou
//! sobre o anterior. Aqui elas são abertas numa pasta só e também criadas,
//! comparando a pasta antes e depois de um passo do build.
//!
//! Um arquivo vazio `.wh.nome` apaga `nome`, e `.wh..wh..opq` esvazia a pasta.

mod attrs;
mod decode;
mod extract;
mod snapshot;

use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::digest::Digest;
use crate::error::{Error, Result};

pub use attrs::Attrs;
pub use decode::decoded;
pub use extract::extract_layer;
pub use snapshot::{write_layer, Snapshot};

const WHITEOUT: &str = ".wh.";
const OPAQUE: &str = ".wh..wh..opq";

/// Uma camada recém-criada.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LayerDiff {
    /// sha256 do tar aberto (vai em `rootfs.diff_ids`).
    pub diff_id: Digest,
    /// sha256 do arquivo compactado, que é o nome dele no registro.
    pub digest: Digest,
    pub size: u64,
    pub uncompressed_size: u64,
}

/// O caminho dentro da raiz, sem `/` na frente. `None` é a própria raiz.
/// `..` é recusado: nenhuma imagem honesta precisa dele.
pub fn sanitize_tar_path(path: &Path) -> Result<Option<PathBuf>> {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::RootDir | Component::CurDir => {}
            Component::Normal(name) if !cfg!(windows) || !name.to_string_lossy().contains([':', '\\']) => out.push(name),
            _ => return Err(Error::Layer(format!("caminho recusado: {}", path.display()))),
        }
    }
    Ok((!out.as_os_str().is_empty()).then_some(out))
}

/// Onde `path` fica de verdade, com `root` no papel de `/`. Os links são
/// seguidos sem nunca sair de `root`; o do final, só com `follow_final`.
pub fn resolve_in_root(root: &Path, path: &Path, follow_final: bool) -> Result<PathBuf> {
    enum Step {
        Up,
        Into(OsString),
    }
    fn steps(path: &Path) -> impl DoubleEndedIterator<Item = Step> + '_ {
        path.components().filter_map(|part| match part {
            Component::ParentDir => Some(Step::Up),
            Component::Normal(name) => Some(Step::Into(name.to_os_string())),
            _ => None,
        })
    }

    let mut todo: VecDeque<Step> = steps(path).collect();
    let mut done: Vec<OsString> = Vec::new();
    let mut links = 0;
    while let Some(step) = todo.pop_front() {
        let Step::Into(name) = step else {
            done.pop();
            continue;
        };
        let here: PathBuf = root.iter().chain(done.iter().map(|d| d.as_os_str())).chain([name.as_os_str()]).collect();
        let is_link = fs::symlink_metadata(&here).is_ok_and(|m| m.is_symlink());
        if !is_link || (todo.is_empty() && !follow_final) {
            done.push(name);
            continue;
        }
        links += 1;
        if links > 40 {
            return Err(Error::Layer(format!("links em círculo em {}", path.display())));
        }
        let target = fs::read_link(&here).map_err(|e| Error::io(&here, e))?;
        if target.has_root() {
            done.clear();
        }
        for step in steps(&target).rev() {
            todo.push_front(step);
        }
    }
    Ok(root.iter().chain(done.iter().map(|d| d.as_os_str())).collect())
}

fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
}

/// Apaga o que houver no caminho, sem seguir links. Não existir também serve.
pub fn remove_any(path: &Path) -> Result<()> {
    let gone = if is_real_dir(path) { fs::remove_dir_all(path) } else { fs::remove_file(path) };
    match gone {
        Err(e) if !matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => Err(Error::io(path, e)),
        _ => Ok(()),
    }
}

/// Garante uma pasta de verdade no caminho, trocando o que estiver lá.
fn make_dir(path: &Path) -> Result<()> {
    if is_real_dir(path) {
        return Ok(());
    }
    remove_any(path)?;
    fs::create_dir_all(path).map_err(|e| Error::io(path, e))
}

#[cfg(unix)]
pub fn symlink(target: &Path, link: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(windows)]
pub fn symlink(target: &Path, link: &Path) -> io::Result<()> {
    use std::os::windows::fs::{symlink_dir, symlink_file};
    if link.parent().is_some_and(|dir| dir.join(target).is_dir()) {
        symlink_dir(target, link)
    } else {
        symlink_file(target, link)
    }
}

/// Identidade de um arquivo com mais de um nome (hardlink).
#[cfg(unix)]
fn shared_inode(meta: &fs::Metadata) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    (meta.is_file() && meta.nlink() > 1).then(|| (meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn shared_inode(_: &fs::Metadata) -> Option<(u64, u64)> {
    None
}

/// Copia um arquivo ou uma pasta inteira com permissões, donos, datas e links.
/// O que já existir no destino continua lá, a não ser onde os nomes coincidem.
pub fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent).map_err(|e| Error::io(parent, e))?;
    }
    copy_entry(from, to, &mut HashMap::new())
}

fn copy_entry(from: &Path, to: &Path, names: &mut HashMap<(u64, u64), PathBuf>) -> Result<()> {
    let meta = fs::symlink_metadata(from).map_err(|e| Error::io(from, e))?;
    let kind = meta.file_type();
    if kind.is_dir() {
        make_dir(to)?;
        for child in fs::read_dir(from).map_err(|e| Error::io(from, e))? {
            let name = child.map_err(|e| Error::io(from, e))?.file_name();
            copy_entry(&from.join(&name), &to.join(&name), names)?;
        }
    } else if kind.is_symlink() {
        remove_any(to)?;
        let target = fs::read_link(from).map_err(|e| Error::io(from, e))?;
        symlink(&target, to).map_err(|e| Error::io(to, e))?;
    } else if kind.is_file() {
        remove_any(to)?;
        if let Some(inode) = shared_inode(&meta) {
            if names.get(&inode).is_some_and(|first| fs::hard_link(first, to).is_ok()) {
                return Ok(());
            }
            names.insert(inode, to.to_path_buf());
        }
        fs::copy(from, to).map_err(|e| Error::io(to, e))?;
    } else {
        // Dispositivos, filas e sockets são de quem está rodando.
        return Ok(());
    }
    Attrs::of(from, &meta).apply(to).map_err(|e| Error::io(to, e))
}

#[cfg(test)]
mod tests;
