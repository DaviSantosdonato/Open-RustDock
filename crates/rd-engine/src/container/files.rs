//! Os arquivos de um contêiner: copiar para dentro e para fora, ver o que
//! mudou, exportar tudo e guardar como imagem.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use rd_core::error::{Error, Result};
use rd_core::layer::{resolve_in_root, write_layer, Snapshot};
use rd_core::reference::Reference;
use serde::{Deserialize, Serialize};
use tar::{Archive, Builder, EntryType, Header};

use super::{ContainerRecord, Status};
use crate::runtime::{is_root, with_files, View};
use crate::util::clean_container_path;
use crate::Engine;

/// Um arquivo do contêiner, como o Docker descreve.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FileStat {
    pub name: String,
    pub size: u64,
    /// Permissões e tipo, como o Linux guarda.
    pub mode: u32,
    pub mtime: i64,
    /// Para onde aponta, se for um link.
    pub link: String,
}

impl FileStat {
    pub fn is_dir(&self) -> bool {
        self.mode & 0o170000 == 0o040000
    }

    fn of(path: &Path, name: &str) -> io::Result<FileStat> {
        let meta = fs::symlink_metadata(path)?;
        let link = if meta.is_symlink() { fs::read_link(path)?.to_string_lossy().into_owned() } else { String::new() };
        #[cfg(unix)]
        let (mode, mtime) = (std::os::unix::fs::MetadataExt::mode(&meta), std::os::unix::fs::MetadataExt::mtime(&meta));
        #[cfg(not(unix))]
        let (mode, mtime) = (if meta.is_dir() { 0o040755 } else { 0o100644 }, 0);
        Ok(FileStat { name: name.into(), size: meta.len(), mode, mtime, link })
    }
}

/// O maior texto que abre na tela.
const MAX_TEXT: u64 = 1024 * 1024;

fn header_of(meta: &fs::Metadata, owner: Option<(u64, u64)>) -> Header {
    let mut header = Header::new_gnu();
    header.set_metadata(meta);
    if let Some((uid, gid)) = owner {
        header.set_uid(uid);
        header.set_gid(gid);
    }
    header
}

pub fn tar_to<W: Write>(out: W) -> Builder<W> {
    Builder::new(out)
}

/// Um arquivo que só existe na memória.
pub fn add_text(tar: &mut Builder<impl Write>, name: &str, text: &str, (uid, gid): (u64, u64), mode: u32) -> io::Result<()> {
    let mut header = Header::new_gnu();
    header.set_size(text.len() as u64);
    header.set_mode(mode);
    header.set_uid(uid);
    header.set_gid(gid);
    tar.append_data(&mut header, name, text.as_bytes())
}

/// Põe `path` no tar com o nome `name`, com tudo o que houver dentro. Os links
/// vão como links. `owner` troca o dono; `skip` deixa caminhos de fora.
pub fn pack(tar: &mut Builder<impl Write>, path: &Path, name: &Path, owner: Option<(u64, u64)>, skip: &dyn Fn(&Path) -> bool) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    let mut header = header_of(&meta, owner);
    let kind = meta.file_type();
    if kind.is_dir() {
        if !name.as_os_str().is_empty() {
            header.set_size(0);
            // Com a barra, como o Docker: há quem reconheça a pasta por ela.
            tar.append_data(&mut header, name.join(""), io::empty())?;
        }
        let mut children: Vec<_> = fs::read_dir(path)?.collect::<io::Result<Vec<_>>>()?.iter().map(fs::DirEntry::file_name).collect();
        children.sort();
        for child in children.iter().filter(|c| !skip(&name.join(c))) {
            match pack(tar, &path.join(child), &name.join(child), owner, skip) {
                // Sumiu enquanto copiava: o contêiner continua trabalhando.
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                other => other?,
            }
        }
        return Ok(());
    }
    if kind.is_symlink() {
        header.set_entry_type(EntryType::Symlink);
        header.set_size(0);
        return tar.append_link(&mut header, name, fs::read_link(path)?);
    }
    if kind.is_file() {
        // Um arquivo que cresce no meio não pode estragar o tar.
        let mut data = File::open(path)?.take(meta.len()).chain(io::repeat(0)).take(meta.len());
        header.set_size(meta.len());
        return tar.append_data(&mut header, name, &mut data);
    }
    #[cfg(unix)]
    if !std::os::unix::fs::FileTypeExt::is_socket(&kind) {
        header.set_size(0);
        return tar.append_data(&mut header, name, io::empty());
    }
    Ok(())
}

/// Abre o tar em `dir`. `rename` troca a primeira parte do nome de tudo. Sem
/// `follow`, um link no meio do caminho é recusado: o tar pode vir de um
/// contêiner, e um link para fora faria gravar em qualquer lugar.
pub fn unpack(from: impl Read, dir: &Path, rename: Option<&str>, follow: bool) -> Result<()> {
    let failed = |e: io::Error| Error::other(format!("não deu para gravar em {}: {}", dir.display(), root_cause(&e)));
    let mut archive = Archive::new(from);
    archive.set_preserve_permissions(true);
    archive.set_preserve_ownerships(is_root());
    archive.set_overwrite(true);
    // As pastas por último: uma pasta só de leitura não aceitaria os filhos.
    let mut folders = Vec::new();
    for entry in archive.entries().map_err(failed)? {
        let mut entry = entry.map_err(failed)?;
        let path = entry.path().map_err(failed)?.into_owned();
        let to = match rename {
            Some(new) => {
                let mut parts = path.components().filter(|c| !matches!(c, std::path::Component::CurDir));
                parts.next();
                Path::new(new).join(parts.collect::<PathBuf>())
            }
            None => path,
        };
        if to.components().any(|c| c == std::path::Component::ParentDir) {
            return Err(Error::other(format!("caminho recusado: {}", to.display())));
        }
        let rel: PathBuf = to.components().filter(|c| matches!(c, std::path::Component::Normal(_))).collect();
        let mut parents = rel.ancestors().skip(1).filter(|p| !p.as_os_str().is_empty());
        if !follow && parents.any(|p| dir.join(p).is_symlink()) {
            return Err(Error::other(format!("recusado: {} passa por um link", rel.display())));
        }
        let to = dir.join(&rel);
        if entry.header().entry_type().is_dir() {
            fs::create_dir_all(&to).map_err(failed)?;
            if !rel.as_os_str().is_empty() {
                folders.push((to, entry));
            }
            continue;
        }
        if fs::symlink_metadata(&to).is_ok_and(|m| m.is_dir()) {
            return Err(Error::other(format!("{} é uma pasta e o que vem é um arquivo", to.display())));
        }
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent).map_err(failed)?;
        }
        if entry.header().entry_type().is_hard_link() {
            // O destino do link é relativo ao tar.
            let first = entry.link_name().map_err(failed)?.map(|l| l.into_owned()).unwrap_or_default();
            let _ = fs::remove_file(&to);
            let first = dir.join(first.components().filter(|c| matches!(c, std::path::Component::Normal(_))).collect::<PathBuf>());
            fs::hard_link(&first, &to).or_else(|_| fs::copy(&first, &to).map(drop)).map_err(failed)?;
            continue;
        }
        entry.unpack(&to).map_err(failed)?;
    }
    for (to, mut folder) in folders.into_iter().rev() {
        folder.unpack(&to).map_err(failed)?;
    }
    Ok(())
}

fn root_cause(e: &io::Error) -> String {
    let mut cause: &dyn std::error::Error = e;
    while let Some(next) = cause.source() {
        cause = next;
    }
    cause.to_string()
}

/// O caminho dentro de `root`. O último link só é seguido se pedirem.
fn locate(root: &Path, path: &str, follow: bool) -> Result<PathBuf> {
    // Com a raiz já trocada o próprio Linux segura os links.
    let absolute = clean_container_path(&format!("/{path}")).unwrap_or_else(|| "/".into());
    resolve_in_root(root, Path::new(&absolute), follow || path.ends_with('/'))
}

fn base_name(path: &str) -> String {
    if path.ends_with("/.") || path == "." {
        return ".".into();
    }
    Path::new(path).file_name().map_or_else(|| "/".into(), |n| n.to_string_lossy().into_owned())
}

/// O que o motor põe em todo contêiner não é uma mudança de quem usa.
const OWN_POINTS: [&str; 7] = ["dev", "proc", "sys", "etc/hosts", "etc/hostname", "etc/resolv.conf", "sbin/rustdock-init"];

/// O que guardar de um contêiner como imagem.
#[derive(Clone, Debug, Default)]
pub struct CommitOptions {
    pub name: Option<String>,
    pub author: Option<String>,
    pub message: Option<String>,
    /// Linhas de Dockerfile que mudam a configuração, como `CMD ["sh"]`.
    pub changes: Vec<String>,
    /// Congela o contêiner enquanto copia.
    pub pause: bool,
}

impl Engine {
    pub fn stat_file(&self, key: &str, path: &str) -> Result<FileStat> {
        let rec = self.get_container(key)?;
        with_files(self, &rec, View::Inside, |root| {
            let found = locate(root, path, false)?;
            FileStat::of(&found, &base_name(path)).map_err(|_| Error::other(format!("não existe no contêiner {}: {path}", rec.config.name)))
        })
    }

    /// Manda em um tar um arquivo ou uma pasta do contêiner. O primeiro nome é
    /// o do próprio item; com `/.` no fim, só o conteúdo. `owner` troca o dono.
    pub fn copy_out(&self, key: &str, path: &str, follow: bool, owner: Option<(u64, u64)>, out: impl Write + Send) -> Result<()> {
        let rec = self.get_container(key)?;
        let rec = &rec;
        with_files(self, rec, View::Inside, move |root| {
            let found = locate(root, path, follow || path.ends_with("/."))?;
            let mut tar = Builder::new(out);
            let failed = |e: io::Error| match e.kind() {
                io::ErrorKind::NotFound => Error::other(format!("não existe no contêiner {}: {path}", rec.config.name)),
                _ => Error::other(format!("copiar {path}: {e}")),
            };
            pack(&mut tar, &found, Path::new(&base_name(path)), owner, &|_| false).map_err(failed)?;
            tar.finish().map_err(failed)
        })
    }

    /// Abre um tar em uma pasta do contêiner.
    pub fn copy_in(&self, key: &str, dir: &str, from: impl Read + Send) -> Result<()> {
        let rec = self.get_container(key)?;
        let rec = &rec;
        with_files(self, rec, View::Inside, move |root| {
            let to = locate(root, dir, true)?;
            if !to.is_dir() {
                return Err(Error::other(format!("não é uma pasta do contêiner {}: {dir}", rec.config.name)));
            }
            unpack(from, &to, None, true)
        })
    }

    /// O que há em uma pasta do contêiner, as pastas primeiro.
    pub fn list_files(&self, key: &str, path: &str) -> Result<Vec<FileStat>> {
        let rec = self.get_container(key)?;
        with_files(self, &rec, View::Inside, |root| {
            let failed = |e: io::Error| Error::other(format!("abrir {path}: {e}"));
            let mut list = Vec::new();
            for entry in fs::read_dir(locate(root, path, true)?).map_err(failed)? {
                let entry = entry.map_err(failed)?;
                // Um arquivo pode sumir no meio da leitura.
                list.extend(FileStat::of(&entry.path(), &entry.file_name().to_string_lossy()));
            }
            list.sort_by(|a, b| b.is_dir().cmp(&a.is_dir()).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
            Ok(list)
        })
    }

    /// O texto de um arquivo pequeno do contêiner.
    pub fn read_text(&self, key: &str, path: &str) -> Result<String> {
        let rec = self.get_container(key)?;
        with_files(self, &rec, View::Inside, |root| {
            let failed = |e: io::Error| Error::other(format!("ler {path}: {e}"));
            let found = locate(root, path, true)?;
            let meta = fs::metadata(&found).map_err(failed)?;
            // Ler um cano ou um aparelho pode não acabar nunca.
            if !meta.is_file() {
                return Err(Error::other(format!("{path} não é um arquivo comum")));
            }
            let mut bytes = Vec::new();
            File::open(&found).and_then(|f| f.take(MAX_TEXT + 1).read_to_end(&mut bytes)).map_err(failed)?;
            if bytes.len() as u64 > MAX_TEXT {
                return Err(Error::other(format!("{path} é grande demais para abrir aqui; copie para o computador")));
            }
            let text = String::from_utf8(bytes).ok().filter(|t| !t.contains('\0'));
            text.ok_or_else(|| Error::other(format!("{path} não é um texto; copie para o computador")))
        })
    }

    /// Troca o texto de um arquivo que já existe. Dono e permissões ficam.
    pub fn write_text(&self, key: &str, path: &str, text: &str) -> Result<()> {
        let rec = self.get_container(key)?;
        with_files(self, &rec, View::Inside, |root| {
            let found = locate(root, path, true)?;
            if !found.is_file() {
                return Err(Error::other(format!("{path} não é um arquivo comum")));
            }
            // Sem pedir para criar: em pastas como /tmp o Linux recusaria o
            // arquivo de outro dono, até para o root.
            let open = File::options().write(true).truncate(true).open(&found);
            open.and_then(|mut f| f.write_all(text.as_bytes())).map_err(|e| Error::other(format!("gravar {path}: {e}")))
        })
    }

    /// Apaga um arquivo ou uma pasta do contêiner.
    pub fn remove_file(&self, key: &str, path: &str) -> Result<()> {
        let rec = self.get_container(key)?;
        with_files(self, &rec, View::Inside, |root| {
            let found = locate(root, path.trim_end_matches('/'), false)?;
            if found == root {
                return Err(Error::other("a pasta principal do contêiner não pode ser apagada"));
            }
            let meta = fs::symlink_metadata(&found).map_err(|_| Error::other(format!("não existe no contêiner {}: {path}", rec.config.name)))?;
            if meta.is_dir() { fs::remove_dir_all(&found) } else { fs::remove_file(&found) }.map_err(|e| Error::other(format!("apagar {path}: {e}")))
        })
    }

    fn snapshots(&self, rec: &ContainerRecord, root: &Path) -> Result<(Snapshot, Snapshot)> {
        let image = self.store.rootfs_dir().join(&rec.config.image_id);
        if !image.is_dir() {
            return Err(Error::other(format!("a imagem {} foi apagada do disco; baixe de novo", rec.config.image_ref)));
        }
        let (mut before, mut after) = (Snapshot::take(&image)?, Snapshot::take(root)?);
        if !self.container_dir(&rec.config.id).join("upper").is_dir() {
            (before, after) = (before.loose(), after.loose());
        }
        let points = OWN_POINTS.iter().map(PathBuf::from).chain(rec.config.mounts.iter().map(|m| m.target.trim_start_matches('/').into()));
        after.forget_points(&before, &points.collect::<Vec<PathBuf>>());
        Ok((before, after))
    }

    /// O que mudou nos arquivos: `A` entrou, `C` mudou, `D` saiu.
    pub fn container_diff(&self, key: &str) -> Result<Vec<(char, String)>> {
        let rec = self.get_container(key)?;
        with_files(self, &rec, View::Plain, |root| {
            let (before, after) = self.snapshots(&rec, root)?;
            Ok(after.changes(&before).into_iter().map(|(kind, path)| (kind, format!("/{}", path.display()))).collect())
        })
    }

    /// Todos os arquivos do contêiner em um tar, sem os volumes.
    pub fn export_container(&self, key: &str, out: impl Write + Send) -> Result<()> {
        let rec = self.get_container(key)?;
        let rec = &rec;
        with_files(self, rec, View::Plain, move |root| {
            let mut tar = Builder::new(out);
            pack(&mut tar, root, Path::new(""), None, &|_| false)
                .and_then(|()| tar.finish())
                .map_err(|e| Error::other(format!("exportar {}: {e}", rec.config.name)))
        })
    }

    /// Guarda o contêiner como uma imagem nova e devolve o ID dela.
    pub fn commit_container(&self, key: &str, options: &CommitOptions) -> Result<String> {
        let rec = self.get_container(key)?;
        let name = options.name.as_deref().map(Reference::parse).transpose()?;
        let _busy = self.store.in_use()?;
        let (mut manifest, mut config) = self.store.load_image(&rec.config.image_manifest.parse()?)?;

        let pause = options.pause && rec.state.status == Status::Running && rec.state.cgroup.is_some();
        if pause {
            self.pause_container(&rec.config.id)?;
        }
        let file = self.store.temp_path("layer");
        let made = with_files(self, &rec, View::Plain, |root| {
            let (before, after) = self.snapshots(&rec, root)?;
            if before.same(&after) { Ok(None) } else { write_layer(&before, &after, root, &file).map(Some) }
        });
        if pause {
            let _ = self.unpause_container(&rec.config.id);
        }
        if let Some(layer) = made? {
            self.store.adopt_blob(&file, &layer.digest)?;
            manifest.layers.push(crate::archive::layer_entry(&layer));
            config.rootfs.diff_ids.push(layer.diff_id);
            config.history.push(crate::archive::history(rec.command().join(" "), options.message.clone(), false));
        } else {
            config.history.push(crate::archive::history(rec.command().join(" "), options.message.clone(), true));
        }

        let (from, to) = (&rec.config, &mut config.config);
        to.env = Some(from.env.clone());
        to.user = from.user.clone();
        to.working_dir = Some(from.workdir.clone());
        to.entrypoint = Some(rec.entrypoint().to_vec()).filter(|e| !e.is_empty());
        to.cmd = Some(rec.command().to_vec()).filter(|c| !c.is_empty());
        to.stop_signal = Some(from.stop_signal.clone());
        to.labels = Some(from.labels.clone()).filter(|l| !l.is_empty());
        for port in &from.ports {
            to.exposed_ports.get_or_insert_default().insert(format!("{}/{}", port.container_port, port.protocol), serde_json::json!({}));
        }
        config.author = options.author.clone().or(config.author);
        let config = crate::build::with_changes(config, &options.changes)?;
        let id = self.keep_image(manifest, config, name.as_slice())?;
        self.container_event(&rec, "commit", &[("imageID", format!("sha256:{id}"))]);
        Ok(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_travels_with_another_name() {
        let base = std::env::temp_dir().join(format!("rd-cp-{}", rd_core::store::random_hex(4)));
        fs::create_dir_all(base.join("de/sub")).unwrap();
        fs::create_dir_all(base.join("para")).unwrap();
        fs::write(base.join("de/sub/a"), "oi").unwrap();
        fs::write(base.join("de/pula"), "x").unwrap();
        let mut tar = Builder::new(Vec::new());
        pack(&mut tar, &base.join("de"), Path::new("de"), Some((0, 0)), &|p| p.ends_with("pula")).unwrap();
        let bytes = tar.into_inner().unwrap();
        unpack(&bytes[..], &base.join("para"), Some("novo"), false).unwrap();
        assert_eq!(fs::read_to_string(base.join("para/novo/sub/a")).unwrap(), "oi");
        assert!(!base.join("para/novo/pula").exists());
        // Um arquivo não passa por cima de uma pasta.
        let mut tar = Builder::new(Vec::new());
        pack(&mut tar, &base.join("de/pula"), Path::new("novo"), None, &|_| false).unwrap();
        assert!(unpack(&tar.into_inner().unwrap()[..], &base.join("para"), None, false).is_err());
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn names_of_what_goes_out() {
        assert_eq!((base_name("/etc/hosts").as_str(), base_name("/etc/").as_str(), base_name("/etc/.").as_str(), base_name("/").as_str()), ("hosts", "etc", ".", "/"));
    }
}
