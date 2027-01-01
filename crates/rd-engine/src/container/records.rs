//! Ler, achar e gravar o que se sabe de cada contêiner.
//!
//! Vários processos mexem ao mesmo tempo (terminal, aplicativo, supervisor),
//! por isso toda mudança passa por `update_record`, que lê e grava com trava.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use fs2::FileExt;
use rd_core::error::{Error, Result};
use rd_core::store::{locked, write_atomic};

use super::{ContainerRecord, Status};
use crate::runtime;
use crate::util::now_rfc3339;
use crate::Engine;

/// Último recurso, sem espaço nenhum: grava por cima, nos pedaços de disco que
/// o arquivo já tem. Uma escrita só, com espaços no fim, para nunca faltar parte.
fn write_over(path: &Path, mut bytes: Vec<u8>) -> std::io::Result<()> {
    const BLOCK: usize = 4096;
    let file = OpenOptions::new().write(true).open(path)?;
    let old = file.metadata()?.len() as usize;
    if bytes.len() > old.div_ceil(BLOCK) * BLOCK {
        return Err(std::io::ErrorKind::StorageFull.into());
    }
    bytes.resize(bytes.len().max(old), b' ');
    let wrote = (&file).write(&bytes)?;
    if wrote == bytes.len() { Ok(()) } else { Err(std::io::ErrorKind::StorageFull.into()) }
}

impl Engine {
    pub fn container_dir(&self, id: &str) -> PathBuf {
        self.store.containers_dir().join(id)
    }

    pub fn container_log_path(&self, id: &str) -> PathBuf {
        self.container_dir(id).join("container.log")
    }

    /// Só o que este contêiner mudou em relação à imagem.
    pub(crate) fn container_changes(&self, id: &str) -> PathBuf {
        let dir = self.container_dir(id);
        let upper = dir.join("upper");
        if upper.is_dir() { upper } else { dir.join("rootfs") }
    }

    /// Trava de nomes, endereços e da lista de contêineres.
    pub(crate) fn containers_lock(&self) -> PathBuf {
        self.store.root().join("containers.lock")
    }

    pub fn read_record(&self, id: &str) -> Result<ContainerRecord> {
        let bytes = fs::read(self.container_dir(id).join("config.json"))
            .map_err(|_| Error::other(format!("contêiner não encontrado: {}", id.get(..12).unwrap_or(id))))?;
        serde_json::from_slice(&bytes).map_err(|e| Error::Corrupt(format!("dados do contêiner {id}: {e}")))
    }

    pub(crate) fn update_record(&self, id: &str, change: impl FnOnce(&mut ContainerRecord)) -> Result<ContainerRecord> {
        let dir = self.container_dir(id);
        locked(&dir.join("config.lock"), || {
            let mut rec = self.read_record(id)?;
            change(&mut rec);
            let (path, bytes) = (dir.join("config.json"), serde_json::to_vec_pretty(&rec)?);
            match write_atomic(&path, &bytes) {
                Err(e) if e.is_full() => {
                    let again = if self.store.spend_reserve() { write_atomic(&path, &bytes) } else { Err(e) };
                    again.or_else(|e| write_over(&path, bytes).map_err(|_| e))?;
                }
                other => other?,
            }
            Ok(rec)
        })
    }

    /// Quem cuida de um contêiner segura esta trava até ele acabar. Se o
    /// processo morrer de qualquer jeito, o kernel solta.
    pub(crate) fn own_container(&self, id: &str) -> Result<File> {
        let path = self.container_dir(id).join("supervisor.lock");
        let file = OpenOptions::new().create(true).read(true).write(true).truncate(false).open(&path).map_err(|e| Error::io(&path, e))?;
        // Quem só confere se está vivo segura a trava por um instante.
        let limit = Instant::now() + Duration::from_secs(1);
        while file.try_lock_exclusive().is_err() {
            if Instant::now() > limit {
                return Err(Error::other("este contêiner já está em execução"));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        file.set_len(0).map_err(|e| Error::io(&path, e))?;
        Ok(file)
    }

    pub(super) fn open_owner(&self, id: &str) -> Option<File> {
        File::open(self.container_dir(id).join("supervisor.lock")).ok()
    }

    pub(crate) fn has_owner(&self, id: &str) -> bool {
        self.open_owner(id).is_some_and(|f| FileExt::try_lock_shared(&f).is_err())
    }

    /// Acha por ID, nome ou começo do ID. O de outra equipe não existe.
    pub fn resolve_container(&self, key: &str) -> Result<String> {
        let mut ids = self.container_ids();
        if self.store.reach().is_some() {
            ids.retain(|id| self.read_record(id).is_ok_and(|r| self.sees(&r.config.labels)));
        }
        if ids.iter().any(|id| id == key) {
            return Ok(key.to_string());
        }
        if let Some(id) = ids.iter().find(|id| self.read_record(id).is_ok_and(|r| r.config.name == key)) {
            return Ok(id.clone());
        }
        let mut close = ids.into_iter().filter(|id| key.len() >= 2 && id.starts_with(key));
        match (close.next(), close.next()) {
            (Some(id), None) => Ok(id),
            (Some(_), Some(_)) => Err(Error::other(format!("mais de um contêiner começa com {key}; escreva mais do ID"))),
            _ => Err(Error::other(format!("contêiner não encontrado: {key}"))),
        }
    }

    fn container_ids(&self) -> Vec<String> {
        let found = fs::read_dir(self.store.containers_dir()).into_iter().flatten().flatten();
        found.filter(|e| e.path().join("config.json").is_file()).filter_map(|e| e.file_name().into_string().ok()).collect()
    }

    /// Os mais novos primeiro. Com `all` falso, só os que estão rodando.
    pub fn list_containers(&self, all: bool) -> Result<Vec<ContainerRecord>> {
        let mut list = self.every_container(all)?;
        list.retain(|c| self.sees(&c.config.labels));
        Ok(list)
    }

    /// Os de todas as equipes: nomes, endereços e o que está em uso valem para
    /// o computador inteiro. Não é para mostrar.
    pub fn every_container(&self, all: bool) -> Result<Vec<ContainerRecord>> {
        let records = self.container_ids().into_iter().filter_map(|id| self.read_record(&id).ok());
        let mut list: Vec<_> = records.map(|r| self.checked(r)).filter(|r| all || r.state.status.is_active()).collect();
        list.sort_by(|a, b| b.config.created.cmp(&a.config.created).then_with(|| a.config.name.cmp(&b.config.name)));
        Ok(list)
    }

    /// Os que existem mas não dá para ler, com o motivo.
    pub fn damaged_containers(&self) -> Vec<(String, Error)> {
        self.container_ids().into_iter().filter_map(|id| match self.read_record(&id) {
            Err(e @ Error::Corrupt(_)) => Some((id, e)),
            _ => None,
        }).collect()
    }

    pub fn get_container(&self, key: &str) -> Result<ContainerRecord> {
        Ok(self.checked(self.read_record(&self.resolve_container(key)?)?))
    }

    /// Diz "em execução" mas ninguém cuida dele: o computador desligou, por
    /// exemplo. Corrige o que está gravado.
    fn checked(&self, rec: ContainerRecord) -> ContainerRecord {
        let id = &rec.config.id;
        if !runtime::is_supported() || !rec.state.status.is_active() || self.has_owner(id) {
            return rec;
        }
        let fixed = self.update_record(id, |r| {
            // Pode ter acabado ou religado neste meio tempo.
            if r.state.status.is_active() && !self.has_owner(id) {
                r.state.status = Status::Exited;
                r.state.pid = None;
                r.state.cgroup = None;
                r.state.finished_at = Some(now_rfc3339());
            }
        });
        fixed.unwrap_or(rec)
    }
}
