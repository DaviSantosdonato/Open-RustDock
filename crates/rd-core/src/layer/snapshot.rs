//! Cria uma camada com a diferença entre dois momentos da mesma pasta.

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use flate2::write::GzEncoder;
use flate2::Compression;
use tar::{Builder, EntryType, Header};

use super::attrs::Attrs;
use super::{shared_inode, LayerDiff, WHITEOUT};
use crate::digest::Hashing;
use crate::error::{Error, Result};

pub(super) const PAX_CAPABILITY: &str = "SCHILY.xattr.security.capability";

#[derive(Clone, Debug, PartialEq, Eq)]
enum Kind {
    /// Tamanho e versão: a versão muda a cada escrita, mesmo que o programa
    /// ponha a data antiga de volta.
    File { size: u64, version: (u64, i64, i64) },
    Dir,
    Symlink(PathBuf),
}

#[derive(Clone, Debug)]
struct Item {
    kind: Kind,
    attrs: Attrs,
    inode: Option<(u64, u64)>,
}

impl Item {
    fn read(path: &Path) -> Result<Option<Item>> {
        let meta = match fs::symlink_metadata(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            other => other.map_err(|e| Error::io(path, e))?,
        };
        let kind = if meta.is_dir() {
            Kind::Dir
        } else if meta.is_symlink() {
            Kind::Symlink(fs::read_link(path).map_err(|e| Error::io(path, e))?)
        } else if meta.is_file() {
            Kind::File { size: meta.len(), version: version(&meta) }
        } else {
            return Ok(None);
        };
        Ok(Some(Item { kind, attrs: Attrs::of(path, &meta), inode: shared_inode(&meta) }))
    }

    fn same(&self, other: &Item) -> bool {
        // A data de um link não diz nada: só o destino importa.
        let (a, b) = (&self.attrs, &other.attrs);
        let dates = a.mtime == b.mtime || matches!(self.kind, Kind::Symlink(_));
        self.kind == other.kind && dates && (a.mode, a.uid, a.gid) == (b.mode, b.uid, b.gid)
    }
}

#[cfg(unix)]
fn version(meta: &fs::Metadata) -> (u64, i64, i64) {
    use std::os::unix::fs::MetadataExt;
    (meta.ino(), meta.ctime(), meta.ctime_nsec())
}

#[cfg(not(unix))]
fn version(_: &fs::Metadata) -> (u64, i64, i64) {
    (0, 0, 0)
}

/// Como uma pasta estava num certo momento, sem o conteúdo dos arquivos.
#[derive(Clone, Debug, Default)]
pub struct Snapshot(BTreeMap<PathBuf, Item>);

impl Snapshot {
    pub fn take(root: &Path) -> Result<Snapshot> {
        let mut items = BTreeMap::new();
        let mut todo = vec![PathBuf::new()];
        while let Some(dir) = todo.pop() {
            let full = root.join(&dir);
            for child in fs::read_dir(&full).map_err(|e| Error::io(&full, e))? {
                let path = dir.join(child.map_err(|e| Error::io(&full, e))?.file_name());
                let Some(item) = Item::read(&root.join(&path))? else { continue };
                if item.kind == Kind::Dir {
                    todo.push(path.clone());
                }
                items.insert(path, item);
            }
        }
        Ok(Snapshot(items))
    }

    /// Nada entrou, saiu ou mudou entre os dois momentos.
    pub fn same(&self, other: &Snapshot) -> bool {
        self.0.len() == other.0.len() && self.0.iter().zip(&other.0).all(|((a, x), (b, y))| a == b && x.same(y))
    }

    fn has_dir(&self, path: &Path) -> bool {
        path.as_os_str().is_empty() || self.0.get(path).is_some_and(|i| i.kind == Kind::Dir)
    }
}

/// Grava em `out` a camada que leva de `before` a `after`. O conteúdo vem de
/// `root`, que está como em `after`.
pub fn write_layer(before: &Snapshot, after: &Snapshot, root: &Path, out: &Path) -> Result<LayerDiff> {
    let file = File::create(out).map_err(|e| Error::io(out, e))?;
    let failed = |e: io::Error| Error::Layer(format!("não deu para gravar: {e}"));
    let mut tar = Builder::new(Hashing::new(GzEncoder::new(Hashing::new(file), Compression::new(6))));

    // Primeiro o que saiu. Se a pasta inteira saiu, basta dizer isso dela.
    for path in before.0.keys().filter(|p| !after.0.contains_key(*p)) {
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else { continue };
        if after.has_dir(parent) {
            let mut mark = OsString::from(WHITEOUT);
            mark.push(name);
            let mut header = header(0o644, 0, 0, 0);
            tar.append_data(&mut header, parent.join(mark), io::empty()).map_err(failed)?;
        }
    }

    // Depois o que entrou ou mudou. A ordem do mapa põe a pasta antes dos filhos.
    let mut names: HashMap<(u64, u64), &Path> = HashMap::new();
    for (path, item) in &after.0 {
        if before.0.get(path).is_some_and(|old| old.same(item)) {
            continue;
        }
        append(&mut tar, root, path, item, &mut names).map_err(|e| Error::io(root.join(path), e))?;
    }

    let (gzip, diff_id, uncompressed_size) = tar.into_inner().map_err(failed)?.finish();
    let (file, digest, size) = gzip.finish().map_err(failed)?.finish();
    file.sync_all().map_err(failed)?;
    Ok(LayerDiff { diff_id, digest, size, uncompressed_size })
}

/// Todos os campos preenchidos: em branco, outros programas recusam a camada.
fn header(mode: u32, uid: u32, gid: u32, time: u64) -> Header {
    let mut header = Header::new_gnu();
    header.set_mode(mode);
    header.set_uid(uid.into());
    header.set_gid(gid.into());
    header.set_mtime(time);
    header.set_size(0);
    header
}

fn append<'a>(
    tar: &mut Builder<impl Write>,
    root: &Path,
    path: &'a Path,
    item: &Item,
    names: &mut HashMap<(u64, u64), &'a Path>,
) -> io::Result<()> {
    let time = u64::try_from(item.attrs.mtime.unix_seconds()).unwrap_or(0);
    let mut header = header(item.attrs.mode, item.attrs.uid, item.attrs.gid, time);
    match &item.kind {
        Kind::Dir => {
            header.set_entry_type(EntryType::Directory);
            tar.append_data(&mut header, path, io::empty())
        }
        Kind::Symlink(target) => {
            header.set_entry_type(EntryType::Symlink);
            tar.append_link(&mut header, path, target)
        }
        Kind::File { size, .. } => {
            if let Some(inode) = item.inode {
                if let Some(first) = names.get(&inode) {
                    header.set_entry_type(EntryType::Link);
                    return tar.append_link(&mut header, path, first);
                }
                names.insert(inode, path);
            }
            if let Some(value) = &item.attrs.capability {
                tar.append_pax_extensions([(PAX_CAPABILITY, value.as_slice())])?;
            }
            header.set_size(*size);
            tar.append_data(&mut header, path, File::open(root.join(path))?.take(*size))
        }
    }
}
