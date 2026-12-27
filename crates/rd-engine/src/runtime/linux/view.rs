//! Ver e mexer nos arquivos de um contêiner pelo lado de fora, ligado ou não.

use std::path::Path;

use rd_core::error::{Error, Result};

use super::rootfs;
use super::sys::{self, check, Doing};
use crate::container::{ContainerRecord, Status};
use crate::Engine;

/// Como os arquivos aparecem.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum View {
    /// Como o programa do contêiner vê, com os volumes, e dá para escrever. A
    /// raiz do processo passa a ser a do contêiner: nenhum link sai dela.
    Inside,
    /// Só a imagem e o que mudou, para leitura e sem os volumes. A raiz do
    /// processo não muda: não siga links.
    Plain,
}

/// Roda `work` com a pasta raiz do contêiner. Sem root, ou sem camadas, é uma
/// pasta comum, e aí quem chama precisa resolver os links.
pub fn with_files<T: Send>(engine: &Engine, rec: &ContainerRecord, view: View, work: impl FnOnce(&Path) -> Result<T> + Send) -> Result<T> {
    let dir = engine.container_dir(&rec.config.id);
    let layered = dir.join("upper").is_dir();
    let running = matches!(rec.state.status, Status::Running | Status::Paused).then_some(rec.state.pid).flatten();
    if !sys::is_root() || !layered && (view == View::Plain || running.is_none()) {
        return work(&dir.join("rootfs"));
    }
    // Uma linha de execução própria: trocar a raiz dela não mexe nas outras.
    let run = || -> Result<T> {
        let failed = |e: std::io::Error| Error::other(format!("abrir os arquivos do contêiner: {e}"));
        if let (View::Inside, Some(pid)) = (view, running) {
            let space = std::fs::File::open(format!("/proc/{pid}/ns/mnt")).map_err(failed)?;
            sys::unshare(libc::CLONE_FS).map_err(failed)?;
            check(unsafe { libc::setns(std::os::fd::AsRawFd::as_raw_fd(&space), libc::CLONE_NEWNS) }).map_err(failed)?;
            return work(Path::new("/"));
        }
        let lower = engine.store.rootfs_dir().join(&rec.config.image_id);
        let merged = dir.join("rootfs");
        sys::unshare(libc::CLONE_NEWNS).and_then(|()| rootfs::detach_from_host()).map_err(failed)?;
        if view == View::Plain {
            rootfs::mount_layers(&lower, &dir.join("upper"), None, &merged).map_err(failed)?;
            return work(&merged);
        }
        rootfs::mount_layers(&lower, &dir.join("upper"), Some(&dir.join("work")), &merged).map_err(failed)?;
        for m in rec.config.mounts.iter().filter(|m| m.kind != "tmpfs") {
            let source = if m.kind == "volume" { engine.volume_data_dir(&m.source) } else { (&m.source).into() };
            if source.exists() {
                rootfs::bind_inside(&merged, &source, &m.target, m.read_only).map_err(failed)?;
            }
        }
        let root = sys::cpath(&merged).map_err(failed)?;
        check(unsafe { libc::chroot(root.as_ptr()) }).doing("trocar a raiz").map_err(failed)?;
        std::env::set_current_dir("/").map_err(failed)?;
        work(Path::new("/"))
    };
    std::thread::scope(|scope| scope.spawn(run).join()).unwrap_or_else(|_| Err(Error::other("a leitura dos arquivos parou no meio")))
}
