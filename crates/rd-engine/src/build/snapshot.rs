//! Fotografia (metadados) do rootfs antes/depois de um `RUN` e geração da
//! camada tar.gz pela diferença — sem copiar a árvore inteira a cada passo.
//!
//! A detecção de mudança compara tipo, permissões, dono, tamanho, mtime,
//! ctime, inode e alvo de link. É o mesmo critério prático de um snapshotter:
//! qualquer escrita/chmod/chown/link cria uma entrada diferente.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::Path;

use flate2::write::GzEncoder;
use flate2::Compression;
use rd_core::digest::Digest;
use rd_core::error::{Error, Result};
use rd_core::layer::LayerDiff;
use sha2::{Digest as _, Sha256};
use tar::{Builder, EntryType, Header};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EntryKind {
    File,
    Dir,
    Symlink,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct EntryMeta {
    pub kind: EntryKind,
    pub mode: u32,
    pub size: u64,
    pub mtime_sec: i64,
    pub mtime_nsec: u32,
    pub ctime_sec: i64,
    pub ctime_nsec: u32,
    pub uid: u32,
    pub gid: u32,
    pub ino: u64,
    pub dev: u64,
    pub link: Option<String>,
}

#[cfg(unix)]
pub(crate) fn meta_from(path: &Path, fs_meta: &fs::Metadata) -> Option<EntryMeta> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let ft = fs_meta.file_type();
    let kind = if ft.is_symlink() {
        EntryKind::Symlink
    } else if ft.is_dir() {
        EntryKind::Dir
    } else if ft.is_file() {
        EntryKind::File
    } else if ft.is_fifo() || ft.is_socket() || ft.is_block_device() || ft.is_char_device() {
        // fifos, sockets e dispositivos não entram em camada tar
        return None;
    } else {
        return None;
    };
    let link = if kind == EntryKind::Symlink {
        Some(fs::read_link(path).ok()?.to_string_lossy().to_string())
    } else {
        None
    };
    Some(EntryMeta {
        kind,
        mode: fs_meta.mode() & 0o7777,
        size: if kind == EntryKind::File { fs_meta.len() } else { 0 },
        mtime_sec: fs_meta.mtime(),
        mtime_nsec: fs_meta.mtime_nsec() as u32,
        ctime_sec: fs_meta.ctime(),
        ctime_nsec: fs_meta.ctime_nsec() as u32,
        uid: fs_meta.uid(),
        gid: fs_meta.gid(),
        ino: fs_meta.ino(),
        dev: fs_meta.dev(),
        link,
    })
}

#[cfg(not(unix))]
pub(crate) fn meta_from(path: &Path, fs_meta: &fs::Metadata) -> Option<EntryMeta> {
    let ft = fs_meta.file_type();
    let kind = if ft.is_symlink() {
        EntryKind::Symlink
    } else if ft.is_dir() {
        EntryKind::Dir
    } else if ft.is_file() {
        EntryKind::File
    } else {
        return None;
    };
    let link = if kind == EntryKind::Symlink {
        Some(fs::read_link(path).ok()?.to_string_lossy().to_string())
    } else {
        None
    };
    let (mtime_sec, mtime_nsec) = fs_meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| (d.as_secs() as i64, d.subsec_nanos()))
        .unwrap_or((0, 0));
    Some(EntryMeta {
        kind,
        mode: if kind == EntryKind::Dir { 0o755 } else { 0o644 },
        size: if kind == EntryKind::File { fs_meta.len() } else { 0 },
        mtime_sec,
        mtime_nsec,
        ctime_sec: 0,
        ctime_nsec: 0,
        uid: 0,
        gid: 0,
        ino: 0,
        dev: 0,
        link,
    })
}

/// Percorre `root` sem seguir links simbólicos e devolve `caminho relativo
/// ("a/b") -> metadados`. Pastas vazias entram; sockets/fifos/dispositivos não.
pub(crate) fn snapshot_tree(root: &Path) -> Result<BTreeMap<String, EntryMeta>> {
    let mut out = BTreeMap::new();
    if !root.exists() {
        return Ok(out);
    }
    let mut stack: Vec<(std::path::PathBuf, String)> = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, rel)) = stack.pop() {
        let rd = match fs::read_dir(&dir) {
            Ok(r) => r,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(Error::io(&dir, e)),
        };
        for entry in rd {
            let entry = entry.map_err(|e| Error::io(&dir, e))?;
            let name = entry.file_name().to_string_lossy().to_string();
            let child_rel = if rel.is_empty() { name } else { format!("{rel}/{name}") };
            let path = entry.path();
            let m = match fs::symlink_metadata(&path) {
                Ok(m) => m,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(Error::io(&path, e)),
            };
            let Some(meta) = meta_from(&path, &m) else { continue };
            if meta.kind == EntryKind::Dir {
                stack.push((path, child_rel.clone()));
            }
            out.insert(child_rel, meta);
        }
    }
    Ok(out)
}

struct HashingWriter<W: Write> {
    inner: W,
    hasher: Sha256,
    written: u64,
}

impl<W: Write> HashingWriter<W> {
    fn new(inner: W) -> Self {
        HashingWriter { inner, hasher: Sha256::new(), written: 0 }
    }
    fn finish(self) -> (W, Digest, u64) {
        (
            self.inner,
            Digest::from_hex(&hex::encode(self.hasher.finalize())).expect("sha256 válido"),
            self.written,
        )
    }
}

impl<W: Write> Write for HashingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.hasher.update(&buf[..n]);
        self.written += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Diz se a entrada mudou entre duas fotografias.
///
/// Para arquivos regulares vale tudo (inclusive ctime e inode, que pegam
/// reescritas de mesmo tamanho). Para pastas e symlinks, ctime/inode ficam de
/// fora: pastas e links restaurados por cópia (artefatos do runtime antes de
/// fotografar o "depois") trocam de inode sem mudança real; para pastas valem
/// modo, dono e mtime, e para links o alvo.
pub(crate) fn entry_changed(old: &EntryMeta, new: &EntryMeta) -> bool {
    if old.kind != new.kind || old.mode != new.mode || old.uid != new.uid || old.gid != new.gid {
        return true;
    }
    match new.kind {
        EntryKind::File => {
            old.size != new.size
                || old.mtime_sec != new.mtime_sec
                || old.mtime_nsec != new.mtime_nsec
                || old.ctime_sec != new.ctime_sec
                || old.ctime_nsec != new.ctime_nsec
                || old.ino != new.ino
                || old.dev != new.dev
        }
        EntryKind::Dir => old.mtime_sec != new.mtime_sec || old.mtime_nsec != new.mtime_nsec,
        EntryKind::Symlink => old.link != new.link,
    }
}

fn parent_key(key: &str) -> Option<&str> {
    key.rsplit_once('/').map(|(p, _)| p)
}

/// Gera o `tar.gz` da diferença `before -> after` lendo os conteúdos de
/// `rootfs` (que já está no estado "depois"). Devolve os digests da camada.
pub(crate) fn diff_layer(
    before: &BTreeMap<String, EntryMeta>,
    after: &BTreeMap<String, EntryMeta>,
    rootfs: &Path,
    out_path: &Path,
) -> Result<LayerDiff> {
    // 1) whiteouts: o que existia antes e sumiu (só o topo da subárvore removida)
    let mut whiteouts: Vec<&str> = Vec::new();
    for key in before.keys() {
        if after.contains_key(key) {
            continue;
        }
        let top_removed = match parent_key(key) {
            Some(parent) => before.contains_key(parent) && !after.contains_key(parent),
            None => false,
        };
        if !top_removed {
            whiteouts.push(key.as_str());
        }
    }
    whiteouts.sort_unstable();

    // 2) entradas novas ou alteradas, pais antes dos filhos
    let mut changed: Vec<(&str, &EntryMeta)> = after
        .iter()
        .filter(|(k, m)| match before.get(*k) {
            Some(old) => entry_changed(old, m),
            None => true,
        })
        .map(|(k, m)| (k.as_str(), m))
        .collect();
    changed.sort_by(|a, b| {
        let da = a.0.matches('/').count();
        let db = b.0.matches('/').count();
        da.cmp(&db).then_with(|| a.0.cmp(b.0))
    });

    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent).map_err(|e| Error::io(parent, e))?;
    }
    let file = File::create(out_path).map_err(|e| Error::io(out_path, e))?;

    let gz_hasher = HashingWriter::new(file);
    let gz = GzEncoder::new(gz_hasher, Compression::new(6));
    let raw_hasher = HashingWriter::new(gz);
    let mut builder = Builder::new(raw_hasher);
    builder.mode(tar::HeaderMode::Deterministic);

    // whiteouts primeiro (mais seguro quando um nome troca de tipo)
    for key in &whiteouts {
        let (parent, name) = match key.rsplit_once('/') {
            Some((p, n)) => (p, n),
            None => ("", *key),
        };
        let wh_rel = if parent.is_empty() {
            format!(".wh.{name}")
        } else {
            format!("{parent}/.wh.{name}")
        };
        let mut header = Header::new_gnu();
        header.set_entry_type(EntryType::Regular);
        header.set_mode(0o644);
        header.set_size(0);
        header.set_mtime(0);
        header.set_uid(0);
        header.set_gid(0);
        builder
            .append_data(&mut header, &wh_rel, io::empty())
            .map_err(|e| Error::Layer(format!("não deu para gravar whiteout {wh_rel}: {e}")))?;
    }

    for (key, meta) in &changed {
        let src = rootfs.join(key);
        let mut header = Header::new_gnu();
        header.set_mtime(meta.mtime_sec.max(0) as u64);
        header.set_uid(meta.uid as u64);
        header.set_gid(meta.gid as u64);
        match meta.kind {
            EntryKind::Dir => {
                header.set_entry_type(EntryType::Directory);
                header.set_mode(meta.mode);
                header.set_size(0);
                builder
                    .append_data(&mut header, *key, io::empty())
                    .map_err(|e| Error::Layer(format!("não deu para gravar pasta {key}: {e}")))?;
            }
            EntryKind::File => {
                header.set_entry_type(EntryType::Regular);
                header.set_mode(meta.mode);
                header.set_size(meta.size);
                let f = File::open(&src).map_err(|e| Error::io(&src, e))?;
                builder
                    .append_data(&mut header, *key, f.take(meta.size))
                    .map_err(|e| Error::Layer(format!("não deu para gravar arquivo {key}: {e}")))?;
            }
            EntryKind::Symlink => {
                header.set_entry_type(EntryType::Symlink);
                header.set_mode(meta.mode);
                header.set_size(0);
                let target = meta.link.as_deref().unwrap_or("");
                builder
                    .append_link(&mut header, *key, target)
                    .map_err(|e| Error::Layer(format!("não deu para gravar link {key}: {e}")))?;
            }
        }
    }

    let raw_hasher = builder.into_inner().map_err(|e| Error::Layer(format!("tar: {e}")))?;
    let (gz, diff_id, uncompressed_size) = raw_hasher.finish();
    let gz_hasher = gz.finish().map_err(|e| Error::Layer(format!("gzip: {e}")))?;
    let (file, digest, size) = gz_hasher.finish();
    file.sync_all().ok();

    Ok(LayerDiff { diff_id, digest, size, uncompressed_size })
}
