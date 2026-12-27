//! Abre uma camada por cima das anteriores.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use filetime::FileTime;
use tar::{Archive, Entry, EntryType};

use super::attrs::Attrs;
use super::decode::decoded;
use super::{is_real_dir, make_dir, remove_any, resolve_in_root, sanitize_tar_path, symlink, OPAQUE, WHITEOUT};
use crate::digest::{Digest, Hashing};
use crate::error::{Error, Result};

/// Aplica a camada sobre `rootfs` e devolve o `diff_id` dela, conferido com o
/// esperado quando há um.
pub fn extract_layer(input: impl Read, rootfs: &Path, expected: Option<&Digest>) -> Result<Digest> {
    let broken = |e: io::Error| Error::Layer(format!("não deu para ler: {e}"));
    fs::create_dir_all(rootfs).map_err(|e| Error::io(rootfs, e))?;
    let mut input = Hashing::new(decoded(input).map_err(broken)?);
    let mut target = Target { root: rootfs, written: HashSet::new(), dirs: Vec::new() };
    let mut archive = Archive::new(&mut input);
    for entry in archive.entries().map_err(broken)? {
        target.put(&mut entry.map_err(broken)?)?;
    }
    target.finish()?;
    // O sha256 é do tar inteiro, com o preenchimento do final.
    io::copy(&mut input, &mut io::sink()).map_err(broken)?;
    let (_, actual, _) = input.finish();
    match expected {
        Some(want) if *want != actual => {
            Err(Error::DigestMismatch { what: "camada".into(), expected: want.encoded(), actual: actual.encoded() })
        }
        _ => Ok(actual),
    }
}

struct Target<'a> {
    root: &'a Path,
    /// O que esta camada pôs. Esvaziar uma pasta só atinge as camadas de baixo.
    written: HashSet<PathBuf>,
    /// As pastas recebem data e permissão no fim, quando ninguém mais mexe.
    dirs: Vec<(PathBuf, Attrs)>,
}

impl Target<'_> {
    fn put(&mut self, entry: &mut Entry<impl Read>) -> Result<()> {
        let bad = |e: io::Error| Error::Layer(format!("item inválido: {e}"));
        let Some(path) = sanitize_tar_path(&entry.path().map_err(bad)?)? else { return Ok(()) };
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else { return Ok(()) };
        let dir = resolve_in_root(self.root, parent, true)?;
        let text = name.to_string_lossy();
        if text == OPAQUE {
            return self.clear(&dir);
        }
        if let Some(gone) = text.strip_prefix(WHITEOUT) {
            // Os que começam com .wh..wh. são anotações internas do Docker.
            let is_name = !gone.is_empty() && gone != "." && gone != ".." && !gone.starts_with(WHITEOUT);
            return if is_name { remove_any(&dir.join(gone)) } else { Ok(()) };
        }

        let to = dir.join(name);
        let attrs = attrs_of(entry).map_err(bad)?;
        fs::create_dir_all(&dir).map_err(|e| Error::io(&dir, e))?;
        match entry.header().entry_type() {
            EntryType::Directory => {
                make_dir(&to)?;
                self.dirs.push((to.clone(), attrs));
            }
            EntryType::Regular | EntryType::Continuous | EntryType::GNUSparse => {
                remove_any(&to)?;
                let mut file = File::options().write(true).create_new(true).open(&to).map_err(|e| Error::io(&to, e))?;
                io::copy(entry, &mut file).map_err(|e| Error::io(&to, e))?;
                drop(file);
                attrs.apply(&to).map_err(|e| Error::io(&to, e))?;
            }
            EntryType::Symlink => {
                remove_any(&to)?;
                symlink(&link_target(entry)?, &to).map_err(|e| Error::io(&to, e))?;
                attrs.apply(&to).map_err(|e| Error::io(&to, e))?;
            }
            EntryType::Link => {
                let first = sanitize_tar_path(&link_target(entry)?)?.ok_or_else(|| Error::Layer("link para a raiz".into()))?;
                let first = resolve_in_root(self.root, &first, false)?;
                if first != to {
                    remove_any(&to)?;
                    fs::hard_link(&first, &to).or_else(|_| fs::copy(&first, &to).map(drop)).map_err(|e| Error::io(&to, e))?;
                }
            }
            // Dispositivos e filas: o contêiner recebe os seus em /dev.
            _ => return Ok(()),
        }
        let mut here = Some(to.as_path());
        while let Some(path) = here.filter(|p| *p != self.root) {
            if !self.written.insert(path.to_path_buf()) {
                break;
            }
            here = path.parent();
        }
        Ok(())
    }

    fn clear(&self, dir: &Path) -> Result<()> {
        if !is_real_dir(dir) {
            return Ok(());
        }
        for child in fs::read_dir(dir).map_err(|e| Error::io(dir, e))? {
            let child = child.map_err(|e| Error::io(dir, e))?.path();
            if self.written.contains(&child) {
                self.clear(&child)?;
            } else {
                remove_any(&child)?;
            }
        }
        Ok(())
    }

    fn finish(self) -> Result<()> {
        let mut seen = HashSet::new();
        // De trás para frente vale a última, e as de dentro vêm antes.
        for (dir, attrs) in self.dirs.iter().rev() {
            if seen.insert(dir) && is_real_dir(dir) {
                attrs.apply(dir).map_err(|e| Error::io(dir, e))?;
            }
        }
        Ok(())
    }
}

fn link_target(entry: &Entry<impl Read>) -> Result<PathBuf> {
    match entry.link_name() {
        Ok(Some(target)) => Ok(target.into_owned()),
        _ => Err(Error::Layer("link sem destino".into())),
    }
}

fn attrs_of(entry: &mut Entry<impl Read>) -> io::Result<Attrs> {
    let mut capability = None;
    if let Some(extras) = entry.pax_extensions()? {
        for extra in extras.flatten() {
            if extra.key_bytes() == super::snapshot::PAX_CAPABILITY.as_bytes() {
                capability = Some(extra.value_bytes().to_vec());
            }
        }
    }
    let header = entry.header();
    // Alguns programas deixam em branco o que não sabem: vale 0, como no tar.
    let id = |value: io::Result<u64>| value.ok().and_then(|n| u32::try_from(n).ok()).unwrap_or(0);
    let seconds = header.mtime().ok().and_then(|n| i64::try_from(n).ok()).unwrap_or(0);
    Ok(Attrs {
        mode: header.mode()? & 0o7777,
        uid: id(header.uid()),
        gid: id(header.gid()),
        mtime: FileTime::from_unix_time(seconds, 0),
        capability,
    })
}
