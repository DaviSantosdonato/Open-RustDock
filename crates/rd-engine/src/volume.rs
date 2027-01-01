//! Volumes: pastas que continuam existindo quando o contêiner sai
//! (`volumes/<nome>/_data`).

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use rd_core::error::{Error, Result};
use rd_core::store::{locked, random_hex, write_atomic};
use serde::{Deserialize, Serialize};

use crate::util::{now_rfc3339, valid_name};
use crate::Engine;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VolumeMeta {
    pub name: String,
    pub created: String,
    /// Criado sozinho, sem nome escolhido: sai junto com o contêiner.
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
    pub labels: BTreeMap<String, String>,
}

impl Engine {
    fn volume_dir(&self, name: &str) -> PathBuf {
        self.store.volumes_dir().join(name)
    }

    pub fn volume_data_dir(&self, name: &str) -> PathBuf {
        self.volume_dir(name).join("_data")
    }

    /// O volume com esse nome, criado se faltar.
    pub fn ensure_volume(&self, name: Option<&str>, anonymous: bool) -> Result<VolumeMeta> {
        self.ensure_labeled_volume(name, anonymous, BTreeMap::new())
    }

    /// As etiquetas só valem para um volume que ainda não existia.
    pub fn ensure_labeled_volume(&self, name: Option<&str>, anonymous: bool, mut labels: BTreeMap<String, String>) -> Result<VolumeMeta> {
        let name = name.map_or_else(|| random_hex(32), str::to_string);
        if !valid_name(&name) {
            return Err(Error::other(format!("nome de volume inválido: {name}")));
        }
        self.sign(&mut labels);
        // Duas equipes pedindo o mesmo nome juntas: só uma fica com ele.
        locked(&self.store.root().join("volumes.lock"), || {
            if let Ok(meta) = self.read_volume(&name) {
                return if self.sees(&meta.labels) { Ok(meta) } else { Err(Error::other(format!("o nome {name} já existe fora da sua equipe; escolha outro para o volume"))) };
            }
            let data = self.volume_data_dir(&name);
            fs::create_dir_all(&data).map_err(|e| Error::io(&data, e))?;
            let meta = VolumeMeta { name, created: now_rfc3339(), anonymous, labels };
            write_atomic(&self.volume_dir(&meta.name).join("volume.json"), &serde_json::to_vec_pretty(&meta)?)?;
            self.volume_event("create", &meta);
            Ok(meta)
        })
    }

    fn volume_event(&self, action: &str, volume: &VolumeMeta) {
        self.event("volume", action, &volume.name, volume.labels.get_key_value(crate::TEAM).map(|(k, v)| (k.clone(), v.clone())).into_iter().collect());
    }

    pub fn get_volume(&self, name: &str) -> Result<VolumeMeta> {
        self.read_volume(name).ok().filter(|v| self.sees(&v.labels)).ok_or_else(|| Error::other(format!("o volume não existe: {name}")))
    }

    fn read_volume(&self, name: &str) -> Result<VolumeMeta> {
        let missing = || Error::other(format!("o volume não existe: {name}"));
        if !valid_name(name) {
            return Err(missing());
        }
        let bytes = fs::read(self.volume_dir(name).join("volume.json")).map_err(|_| missing())?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    /// Nomes dos contêineres que usam o volume.
    fn volume_users(&self, name: &str) -> Result<Vec<String>> {
        let uses = |c: &crate::ContainerRecord| c.config.mounts.iter().any(|m| m.kind == "volume" && m.source == name);
        let shown = |c: crate::ContainerRecord| if self.sees(&c.config.labels) { c.config.name } else { "um contêiner de fora da sua equipe".into() };
        let mut users: Vec<String> = self.every_container(true)?.into_iter().filter(uses).map(shown).collect();
        // O cluster guarda os dados mesmo desligado e sem pod nenhum.
        if let Some(claim) = self.get_volume(name)?.labels.get(crate::KUBE_CLAIM) {
            users.push(format!("Kubernetes ({claim})"));
        }
        Ok(users)
    }

    pub fn list_volumes(&self) -> Result<Vec<Volume>> {
        let containers = self.every_container(true)?;
        let mounts: Vec<_> = containers.iter().flat_map(|c| &c.config.mounts).filter(|m| m.kind == "volume").collect();
        let names = fs::read_dir(self.store.volumes_dir()).into_iter().flatten().flatten().filter_map(|e| e.file_name().into_string().ok());
        let mut out: Vec<Volume> = names
            .filter_map(|name| self.get_volume(&name).ok())
            .map(|meta| {
                let data = self.volume_data_dir(&meta.name);
                Volume {
                    mountpoint: data.display().to_string(),
                    size: self.recent_size(&data),
                    in_use: mounts.iter().filter(|m| m.source == meta.name).count() + usize::from(meta.labels.contains_key(crate::KUBE_CLAIM)),
                    name: meta.name,
                    created: meta.created,
                    anonymous: meta.anonymous,
                    labels: meta.labels,
                }
            })
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    pub fn remove_volume(&self, name: &str, force: bool) -> Result<()> {
        let volume = self.get_volume(name)?;
        let users = if force { Vec::new() } else { self.volume_users(name)? };
        if !users.is_empty() {
            return Err(Error::other(format!("o volume {name} está em uso por: {}", users.join(", "))));
        }
        let gone = self.store.temp_path("volume");
        let dir = self.volume_dir(name);
        fs::rename(&dir, &gone).map_err(|e| Error::io(&dir, e))?;
        self.volume_event("destroy", &volume);
        fs::remove_dir_all(&gone).map_err(|e| Error::io(&gone, e))
    }
}
