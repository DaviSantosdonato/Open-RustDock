//! Permissões, donos, datas e poderes de um arquivo.

// As trocas que a biblioteca sugere ainda não existem em todo Rust em uso.
#![allow(deprecated)]

use std::fs;
use std::io;
use std::path::Path;

use filetime::FileTime;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attrs {
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub mtime: FileTime,
    /// Poderes de root que o programa ganha ao rodar (`setcap`), como o `ping`
    /// de algumas imagens.
    pub capability: Option<Vec<u8>>,
}

#[cfg(unix)]
impl Attrs {
    pub fn of(path: &Path, meta: &fs::Metadata) -> Attrs {
        use std::os::unix::fs::MetadataExt;
        Attrs {
            mode: meta.mode() & 0o7777,
            uid: meta.uid(),
            gid: meta.gid(),
            mtime: FileTime::from_last_modification_time(meta),
            capability: meta.is_file().then(|| capability(path)).flatten(),
        }
    }

    /// Só o root pode dar o arquivo a outro dono; os demais ficam com ele.
    pub fn apply(&self, path: &Path) -> io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let link = fs::symlink_metadata(path)?.is_symlink();
        // Trocar o dono apaga o setuid e os poderes: eles vêm depois.
        if unsafe { libc::geteuid() } == 0 {
            std::os::unix::fs::lchown(path, Some(self.uid), Some(self.gid))?;
        }
        if !link {
            fs::set_permissions(path, fs::Permissions::from_mode(self.mode))?;
        }
        if let Some(value) = &self.capability {
            set_capability(path, value)?;
        }
        filetime::set_symlink_file_times(path, self.mtime, self.mtime)
    }
}

#[cfg(not(unix))]
impl Attrs {
    pub fn of(_: &Path, meta: &fs::Metadata) -> Attrs {
        let mode = if meta.is_dir() { 0o755 } else { 0o644 };
        Attrs { mode, uid: 0, gid: 0, mtime: FileTime::from_last_modification_time(meta), capability: None }
    }

    pub fn apply(&self, path: &Path) -> io::Result<()> {
        if fs::symlink_metadata(path)?.is_symlink() {
            return Ok(());
        }
        filetime::set_file_mtime(path, self.mtime)
    }
}

#[cfg(target_os = "linux")]
const CAPABILITY: &std::ffi::CStr = c"security.capability";

#[cfg(target_os = "linux")]
fn c_path(path: &Path) -> io::Result<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt;
    Ok(std::ffi::CString::new(path.as_os_str().as_bytes())?)
}

#[cfg(target_os = "linux")]
fn capability(path: &Path) -> Option<Vec<u8>> {
    let path = c_path(path).ok()?;
    let mut value = [0u8; 64];
    let n = unsafe { libc::lgetxattr(path.as_ptr(), CAPABILITY.as_ptr(), value.as_mut_ptr().cast(), value.len()) };
    usize::try_from(n).ok().map(|n| value[..n].to_vec())
}

#[cfg(target_os = "linux")]
fn set_capability(path: &Path, value: &[u8]) -> io::Result<()> {
    let path = c_path(path)?;
    let done = unsafe { libc::lsetxattr(path.as_ptr(), CAPABILITY.as_ptr(), value.as_ptr().cast(), value.len(), 0) };
    match io::Error::last_os_error() {
        // Sem root, ou num disco que não guarda isso: o arquivo serve assim mesmo.
        e if done != 0 && !matches!(e.raw_os_error(), Some(libc::EPERM | libc::EOPNOTSUPP)) => Err(e),
        _ => Ok(()),
    }
}

#[cfg(all(unix, not(target_os = "linux")))]
fn capability(_: &Path) -> Option<Vec<u8>> {
    None
}

#[cfg(all(unix, not(target_os = "linux")))]
fn set_capability(_: &Path, _: &[u8]) -> io::Result<()> {
    Ok(())
}
