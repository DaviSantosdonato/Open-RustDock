//! O que os builds guardam para a próxima vez: ver e limpar.

use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use rd_core::error::Result;
use rd_core::store::Store;

use super::stage::Entry;
use crate::Engine;

/// Um pedaço do cache de build.
#[derive(Clone, Debug)]
pub struct Cached {
    pub id: String,
    /// `regular` é um passo; `exec.cachemount` é uma pasta de `--mount=type=cache`.
    pub kind: &'static str,
    pub about: String,
    pub size: u64,
    pub used: SystemTime,
    path: PathBuf,
}

impl Engine {
    fn build_folder(&self, name: &str) -> Vec<(String, PathBuf, SystemTime)> {
        let all = self.store.build_cache_dirs().into_iter().filter_map(|dir| fs::read_dir(dir.join(name)).ok()).flatten().flatten();
        let one = |e: fs::DirEntry| Some((e.file_name().to_string_lossy().trim_end_matches(".json").to_string(), e.path(), e.metadata().ok()?.modified().ok()?));
        all.filter_map(one).collect()
    }

    /// Do usado há mais tempo ao mais novo.
    pub fn build_cache(&self) -> Vec<Cached> {
        let mut seen = HashSet::new();
        let steps = self.build_folder("entries").into_iter().filter_map(|(id, path, used)| {
            let entry: Entry = serde_json::from_slice(&fs::read(&path).ok()?).ok()?;
            // Dois passos podem ter dado a mesma camada: ela só ocupa uma vez.
            let size = entry.layer.filter(|l| self.store.has_blob(&l.digest) && seen.insert(l.digest.clone())).map_or(0, |l| l.size);
            Some(Cached { id, kind: "regular", about: entry.about, size, used, path })
        });
        let mut all: Vec<Cached> = steps.collect();
        all.extend(self.build_folder("mounts").into_iter().map(|(id, path, used)| {
            let about = "pasta de RUN --mount=type=cache".to_string();
            Cached { id, kind: "exec.cachemount", about, size: Store::dir_size(&path), used, path }
        }));
        all.sort_by_key(|c| c.used);
        all
    }

    /// Apaga o que não foi usado nesse tempo; sem ele, tudo. Com um build em
    /// andamento, as pastas de cache ficam: ele pode estar com uma aberta.
    pub fn clear_build_cache(&self, unused_for: Option<Duration>) -> Result<Vec<Cached>> {
        let idle = self.store.idle()?;
        let old = |used: SystemTime| unused_for.is_none_or(|limit| used.elapsed().is_ok_and(|t| t >= limit));
        let mut gone = Vec::new();
        for item in self.build_cache().into_iter().filter(|c| old(c.used)) {
            let done = match item.kind {
                "regular" => fs::remove_file(&item.path).is_ok(),
                _ => idle.is_some() && fs::remove_dir_all(&item.path).is_ok(),
            };
            if done {
                gone.push(item);
            }
        }
        for (_, path, _) in self.build_folder("images").into_iter().filter(|(_, _, used)| old(*used)) {
            let _ = fs::remove_file(path);
        }
        drop(idle);
        self.store.gc_unused(self.images_in_use()?)?;
        Ok(gone)
    }
}
