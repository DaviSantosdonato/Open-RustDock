//! Criar um contêiner a partir de uma imagem que já está no computador.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use rd_core::error::{Error, Result};
use rd_core::layer::{copy_tree, resolve_in_root};
use rd_core::store::{locked, random_hex, random_id, write_atomic};

use super::{valid_restart, ContainerConfig, ContainerRecord, ContainerState, CreateOptions, MountSpec};
use crate::network::Network;
use crate::runtime;
use crate::util::{clean_container_path, now_rfc3339, valid_name};
use crate::Engine;

const ADJECTIVES: &[&str] = &[
    "calmo", "veloz", "sereno", "firme", "claro", "leve", "bravo", "nobre", "fiel", "vivo",
    "astro", "nuvem", "brisa", "farol", "lume", "norte", "eco", "prisma", "cedro", "cais",
    "porto", "ferro", "cobre", "linho", "verso", "cristal", "solar", "lunar", "boreal", "aurora",
];

const HEROES: &[&str] = &[
    "turing", "curie", "lovelace", "hopper", "ritchie", "torvalds", "margulis", "knuth",
    "dijkstra", "lamport", "berners", "cerf", "kahn", "codd", "backus", "mccarthy",
    "santosdumont", "maua", "nise", "barbosa", "sagan", "cousteau", "darwin", "galileu",
    "newton", "euler", "gauss", "noether", "tesla", "faraday",
];

/// Variáveis de ambiente na ordem em que apareceram; repetir troca o valor.
#[derive(Default)]
pub(super) struct Env(Vec<(String, String)>);

impl Env {
    /// `CHAVE=valor`, ou só `CHAVE` para usar o valor deste computador.
    pub(super) fn set(&mut self, entry: &str) {
        let (key, value) = match entry.split_once('=') {
            Some((k, v)) => (k, v.to_string()),
            None => match std::env::var(entry) {
                Ok(v) => (entry, v),
                Err(_) => return,
            },
        };
        match self.0.iter_mut().find(|(k, _)| k == key) {
            Some((_, old)) => *old = value,
            None => self.0.push((key.to_string(), value)),
        }
    }

    pub(super) fn set_all<S: AsRef<str>>(&mut self, entries: impl IntoIterator<Item = S>) {
        entries.into_iter().for_each(|e| self.set(e.as_ref()));
    }

    pub(super) fn read_file(&mut self, path: &Path) -> Result<()> {
        let text = fs::read_to_string(path).map_err(|e| Error::io(path, e))?;
        self.set_all(text.lines().map(str::trim_start).filter(|l| !l.is_empty() && !l.starts_with('#')));
        Ok(())
    }

    pub(super) fn into_map(self) -> BTreeMap<String, String> {
        self.0.into_iter().collect()
    }

    fn into_list(self) -> Vec<String> {
        self.0.into_iter().map(|(k, v)| format!("{k}={v}")).collect()
    }
}

impl Engine {
    /// Cria sem ligar.
    pub fn create_container(&self, opts: CreateOptions) -> Result<ContainerRecord> {
        let img = &opts.image_config;
        let (argv, entrypoint_len) = command(&opts)?;
        let mut env = Env::default();
        env.set("PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin");
        env.set_all(img.env());
        for file in &opts.env_files {
            env.read_file(file)?;
        }
        env.set_all(&opts.env);

        let workdir = opts.workdir.clone().unwrap_or_else(|| img.working_dir());
        let workdir = clean_container_path(&workdir)
            .ok_or_else(|| Error::other(format!("a pasta de trabalho precisa começar com /: {workdir}")))?;
        let restart = opts.restart.clone().unwrap_or_else(|| "no".into());
        if !valid_restart(&restart) {
            return Err(Error::other(format!(
                "política de reinício inválida: {restart} (use no, on-failure[:N], always ou unless-stopped)"
            )));
        }
        if let Some(name) = opts.name.as_ref().filter(|n| !valid_name(n)) {
            return Err(Error::other(format!(
                "nome de contêiner inválido: {name} (use letras, números, _ . - e comece por letra ou número)"
            )));
        }
        let network = self.get_network(opts.network.as_deref().unwrap_or("bridge"))?;
        let mut joined = vec![network.clone()];
        for extra in &opts.extra_networks {
            joined.push(self.get_network(extra)?);
            if !joined.iter().all(Network::is_bridged) {
                return Err(Error::other(format!("as redes {} e {extra} não funcionam juntas", network.name)));
            }
        }
        for (name, fixed) in opts.fixed.iter().filter(|(_, f)| !f.is_empty()) {
            let net = joined.iter().find(|n| n.name == *name).ok_or_else(|| Error::other(format!("o contêiner não está na rede {name}")))?;
            net.check(fixed)?;
        }
        opts.extra.check(network.kind == "host")?;
        let mut extra = super::Extra { entrypoint_len, ..opts.extra.clone() };
        for mode in [&mut extra.pid_mode, &mut extra.ipc_mode] {
            if let Some(owner) = super::Extra::shares_with(mode) {
                *mode = Some(format!("container:{}", self.resolve_container(owner)?));
            }
        }
        let healthcheck = opts.healthcheck.over(img.config.healthcheck.as_ref());
        let mut warnings = Vec::new();
        if !network.is_bridged() && !opts.ports.is_empty() {
            warnings.push(format!("as portas publicadas não valem na rede {}", network.name));
        } else if joined.iter().all(|n| n.internal) && !opts.ports.is_empty() {
            warnings.push(format!("a rede {} é interna: as portas publicadas não valem", network.name));
        }
        let image = self.store.rootfs_dir().join(&opts.image_id);
        if !image.is_dir() {
            return Err(Error::other(format!("a imagem {} não está pronta no computador; baixe de novo", opts.image_ref_display)));
        }

        let mut mounts = opts.mounts.clone();
        for declared in img.config.volumes.iter().flat_map(|v| v.keys()).filter_map(|p| clean_container_path(p)) {
            if !mounts.iter().any(|m| m.target == declared) {
                let volume = self.ensure_volume(None, true)?;
                mounts.push(MountSpec { kind: "volume".into(), source: volume.name, target: declared, read_only: false });
            }
        }
        for m in mounts.iter().filter(|m| m.kind == "volume") {
            fill_volume(&image, &m.target, &self.volume_data_dir(&m.source))?;
        }

        if self.store.reach().is_some() {
            mounts.iter().filter(|m| m.kind == "volume").try_for_each(|m| self.get_volume(&m.source).map(drop))?;
        }

        let mut secrets: Vec<crate::secret::SecretUse> = Vec::new();
        for wanted in &opts.extra.secrets {
            if secrets.iter().any(|s| s.target == wanted.target) || mounts.iter().any(|m| m.target == wanted.target) {
                return Err(Error::other(format!("o destino {} está montado mais de uma vez", wanted.target)));
            }
            secrets.push(crate::secret::SecretUse { id: self.get_secret(&wanted.name)?.id, ..wanted.clone() });
        }
        extra.secrets = secrets;

        let id = random_id();
        let mut labels = img.config.labels.clone().unwrap_or_default();
        // Uma imagem não escolhe de quem é o contêiner.
        labels.remove(crate::TEAM);
        labels.extend(opts.labels.clone());
        self.sign(&mut labels);
        let config = ContainerConfig {
            name: String::new(),
            image_ref: opts.image_ref_display,
            image_id: opts.image_id,
            image_manifest: opts.image_manifest.encoded(),
            created: now_rfc3339(),
            argv,
            env: env.into_list(),
            workdir,
            user: opts.user.or_else(|| img.user()),
            hostname: opts.hostname.unwrap_or_else(|| id[..12].to_string()),
            tty: opts.tty,
            open_stdin: opts.open_stdin,
            mounts,
            ports: opts.ports,
            network: network.name,
            extra_networks: joined.into_iter().skip(1).map(|n| n.name).collect(),
            aliases: opts.aliases,
            fixed: opts.fixed.into_iter().filter(|(_, f)| !f.is_empty()).collect(),
            extra_hosts: opts.extra_hosts,
            healthcheck,
            labels,
            memory: opts.memory,
            cpus: opts.cpus,
            pids_limit: opts.pids_limit,
            restart,
            auto_remove: opts.auto_remove,
            stop_signal: opts.stop_signal.or_else(|| img.config.stop_signal.clone()).unwrap_or_else(|| "SIGTERM".into()),
            stop_timeout: opts.stop_timeout.unwrap_or(10),
            platform: opts.platform,
            extra,
            id,
        };
        let mut record = ContainerRecord { config, state: ContainerState { warnings, ..Default::default() } };

        // Monta tudo ao lado e só aparece pronto, de uma vez.
        let draft = self.store.temp_path("create");
        let made = self.fill_container(&draft, &image).and_then(|()| {
            locked(&self.containers_lock(), || {
                record.config.name = self.pick_name(opts.name.as_deref())?;
                write_atomic(&draft.join("config.json"), &serde_json::to_vec_pretty(&record)?)?;
                let home = self.container_dir(&record.config.id);
                fs::rename(&draft, &home).map_err(|e| Error::io(&home, e))
            })
        });
        if let Err(e) = made {
            let _ = fs::remove_dir_all(&draft);
            return Err(e);
        }
        self.container_event(&record, "create", &[]);
        Ok(record)
    }

    /// Os arquivos do contêiner: só uma camada vazia por cima da imagem, ou uma
    /// cópia dela quando o disco não aceita camadas.
    fn fill_container(&self, dir: &Path, image: &Path) -> Result<()> {
        let make = |path: &Path| fs::create_dir_all(path).map_err(|e| Error::io(path, e));
        make(dir)?;
        if !runtime::overlay_works(&self.store.tmp_dir()) {
            return copy_tree(image, &dir.join("rootfs"));
        }
        for name in ["upper", "work", "rootfs"] {
            make(&dir.join(name))?;
        }
        // A raiz que o contêiner vê tem as permissões desta pasta.
        let upper = dir.join("upper");
        let like = fs::metadata(image).map_err(|e| Error::io(image, e))?.permissions();
        fs::set_permissions(&upper, like).map_err(|e| Error::io(&upper, e))
    }

    /// O nome é um só no computador inteiro, mesmo entre equipes.
    pub(super) fn free_name(&self, name: &str) -> Result<()> {
        match self.every_container(true)?.iter().find(|c| c.config.name == name) {
            Some(c) if self.sees(&c.config.labels) => Err(Error::other(format!("já existe um contêiner chamado {name}"))),
            Some(_) => Err(Error::other(format!("o nome {name} já existe fora da sua equipe; escolha outro"))),
            None => Ok(()),
        }
    }

    fn pick_name(&self, wanted: Option<&str>) -> Result<String> {
        let used: Vec<String> = self.every_container(true)?.into_iter().map(|c| c.config.name).collect();
        if let Some(name) = wanted {
            self.free_name(name)?;
            return Ok(name.to_string());
        }
        let any = |list: &[&'static str]| list[rand::random::<usize>() % list.len()];
        let free = (0..50).map(|_| format!("{}_{}", any(ADJECTIVES), any(HEROES))).find(|n| !used.contains(n));
        Ok(free.unwrap_or_else(|| format!("rustdock_{}", random_hex(4))))
    }
}

/// Entrypoint e comando, da imagem ou de quem chamou. Trocar o entrypoint
/// descarta o comando da imagem, que era feito para o outro.
fn command(opts: &CreateOptions) -> Result<(Vec<String>, usize)> {
    let img = &opts.image_config;
    let mut argv = opts.entrypoint.clone().unwrap_or_else(|| img.entrypoint());
    let entrypoint_len = argv.len();
    if !opts.command.is_empty() {
        argv.extend(opts.command.iter().cloned());
    } else if opts.entrypoint.is_none() {
        argv.extend(img.cmd());
    }
    if argv.is_empty() {
        return Err(Error::other("a imagem não diz o que rodar; escreva um comando depois do nome dela"));
    }
    Ok((argv, entrypoint_len))
}

/// Um volume novo começa com o que a imagem já tem naquela pasta, com os
/// mesmos donos. Bancos de dados dependem disso para poder gravar.
fn fill_volume(image: &Path, target: &str, data: &Path) -> Result<()> {
    let empty = fs::read_dir(data).map(|mut d| d.next().is_none()).unwrap_or(false);
    let source = resolve_in_root(image, Path::new(target), true)?;
    if empty && source.is_dir() {
        copy_tree(&source, data)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_replaces_in_place() {
        let mut env = Env::default();
        env.set_all(["A=1", "B=2", "A=3=4", "RD_NAO_EXISTE"]);
        assert_eq!(env.into_list(), ["A=3=4", "B=2"]);
    }
}
