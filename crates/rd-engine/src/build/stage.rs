//! Uma etapa do build: a configuração, as camadas e, só quando precisa, a
//! pasta com os arquivos. Se tudo vier do cache a pasta nem é montada.

// As trocas que a biblioteca de datas sugere ainda não existem em todo Rust.
#![allow(deprecated)]

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use filetime::FileTime;
use rd_core::error::{Error, Result};
use rd_core::layer::{copy_tree, extract_layer, resolve_in_root, symlink, write_layer, LayerDiff, Snapshot};
use rd_core::oci::{Descriptor, HistoryEntry, ImageConfig, MEDIA_TYPE_OCI_LAYER_GZIP};
use rd_core::store::{write_atomic, Store};
use rd_core::Digest;
use serde::{Deserialize, Serialize};

use crate::util::now_rfc3339;

#[derive(Clone)]
pub struct Stage {
    pub config: ImageConfig,
    pub layers: Vec<Descriptor>,
    pub shell: Vec<String>,
    pub args: BTreeMap<String, String>,
    /// O `CMD` foi escrito nesta etapa, e não herdado.
    pub has_cmd: bool,
    /// Uma imagem já aberta com as primeiras camadas desta etapa.
    base: Option<(PathBuf, usize)>,
    dir: PathBuf,
    /// Quantas camadas já estão em `dir`.
    applied: Option<usize>,
}

impl Stage {
    pub fn new(config: ImageConfig, layers: Vec<Descriptor>, rootfs: Option<PathBuf>, dir: PathBuf) -> Stage {
        let shell = config.config.shell.clone().unwrap_or_else(|| vec!["/bin/sh".into(), "-c".into()]);
        let base = rootfs.map(|r| (r, layers.len()));
        Stage { config, layers, shell, args: BTreeMap::new(), has_cmd: false, base, dir, applied: None }
    }

    /// Uma etapa nova que começa de onde esta parou.
    pub fn fork(&self, dir: PathBuf) -> Stage {
        Stage { args: BTreeMap::new(), has_cmd: false, dir, applied: None, ..self.clone() }
    }

    /// Os arquivos, resumidos: camadas iguais dão o mesmo resultado.
    pub fn state(&self) -> String {
        let ids: Vec<&str> = self.config.rootfs.diff_ids.iter().map(Digest::hex).collect();
        Digest::sha256_bytes(ids.join("\n").as_bytes()).hex().to_string()
    }

    pub fn var(&self, name: &str) -> Option<String> {
        let env = self.config.config.env.iter().flatten().filter_map(|e| e.split_once('='));
        env.filter(|(k, _)| *k == name).last().map(|(_, v)| v.to_string()).or_else(|| self.args.get(name).cloned())
    }

    pub fn set_env(&mut self, name: &str, value: &str) {
        let env = self.config.config.env.get_or_insert_default();
        let new = format!("{name}={value}");
        match env.iter_mut().find(|e| e.split_once('=').is_some_and(|(k, _)| k == name)) {
            Some(old) => *old = new,
            None => env.push(new),
        }
    }

    pub fn note(&mut self, by: &str, empty_layer: bool) {
        self.config.history.push(HistoryEntry { created: Some(now_rfc3339()), created_by: Some(by.into()), empty_layer, ..Default::default() });
    }

    fn add(&mut self, layer: Option<&LayerDiff>, by: &str) {
        if let Some(layer) = layer {
            self.layers.push(Descriptor {
                media_type: MEDIA_TYPE_OCI_LAYER_GZIP.into(),
                digest: layer.digest.clone(),
                size: layer.size,
                platform: None,
                annotations: None,
                artifact_type: None,
            });
            self.config.rootfs.diff_ids.push(layer.diff_id.clone());
        }
        self.note(by, layer.is_none());
    }

    /// A pasta desta etapa, em dia e pronta para ser mexida.
    pub fn open(&mut self, store: &Store) -> Result<PathBuf> {
        let mut done = match self.applied {
            Some(n) => n,
            None => {
                fs::create_dir_all(&self.dir).map_err(|e| Error::io(&self.dir, e))?;
                if let Some((rootfs, _)) = &self.base {
                    copy_tree(rootfs, &self.dir)?;
                }
                self.base.as_ref().map_or(0, |(_, n)| *n)
            }
        };
        while done < self.layers.len() {
            let blob = store.blob_path(&self.layers[done].digest);
            let file = File::open(&blob).map_err(|e| Error::io(&blob, e))?;
            extract_layer(file, &self.dir, Some(&self.config.rootfs.diff_ids[done]))?;
            done += 1;
        }
        self.applied = Some(done);
        Ok(self.dir.clone())
    }

    /// Só para ler: a imagem de base serve se nada mudou por cima dela.
    pub fn look(&mut self, store: &Store) -> Result<PathBuf> {
        match &self.base {
            Some((rootfs, n)) if self.applied.is_none() && *n == self.layers.len() => Ok(rootfs.clone()),
            _ => self.open(store),
        }
    }

    /// A pasta, se já estiver montada com tudo.
    pub fn ready(&self) -> Option<&Path> {
        (self.applied == Some(self.layers.len())).then_some(&self.dir)
    }

    /// Faz um passo mexendo na pasta e guarda o que mudou como camada.
    /// `points` são os lugares onde algo vai ser montado durante o passo.
    pub fn change(&mut self, cache: &Cache, keys: &[String], by: &str, points: &[Point], work: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
        let root = self.open(&cache.store)?;
        let points = Points::prepare(&root, points)?;
        let before = Snapshot::take(&root)?;
        work(&root)?;
        let after = Snapshot::take(&root)?;
        let layer = if before.same(&after) {
            None
        } else {
            let file = cache.store.temp_path("layer");
            let written = write_layer(&before, &after, &root, &file).and_then(|l| cache.store.adopt_blob(&file, &l.digest).map(|()| l));
            let _ = fs::remove_file(&file);
            Some(written?)
        };
        points.undo();
        self.add(layer.as_ref(), by);
        self.applied = Some(self.layers.len());
        cache.keep(keys, &layer, by);
        Ok(())
    }

    /// Repete um passo já feito, se o cache tiver.
    pub fn repeat(&mut self, cache: &Cache, key: &str, by: &str) -> bool {
        let found = cache.find(key);
        if let Some(layer) = &found {
            self.add(layer.as_ref(), by);
        }
        found.is_some()
    }
}

/// Resultados de passos anteriores, pelo resumo de tudo que influi neles.
pub struct Cache {
    pub store: Store,
    pub dir: PathBuf,
    /// Com `--no-cache` os passos são refeitos, mas o resultado fica guardado.
    pub read: bool,
    /// Nesse caso ainda vale o que este mesmo build fez, entre estas horas,
    /// para as plataformas anteriores.
    pub ours: Option<(SystemTime, SystemTime)>,
}

#[derive(Serialize, Deserialize)]
pub struct Entry {
    pub layer: Option<LayerDiff>,
    /// A linha do Dockerfile, para mostrar.
    #[serde(default)]
    pub about: String,
}

impl Cache {
    pub fn key(&self, stage: &Stage, what: &str) -> String {
        Digest::sha256_bytes(format!("rustdock-build-v5\n{}\n{what}", stage.state()).as_bytes()).hex().to_string()
    }

    fn path(&self, key: &str) -> PathBuf {
        self.dir.join("entries").join(format!("{key}.json"))
    }

    pub fn find(&self, key: &str) -> Option<Option<LayerDiff>> {
        let ours = || {
            let made = fs::metadata(self.path(key)).ok()?.modified().ok()?;
            self.ours.map(|(from, to)| from <= made && made < to)
        };
        if !self.read && ours() != Some(true) {
            return None;
        }
        let bytes = fs::read(self.path(key)).ok()?;
        let entry: Entry = serde_json::from_slice(&bytes).ok()?;
        let whole = |l: &LayerDiff| fs::metadata(self.store.blob_path(&l.digest)).is_ok_and(|m| m.len() == l.size);
        let good = entry.layer.as_ref().is_none_or(whole);
        if good {
            // A limpeza começa pelo que ninguém usa há mais tempo.
            let _ = filetime::set_file_mtime(self.path(key), FileTime::now());
        }
        good.then_some(entry.layer)
    }

    /// O cache só economiza tempo: não conseguir gravar não estraga o build.
    fn keep(&self, keys: &[String], layer: &Option<LayerDiff>, about: &str) {
        let Ok(bytes) = serde_json::to_vec(&Entry { layer: layer.clone(), about: about.into() }) else { return };
        for key in keys {
            let _ = write_atomic(&self.path(key), &bytes);
        }
    }

    /// Liga uma chave nova a um resultado que já existe.
    pub fn alias(&self, key: &str, existing: &str, about: &str) {
        if let Some(layer) = self.find(existing) {
            self.keep(&[key.to_string()], &layer, about);
        }
    }
}

/// Lugar na imagem que recebe uma montagem durante o passo.
pub struct Point {
    pub path: String,
    pub is_dir: bool,
}

/// O que foi criado só para montar por cima não pode ficar na imagem.
#[derive(Default)]
struct Points {
    made: Vec<(PathBuf, FileTime)>,
    links: Vec<(PathBuf, PathBuf)>,
    /// Pastas que já existiam, com a data de antes e a de depois da criação.
    parents: Vec<(PathBuf, FileTime, FileTime)>,
}

fn time_of(path: &Path) -> Option<FileTime> {
    fs::symlink_metadata(path).ok().map(|m| FileTime::from_last_modification_time(&m))
}

impl Points {
    fn prepare(root: &Path, points: &[Point]) -> Result<Points> {
        let mut done = Points::default();
        let mut made = Vec::new();
        for point in points {
            let path = Path::new(&point.path);
            let (parent, name) = (path.parent().unwrap_or(path), path.file_name());
            let mut full = resolve_in_root(root, if point.is_dir { path } else { parent }, true)?;
            let mut missing: Vec<PathBuf> = full.ancestors().take_while(|p| fs::symlink_metadata(p).is_err()).map(Path::to_path_buf).collect();
            let new_file = if let (false, Some(name)) = (point.is_dir, name) {
                full.push(name);
                fs::symlink_metadata(&full).map_or(true, |m| m.is_symlink())
            } else {
                false
            };
            let first = missing.last().or(new_file.then_some(&full)).and_then(|p| p.parent());
            if let Some(parent) = first.filter(|p| !made.contains(&p.to_path_buf()) && done.parents.iter().all(|(d, ..)| d != p)) {
                let time = time_of(parent).unwrap_or(FileTime::zero());
                done.parents.push((parent.to_path_buf(), time, time));
            }
            while let Some(dir) = missing.pop() {
                fs::create_dir(&dir).map_err(|e| Error::io(&dir, e))?;
                made.push(dir);
            }
            if new_file {
                if let Ok(target) = fs::read_link(&full) {
                    fs::remove_file(&full).map_err(|e| Error::io(&full, e))?;
                    done.links.push((full.clone(), target));
                }
                File::create(&full).map_err(|e| Error::io(&full, e))?;
                made.push(full);
            }
        }
        done.made = made.into_iter().filter_map(|p| time_of(&p).map(|t| (p, t))).collect();
        for (path, _, after) in &mut done.parents {
            *after = time_of(path).unwrap_or(*after);
        }
        Ok(done)
    }

    /// Tira o que o passo não aproveitou. Uma pasta em que ele mexeu fica.
    fn undo(self) {
        let same: Vec<PathBuf> = self.made.into_iter().filter(|(p, t)| time_of(p) == Some(*t)).map(|(p, _)| p).collect();
        let parents: Vec<_> = self.parents.into_iter().filter(|(p, _, after)| time_of(p) == Some(*after)).collect();
        for path in same.iter().rev() {
            // Só sai se estiver vazio.
            if path.is_dir() {
                let _ = fs::remove_dir(path);
            } else if fs::metadata(path).is_ok_and(|m| m.len() == 0) {
                let _ = fs::remove_file(path);
            }
        }
        for (link, target) in self.links {
            let _ = symlink(&target, &link);
        }
        for (path, before, _) in parents {
            let _ = filetime::set_file_mtime(&path, before);
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn mount_points_leave_no_trace() {
        let root = std::env::temp_dir().join(format!("rd-points-{}", rd_core::store::random_hex(6)));
        fs::create_dir_all(root.join("etc")).unwrap();
        fs::write(root.join("etc/hosts"), "meu").unwrap();
        symlink(Path::new("../run/x"), &root.join("etc/resolv.conf")).unwrap();
        let start = Snapshot::take(&root).unwrap();
        let point = |path: &str, is_dir| Point { path: path.into(), is_dir };
        let points = [point("/proc", true), point("/etc/resolv.conf", false), point("/etc/hosts", false), point("/root/.cache/x", true), point("/usado/x", true)];

        let made = Points::prepare(&root, &points).unwrap();
        assert!(root.join("root/.cache/x").is_dir() && root.join("etc/resolv.conf").is_file());
        made.undo();
        assert!(Snapshot::take(&root).unwrap().same(&start));

        let made = Points::prepare(&root, &points).unwrap();
        fs::write(root.join("usado/arquivo"), "do passo").unwrap();
        made.undo();
        assert!(root.join("usado/arquivo").exists() && !root.join("usado/x").exists() && !root.join("proc").exists());
        fs::remove_dir_all(&root).unwrap();
    }
}
