//! Operações de cópia do builder: `.dockerignore`, resolução de origens com
//! wildcard, `--chown`/`--chmod`, palco do COPY/ADD e extração de tar do ADD.
//!
//! Tudo que vai para a camada é montado primeiro num diretório de "palco"
//! (`stage`) espelhando os caminhos do contêiner; o `layer_from_stage` do
//! núcleo transforma esse palco em tar.gz. Nada é copiado para fora da raiz
//! de origem e o `.dockerignore` é respeitado em todos os níveis.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, BufReader, Read};
use std::path::{Path, PathBuf};

use flate2::read::MultiGzDecoder;
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use rd_core::error::{Error, Result};
use rd_core::layer::{resolve_in_root, sanitize_tar_path};
use sha2::{Digest as _, Sha256};
use tar::EntryType;

use crate::util::clean_container_path;

// ---------------------------------------------------------------------------
// .dockerignore
// ---------------------------------------------------------------------------

/// Matcher do `.dockerignore` (e, opcionalmente, do `<Dockerfile>.dockerignore`).
pub(crate) struct ContextFilter {
    gi: Gitignore,
}

impl ContextFilter {
    pub(crate) fn load(context: &Path, dockerfile: &Path) -> Result<Self> {
        let mut b = GitignoreBuilder::new(context);
        let mut add = |path: &Path| -> Result<()> {
            if !path.is_file() {
                return Ok(());
            }
            if let Some(err) = b.add(path) {
                return Err(Error::other(format!(
                    "não deu para ler {}: {err}",
                    path.display()
                )));
            }
            Ok(())
        };
        let root_ignore = context.join(".dockerignore");
        add(&root_ignore)?;
        // Docker também aceita um `.dockerignore` específico ao lado do Dockerfile
        if let Some(name) = dockerfile.file_name().and_then(|n| n.to_str()) {
            let specific = dockerfile.with_file_name(format!("{name}.dockerignore"));
            if specific != root_ignore {
                add(&specific)?;
            }
        }
        let gi = b
            .build()
            .map_err(|e| Error::other(format!(".dockerignore inválido: {e}")))?;
        Ok(ContextFilter { gi })
    }

    pub(crate) fn has_whitelists(&self) -> bool {
        self.gi.num_whitelists() > 0
    }

    /// `rel` é relativo à raiz do contexto, com `/`.
    pub(crate) fn is_ignored(&self, rel: &str, is_dir: bool) -> bool {
        if rel.is_empty() {
            return false;
        }
        // caminho relativo: nunca tem raiz
        let p = Path::new(rel);
        self.gi.matched_path_or_any_parents(p, is_dir).is_ignore()
    }
}

// ---------------------------------------------------------------------------
// Dono e permissões
// ---------------------------------------------------------------------------

pub(crate) fn mode_of(meta: &fs::Metadata) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o7777
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        0o644
    }
}

pub(crate) fn owner_of(meta: &fs::Metadata) -> (u32, u32) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        (meta.uid(), meta.gid())
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        (0, 0)
    }
}

pub(crate) fn set_mode(path: &Path, mode: u32) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode & 0o7777));
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
    }
}

/// `lchown` best-effort (sem privilégio simplesmente não faz nada).
pub(crate) fn set_owner(path: &Path, uid: u32, gid: u32) {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        if let Ok(c) = std::ffi::CString::new(path.as_os_str().as_bytes()) {
            unsafe {
                libc::lchown(c.as_ptr(), uid, gid);
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (path, uid, gid);
    }
}

/// Lê um campo de `/etc/passwd` ou `/etc/group` dentro do rootfs.
fn lookup_id_file(rootfs: &Path, file: &str, name: &str, id_field: usize, extra_field: Option<usize>) -> Option<(u32, Option<u32>)> {
    let path = rootfs.join(file.trim_start_matches('/'));
    let text = fs::read_to_string(path).ok()?;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split(':').collect();
        if fields.first().copied() == Some(name) {
            let id = fields.get(id_field)?.parse::<u32>().ok()?;
            let extra = match extra_field {
                Some(idx) => fields.get(idx).and_then(|v| v.parse::<u32>().ok()),
                None => None,
            };
            return Some((id, extra));
        }
    }
    None
}

/// Resolve `user[:group]` (nomes ou números) usando o `/etc/passwd` e o
/// `/etc/group` do rootfs. Sem grupo: usa o grupo primário do usuário; para
/// UID numérico, o GID é o mesmo UID.
pub(crate) fn resolve_chown(spec: &str, rootfs: &Path) -> Result<(u32, u32)> {
    let spec = spec.trim();
    if spec.is_empty() {
        return Err(Error::other("--chown vazio"));
    }
    let (user_s, group_s) = match spec.split_once(':') {
        Some((u, g)) => (u.trim(), Some(g.trim())),
        None => (spec, None),
    };
    if user_s.is_empty() {
        return Err(Error::other(format!("--chown inválido (usuário vazio): {spec}")));
    }
    let (uid, primary_gid) = match user_s.parse::<u32>() {
        Ok(n) => (n, None),
        Err(_) => match lookup_id_file(rootfs, "etc/passwd", user_s, 2, Some(3)) {
            Some((uid, gid)) => (uid, gid),
            None => {
                return Err(Error::other(format!(
                    "--chown: usuário '{user_s}' não existe no /etc/passwd da imagem"
                )))
            }
        },
    };
    let gid = match group_s {
        Some(g) if !g.is_empty() => match g.parse::<u32>() {
            Ok(n) => n,
            Err(_) => match lookup_id_file(rootfs, "etc/group", g, 2, None) {
                Some((gid, _)) => gid,
                None => {
                    return Err(Error::other(format!(
                        "--chown: grupo '{g}' não existe no /etc/group da imagem"
                    )))
                }
            },
        },
        _ => primary_gid.unwrap_or(uid),
    };
    Ok((uid, gid))
}

/// Interpreta `--chmod` em octal (`755`, `0755`, `0644`…).
pub(crate) fn parse_chmod(s: &str) -> Result<u32> {
    let t = s.trim();
    let t = t.strip_prefix("0o").or_else(|| t.strip_prefix("0O")).unwrap_or(t);
    if t.is_empty() || t.len() > 4 || !t.chars().all(|c| ('0'..='7').contains(&c)) {
        return Err(Error::other(format!(
            "--chmod inválido: '{s}' (use octal, como 755 ou 0644)"
        )));
    }
    u32::from_str_radix(t, 8).map_err(|_| Error::other(format!("--chmod inválido: '{s}'")))
}

// ---------------------------------------------------------------------------
// Caminhos de contêiner e glob
// ---------------------------------------------------------------------------

fn join_container(dir_abs: &str, child: &str) -> String {
    if dir_abs == "/" {
        format!("/{child}")
    } else {
        format!("{}/{}", dir_abs.trim_end_matches('/'), child)
    }
}

fn stage_path(stage: &Path, container_abs: &str) -> PathBuf {
    let rel = container_abs.trim_start_matches('/');
    if rel.is_empty() {
        stage.to_path_buf()
    } else {
        stage.join(rel)
    }
}

fn rel_slash(p: &Path) -> String {
    p.components()
        .filter_map(|c| match c {
            std::path::Component::Normal(s) => Some(s.to_string_lossy().to_string()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn remove_path(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(m) => {
            if m.is_dir() && !m.file_type().is_symlink() {
                fs::remove_dir_all(path).map_err(|e| Error::io(path, e))?;
            } else {
                let _ = set_mode_force(path, 0o700);
                fs::remove_file(path).map_err(|e| Error::io(path, e))?;
            }
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Error::io(path, e)),
    }
}

fn set_mode_force(path: &Path, mode: u32) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
        Ok(())
    }
}

fn make_symlink(target: &Path, link: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)
    }
    #[cfg(not(unix))]
    {
        // Windows sem privilégio de symlink: cria um arquivo de texto com o alvo
        // (só afeta builds feitos fora do Linux; o runtime é Linux).
        let _ = (target, link);
        Err(io::Error::new(io::ErrorKind::Unsupported, "link simbólico não suportado neste sistema"))
    }
}

/// Normaliza um caminho relativo de origem: tira `/` inicial, `.`, resolve
/// `..` e recusa escapar da raiz. Devolve componentes separados por `/`.
pub(crate) fn normalize_rel(src: &str, what: &str) -> Result<String> {
    let mut parts: Vec<&str> = Vec::new();
    for comp in src.split('/') {
        match comp {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    return Err(Error::other(format!(
                        "{what}: caminho de origem escapa da raiz: '{src}'"
                    )));
                }
            }
            other => parts.push(other),
        }
    }
    Ok(parts.join("/"))
}

fn has_glob_meta(s: &str) -> bool {
    s.chars().any(|c| matches!(c, '*' | '?' | '['))
}

/// Casa um caminho relativo com um padrão de glob (`*`, `?`, `[...]`, `**`).
pub(crate) fn glob_match(pattern: &str, text: &str) -> bool {
    let chars: Vec<char> = pattern.chars().collect();
    let len = chars.len();
    let mut re = String::from("^");
    let mut i = 0usize;
    while i < len {
        match chars[i] {
            '*' => {
                if i + 1 < len && chars[i + 1] == '*' {
                    if i + 2 < len && chars[i + 2] == '/' {
                        re.push_str("(?:.*/)?");
                        i += 3;
                    } else {
                        re.push_str(".*");
                        i += 2;
                    }
                } else {
                    re.push_str("[^/]*");
                    i += 1;
                }
            }
            '?' => {
                re.push_str("[^/]");
                i += 1;
            }
            '[' => {
                let mut j = i + 1;
                if j < len && (chars[j] == '!' || chars[j] == '^') {
                    j += 1;
                }
                if j < len && chars[j] == ']' {
                    j += 1;
                }
                while j < len && chars[j] != ']' {
                    j += 1;
                }
                if j >= len {
                    re.push_str("\\[");
                    i += 1;
                } else {
                    let inner: String = chars[i + 1..j].iter().collect();
                    re.push('[');
                    if let Some(rest) = inner.strip_prefix('!') {
                        re.push('^');
                        re.push_str(&rest.replace('\\', "\\\\"));
                    } else if let Some(rest) = inner.strip_prefix('^') {
                        re.push_str("\\^");
                        re.push_str(&rest.replace('\\', "\\\\"));
                    } else {
                        re.push_str(&inner.replace('\\', "\\\\"));
                    }
                    re.push(']');
                    i = j + 1;
                }
            }
            '\\' => {
                if i + 1 < len {
                    re.push_str(&regex::escape(&chars[i + 1].to_string()));
                    i += 2;
                } else {
                    re.push_str("\\\\");
                    i += 1;
                }
            }
            c => {
                re.push_str(&regex::escape(&c.to_string()));
                i += 1;
            }
        }
    }
    re.push('$');
    match regex::Regex::new(&re) {
        Ok(r) => r.is_match(text),
        Err(_) => false,
    }
}

/// Tipo de arquivo compactado reconhecido pelo ADD.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ArchiveKind {
    Gzip,
    Tar,
    Xz,
    Bzip2,
    Zstd,
}

/// Detecta se `path` é um tar local (pelo conteúdo mágico ou pela extensão).
pub(crate) fn classify_archive(path: &Path) -> Option<ArchiveKind> {
    let mut head = [0u8; 512];
    let n = match File::open(path).and_then(|mut f| f.read(&mut head)) {
        Ok(n) => n,
        Err(_) => 0,
    };
    let h = &head[..n];
    if h.len() >= 2 && h[0] == 0x1f && h[1] == 0x8b {
        return Some(ArchiveKind::Gzip);
    }
    if h.len() >= 6 && h[..6] == [0xfd, b'7', b'z', b'X', b'Z', 0x00] {
        return Some(ArchiveKind::Xz);
    }
    if h.len() >= 3 && &h[..3] == b"BZh" {
        return Some(ArchiveKind::Bzip2);
    }
    if h.len() >= 4 && h[..4] == [0x28, 0xb5, 0x2f, 0xfd] {
        return Some(ArchiveKind::Zstd);
    }
    let lower = path
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if h.len() >= 262 && &h[257..262] == b"ustar" {
        // um .tar.gz sem magic de gzip não existe; então é tar puro
        return Some(ArchiveKind::Tar);
    }
    if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
        return Some(ArchiveKind::Gzip);
    }
    if lower.ends_with(".tar") {
        return Some(ArchiveKind::Tar);
    }
    if lower.ends_with(".tar.xz") || lower.ends_with(".txz") {
        return Some(ArchiveKind::Xz);
    }
    if lower.ends_with(".tar.bz2") || lower.ends_with(".tbz2") || lower.ends_with(".tbz") {
        return Some(ArchiveKind::Bzip2);
    }
    if lower.ends_with(".tar.zst") || lower.ends_with(".tzst") {
        return Some(ArchiveKind::Zstd);
    }
    None
}

// ---------------------------------------------------------------------------
// Resolução de origens (contexto ou rootfs de outro estágio)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub(crate) struct SrcItem {
    /// Relativo à raiz de origem, com `/` ("" = a própria raiz).
    pub rel: String,
    /// Caminho no host (contexto ou rootfs de origem).
    pub host: PathBuf,
    pub is_dir: bool,
    pub archive: Option<ArchiveKind>,
}

fn entry_is_dir(meta: &fs::Metadata) -> bool {
    meta.is_dir() && !meta.file_type().is_symlink()
}

/// Anda por `root` coletando entradas (rel com `/`). `filter` decide o que fica
/// de fora; pastas ignoradas ainda são visitadas se há whitelist (`!padrão`).
fn walk_entries(
    root: &Path,
    start_rel: &str,
    filter: Option<&ContextFilter>,
    mut visit: impl FnMut(&Path, &str, bool) -> Result<()>,
) -> Result<()> {
    let start_host = if start_rel.is_empty() { root.to_path_buf() } else { root.join(start_rel) };
    let meta = match fs::symlink_metadata(&start_host) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(Error::io(&start_host, e)),
    };
    if !entry_is_dir(&meta) {
        return Ok(());
    }
    let mut stack: Vec<(PathBuf, String)> = vec![(start_host, start_rel.to_string())];
    while let Some((dir, rel)) = stack.pop() {
        let rd = fs::read_dir(&dir).map_err(|e| Error::io(&dir, e))?;
        let mut children: Vec<(String, PathBuf)> = Vec::new();
        for entry in rd {
            let entry = entry.map_err(|e| Error::io(&dir, e))?;
            children.push((entry.file_name().to_string_lossy().to_string(), entry.path()));
        }
        children.sort_by(|a, b| a.0.cmp(&b.0));
        // empilha em ordem reversa para visitar em ordem alfabética
        for (name, path) in children.into_iter().rev() {
            let child_rel = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
            let m = match fs::symlink_metadata(&path) {
                Ok(m) => m,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(Error::io(&path, e)),
            };
            let is_dir = entry_is_dir(&m);
            if let Some(f) = filter {
                if f.is_ignored(&child_rel, is_dir) {
                    if is_dir && f.has_whitelists() {
                        stack.push((path, child_rel));
                    }
                    continue;
                }
            }
            if is_dir {
                stack.push((path.clone(), child_rel.clone()));
            }
            visit(&path, &child_rel, is_dir)?;
        }
    }
    Ok(())
}

fn item_from(_root: &Path, rel: &str, path: &Path, is_dir: bool, want_archive: bool) -> SrcItem {
    let archive = if want_archive && !is_dir {
        match fs::symlink_metadata(path) {
            Ok(m) if m.is_file() && !m.file_type().is_symlink() => classify_archive(path),
            _ => None,
        }
    } else {
        None
    };
    SrcItem { rel: rel.to_string(), host: path.to_path_buf(), is_dir, archive }
}

/// Resolve a lista de origens de um COPY/ADD. Com wildcard, casa contra os
/// caminhos relativos e descarta entradas já cobertas por uma pasta casada.
pub(crate) fn resolve_sources(
    root: &Path,
    srcs: &[String],
    filter: Option<&ContextFilter>,
    want_archive: bool,
) -> Result<Vec<SrcItem>> {
    let mut items: Vec<SrcItem> = Vec::new();
    for raw in srcs {
        let rel = normalize_rel(raw, "origem")?;
        if has_glob_meta(&rel) {
            // começa a varredura na pasta fixa antes do primeiro metacaractere
            let comps: Vec<&str> = rel.split('/').collect();
            let first_meta = comps.iter().position(|c| has_glob_meta(c)).unwrap_or(comps.len());
            let prefix = comps[..first_meta].join("/");
            let mut matched: Vec<(String, PathBuf, bool)> = Vec::new();
            walk_entries(root, &prefix, filter, |path, child_rel, is_dir| {
                if glob_match(&rel, child_rel) {
                    matched.push((child_rel.to_string(), path.to_path_buf(), is_dir));
                }
                Ok(())
            })?;
            // pais antes dos filhos: uma pasta casada já copia os filhos
            matched.sort_by(|a, b| {
                let da = a.0.matches('/').count();
                let db = b.0.matches('/').count();
                da.cmp(&db).then_with(|| a.0.cmp(&b.0))
            });
            let mut accepted: Vec<String> = Vec::new();
            for (mrel, mhost, mis_dir) in matched {
                let covered = accepted
                    .iter()
                    .any(|a| mrel.len() > a.len() && mrel.starts_with(a.as_str()) && mrel.as_bytes()[a.len()] == b'/');
                if covered {
                    continue;
                }
                allocated_check(&mrel)?;
                if mis_dir {
                    accepted.push(mrel.clone());
                }
                items.push(item_from(root, &mrel, &mhost, mis_dir, want_archive));
            }
            if items.is_empty() {
                return Err(Error::other(format!(
                    "nenhum arquivo ou pasta casou com a origem '{raw}'"
                )));
            }
        } else {
            let host = if rel.is_empty() { root.to_path_buf() } else { root.join(&rel) };
            let meta = match fs::symlink_metadata(&host) {
                Ok(m) => m,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    return Err(Error::other(format!(
                        "origem não encontrada: '{raw}' ({}); no COPY/ADD a origem é relativa à raiz do contexto",
                        host.display()
                    )))
                }
                Err(e) => return Err(Error::io(&host, e)),
            };
            let is_dir = entry_is_dir(&meta);
            if let Some(f) = filter {
                if f.is_ignored(&rel, is_dir) {
                    return Err(Error::other(format!(
                        "a origem '{raw}' está excluída pelo .dockerignore"
                    )));
                }
            }
            items.push(item_from(root, &rel, &host, is_dir, want_archive));
        }
    }
    Ok(items)
}

fn allocated_check(rel: &str) -> Result<()> {
    if rel.as_bytes().contains(&0) {
        return Err(Error::other(format!("caminho de origem inválido: {rel}")));
    }
    Ok(())
}

/// Hash do conteúdo das origens (caminhos, tipos, permissões, donos, alvos de
/// link e bytes dos arquivos) para a chave de cache do COPY/ADD.
pub(crate) fn fingerprint_sources(items: &[SrcItem], filter: Option<&ContextFilter>) -> Result<String> {
    let mut h = Sha256::new();
    let mut buf = [0u8; 65536];
    fn hash_file(h: &mut Sha256, path: &Path, buf: &mut [u8; 65536]) -> Result<()> {
        let mut f = File::open(path).map_err(|e| Error::io(path, e))?;
        loop {
            let n = f.read(buf).map_err(|e| Error::io(path, e))?;
            if n == 0 {
                break;
            }
            h.update(&buf[..n]);
        }
        Ok(())
    }
    fn hash_entry(h: &mut Sha256, path: &Path, rel: &str, filter: Option<&ContextFilter>, buf: &mut [u8; 65536]) -> Result<bool> {
        let m = match fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(Error::io(path, e)),
        };
        let ft = m.file_type();
        let is_dir = entry_is_dir(&m);
        let ignored = filter.map(|f| f.is_ignored(rel, is_dir)).unwrap_or(false);
        if ignored && !(is_dir && filter.map(|f| f.has_whitelists()).unwrap_or(false)) {
            return Ok(false);
        }
        let (uid, gid) = owner_of(&m);
        if ft.is_symlink() {
            if !ignored {
                let target = fs::read_link(path).map_err(|e| Error::io(path, e))?;
                h.update(format!("l|{rel}|{target:?}\n").as_bytes());
            }
            let _ = (uid, gid);
            return Ok(false);
        }
        if is_dir {
            if !ignored {
                h.update(format!("d|{rel}|{:o}|{uid}:{gid}\n", mode_of(&m)).as_bytes());
            }
            let mut children: Vec<(String, PathBuf)> = Vec::new();
            let rd = fs::read_dir(path).map_err(|e| Error::io(path, e))?;
            for e in rd {
                let e = e.map_err(|err| Error::io(path, err))?;
                children.push((e.file_name().to_string_lossy().to_string(), e.path()));
            }
            children.sort_by(|a, b| a.0.cmp(&b.0));
            for (name, cpath) in children {
                let crel = if rel.is_empty() { name } else { format!("{rel}/{name}") };
                hash_entry(h, &cpath, &crel, filter, buf)?;
            }
            return Ok(false);
        }
        if ft.is_file() && !ignored {
            h.update(format!("f|{rel}|{:o}|{uid}:{gid}|{}\n", mode_of(&m), m.len()).as_bytes());
            hash_file(h, path, buf)?;
        }
        Ok(false)
    }
    for item in items {
        h.update(format!("item|{}|{}|{:?}\n", item.rel, item.is_dir, item.archive).as_bytes());
        if item.is_dir {
            let m = fs::symlink_metadata(&item.host).map_err(|e| Error::io(&item.host, e))?;
            let (uid, gid) = owner_of(&m);
            // a pasta em si não é enviada (só o conteúdo), mas o conteúdo é
            let _ = (uid, gid);
            hash_entry(&mut h, &item.host, &item.rel, filter, &mut buf)?;
        } else {
            hash_entry(&mut h, &item.host, &item.rel, None, &mut buf)?;
        }
    }
    Ok(hex::encode(h.finalize()))
}

// ---------------------------------------------------------------------------
// Palco do COPY/ADD
// ---------------------------------------------------------------------------

pub(crate) struct StageBuilder<'a> {
    stage: &'a Path,
    rootfs: &'a Path,
    /// `--chown` (aplica a todas as entradas do palco).
    owner: Option<(u32, u32)>,
    /// `--chmod` (aplica a arquivos/pastas copiados).
    chmod: Option<u32>,
    /// `--from`: preserva o dono das origens (em vez de 0:0).
    source_owner: bool,
    /// path absoluto do contêiner -> modo final (pastas)
    dir_modes: BTreeMap<String, u32>,
    /// path absoluto do contêiner -> dono (quando `source_owner`/tar)
    owners: BTreeMap<String, (u32, u32)>,
}

impl<'a> StageBuilder<'a> {
    pub(crate) fn new(
        stage: &'a Path,
        rootfs: &'a Path,
        owner: Option<(u32, u32)>,
        chmod: Option<u32>,
        source_owner: bool,
    ) -> Self {
        StageBuilder {
            stage,
            rootfs,
            owner,
            chmod,
            source_owner,
            dir_modes: BTreeMap::new(),
            owners: BTreeMap::new(),
        }
    }

    fn rootfs_dir_mode(&self, container_abs: &str) -> u32 {
        let rel = container_abs.trim_start_matches('/');
        if rel.is_empty() {
            return 0o755;
        }
        if let Ok(host) = resolve_in_root(self.rootfs, Path::new(rel), true) {
            if let Ok(m) = fs::symlink_metadata(&host) {
                if entry_is_dir(&m) {
                    return mode_of(&m);
                }
            }
        }
        0o755
    }

    /// Garante a pasta `container_abs` no palco (e os pais), registrando o modo
    /// final. Pastas que já existem na imagem conservam o modo atual; as novas
    /// nascem 0755. `explicit_mode` vem de uma pasta copiada da origem.
    pub(crate) fn ensure_dir(&mut self, container_abs: &str, explicit_mode: Option<u32>) -> Result<()> {
        let cleaned = clean_container_path(container_abs)
            .ok_or_else(|| Error::other(format!("caminho de destino inválido: {container_abs}")))?;
        let comps: Vec<&str> = cleaned.split('/').filter(|s| !s.is_empty()).collect();
        let mut prefix = String::new();
        for (i, comp) in comps.iter().enumerate() {
            prefix.push('/');
            prefix.push_str(comp);
            let is_last = i + 1 == comps.len();
            let explicit = if is_last { explicit_mode } else { None };
            let sp = stage_path(self.stage, &prefix);
            let exists_as_dir = matches!(fs::symlink_metadata(&sp), Ok(m) if entry_is_dir(&m));
            if exists_as_dir {
                if let Some(m) = explicit {
                    self.dir_modes.insert(prefix.clone(), m);
                } else if !self.dir_modes.contains_key(&prefix) {
                    let cur = fs::symlink_metadata(&sp).map(|m| mode_of(&m)).unwrap_or(0o755);
                    self.dir_modes.insert(prefix.clone(), cur);
                }
                continue;
            }
            if fs::symlink_metadata(&sp).is_ok() {
                remove_path(&sp)?;
            }
            fs::create_dir_all(&sp).map_err(|e| Error::io(&sp, e))?;
            let mode = match explicit {
                Some(m) => m,
                None => self.rootfs_dir_mode(&prefix),
            };
            self.dir_modes.insert(prefix.clone(), mode);
            // permissivo durante a montagem; o modo final é aplicado no finish
            let _ = set_mode_force(&sp, 0o755);
        }
        Ok(())
    }

    fn record_owner(&mut self, container_abs: &str, src_meta: Option<&fs::Metadata>) {
        if self.source_owner {
            let (uid, gid) = src_meta.map(owner_of).unwrap_or((0, 0));
            self.owners.insert(container_abs.to_string(), (uid, gid));
        }
    }

    #[allow(deprecated)]
    fn insert_file_at(&mut self, container_abs: &str, src: &Path, src_meta: &fs::Metadata) -> Result<()> {
        let cleaned = clean_container_path(container_abs)
            .ok_or_else(|| Error::other(format!("destino inválido: {container_abs}")))?;
        let (parent_abs, name) = match cleaned.rsplit_once('/') {
            Some((p, n)) => (if p.is_empty() { "/".to_string() } else { p.to_string() }, n.to_string()),
            None => ("/".to_string(), cleaned.clone()),
        };
        if name.is_empty() || name == "." || name == ".." {
            return Err(Error::other(format!("destino inválido: {container_abs}")));
        }
        self.ensure_dir(&parent_abs, None)?;
        let target = stage_path(self.stage, &cleaned);
        if fs::symlink_metadata(&target).is_ok() {
            remove_path(&target)?;
        }
        fs::copy(src, &target).map_err(|e| Error::io(&target, e))?;
        let mode = self.chmod.unwrap_or_else(|| mode_of(src_meta));
        set_mode(&target, mode);
        if let Ok(mtime) = src_meta.modified() {
            let ft = filetime::FileTime::from_system_time(mtime);
            let _ = filetime::set_file_mtime(&target, ft);
        }
        self.record_owner(&cleaned, Some(src_meta));
        Ok(())
    }

    fn insert_symlink_at(&mut self, container_abs: &str, link_target: &Path, src_meta: Option<&fs::Metadata>) -> Result<()> {
        let cleaned = clean_container_path(container_abs)
            .ok_or_else(|| Error::other(format!("destino inválido: {container_abs}")))?;
        let (parent_abs, name) = match cleaned.rsplit_once('/') {
            Some((p, n)) => (if p.is_empty() { "/".to_string() } else { p.to_string() }, n.to_string()),
            None => ("/".to_string(), cleaned.clone()),
        };
        self.ensure_dir(&parent_abs, None)?;
        let target = stage_path(self.stage, &cleaned);
        if fs::symlink_metadata(&target).is_ok() {
            remove_path(&target)?;
        }
        if let Err(e) = make_symlink(link_target, &target) {
            // Sem suporte a symlink no host: avisa e segue sem criar
            if e.kind() == io::ErrorKind::Unsupported {
                return Ok(());
            }
            return Err(Error::io(&target, e));
        }
        self.record_owner(&cleaned, src_meta);
        let _ = name;
        Ok(())
    }

    /// Copia um arquivo ou link solto da origem para `container_abs`.
    fn copy_leaf(&mut self, src: &Path, container_abs: &str) -> Result<()> {
        let m = match fs::symlink_metadata(src) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Err(Error::other(format!("origem sumiu durante a cópia: {}", src.display())))
            }
            Err(e) => return Err(Error::io(src, e)),
        };
        if m.file_type().is_symlink() {
            let target = fs::read_link(src).map_err(|e| Error::io(src, e))?;
            self.insert_symlink_at(container_abs, &target, Some(&m))
        } else if m.is_file() {
            self.insert_file_at(container_abs, src, &m)
        } else if m.is_dir() {
            // origem era para ser arquivo; trata como pasta (conteúdo em container_abs)
            self.ensure_dir(container_abs, Some(mode_of(&m)))?;
            self.copy_dir_contents(src, "", container_abs, None)
        } else {
            Ok(())
        }
    }

    /// Copia o conteúdo da pasta `src_dir` para `container_dir` (a pasta de
    /// origem em si não entra, só os filhos). `src_rel` é o caminho relativo da
    /// origem na raiz do contexto/stage (para o filtro).
    pub(crate) fn copy_dir_contents(
        &mut self,
        src_dir: &Path,
        src_rel: &str,
        container_dir: &str,
        filter: Option<&ContextFilter>,
    ) -> Result<()> {
        let rd = fs::read_dir(src_dir).map_err(|e| Error::io(src_dir, e))?;
        let mut children: Vec<(String, PathBuf)> = Vec::new();
        for e in rd {
            let e = e.map_err(|err| Error::io(src_dir, err))?;
            children.push((e.file_name().to_string_lossy().to_string(), e.path()));
        }
        children.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, path) in children {
            let child_rel = if src_rel.is_empty() { name.clone() } else { format!("{src_rel}/{name}") };
            let child_container = join_container(container_dir, &name);
            let m = match fs::symlink_metadata(&path) {
                Ok(m) => m,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(Error::io(&path, e)),
            };
            let ft = m.file_type();
            let is_dir = entry_is_dir(&m);
            if let Some(f) = filter {
                if f.is_ignored(&child_rel, is_dir) {
                    if is_dir && f.has_whitelists() {
                        self.copy_dir_contents(&path, &child_rel, &child_container, filter)?;
                    }
                    continue;
                }
            }
            if is_dir {
                let mode = self.chmod.unwrap_or_else(|| mode_of(&m));
                self.ensure_dir(&child_container, Some(mode))?;
                if self.source_owner {
                    let (uid, gid) = owner_of(&m);
                    self.owners.insert(child_container.clone(), (uid, gid));
                }
                self.copy_dir_contents(&path, &child_rel, &child_container, filter)?;
            } else if ft.is_symlink() {
                let target = fs::read_link(&path).map_err(|e| Error::io(&path, e))?;
                // dono do link: do próprio link (lstat)
                self.insert_symlink_at(&child_container, &target, Some(&m))?;
            } else if ft.is_file() {
                self.insert_file_at(&child_container, &path, &m)?;
            }
        }
        Ok(())
    }

    /// Extrai um tar local (ADD) direto para `dest_abs` no palco.
    pub(crate) fn extract_archive_into(&mut self, archive: &Path, dest_abs: &str, archive_rel: &str) -> Result<()> {
        let kind = match classify_archive(archive) {
            Some(k) => k,
            None => {
                return Err(Error::other(format!(
                    "ADD: '{}' não parece um tar suportado (tar, tar.gz, tgz)",
                    archive_rel
                )))
            }
        };
        let reader: Box<dyn Read> = match kind {
            ArchiveKind::Gzip => Box::new(MultiGzDecoder::new(BufReader::new(
                File::open(archive).map_err(|e| Error::io(archive, e))?,
            ))),
            ArchiveKind::Tar => Box::new(BufReader::new(File::open(archive).map_err(|e| Error::io(archive, e))?)),
            ArchiveKind::Xz | ArchiveKind::Bzip2 | ArchiveKind::Zstd => {
                return Err(Error::other(format!(
                    "ADD: compressão {:?} não é suportada em '{}'; use tar puro ou gzip (.tar.gz/.tgz)",
                    kind, archive_rel
                )))
            }
        };
        self.ensure_dir(dest_abs, None)?;
        let mut ar = tar::Archive::new(reader);
        let entries = ar
            .entries()
            .map_err(|e| Error::other(format!("ADD: tar inválido em '{archive_rel}': {e}")))?;
        for entry in entries {
            let mut entry = entry.map_err(|e| Error::other(format!("ADD: tar inválido em '{archive_rel}': {e}")))?;
            let raw_path = entry
                .path()
                .map_err(|e| Error::other(format!("ADD: caminho inválido em '{archive_rel}': {e}")))?
                .into_owned();
            let Some(rel) = sanitize_tar_path(&raw_path)? else { continue };
            let rel_s = rel_slash(&rel);
            if rel_s.is_empty() {
                continue;
            }
            let container = join_container(dest_abs, &rel_s);
            let etype = entry.header().entry_type();
            let mode = entry.header().mode().unwrap_or(if etype.is_dir() { 0o755 } else { 0o644 }) & 0o7777;
            let uid = entry.header().uid().unwrap_or(0).min(u32::MAX as u64) as u32;
            let gid = entry.header().gid().unwrap_or(0).min(u32::MAX as u64) as u32;
            let ex_owner = self.owner;
            let eff_mode = self.chmod.unwrap_or(mode);
            match etype {
                EntryType::Directory => {
                    self.ensure_dir(&container, Some(eff_mode))?;
                    if ex_owner.is_none() {
                        self.owners.insert(container, (uid, gid));
                    }
                }
                EntryType::Regular | EntryType::Continuous | EntryType::GNUSparse => {
                    let cleaned = clean_container_path(&container)
                        .ok_or_else(|| Error::other(format!("ADD: destino inválido: {container}")))?;
                    let (parent_abs, name) = match cleaned.rsplit_once('/') {
                        Some((p, n)) => (if p.is_empty() { "/".into() } else { p.to_string() }, n.to_string()),
                        None => ("/".into(), cleaned.clone()),
                    };
                    self.ensure_dir(&parent_abs, None)?;
                    let target = stage_path(self.stage, &cleaned);
                    if fs::symlink_metadata(&target).is_ok() {
                        remove_path(&target)?;
                    }
                    let mut out = File::create(&target).map_err(|e| Error::io(&target, e))?;
                    io::copy(&mut entry, &mut out).map_err(|e| Error::io(&target, e))?;
                    drop(out);
                    set_mode(&target, eff_mode);
                    if ex_owner.is_none() {
                        self.owners.insert(cleaned, (uid, gid));
                    }
                    let _ = name;
                }
                EntryType::Symlink => {
                    let target_link = entry
                        .link_name()
                        .map_err(|e| Error::other(format!("ADD: symlink inválido em '{archive_rel}': {e}")))?
                        .ok_or_else(|| Error::other(format!("ADD: symlink sem destino em '{archive_rel}'")))?
                        .into_owned();
                    self.insert_symlink_at(&container, &target_link, None)?;
                    if ex_owner.is_none() {
                        self.owners.insert(container, (uid, gid));
                    }
                }
                EntryType::Link => {
                    let target_rel_raw = entry
                        .link_name()
                        .map_err(|e| Error::other(format!("ADD: hardlink inválido em '{archive_rel}': {e}")))?
                        .ok_or_else(|| Error::other(format!("ADD: hardlink sem destino em '{archive_rel}'")))?
                        .into_owned();
                    let Some(target_rel) = sanitize_tar_path(&target_rel_raw)? else { continue };
                    let target_container = join_container(dest_abs, &rel_slash(&target_rel));
                    let target_stage = stage_path(self.stage, &target_container);
                    let cleaned = clean_container_path(&container)
                        .ok_or_else(|| Error::other(format!("ADD: destino inválido: {container}")))?;
                    let (parent_abs, name) = match cleaned.rsplit_once('/') {
                        Some((p, n)) => (if p.is_empty() { "/".into() } else { p.to_string() }, n.to_string()),
                        None => ("/".into(), cleaned.clone()),
                    };
                    self.ensure_dir(&parent_abs, None)?;
                    let host_link = stage_path(self.stage, &cleaned);
                    if fs::symlink_metadata(&host_link).is_ok() {
                        remove_path(&host_link)?;
                    }
                    if fs::hard_link(&target_stage, &host_link).is_err() {
                        if let Ok(m) = fs::symlink_metadata(&target_stage) {
                            if m.is_file() {
                                fs::copy(&target_stage, &host_link).map_err(|e| Error::io(&host_link, e))?;
                            }
                        }
                    }
                    let _ = name;
                    if ex_owner.is_none() {
                        self.owners.insert(cleaned, (uid, gid));
                    }
                }
                // dispositivos, fifos e outros não são criados
                _ => {}
            }
        }
        Ok(())
    }

    /// Aplica permissões finais das pastas e donos. Percorre o palco inteiro:
    /// o que estiver lá é exatamente o que vai para a camada.
    pub(crate) fn finish(self) -> Result<()> {
        let mut entries: Vec<(String, PathBuf, bool, bool)> = Vec::new(); // (container_abs, host, is_dir, is_symlink)
        let mut stack: Vec<(PathBuf, String)> = vec![(self.stage.to_path_buf(), String::new())];
        while let Some((dir, rel)) = stack.pop() {
            let rd = match fs::read_dir(&dir) {
                Ok(r) => r,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(Error::io(&dir, e)),
            };
            for e in rd {
                let e = e.map_err(|err| Error::io(&dir, err))?;
                let name = e.file_name().to_string_lossy().to_string();
                let crel = if rel.is_empty() { name } else { format!("{rel}/{name}") };
                let path = e.path();
                let m = fs::symlink_metadata(&path).map_err(|err| Error::io(&path, err))?;
                let is_dir = entry_is_dir(&m);
                let is_symlink = m.file_type().is_symlink();
                if is_dir {
                    stack.push((path.clone(), crel.clone()));
                }
                entries.push((format!("/{crel}"), path, is_dir, is_symlink));
            }
        }
        // pastas: mais profundas primeiro (para permitir tirar permissão de escrita)
        let mut dirs: Vec<(usize, String, PathBuf)> = entries
            .iter()
            .filter(|(_, _, is_dir, _)| *is_dir)
            .map(|(cabs, host, _, _)| (cabs.matches('/').count(), cabs.clone(), host.clone()))
            .collect();
        dirs.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        for (_, cabs, host) in &dirs {
            if let Some(mode) = self.dir_modes.get(cabs) {
                set_mode(host, *mode);
            }
        }
        // donos
        for (cabs, host, _, _) in &entries {
            let (uid, gid) = match self.owner {
                Some(o) => o,
                None => self.owners.get(cabs).copied().unwrap_or((0, 0)),
            };
            set_owner(host, uid, gid);
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Plano do COPY/ADD (resolução pura, antes de qualquer cache)
// ---------------------------------------------------------------------------

pub(crate) struct CopyPlan<'b> {
    pub rootfs: PathBuf,
    pub filter: Option<&'b ContextFilter>,
    pub items: Vec<SrcItem>,
    pub dest_abs: String,
    pub dest_is_dir: bool,
    pub extract_archives: bool,
    pub owner: Option<(u32, u32)>,
    pub chmod: Option<u32>,
    pub source_owner: bool,
}

pub(crate) struct CopyRequest<'a, 'b> {
    pub src_root: &'a Path,
    pub rootfs: &'a Path,
    pub filter: Option<&'b ContextFilter>,
    pub srcs: &'a [String],
    /// Destino já com variáveis expandidas (cru, pode ser relativo).
    pub dest_raw: &'a str,
    pub workdir: &'a str,
    pub extract_archives: bool,
    pub chown: Option<&'a str>,
    pub chmod: Option<&'a str>,
    /// `true` quando a origem é rootfs de outro estágio/imagem (`--from`).
    pub source_owner: bool,
}

fn dest_is_existing_dir(rootfs: &Path, dest_abs: &str) -> bool {
    let rel = dest_abs.trim_start_matches('/');
    if rel.is_empty() {
        return true;
    }
    match resolve_in_root(rootfs, Path::new(rel), true) {
        Ok(host) => matches!(fs::symlink_metadata(&host), Ok(m) if entry_is_dir(&m)),
        Err(_) => false,
    }
}

/// Monta o plano do COPY/ADD: valida caminhos, resolve origens (com glob e
/// `.dockerignore`), dono/permissões e decide se o destino é pasta.
///
/// O plano só empresta o filtro (`'b`): todo o resto (origens, caminhos) vira
/// dado próprio, para o chamador poder mexer no estágio enquanto o plano vive.
pub(crate) fn plan_copy<'a, 'b>(req: &CopyRequest<'a, 'b>) -> Result<CopyPlan<'b>> {
    if req.srcs.is_empty() {
        return Err(Error::other("COPY/ADD: informe pelo menos uma origem"));
    }
    let raw_dest = req.dest_raw.trim();
    if raw_dest.is_empty() {
        return Err(Error::other("COPY/ADD: destino vazio"));
    }
    let dest_trailing = raw_dest.ends_with('/');
    let dest_abs = if raw_dest.starts_with('/') {
        clean_container_path(raw_dest)
            .ok_or_else(|| Error::other(format!("COPY/ADD: destino inválido: {raw_dest}")))?
    } else {
        let wd = clean_container_path(req.workdir).unwrap_or_else(|| "/".to_string());
        let joined = if wd == "/" { format!("/{raw_dest}") } else { format!("{wd}/{raw_dest}") };
        clean_container_path(&joined)
            .ok_or_else(|| Error::other(format!("COPY/ADD: destino inválido: {raw_dest}")))?
    };
    let chmod = match req.chmod {
        Some(c) if !c.trim().is_empty() => Some(parse_chmod(c)?),
        _ => None,
    };
    let owner = match req.chown {
        Some(c) if !c.trim().is_empty() => Some(resolve_chown(c, req.rootfs)?),
        _ => None,
    };
    let items = resolve_sources(req.src_root, req.srcs, req.filter, req.extract_archives)?;
    if items.len() > 1 && !dest_trailing {
        return Err(Error::other(
            "COPY/ADD com várias origens exige que o destino termine com '/'",
        ));
    }
    let any_dir = items.iter().any(|i| i.is_dir);
    let any_archive = req.extract_archives && items.iter().any(|i| i.archive.is_some());
    let dest_is_dir = dest_trailing
        || any_dir
        || any_archive
        || dest_is_existing_dir(req.rootfs, &dest_abs);
    Ok(CopyPlan {
        rootfs: req.rootfs.to_path_buf(),
        filter: req.filter,
        items,
        dest_abs,
        dest_is_dir,
        extract_archives: req.extract_archives,
        owner,
        chmod,
        source_owner: req.source_owner,
    })
}

impl<'b> CopyPlan<'b> {
    pub(crate) fn fingerprint(&self) -> Result<String> {
        fingerprint_sources(&self.items, self.filter)
    }
}

/// Executa o plano enchendo `stage` (que deve estar vazio).
pub(crate) fn run_copy(plan: &CopyPlan, stage: &Path) -> Result<()> {
    fs::create_dir_all(stage).map_err(|e| Error::io(stage, e))?;
    let mut sb = StageBuilder::new(
        stage,
        &plan.rootfs,
        plan.owner,
        plan.chmod,
        plan.source_owner,
    );
    for item in &plan.items {
        if item.is_dir {
            sb.ensure_dir(&plan.dest_abs, None)?;
            sb.copy_dir_contents(&item.host, &item.rel, &plan.dest_abs, plan.filter)?;
        } else if plan.extract_archives && item.archive.is_some() {
            sb.ensure_dir(&plan.dest_abs, None)?;
            sb.extract_archive_into(&item.host, &plan.dest_abs, &item.rel)?;
        } else {
            let name = item.rel.rsplit('/').next().unwrap_or("");
            if name.is_empty() {
                return Err(Error::other(format!("origem inválida: '{}'", item.rel)));
            }
            let target = if plan.dest_is_dir {
                join_container(&plan.dest_abs, name)
            } else {
                plan.dest_abs.clone()
            };
            sb.copy_leaf(&item.host, &target)?;
        }
    }
    sb.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rd-fsops-{name}-{}", rd_core::store::random_hex(4)));
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn globs() {
        assert!(glob_match("*.txt", "a.txt"));
        assert!(!glob_match("*.txt", "sub/a.txt"));
        assert!(glob_match("**/*.txt", "sub/a.txt"));
        assert!(glob_match("**/*.txt", "a.txt"));
        assert!(glob_match("a/?/c", "a/b/c"));
        assert!(glob_match("a/[bc]*", "a/beta"));
        assert!(!glob_match("a/[!bc]*", "a/beta"));
        assert!(glob_match("src/**/x.rs", "src/x.rs"));
        assert!(glob_match("src/**/x.rs", "src/a/b/x.rs"));
    }

    #[test]
    fn normalizes_and_blocks_escape() {
        assert_eq!(normalize_rel("/a/./b", "x").unwrap(), "a/b");
        assert_eq!(normalize_rel("a/../b", "x").unwrap(), "b");
        assert!(normalize_rel("../fora", "x").is_err());
        assert!(normalize_rel("a/../../fora", "x").is_err());
        assert_eq!(normalize_rel(".", "x").unwrap(), "");
    }

    #[test]
    fn chmod_and_archive_detection() {
        assert_eq!(parse_chmod("755").unwrap(), 0o755);
        assert_eq!(parse_chmod("0644").unwrap(), 0o644);
        assert_eq!(parse_chmod("0o600").unwrap(), 0o600);
        assert!(parse_chmod("rwxr-xr-x").is_err());
        let d = tmp("arch");
        let plain = d.join("a.tar");
        fs::write(&plain, b"nao tar").unwrap();
        assert_eq!(classify_archive(&plain).unwrap(), ArchiveKind::Tar);
        let gz = d.join("a.bin");
        fs::write(&gz, [0x1f, 0x8b, 0x08, 0x00]).unwrap();
        assert_eq!(classify_archive(&gz).unwrap(), ArchiveKind::Gzip);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn plan_and_copy_with_ignore() {
        let d = tmp("copy");
        let ctx = d.join("ctx");
        fs::create_dir_all(ctx.join("src/sub")).unwrap();
        fs::write(ctx.join("src/a.txt"), b"a").unwrap();
        fs::write(ctx.join("src/b.log"), b"b").unwrap();
        fs::write(ctx.join("src/sub/c.txt"), b"c").unwrap();
        fs::write(ctx.join(".dockerignore"), b"*.log\n").unwrap();
        let filter = ContextFilter::load(&ctx, &ctx.join("Dockerfile")).unwrap();
        let rootfs = d.join("rootfs");
        fs::create_dir_all(&rootfs).unwrap();
        let stage = d.join("stage");
        let srcs = vec!["src".to_string()];
        let plan = plan_copy(&CopyRequest {
            src_root: &ctx,
            rootfs: &rootfs,
            filter: Some(&filter),
            srcs: &srcs,
            dest_raw: "/app",
            workdir: "/",
            extract_archives: false,
            chown: None,
            chmod: None,
            source_owner: false,
        })
        .unwrap();
        assert_eq!(plan.dest_abs, "/app");
        assert!(plan.dest_is_dir);
        let fp1 = plan.fingerprint().unwrap();
        run_copy(&plan, &stage).unwrap();
        assert_eq!(fs::read(stage.join("app/a.txt")).unwrap(), b"a");
        assert!(!stage.join("app/b.log").exists());
        assert_eq!(fs::read(stage.join("app/sub/c.txt")).unwrap(), b"c");
        // fingerprint muda quando conteúdo muda
        fs::write(ctx.join("src/a.txt"), b"outro").unwrap();
        let plan2 = plan_copy(&CopyRequest {
            src_root: &ctx,
            rootfs: &rootfs,
            filter: Some(&filter),
            srcs: &srcs,
            dest_raw: "/app",
            workdir: "/",
            extract_archives: false,
            chown: None,
            chmod: None,
            source_owner: false,
        })
        .unwrap();
        assert_ne!(fp1, plan2.fingerprint().unwrap());
        let _ = fs::remove_dir_all(&d);
    }

    #[cfg(unix)]
    #[test]
    fn wildcard_and_single_file_dest() {
        use std::os::unix::fs::PermissionsExt;
        let d = tmp("wild");
        let ctx = d.join("ctx");
        fs::create_dir_all(ctx.join("conf")).unwrap();
        fs::write(ctx.join("conf/a.conf"), b"1").unwrap();
        fs::write(ctx.join("conf/b.conf"), b"2").unwrap();
        fs::write(ctx.join("conf/c.txt"), b"3").unwrap();
        let rootfs = d.join("rootfs");
        fs::create_dir_all(rootfs.join("etc/app")).unwrap();
        let plan = plan_copy(&CopyRequest {
            src_root: &ctx,
            rootfs: &rootfs,
            filter: None,
            srcs: &["conf/*.conf".to_string()],
            dest_raw: "/etc/app/",
            workdir: "/",
            extract_archives: false,
            chown: None,
            chmod: None,
            source_owner: false,
        })
        .unwrap();
        assert_eq!(plan.items.len(), 2);
        let stage = d.join("stage1");
        run_copy(&plan, &stage).unwrap();
        assert_eq!(fs::read(stage.join("etc/app/a.conf")).unwrap(), b"1");
        assert_eq!(fs::read(stage.join("etc/app/b.conf")).unwrap(), b"2");
        // arquivo único para pasta existente sem barra final: entra dentro
        let plan = plan_copy(&CopyRequest {
            src_root: &ctx,
            rootfs: &rootfs,
            filter: None,
            srcs: &["conf/c.txt".to_string()],
            dest_raw: "/etc/app",
            workdir: "/",
            extract_archives: false,
            chown: None,
            chmod: Some("600"),
            source_owner: false,
        })
        .unwrap();
        assert!(plan.dest_is_dir);
        let stage = d.join("stage2");
        run_copy(&plan, &stage).unwrap();
        assert_eq!(fs::read(stage.join("etc/app/c.txt")).unwrap(), b"3");
        let mode = fs::metadata(stage.join("etc/app/c.txt")).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode, 0o600);
        let _ = fs::remove_dir_all(&d);
    }
}
