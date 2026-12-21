//! Camadas OCI: extração segura direto no rootfs unido (com whiteouts) e
//! geração de camadas novas a partir da diferença entre dois rootfs.
//!
//! O rootfs de uma imagem é montado aplicando as camadas em ordem sobre uma
//! pasta comum, exatamente como o kernel veria: links simbólicos resolvidos
//! dentro da raiz (estilo chroot), `.wh.<nome>` apaga o alvo e
//! `.wh..wh..opq` esvazia a pasta. Nada de caminhos que escapam da raiz.

use std::collections::{BTreeMap, VecDeque};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Component, Path, PathBuf};

use flate2::read::MultiGzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use tar::{Builder, EntryType, Header};

use crate::digest::Digest;
use crate::error::{Error, Result};

/// Resultado de gerar uma camada tar.gz.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LayerDiff {
    /// sha256 do tar sem compactar (vai em `rootfs.diff_ids`).
    pub diff_id: Digest,
    /// sha256 do tar.gz (é o digest do blob no registro).
    pub digest: Digest,
    /// Tamanho do .tar.gz em bytes.
    pub size: u64,
    /// Tamanho do tar sem compactar.
    pub uncompressed_size: u64,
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

/// Normaliza o caminho de uma entrada de tar: sem raiz, sem `.`, sem `..`,
/// sem NUL. Devolve `None` para entradas vazias (a raiz).
pub fn sanitize_tar_path(path: &Path) -> Result<Option<PathBuf>> {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(_) => {
                // "C:" em tar feito no Windows: não faz sentido dentro do rootfs
                return Err(Error::Layer(format!("caminho com unidade do Windows: {}", path.display())));
            }
            Component::RootDir | Component::CurDir => continue,
            Component::ParentDir => {
                return Err(Error::Layer(format!("caminho com '..' recusado: {}", path.display())));
            }
            Component::Normal(c) => {
                let s = c.to_string_lossy();
                if s.contains('\0') {
                    return Err(Error::Layer("caminho com byte nulo".into()));
                }
                #[cfg(windows)]
                {
                    if s.contains('\\') || s.contains(':') {
                        return Err(Error::Layer(format!("nome inválido no Windows: {s}")));
                    }
                }
                out.push(c);
            }
        }
    }
    if out.as_os_str().is_empty() {
        Ok(None)
    } else {
        Ok(Some(out))
    }
}

/// Resolve um caminho relativo dentro de `root` seguindo links simbólicos
/// como se `root` fosse o `/` (nunca sai de `root`).
pub fn resolve_in_root(root: &Path, rel: &Path, follow_final: bool) -> Result<PathBuf> {
    let mut queue: VecDeque<String> = VecDeque::new();
    for part in rel.to_string_lossy().split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        queue.push_back(part.to_string());
    }
    let mut resolved: Vec<String> = Vec::new();
    let mut links = 0usize;
    while let Some(tok) = queue.pop_front() {
        if tok == ".." {
            resolved.pop();
            continue;
        }
        let is_last = queue.is_empty();
        let candidate = join_tokens(root, &resolved, Some(&tok));
        let meta = fs::symlink_metadata(&candidate);
        if let Ok(m) = &meta {
            if m.file_type().is_symlink() && (!is_last || follow_final) {
                links += 1;
                if links > 64 {
                    return Err(Error::Layer(format!(
                        "muitos links simbólicos ao resolver {}",
                        rel.display()
                    )));
                }
                let target = fs::read_link(&candidate).map_err(|e| Error::io(&candidate, e))?;
                let t = target.to_string_lossy().to_string();
                let target_abs = t.starts_with('/');
                let mut tokens: Vec<String> = t
                    .split('/')
                    .filter(|p| !p.is_empty() && *p != ".")
                    .map(|p| p.to_string())
                    .collect();
                if target_abs {
                    resolved.clear();
                }
                while let Some(tok) = tokens.pop() {
                    queue.push_front(tok);
                }
                continue;
            }
        }
        resolved.push(tok);
    }
    Ok(join_tokens(root, &resolved, None))
}

fn join_tokens(root: &Path, resolved: &[String], last: Option<&str>) -> PathBuf {
    let mut p = root.to_path_buf();
    for t in resolved {
        p.push(t);
    }
    if let Some(l) = last {
        p.push(l);
    }
    p
}

fn remove_entry(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(m) => {
            if m.is_dir() && !m.file_type().is_symlink() {
                fs::remove_dir_all(path).map_err(|e| Error::io(path, e))?;
            } else {
                let _ = set_mode(path, 0o700);
                fs::remove_file(path).map_err(|e| Error::io(path, e))?;
            }
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Error::io(path, e)),
    }
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) -> io::Result<()> {
    Ok(())
}

fn ensure_dir(host: &Path, mode: u32) -> Result<()> {
    match fs::symlink_metadata(host) {
        Ok(m) if m.is_dir() && !m.file_type().is_symlink() => {}
        Ok(_) => {
            remove_entry(host)?;
            fs::create_dir_all(host).map_err(|e| Error::io(host, e))?;
        }
        Err(_) => fs::create_dir_all(host).map_err(|e| Error::io(host, e))?,
    }
    let _ = set_mode(host, mode | 0o700);
    Ok(())
}

struct CountingReader<R: Read> {
    inner: R,
    hasher: Sha256,
    read: u64,
}

impl<R: Read> Read for CountingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.hasher.update(&buf[..n]);
        self.read += n as u64;
        Ok(n)
    }
}

/// Extrai uma camada (tar ou tar.gz) diretamente sobre `rootfs`, aplicando
/// whiteouts. Devolve o `diff_id` (sha256 do tar descompactado).
///
/// `expected_diff_id`, quando dado, é conferido ao final.
pub fn extract_layer<R: Read>(
    reader: R,
    rootfs: &Path,
    expected_diff_id: Option<&Digest>,
) -> Result<Digest> {
    fs::create_dir_all(rootfs).map_err(|e| Error::io(rootfs, e))?;
    let mut buf = BufReader::new(reader);
    let is_gzip = {
        let head = buf.fill_buf().map_err(|e| Error::io(rootfs, e))?;
        head.len() >= 2 && head[0] == 0x1f && head[1] == 0x8b
    };
    let mut counter = CountingReader {
        inner: if is_gzip {
            Box::new(MultiGzDecoder::new(buf)) as Box<dyn Read>
        } else {
            Box::new(buf) as Box<dyn Read>
        },
        hasher: Sha256::new(),
        read: 0,
    };

    // Pastas com permissão final aplicada só no fim (para dar tempo de escrever dentro).
    let mut dir_modes: Vec<(PathBuf, u32)> = Vec::new();
    {
        let mut archive = tar::Archive::new(&mut counter);
        let entries = archive.entries().map_err(|e| Error::Layer(format!("tar inválido: {e}")))?;
        for entry in entries {
            let mut entry = entry.map_err(|e| Error::Layer(format!("tar inválido: {e}")))?;
            let raw_path = entry.path().map_err(|e| Error::Layer(format!("caminho inválido no tar: {e}")))?.into_owned();
            let Some(rel) = sanitize_tar_path(&raw_path)? else { continue };
            let kind = entry.header().entry_type();
            let mode = entry.header().mode().unwrap_or(if kind.is_dir() { 0o755 } else { 0o644 }) & 0o7777;
            let file_name = rel.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();

            // Whiteouts
            let parent_rel = rel.parent().map(|p| p.to_path_buf()).unwrap_or_default();
            if file_name == ".wh..wh..opq" {
                let dir = resolve_in_root(rootfs, &parent_rel, true)?;
                if let Ok(md) = fs::symlink_metadata(&dir) {
                    if md.is_dir() && !md.file_type().is_symlink() {
                        let _ = set_mode(&dir, 0o700);
                        if let Ok(rd) = fs::read_dir(&dir) {
                            for child in rd.flatten() {
                                remove_entry(&child.path())?;
                            }
                        }
                    }
                }
                continue;
            }
            if let Some(target_name) = file_name.strip_prefix(".wh.") {
                if target_name.starts_with(".wh.") {
                    continue; // metadados internos do Docker (ex.: .wh..wh.plnk)
                }
                let dir = resolve_in_root(rootfs, &parent_rel, true)?;
                remove_entry(&dir.join(target_name))?;
                continue;
            }

            let parent_host = resolve_in_root(rootfs, &parent_rel, true)?;
            match kind {
                EntryType::Directory => {
                    let host = resolve_in_root(rootfs, &rel, true)?;
                    ensure_dir(&host, mode)?;
                    dir_modes.push((host, mode));
                }
                EntryType::Regular | EntryType::Continuous | EntryType::GNUSparse => {
                    ensure_dir(&parent_host, 0o755)?;
                    let host = parent_host.join(&file_name);
                    remove_entry(&host)?;
                    let mut out = File::create(&host).map_err(|e| Error::io(&host, e))?;
                    io::copy(&mut entry, &mut out).map_err(|e| Error::io(&host, e))?;
                    drop(out);
                    let _ = set_mode(&host, mode);
                }
                EntryType::Symlink => {
                    ensure_dir(&parent_host, 0o755)?;
                    let host = parent_host.join(&file_name);
                    remove_entry(&host)?;
                    let target = entry
                        .link_name()
                        .map_err(|e| Error::Layer(format!("link simbólico inválido: {e}")))?
                        .ok_or_else(|| Error::Layer(format!("link simbólico sem destino: {}", rel.display())))?
                        .into_owned();
                    symlink(&target, &host)?;
                }
                EntryType::Link => {
                    ensure_dir(&parent_host, 0o755)?;
                    let host = parent_host.join(&file_name);
                    remove_entry(&host)?;
                    let target_rel_raw = entry
                        .link_name()
                        .map_err(|e| Error::Layer(format!("hardlink inválido: {e}")))?
                        .ok_or_else(|| Error::Layer(format!("hardlink sem destino: {}", rel.display())))?
                        .into_owned();
                    let target_rel = sanitize_tar_path(&target_rel_raw)?
                        .ok_or_else(|| Error::Layer("hardlink para a raiz".into()))?;
                    let target_host = resolve_in_root(rootfs, &target_rel, true)?;
                    if fs::hard_link(&target_host, &host).is_err() {
                        // sistemas de arquivos sem hardlink (ou alvo ainda ausente): copia
                        if fs::symlink_metadata(&target_host).map(|m| m.is_file()).unwrap_or(false) {
                            fs::copy(&target_host, &host).map_err(|e| Error::io(&host, e))?;
                        } else {
                            return Err(Error::Layer(format!(
                                "hardlink {} -> {} não pôde ser criado",
                                rel.display(),
                                target_rel.display()
                            )));
                        }
                    }
                }
                // dispositivos, FIFOs e cabeçalhos especiais não são criados
                _ => {}
            }
        }
    }

    // Drena o resto do stream para o diff_id incluir todo o tar (inclusive o padding).
    io::copy(&mut counter, &mut io::sink()).map_err(|e| Error::Layer(format!("erro lendo camada: {e}")))?;
    let diff_id = Digest::from_hex(&hex::encode(counter.hasher.finalize())).expect("sha256 válido");
    if let Some(expected) = expected_diff_id {
        if &diff_id != expected {
            return Err(Error::DigestMismatch {
                what: "diff_id da camada".into(),
                expected: expected.encoded(),
                actual: diff_id.encoded(),
            });
        }
    }

    // Aplica as permissões finais das pastas (de baixo para cima).
    for (dir, mode) in dir_modes.into_iter().rev() {
        let _ = set_mode(&dir, mode);
    }
    let _ = counter.read;
    Ok(diff_id)
}

#[cfg(unix)]
fn symlink(target: &Path, link: &Path) -> Result<()> {
    std::os::unix::fs::symlink(target, link).map_err(|e| Error::io(link, e))
}

#[cfg(windows)]
fn symlink(target: &Path, link: &Path) -> Result<()> {
    // No Windows (usado só em testes do núcleo), escolhe pelo alvo existente.
    let resolved = link.parent().map(|p| p.join(target)).unwrap_or_else(|| target.to_path_buf());
    let res = if resolved.is_dir() {
        std::os::windows::fs::symlink_dir(target, link)
    } else {
        std::os::windows::fs::symlink_file(target, link)
    };
    res.map_err(|e| Error::io(link, e))
}

// ---------------------------------------------------------------------------
// Cópia de árvore (para rootfs de contêiner e snapshots de build)
// ---------------------------------------------------------------------------

/// Copia `src` para `dst` preservando permissões, links simbólicos e mtime.
pub fn copy_tree(src: &Path, dst: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(src).map_err(|e| Error::io(src, e))?;
    copy_entry(src, dst, &meta)
}

#[allow(deprecated)]
fn copy_entry(src: &Path, dst: &Path, meta: &fs::Metadata) -> Result<()> {
    let ft = meta.file_type();
    if ft.is_symlink() {
        let target = fs::read_link(src).map_err(|e| Error::io(src, e))?;
        if let Some(parent) = dst.parent() {
            ensure_dir(parent, 0o755)?;
        }
        let _ = fs::remove_file(dst);
        symlink(&target, dst)?;
        preserve_owner(dst, meta);
        return Ok(());
    }
    if ft.is_dir() {
        ensure_dir(dst, 0o755)?;
        let mut children: Vec<_> = fs::read_dir(src)
            .map_err(|e| Error::io(src, e))?
            .filter_map(|e| e.ok())
            .collect();
        children.sort_by_key(|e| e.file_name());
        for child in children {
            let cmeta = child.metadata().map_err(|e| Error::io(child.path(), e))?;
            copy_entry(&child.path(), &dst.join(child.file_name()), &cmeta)?;
        }
        // permissões e mtime da pasta depois dos filhos
        let mode = mode_of(meta);
        let _ = set_mode(dst, mode | 0o700);
        let mtime = filetime::FileTime::from_last_modification_time(meta);
        let _ = filetime::set_file_mtime(dst, mtime);
        preserve_owner(dst, meta);
        let _ = set_mode(dst, mode);
        return Ok(());
    }
    if ft.is_file() {
        if let Some(parent) = dst.parent() {
            ensure_dir(parent, 0o755)?;
        }
        let _ = fs::remove_file(dst);
        fs::copy(src, dst).map_err(|e| Error::io(dst, e))?;
        preserve_owner(dst, meta);
        let _ = set_mode(dst, mode_of(meta));
        let mtime = filetime::FileTime::from_last_modification_time(meta);
        let _ = filetime::set_file_mtime(dst, mtime);
        return Ok(());
    }
    // sockets, FIFOs e dispositivos são ignorados
    Ok(())
}

/// Mantém o dono (uid/gid) das entradas copiadas quando o processo tem permissão
/// (root). Sem permissão, simplesmente ignora — igual a um `cp` comum.
#[cfg(unix)]
fn preserve_owner(path: &Path, meta: &fs::Metadata) {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    let Ok(c) = std::ffi::CString::new(path.as_os_str().as_bytes()) else { return };
    unsafe {
        libc::lchown(c.as_ptr(), meta.uid(), meta.gid());
    }
}

#[cfg(not(unix))]
fn preserve_owner(_path: &Path, _meta: &fs::Metadata) {}

fn mode_of(meta: &fs::Metadata) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o7777
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        if meta.is_dir() { 0o755 } else { 0o644 }
    }
}

// ---------------------------------------------------------------------------
// Diff entre dois rootfs -> nova camada tar.gz
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
enum Kind {
    File,
    Dir,
    Symlink,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Meta {
    kind: Kind,
    mode: u32,
    size: u64,
    mtime_sec: i64,
    mtime_nsec: u32,
    uid: u32,
    gid: u32,
    link: Option<String>,
}

#[cfg(unix)]
fn owner_of(meta: &fs::Metadata) -> (u32, u32) {
    use std::os::unix::fs::MetadataExt;
    (meta.uid(), meta.gid())
}

#[cfg(not(unix))]
fn owner_of(_meta: &fs::Metadata) -> (u32, u32) {
    (0, 0)
}

fn scan_tree(root: &Path) -> Result<BTreeMap<String, Meta>> {
    let mut out = BTreeMap::new();
    if !root.exists() {
        return Ok(out);
    }
    let mut stack = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, rel)) = stack.pop() {
        let rd = match fs::read_dir(&dir) {
            Ok(r) => r,
            Err(e) => return Err(Error::io(&dir, e)),
        };
        for entry in rd {
            let entry = entry.map_err(|e| Error::io(&dir, e))?;
            let name = entry.file_name().to_string_lossy().to_string();
            let child_rel = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
            let path = entry.path();
            let meta = fs::symlink_metadata(&path).map_err(|e| Error::io(&path, e))?;
            let ft = meta.file_type();
            let kind = if ft.is_symlink() {
                Kind::Symlink
            } else if ft.is_dir() {
                Kind::Dir
            } else if ft.is_file() {
                Kind::File
            } else {
                Kind::Other
            };
            let mtime = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
            let (mtime_sec, mtime_nsec) = match mtime {
                Some(d) => (d.as_secs() as i64, d.subsec_nanos()),
                None => (0, 0),
            };
            let link = if ft.is_symlink() {
                Some(fs::read_link(&path).map_err(|e| Error::io(&path, e))?.to_string_lossy().to_string())
            } else {
                None
            };
            if kind == Kind::Dir {
                stack.push((path, child_rel.clone()));
            }
            let (uid, gid) = owner_of(&meta);
            if kind != Kind::Other {
                out.insert(
                    child_rel,
                    Meta { kind, mode: mode_of(&meta), size: if ft.is_file() { meta.len() } else { 0 }, mtime_sec, mtime_nsec, uid, gid, link },
                );
            }
        }
    }
    Ok(out)
}

fn parent_key(key: &str) -> Option<&str> {
    key.rsplit_once('/').map(|(p, _)| p)
}

/// Gera um `tar.gz` com a diferença entre `prev` (pode não existir) e `cur`:
/// arquivos novos ou alterados entram inteiros; o que sumiu vira `.wh.<nome>`.
/// Devolve os digests da camada e grava o `.tar.gz` em `out_path`.
pub fn diff_to_layer(prev: Option<&Path>, cur: &Path, out_path: &Path) -> Result<LayerDiff> {
    let prev_map = match prev {
        Some(p) if p.exists() => scan_tree(p)?,
        _ => BTreeMap::new(),
    };
    let cur_map = scan_tree(cur)?;

    // whiteouts: caminhos que existiam e sumiram (só o topo da subárvore removida)
    let mut whiteouts: Vec<String> = Vec::new();
    for key in prev_map.keys() {
        if !cur_map.contains_key(key) {
            let top_removed = match parent_key(key) {
                Some(parent) => prev_map.contains_key(parent) && !cur_map.contains_key(parent),
                None => false,
            };
            if !top_removed {
                whiteouts.push(key.clone());
            }
        }
    }
    whiteouts.sort();

    let mut changed: Vec<String> = Vec::new();
    for (key, meta) in &cur_map {
        match prev_map.get(key) {
            None => changed.push(key.clone()),
            Some(old) => {
                if old != meta {
                    changed.push(key.clone());
                }
            }
        }
    }
    // pastas e arquivos novos primeiro (pais antes dos filhos); whiteouts por último?
    // Whiteouts primeiro é mais seguro quando um nome é trocado de tipo (pasta -> arquivo).
    changed.sort_by(|a, b| {
        let da = a.matches('/').count();
        let db = b.matches('/').count();
        da.cmp(&db).then_with(|| a.cmp(b))
    });

    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent).map_err(|e| Error::io(parent, e))?;
    }
    let file = File::create(out_path).map_err(|e| Error::io(out_path, e))?;

    // camadas: arquivo <- (sha256 comprimido) <- gzip <- (sha256 sem comprimir) <- tar
    let gz_hasher = HashingWriter::new(file);
    let gz = GzEncoder::new(gz_hasher, Compression::new(6));
    let raw_hasher = HashingWriter::new(gz);
    let mut builder = Builder::new(raw_hasher);
    builder.mode(tar::HeaderMode::Deterministic);

    let append_whiteout = |builder: &mut Builder<HashingWriter<GzEncoder<HashingWriter<File>>>>, key: &str| -> Result<()> {
        let (parent, name) = match key.rsplit_once('/') {
            Some((p, n)) => (p, n),
            None => ("", key),
        };
        let wh_rel = if parent.is_empty() { format!(".wh.{name}") } else { format!("{parent}/.wh.{name}") };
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
        Ok(())
    };

    for key in &whiteouts {
        if cur_map.contains_key(key) {
            continue;
        }
        append_whiteout(&mut builder, key)?;
    }

    for key in &changed {
        let meta = &cur_map[key];
        let src = cur.join(key);
        let mut header = Header::new_gnu();
        header.set_mtime(meta.mtime_sec.max(0) as u64);
        header.set_uid(meta.uid as u64);
        header.set_gid(meta.gid as u64);
        match meta.kind {
            Kind::Dir => {
                header.set_entry_type(EntryType::Directory);
                header.set_mode(meta.mode);
                header.set_size(0);
                builder
                    .append_data(&mut header, key, io::empty())
                    .map_err(|e| Error::Layer(format!("não deu para gravar pasta {key}: {e}")))?;
            }
            Kind::File => {
                header.set_entry_type(EntryType::Regular);
                header.set_mode(meta.mode);
                header.set_size(meta.size);
                let f = File::open(&src).map_err(|e| Error::io(&src, e))?;
                builder
                    .append_data(&mut header, key, f.take(meta.size))
                    .map_err(|e| Error::Layer(format!("não deu para gravar arquivo {key}: {e}")))?;
            }
            Kind::Symlink => {
                header.set_entry_type(EntryType::Symlink);
                header.set_mode(meta.mode);
                header.set_size(0);
                let target = meta.link.as_deref().unwrap_or("");
                builder
                    .append_link(&mut header, key, target)
                    .map_err(|e| Error::Layer(format!("não deu para gravar link {key}: {e}")))?;
            }
            Kind::Other => {}
        }
    }

    let raw_hasher = builder.into_inner().map_err(|e| Error::Layer(format!("tar: {e}")))?;
    let (gz, diff_id, uncompressed_size) = raw_hasher.finish();
    let gz_hasher = gz.finish().map_err(|e| Error::Layer(format!("gzip: {e}")))?;
    let (file, digest, size) = gz_hasher.finish();
    file.sync_all().ok();

    Ok(LayerDiff { diff_id, digest, size, uncompressed_size })
}

/// Cria uma camada tar.gz a partir de uma pasta de "palco" (usada pelo COPY).
pub fn layer_from_stage(stage: &Path, out_path: &Path) -> Result<LayerDiff> {
    diff_to_layer(None, stage, out_path)
}

/// Verifica se um arquivo é um tar.gz de camada válido? (não usado em produção;
/// mantido para testes e ferramentas).

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rd-layer-{name}-{}", crate::store::random_hex(4)));
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn add_file(root: &Path, rel: &str, data: &[u8]) {
        let p = root.join(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(p, data).unwrap();
    }

    /// Tar (sem gzip) com um único arquivo regular e caminho cru, sem as
    /// validações do crate `tar` — para testar caminhos maliciosos.
    #[allow(dead_code)]
    fn raw_tar_entry(name: &str, data: &[u8]) -> Vec<u8> {
        let mut header = [0u8; 512];
        header[..name.len()].copy_from_slice(name.as_bytes());
        header[100..108].copy_from_slice(b"0000644\0");
        header[108..116].copy_from_slice(b"0000000\0");
        header[116..124].copy_from_slice(b"0000000\0");
        let size = format!("{:011o}\0", data.len());
        header[124..136].copy_from_slice(size.as_bytes());
        header[136..148].copy_from_slice(b"00000000000\0");
        header[148..156].copy_from_slice(b"        ");
        header[156] = b'0';
        let sum: u32 = header.iter().map(|b| *b as u32).sum();
        let chk = format!("{:06o}\0 ", sum);
        header[148..156].copy_from_slice(chk.as_bytes());
        let mut out = header.to_vec();
        out.extend_from_slice(data);
        let rem = (512 - (data.len() % 512)) % 512;
        out.resize(out.len() + rem, 0);
        out.extend_from_slice(&[0u8; 1024]);
        out
    }

    fn build_tar_gz(entries: &[(&str, EntryType, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let gz = GzEncoder::new(&mut out, Compression::default());
            let mut b = Builder::new(gz);
            for (path, kind, data) in entries {
                let mut h = Header::new_gnu();
                h.set_entry_type(*kind);
                h.set_mode(if *kind == EntryType::Directory { 0o755 } else { 0o644 });
                h.set_size(data.len() as u64);
                h.set_mtime(0);
                b.append_data(&mut h, path, *data).unwrap();
            }
            b.finish().unwrap();
        }
        out
    }

    #[test]
    fn extracts_layers_with_whiteouts() {
        let dir = tmp("wh");
        let rootfs = dir.join("rootfs");
        let l1 = build_tar_gz(&[
            ("etc", EntryType::Directory, b""),
            ("etc/a.txt", EntryType::Regular, b"a"),
            ("etc/b.txt", EntryType::Regular, b"b"),
            ("dir", EntryType::Directory, b""),
            ("dir/velho.txt", EntryType::Regular, b"velho"),
        ]);
        extract_layer(&l1[..], &rootfs, None).unwrap();
        assert_eq!(fs::read(rootfs.join("etc/a.txt")).unwrap(), b"a");

        // camada 2: apaga a.txt, esvazia dir/, cria c.txt
        let l2 = build_tar_gz(&[
            ("etc/.wh.a.txt", EntryType::Regular, b""),
            ("dir/.wh..wh..opq", EntryType::Regular, b""),
            ("etc/c.txt", EntryType::Regular, b"c"),
        ]);
        extract_layer(&l2[..], &rootfs, None).unwrap();
        assert!(!rootfs.join("etc/a.txt").exists());
        assert_eq!(fs::read(rootfs.join("etc/b.txt")).unwrap(), b"b");
        assert!(!rootfs.join("dir/velho.txt").exists());
        assert!(rootfs.join("dir").is_dir());
        assert_eq!(fs::read(rootfs.join("etc/c.txt")).unwrap(), b"c");
        let _ = fs::remove_dir_all(&dir);
    }

    #[allow(deprecated)]
    #[test]
    fn diff_roundtrip_with_delete() {
        let dir = tmp("diff");
        let prev = dir.join("prev");
        let cur = dir.join("cur");
        fs::create_dir_all(&prev).unwrap();
        fs::create_dir_all(&cur).unwrap();
        add_file(&prev, "a.txt", b"igual");
        add_file(&prev, "b.txt", b"some");
        add_file(&prev, "sub/c.txt", b"muda");
        add_file(&cur, "a.txt", b"igual");
        add_file(&cur, "sub/c.txt", b"mudou!");
        add_file(&cur, "novo/d.txt", b"novo");
        // mesma mtime para a.txt para não aparecer como alterado
        let t = filetime::FileTime::from_unix_time(1_700_000_000, 0);
        filetime::set_file_mtime(prev.join("a.txt"), t).unwrap();
        filetime::set_file_mtime(cur.join("a.txt"), t).unwrap();

        let layer = dir.join("l.tar.gz");
        let diff = diff_to_layer(Some(&prev), &cur, &layer).unwrap();
        // aplica sobre uma cópia de prev
        let merged = dir.join("merged");
        copy_tree(&prev, &merged).unwrap();
        let bytes = fs::read(&layer).unwrap();
        assert_eq!(&Digest::sha256_bytes(&bytes), &diff.digest);
        let got = extract_layer(&bytes[..], &merged, Some(&diff.diff_id)).unwrap();
        assert_eq!(got, diff.diff_id);
        assert_eq!(fs::read(merged.join("sub/c.txt")).unwrap(), b"mudou!");
        assert!(!merged.join("b.txt").exists());
        assert_eq!(fs::read(merged.join("novo/d.txt")).unwrap(), b"novo");
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn follows_symlinks_inside_root_and_blocks_escape() {
        let dir = tmp("links");
        let rootfs = dir.join("rootfs");
        let l1 = build_tar_gz(&[("usr", EntryType::Directory, b""), ("usr/bin", EntryType::Directory, b"")]);
        extract_layer(&l1[..], &rootfs, None).unwrap();
        // link /bin -> usr/bin
        std::os::unix::fs::symlink("usr/bin", rootfs.join("bin")).unwrap();
        // camada escreve em bin/ola (através do link) e tenta escapar com ../../
        let l2 = build_tar_gz(&[("bin/ola", EntryType::Regular, b"oi")]);
        extract_layer(&l2[..], &rootfs, None).unwrap();
        assert_eq!(fs::read(rootfs.join("usr/bin/ola")).unwrap(), b"oi");
        // entrada com .. é recusada (tar cru: o crate `tar` não monta caminho com `..`)
        let bad = raw_tar_entry("../fora.txt", b"x");
        let err = extract_layer(&bad[..], &rootfs, None).unwrap_err();
        assert!(err.to_string().contains(".."), "{err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_absolute_prefix_is_stripped() {
        // tar com caminho absoluto (montado à mão): extrai relativo à raiz (sem escapar)
        let dir = tmp("abs");
        let rootfs = dir.join("rootfs");
        let mut header = [0u8; 512];
        let name = b"/etc/abs.txt";
        header[..name.len()].copy_from_slice(name);
        header[100..108].copy_from_slice(b"0000644\0");
        header[108..116].copy_from_slice(b"0000000\0");
        header[116..124].copy_from_slice(b"0000000\0");
        header[124..136].copy_from_slice(b"00000000002\0");
        header[136..148].copy_from_slice(b"00000000000\0");
        header[148..156].copy_from_slice(b"        ");
        header[156] = b'0';
        let sum: u32 = header.iter().map(|b| *b as u32).sum();
        let chk = format!("{:06o}\0 ", sum);
        header[148..156].copy_from_slice(chk.as_bytes());
        let mut tar_bytes = header.to_vec();
        tar_bytes.extend_from_slice(b"ok");
        tar_bytes.resize(512 + 512, 0);
        tar_bytes.extend_from_slice(&[0u8; 1024]);
        extract_layer(&tar_bytes[..], &rootfs, None).unwrap();
        assert_eq!(fs::read(rootfs.join("etc/abs.txt")).unwrap(), b"ok");
        let _ = fs::remove_dir_all(&dir);
    }
}
