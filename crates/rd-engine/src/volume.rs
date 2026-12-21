//! Volumes: pastas persistentes gerenciadas pelo RustDock (`volumes/<nome>/_data`).

use std::collections::BTreeMap;

use rd_core::error::{Error, Result};
use serde::{Deserialize, Serialize};

use crate::util::{now_rfc3339, valid_name};
use crate::Engine;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VolumeMeta {
    pub name: String,
    pub created: String,
    #[serde(default)]
    pub anonymous: bool,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Volume {
    pub name: String,
    pub created: String,
    pub anonymous: bool,
    pub mountpoint: String,
    pub size: u64,
    pub in_use: usize,
}

impl Engine {
    pub fn volume_dir(&self, name: &str) -> std::path::PathBuf {
        self.store.volumes_dir().join(name)
    }

    pub fn volume_data_dir(&self, name: &str) -> std::path::PathBuf {
        self.volume_dir(name).join("_data")
    }

    /// Garante que o volume existe; se não existir, cria.
    pub fn ensure_volume(&self, name: Option<&str>, anonymous: bool) -> Result<VolumeMeta> {
        let name = match name {
            Some(n) => {
                if !valid_name(n) {
                    return Err(Error::other(format!("nome de volume inválido: {n}")));
                }
                n.to_string()
            }
            None => rd_core::store::random_hex(32),
        };
        let dir = self.volume_dir(&name);
        let meta_path = dir.join("volume.json");
        if meta_path.is_file() {
            let bytes = std::fs::read(&meta_path).map_err(|e| Error::io(&meta_path, e))?;
            return Ok(serde_json::from_slice(&bytes)?);
        }
        std::fs::create_dir_all(dir.join("_data")).map_err(|e| Error::io(dir.join("_data"), e))?;
        let meta = VolumeMeta { name: name.clone(), created: now_rfc3339(), anonymous, labels: BTreeMap::new() };
        let bytes = serde_json::to_vec_pretty(&meta)?;
        rd_core::store::write_atomic(&meta_path, &bytes)?;
        Ok(meta)
    }

    pub fn get_volume(&self, name: &str) -> Result<VolumeMeta> {
        let meta_path = self.volume_dir(name).join("volume.json");
        let bytes = std::fs::read(&meta_path).map_err(|_| Error::other(format!("volume não existe: {name}")))?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    pub fn list_volumes(&self) -> Result<Vec<Volume>> {
        let containers = self.list_containers(true)?;
        let mut out = Vec::new();
        let dir = self.store.volumes_dir();
        let Ok(rd) = std::fs::read_dir(&dir) else { return Ok(out) };
        for entry in rd.flatten() {
            let meta_path = entry.path().join("volume.json");
            let Ok(bytes) = std::fs::read(&meta_path) else { continue };
            let Ok(meta) = serde_json::from_slice::<VolumeMeta>(&bytes) else { continue };
            let in_use = containers
                .iter()
                .flat_map(|c| c.config.mounts.iter())
                .filter(|m| m.kind == "volume" && m.source == meta.name)
                .count();
            out.push(Volume {
                mountpoint: self.volume_data_dir(&meta.name).display().to_string(),
                size: rd_core::store::Store::dir_size(&self.volume_data_dir(&meta.name)),
                name: meta.name.clone(),
                created: meta.created,
                anonymous: meta.anonymous,
                in_use,
            });
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    pub fn remove_volume(&self, name: &str, force: bool) -> Result<()> {
        let _ = self.get_volume(name)?;
        if !force {
            let users: Vec<String> = self
                .list_containers(true)?
                .into_iter()
                .filter(|c| c.config.mounts.iter().any(|m| m.kind == "volume" && m.source == name))
                .map(|c| c.config.name)
                .collect();
            if !users.is_empty() {
                return Err(Error::other(format!(
                    "o volume {name} está em uso por: {} (pare/remova esses contêineres ou use -f)",
                    users.join(", ")
                )));
            }
        }
        let dir = self.volume_dir(name);
        std::fs::remove_dir_all(&dir).map_err(|e| Error::io(&dir, e))?;
        Ok(())
    }
}
