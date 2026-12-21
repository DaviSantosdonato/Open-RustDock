//! Execução das instruções do Dockerfile (tudo menos `FROM`, que fica no
//! módulo principal porque cria o estágio).
//!
//! Instruções que não geram camada (ENV, ARG, CMD…) entram no histórico como
//! `empty_layer` e mexem no "\"estado encadeado\" do estágio, para que qualquer
//! mudança nelas invalide o cache dos passos seguintes — o mesmo efeito do
//! Dockerfile no cache do BuildKit.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use filetime::FileTime;
use rd_core::error::{Error, Result};
use rd_core::layer::{copy_tree, resolve_in_root};
use rd_core::platform::Platform;
use rd_core::store::random_hex;

use crate::build::dockerfile::{
    expand_vars, parse_arg_def, parse_flags, parse_key_values, split_args_or_json, split_words,
    try_json_array, Instr,
};
use crate::build::fsops::{self, ContextFilter, CopyRequest};
use crate::build::snapshot;
use crate::build::{
    append_history, lookup_stage, run_build_command, set_env_value, sha256_hex, BuildCtx,
    StageState,
};
use crate::engine::PullPolicy;
use crate::util::{clean_container_path, parse_signal};

/// Registra uma instrução sem camada: histórico + encadeamento de estado.
fn finish_empty(stage: &mut StageState, created_by: &str, material: &str) {
    append_history(stage, created_by, true);
    stage.chain_key = sha256_hex(format!("{}:empty:{}", stage.chain_key, material).as_bytes());
}

fn shell_argv(shell: &[String], command: &str) -> Vec<String> {
    let mut argv = shell.to_vec();
    argv.push(command.to_string());
    argv
}

/// `CMD`/`ENTRYPOINT`: forma exec (JSON) ou forma shell (com o SHELL do estágio).
fn parse_cmd_form(args: &str, shell: &[String], line: usize, kw: &str) -> Result<Vec<String>> {
    let t = args.trim();
    if t.is_empty() {
        return Err(Error::other(format!("Dockerfile linha {line}: {kw} sem argumentos")));
    }
    if t.starts_with('[') {
        if let Ok(arr) = serde_json::from_str::<Vec<String>>(t) {
            if arr.is_empty() {
                return Err(Error::other(format!("Dockerfile linha {line}: {kw} com lista vazia")));
            }
            return Ok(arr);
        }
    }
    Ok(shell_argv(shell, t))
}

// ---------------------------------------------------------------------------
// Proteção dos caminhos que o runtime mexe no rootfs durante um RUN
// ---------------------------------------------------------------------------

/// Caminhos que o runtime do `__step` cria/altera no rootfs (alvos de bind
/// mount e pastas de pseudo-sistemas). Precisam voltar ao estado anterior ao
/// RUN para não entrarem na camada gerada.
const GUARD_PATHS: &[&str] = &[
    "proc",
    "dev/null",
    "dev/zero",
    "dev/full",
    "dev/random",
    "dev/urandom",
    "dev/tty",
    "dev/ptmx",
    "dev/pts",
    "dev/shm",
    "etc/resolv.conf",
    "etc/hosts",
];

/// Pastas pai cujo mtime/ctime é afetado pela criação/remoção dos alvos acima.
const GUARD_PARENTS: &[&str] = &["dev", "etc"];

struct ParentTime {
    atime: FileTime,
    mtime: FileTime,
}

struct RuntimeGuard {
    rootfs: PathBuf,
    backup: PathBuf,
    /// Estado anterior de cada caminho vigiado (`None` = não existia).
    entries: Vec<(&'static str, Option<snapshot::EntryMeta>)>,
    parents: Vec<(&'static str, Option<ParentTime>)>,
    active: bool,
}

fn remove_any(path: &Path) {
    if let Ok(m) = fs::symlink_metadata(path) {
        if m.is_dir() && !m.file_type().is_symlink() {
            fsops::set_mode(path, 0o700);
            let _ = fs::remove_dir_all(path);
        } else {
            let _ = fs::remove_file(path);
        }
    }
}

impl RuntimeGuard {
    fn capture(rootfs: &Path, backup: &Path) -> Result<Self> {
        let _ = fs::remove_dir_all(backup);
        fs::create_dir_all(backup).map_err(|e| Error::io(backup, e))?;
        let mut entries = Vec::new();
        for (i, rel) in GUARD_PATHS.iter().enumerate() {
            let p = rootfs.join(rel);
            let prev = fs::symlink_metadata(&p)
                .ok()
                .and_then(|m| snapshot::meta_from(&p, &m));
            if prev.is_some() {
                copy_tree(&p, &backup.join(format!("e{i}")))?;
            }
            entries.push((*rel, prev));
        }
        let mut parents = Vec::new();
        for rel in GUARD_PARENTS {
            let p = rootfs.join(rel);
            let rec = fs::symlink_metadata(&p)
                .ok()
                .filter(|m| m.is_dir() && !m.file_type().is_symlink())
                .map(|m| ParentTime {
                    atime: m.accessed().map(FileTime::from_system_time).unwrap_or_else(|_| FileTime::zero()),
                    mtime: m.modified().map(FileTime::from_system_time).unwrap_or_else(|_| FileTime::zero()),
                });
            parents.push((*rel, rec));
        }
        Ok(RuntimeGuard {
            rootfs: rootfs.to_path_buf(),
            backup: backup.to_path_buf(),
            entries,
            parents,
            active: true,
        })
    }

    #[allow(deprecated)]
    fn restore(&mut self) {
        if !self.active {
            return;
        }
        self.active = false;
        // Caminhos que o runtime mexeu (ou que sumiram): voltam ao estado anterior.
        let mut restored: Vec<&'static str> = Vec::new();
        for (i, (rel, prev)) in self.entries.iter().enumerate() {
            let p = self.rootfs.join(rel);
            let cur = fs::symlink_metadata(&p)
                .ok()
                .and_then(|m| snapshot::meta_from(&p, &m));
            if cur == *prev {
                continue;
            }
            remove_any(&p);
            if prev.is_some() {
                let _ = copy_tree(&self.backup.join(format!("e{i}")), &p);
            }
            restored.push(rel);
        }
        for (rel, rec) in &self.parents {
            if !restored.iter().any(|r| r.starts_with(&format!("{rel}/"))) {
                continue;
            }
            let p = self.rootfs.join(rel);
            match rec {
                Some(t) => {
                    if p.is_dir() {
                        let _ = filetime::set_file_times(&p, t.atime, t.mtime);
                    }
                }
                None => {
                    let _ = fs::remove_dir(&p);
                }
            }
        }
        let _ = fs::remove_dir_all(&self.backup);
    }
}

impl Drop for RuntimeGuard {
    fn drop(&mut self) {
        self.restore();
    }
}

// ---------------------------------------------------------------------------
// Copiar / adicionar
// ---------------------------------------------------------------------------

fn handle_copy_add(
    ctx: &mut BuildCtx,
    stage: &mut StageState,
    ins: &Instr,
    target_platform: &Platform,
    stages: &[StageState],
) -> Result<bool> {
    let is_add = ins.kw == "ADD";
    let (flags, rest) = parse_flags(&ins.args, &["from", "chown", "chmod", "link", "keep-git-dir"])
        .map_err(|e| Error::other(format!("Dockerfile linha {}: {}: {e}", ins.line, ins.kw)))?;
    let (mut words, _json) = split_args_or_json(&rest)
        .map_err(|e| Error::other(format!("Dockerfile linha {}: {}: {e}", ins.line, ins.kw)))?;
    if words.len() < 2 {
        return Err(Error::other(format!(
            "Dockerfile linha {}: {} precisa de pelo menos uma origem e um destino",
            ins.line, ins.kw
        )));
    }

    // Expansão de variáveis em cada palavra (origens e destino).
    let expanded: Vec<String> = {
        let lk = lookup_stage(stage);
        words.iter().map(|w| expand_vars(w, &lk)).collect()
    };
    let dest = expanded.last().cloned().unwrap_or_default();
    let srcs: Vec<String> = expanded[..expanded.len() - 1].to_vec();
    words.clear();

    let expand_flag = |stage: &StageState, key: &str| -> Option<String> {
        flags.get(key).map(|raw| {
            let lk = lookup_stage(stage);
            expand_vars(raw, &lk)
        })
    };
    let chown = expand_flag(stage, "chown");
    let chmod = expand_flag(stage, "chmod");
    let from_raw = expand_flag(stage, "from");

    if is_add && from_raw.is_none() {
        for s in &srcs {
            let low = s.to_ascii_lowercase();
            if low.starts_with("http://") || low.starts_with("https://") || low.starts_with("git://") {
                return Err(Error::other(format!(
                    "Dockerfile linha {}: ADD de URL/Git não é suportado ('{s}'); baixe com RUN ou copie um arquivo local",
                    ins.line
                )));
            }
        }
    }

    // Origem: contexto do build ou rootfs de outro estágio/imagem.
    let from_stage_or_image = from_raw.clone().filter(|f| !f.trim().is_empty());
    let mut filter_rc = None;
    let src_root: PathBuf = match &from_stage_or_image {
        Some(from) => {
            let f = from.trim();
            let hit = stages
                .iter()
                .find(|s| {
                    s.name
                        .as_deref()
                        .map(|n| n.eq_ignore_ascii_case(f))
                        .unwrap_or(false)
                })
                .or_else(|| f.parse::<usize>().ok().and_then(|i| stages.get(i)));
            match hit {
                Some(s) => s.rootfs.clone(),
                None => {
                    let policy = if ctx.opts.pull { PullPolicy::Always } else { PullPolicy::Missing };
                    let plat_s = target_platform.to_string();
                    let resolved = ctx
                        .engine
                        .ensure_image(f, Some(&plat_s), policy, None)
                        .map_err(|e| {
                            Error::other(format!(
                                "Dockerfile linha {}: {} --from={f}: {e}",
                                ins.line, ins.kw
                            ))
                        })?;
                    resolved.rootfs.clone()
                }
            }
        }
        None => {
            filter_rc = Some(ctx.filter.clone());
            ctx.context.clone()
        }
    };
    let from_context = filter_rc.is_some();
    let filter: Option<&ContextFilter> = filter_rc.as_deref();
    let source_owner = !from_context;
    let workdir = stage.workdir();

    let plan = fsops::plan_copy(&CopyRequest {
        src_root: &src_root,
        rootfs: &stage.rootfs,
        filter,
        srcs: &srcs,
        dest_raw: &dest,
        workdir: &workdir,
        extract_archives: is_add && from_context,
        chown: chown.as_deref(),
        chmod: chmod.as_deref(),
        source_owner,
    })
    .map_err(|e| Error::other(format!("Dockerfile linha {}: {}", ins.line, e)))?;

    let fp = plan.fingerprint()?;
    let material = format!(
        "{} from={:?} srcs={:?} dest_raw={:?} dest_abs={} dest_is_dir={} workdir={:?} chown={:?} chmod={:?} extract={} source_owner={} fp={}",
        ins.kw, from_raw, srcs, dest, plan.dest_abs, plan.dest_is_dir, workdir, chown, chmod,
        plan.extract_archives, source_owner, fp
    );
    let cached = ctx.copy_step(stage, &plan, &material, &ins.raw)?;
    Ok(cached)
}

// ---------------------------------------------------------------------------
// Entrada
// ---------------------------------------------------------------------------

/// Executa uma instrução que não é `FROM`. Devolve `true` quando o passo veio
/// do cache de build.
pub(crate) fn handle(
    ctx: &mut BuildCtx,
    stage: &mut StageState,
    ins: &Instr,
    global_args: &BTreeMap<String, String>,
    consumed: &mut BTreeSet<String>,
    target_platform: &Platform,
    stages: &[StageState],
) -> Result<bool> {
    match ins.kw.as_str() {
        "ARG" => {
            let (name, default) = parse_arg_def(&ins.args, ins.line)?;
            let value = if let Some(v) = ctx.opts.build_args.get(&name) {
                consumed.insert(name.clone());
                Some(v.clone())
            } else if let Some(d) = default {
                let expanded = {
                    let lk = lookup_stage(stage);
                    expand_vars(&d, &lk)
                };
                Some(expanded)
            } else {
                global_args.get(&name).cloned()
            };
            match value {
                Some(v) => {
                    stage.args.insert(name.clone(), v.clone());
                    finish_empty(stage, &ins.raw, &format!("ARG {name}={v}"));
                }
                None => {
                    stage.args.remove(&name);
                    finish_empty(stage, &ins.raw, &format!("ARG {name}"));
                }
            }
            Ok(false)
        }

        "ENV" => {
            let pairs = parse_key_values(&ins.args, ins.line, "ENV")?;
            let expanded: Vec<(String, String)> = {
                let lk = lookup_stage(stage);
                pairs
                    .iter()
                    .map(|(k, v)| (k.clone(), expand_vars(v, &lk)))
                    .collect()
            };
            for (k, v) in &expanded {
                if k.is_empty() || k.contains('=') {
                    return Err(Error::other(format!(
                        "Dockerfile linha {}: nome de variável inválido em ENV: '{k}'",
                        ins.line
                    )));
                }
                set_env_value(&mut stage.config.config, k, v);
            }
            finish_empty(stage, &ins.raw, &format!("ENV {expanded:?}"));
            Ok(false)
        }

        "LABEL" => {
            let pairs = parse_key_values(&ins.args, ins.line, "LABEL")?;
            let expanded: Vec<(String, String)> = {
                let lk = lookup_stage(stage);
                pairs
                    .iter()
                    .map(|(k, v)| (k.clone(), expand_vars(v, &lk)))
                    .collect()
            };
            {
                let labels = stage.config.config.labels.get_or_insert_with(BTreeMap::new);
                for (k, v) in &expanded {
                    labels.insert(k.clone(), v.clone());
                }
            }
            finish_empty(stage, &ins.raw, &format!("LABEL {expanded:?}"));
            Ok(false)
        }

        "WORKDIR" => {
            let target = {
                let lk = lookup_stage(stage);
                expand_vars(&ins.args, &lk)
            };
            let target = target.trim();
            if target.is_empty() {
                return Err(Error::other(format!(
                    "Dockerfile linha {}: WORKDIR sem caminho",
                    ins.line
                )));
            }
            let joined = if target.starts_with('/') {
                target.to_string()
            } else {
                format!("{}/{}", stage.workdir(), target)
            };
            let abs = clean_container_path(&joined).ok_or_else(|| {
                Error::other(format!("Dockerfile linha {}: WORKDIR inválido: {target}", ins.line))
            })?;
            let rel = abs.trim_start_matches('/').to_string();
            let exists = rel.is_empty()
                || match resolve_in_root(&stage.rootfs, Path::new(&rel), true) {
                    Ok(host) => matches!(
                        fs::symlink_metadata(&host),
                        Ok(m) if m.is_dir() && !m.file_type().is_symlink()
                    ),
                    Err(_) => false,
                };
            let material = format!("WORKDIR {abs}");
            if exists {
                stage.config.config.working_dir = Some(abs);
                finish_empty(stage, &ins.raw, &format!("{material} existe"));
                Ok(false)
            } else {
                let root = stage.rootfs.clone();
                let cached = ctx.metadata_step(stage, &material, &ins.raw, move |_st| {
                    let dir = root.join(&rel);
                    fs::create_dir_all(&dir).map_err(|e| Error::io(&dir, e))?;
                    fsops::set_mode(&dir, 0o755);
                    Ok(())
                })?;
                stage.config.config.working_dir = Some(abs);
                Ok(cached)
            }
        }

        "RUN" => {
            let (_flags, rest) = parse_flags(&ins.args, &[]).map_err(|e| {
                Error::other(format!("Dockerfile linha {}: RUN: {e}", ins.line))
            })?;
            let rest = rest.trim();
            if rest.is_empty() {
                return Err(Error::other(format!(
                    "Dockerfile linha {}: RUN sem comando",
                    ins.line
                )));
            }
            let argv: Vec<String> = if rest.starts_with('[') {
                match try_json_array(rest) {
                    Some(arr) if !arr.is_empty() => arr,
                    Some(_) => {
                        return Err(Error::other(format!(
                            "Dockerfile linha {}: RUN com lista JSON vazia",
                            ins.line
                        )))
                    }
                    None => shell_argv(&stage.shell, rest),
                }
            } else {
                shell_argv(&stage.shell, rest)
            };
            let material = format!(
                "RUN argv={argv:?} workdir={} user={:?} shell={:?}",
                stage.workdir(),
                stage.config.user(),
                stage.shell
            );
            let backup = ctx.work.join(format!("rt-{}", random_hex(6)));
            let args_env = stage.args.clone();
            let raw = ins.raw.clone();
            let line = ins.line;
            let cached = ctx.metadata_step(stage, &material, &ins.raw, move |st| {
                let mut guard = RuntimeGuard::capture(&st.rootfs, &backup)?;
                let code_res = run_build_command(st, argv, &args_env);
                guard.restore();
                let code = code_res?;
                if code != 0 {
                    return Err(Error::other(format!(
                        "Dockerfile linha {line}: RUN falhou com código {code}: {raw}"
                    )));
                }
                Ok(())
            })?;
            Ok(cached)
        }

        "COPY" | "ADD" => handle_copy_add(ctx, stage, ins, target_platform, stages),

        "CMD" | "ENTRYPOINT" => {
            let argv = parse_cmd_form(&ins.args, &stage.shell, ins.line, &ins.kw)?;
            if ins.kw == "CMD" {
                stage.config.config.cmd = Some(argv.clone());
            } else {
                stage.config.config.entrypoint = Some(argv.clone());
                // Como no Docker: definir ENTRYPOINT zera o CMD herdado.
                stage.config.config.cmd = None;
            }
            finish_empty(stage, &ins.raw, &format!("{} {argv:?}", ins.kw));
            Ok(false)
        }

        "EXPOSE" => {
            let expanded: Vec<String> = {
                let lk = lookup_stage(stage);
                let words = split_words(&ins.args)?;
                words.iter().map(|w| expand_vars(w, &lk)).collect()
            };
            let mut ports = Vec::new();
            for w in &expanded {
                for p in w.split_whitespace() {
                    let (port, proto) = match p.split_once('/') {
                        Some((a, b)) => (a, b.to_ascii_lowercase()),
                        None => (p, "tcp".to_string()),
                    };
                    if !matches!(proto.as_str(), "tcp" | "udp" | "sctp") {
                        return Err(Error::other(format!(
                            "Dockerfile linha {}: EXPOSE com protocolo desconhecido: '{p}'",
                            ins.line
                        )));
                    }
                    if port.is_empty()
                        || !port.chars().all(|c| c.is_ascii_digit() || c == '-')
                        || port.starts_with('-')
                        || port.ends_with('-')
                    {
                        return Err(Error::other(format!(
                            "Dockerfile linha {}: EXPOSE inválido: '{p}'",
                            ins.line
                        )));
                    }
                    ports.push(format!("{port}/{proto}"));
                }
            }
            if ports.is_empty() {
                return Err(Error::other(format!(
                    "Dockerfile linha {}: EXPOSE sem portas",
                    ins.line
                )));
            }
            {
                let map = stage
                    .config
                    .config
                    .exposed_ports
                    .get_or_insert_with(BTreeMap::new);
                for p in &ports {
                    map.insert(p.clone(), serde_json::json!({}));
                }
            }
            finish_empty(stage, &ins.raw, &format!("EXPOSE {ports:?}"));
            Ok(false)
        }

        "USER" => {
            let v = {
                let lk = lookup_stage(stage);
                expand_vars(&ins.args, &lk)
            };
            let v = v.trim();
            if v.is_empty() {
                return Err(Error::other(format!(
                    "Dockerfile linha {}: USER sem valor",
                    ins.line
                )));
            }
            stage.config.config.user = Some(v.to_string());
            finish_empty(stage, &ins.raw, &format!("USER {v}"));
            Ok(false)
        }

        "VOLUME" => {
            let (words, _json) = split_args_or_json(&ins.args)?;
            if words.is_empty() {
                return Err(Error::other(format!(
                    "Dockerfile linha {}: VOLUME sem caminhos",
                    ins.line
                )));
            }
            let expanded: Vec<String> = {
                let lk = lookup_stage(stage);
                words.iter().map(|w| expand_vars(w, &lk)).collect()
            };
            let mut paths = Vec::new();
            {
                let map = stage.config.config.volumes.get_or_insert_with(BTreeMap::new);
                for v in &expanded {
                    let abs = clean_container_path(v).ok_or_else(|| {
                        Error::other(format!(
                            "Dockerfile linha {}: VOLUME precisa de caminho absoluto: '{v}'",
                            ins.line
                        ))
                    })?;
                    map.insert(abs.clone(), serde_json::json!({}));
                    paths.push(abs);
                }
            }
            finish_empty(stage, &ins.raw, &format!("VOLUME {paths:?}"));
            Ok(false)
        }

        "SHELL" => {
            let arr = try_json_array(&ins.args).ok_or_else(|| {
                Error::other(format!(
                    "Dockerfile linha {}: SHELL precisa do formato JSON, ex.: SHELL [\"/bin/bash\", \"-c\"]",
                    ins.line
                ))
            })?;
            if arr.is_empty() {
                return Err(Error::other(format!(
                    "Dockerfile linha {}: SHELL com lista vazia",
                    ins.line
                )));
            }
            let expanded: Vec<String> = {
                let lk = lookup_stage(stage);
                arr.iter().map(|w| expand_vars(w, &lk)).collect()
            };
            stage.shell = expanded.clone();
            stage.config.config.shell = Some(expanded.clone());
            finish_empty(stage, &ins.raw, &format!("SHELL {expanded:?}"));
            Ok(false)
        }

        "STOPSIGNAL" => {
            let v = {
                let lk = lookup_stage(stage);
                expand_vars(&ins.args, &lk)
            };
            let v = v.trim();
            if parse_signal(v).is_none() {
                return Err(Error::other(format!(
                    "Dockerfile linha {}: STOPSIGNAL inválido: '{v}'",
                    ins.line
                )));
            }
            stage.config.config.stop_signal = Some(v.to_string());
            finish_empty(stage, &ins.raw, &format!("STOPSIGNAL {v}"));
            Ok(false)
        }

        "MAINTAINER" => {
            let v = {
                let lk = lookup_stage(stage);
                expand_vars(&ins.args, &lk)
            };
            let v = v.trim();
            if v.is_empty() {
                return Err(Error::other(format!(
                    "Dockerfile linha {}: MAINTAINER sem valor",
                    ins.line
                )));
            }
            stage.config.author = Some(v.to_string());
            finish_empty(stage, &ins.raw, &format!("MAINTAINER {v}"));
            Ok(false)
        }

        "HEALTHCHECK" => {
            ctx.warn(format!(
                "Dockerfile linha {}: HEALTHCHECK ignorado (ainda não suportado pelo RustDock)",
                ins.line
            ));
            Ok(false)
        }

        "ONBUILD" => {
            ctx.warn(format!(
                "Dockerfile linha {}: ONBUILD ignorado (ainda não suportado pelo RustDock)",
                ins.line
            ));
            Ok(false)
        }

        "FROM" => Err(Error::other(format!(
            "Dockerfile linha {}: FROM fora de posição",
            ins.line
        ))),

        other => Err(Error::other(format!(
            "Dockerfile linha {}: instrução desconhecida ou não suportada: '{other}'",
            ins.line
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cmd_forms() {
        let sh = vec!["/bin/sh".to_string(), "-c".to_string()];
        assert_eq!(
            parse_cmd_form("[\"eco\", \"oi\"]", &sh, 1, "CMD").unwrap(),
            vec!["eco", "oi"]
        );
        assert_eq!(
            parse_cmd_form("eco oi", &sh, 1, "CMD").unwrap(),
            vec!["/bin/sh", "-c", "eco oi"]
        );
        assert!(parse_cmd_form("   ", &sh, 1, "CMD").is_err());
        assert!(parse_cmd_form("[]", &sh, 1, "CMD").is_err());
    }

    #[test]
    fn guard_restores_runtime_artifacts() {
        let d = std::env::temp_dir().join(format!("rd-guard-{}", random_hex(6)));
        let root = d.join("root");
        let backup = d.join("backup");
        fs::create_dir_all(root.join("etc")).unwrap();
        fs::write(root.join("etc/hosts"), b"hosts original\n").unwrap();
        #[cfg(unix)]
        {
            let _ = std::os::unix::fs::symlink("/run/resolv.conf", root.join("etc/resolv.conf"));
        }
        let before = crate::build::snapshot::snapshot_tree(&root).unwrap();
        {
            let mut g = RuntimeGuard::capture(&root, &backup).unwrap();
            // simula o que o runtime faz: mexe em /etc (link vira arquivo
            // vazio), cria /proc e /dev/pts e /dev/null
            let _ = fs::remove_file(root.join("etc/resolv.conf"));
            fs::write(root.join("etc/resolv.conf"), b"").unwrap();
            fs::create_dir_all(root.join("dev/pts")).unwrap();
            fs::create_dir_all(root.join("proc")).unwrap();
            fs::write(root.join("dev/null"), b"").unwrap();
            fs::write(root.join("etc/novo-arquivo"), b"do RUN").unwrap();
            g.restore();
        }
        assert_eq!(fs::read(root.join("etc/hosts")).unwrap(), b"hosts original\n");
        assert!(!root.join("proc").exists());
        assert!(!root.join("dev").exists());
        // o que o RUN criou de verdade em /etc continua lá
        assert_eq!(fs::read(root.join("etc/novo-arquivo")).unwrap(), b"do RUN");
        #[cfg(unix)]
        assert_eq!(
            fs::read_link(root.join("etc/resolv.conf")).unwrap(),
            PathBuf::from("/run/resolv.conf")
        );
        let after = crate::build::snapshot::snapshot_tree(&root).unwrap();
        // /etc continua equivalente (modo, dono e mtime restaurados; só o ctime
        // muda) e a pasta /etc em si não precisa entrar na camada.
        assert!(!snapshot::entry_changed(before.get("etc").unwrap(), after.get("etc").unwrap()));
        for (k, v) in &before {
            if k == "etc" {
                continue;
            }
            let now = after.get(k).unwrap_or_else(|| panic!("entrada {k} sumiu"));
            assert!(!snapshot::entry_changed(v, now), "entrada {k} deveria estar igual");
        }
        assert_eq!(after.keys().filter(|k| !before.contains_key(*k)).collect::<Vec<_>>(), vec!["etc/novo-arquivo"]);
        let _ = fs::remove_dir_all(&d);
    }
}
