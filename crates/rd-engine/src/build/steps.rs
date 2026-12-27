//! As instruções do Dockerfile, menos o `FROM` e o `RUN`.

use std::path::Path;

use rd_core::error::{Error, Result};
use rd_core::git::Repo;
use rd_core::layer::extract_layer;
use rd_core::oci::ImageConfig;
use rd_core::store::random_hex;
use serde_json::{json, Value};
use sha2::{Digest as _, Sha256};

use super::files::{self, Filter, Put, Source};
use super::parse::{Heredoc, Instr, Lexer};
use super::stage::Stage;
use super::remote::clone_repo;
use super::{expand, Builder};
use crate::util::{parse_duration, parse_signal};

impl Builder<'_> {
    /// Devolve `true` se o passo veio do cache.
    pub(super) fn step(&mut self, stage: &mut Stage, ins: &Instr) -> Result<bool> {
        match ins.kw.as_str() {
            "RUN" => return self.run(stage, ins),
            "COPY" | "ADD" => return self.copy(stage, ins),
            "WORKDIR" => return self.workdir(stage, ins),
            "ARG" => self.arg(stage, ins)?,
            "HEALTHCHECK" => stage.config.config.healthcheck = Some(healthcheck(ins)?),
            _ => settings(stage, ins)?,
        }
        stage.note(&ins.text(), true);
        Ok(false)
    }

    fn arg(&mut self, stage: &mut Stage, ins: &Instr) -> Result<()> {
        for (name, default) in definitions(ins, &|n| stage.var(n))? {
            self.used_args.insert(name.clone());
            let value = self.opts.build_args.get(&name).cloned().or(default).or_else(|| self.global_args.get(&name).cloned());
            match value {
                Some(value) => stage.args.insert(name, value),
                None => stage.args.remove(&name),
            };
        }
        Ok(())
    }

    fn workdir(&mut self, stage: &mut Stage, ins: &Instr) -> Result<bool> {
        let dir = files::destination(&expand(stage, ins, &ins.args)?, &stage.config.working_dir()).map_err(|_| ins.fail("falta a pasta"))?;
        let dir = if dir == "/" { dir } else { dir.trim_end_matches('/').to_string() };
        stage.config.config.working_dir = Some(dir.clone());
        let key = self.cache().key(stage, &format!("WORKDIR {dir}"));
        if stage.repeat(&self.cache(), &key, &ins.text()) {
            return Ok(true);
        }
        stage.change(&self.cache(), &[key], &ins.text(), &[], |root| files::make_folders(root, Path::new(&dir), None).map(drop))?;
        Ok(false)
    }

    fn copy(&mut self, stage: &mut Stage, ins: &Instr) -> Result<bool> {
        let is_add = ins.kw == "ADD";
        ins.only_flags(if is_add { &["chown", "chmod", "link", "checksum", "exclude", "keep-git-dir", "unpack"] } else { &["from", "chown", "chmod", "link", "exclude", "parents"] })?;
        let mut words = match ins.json() {
            Some(list) => list.iter().map(|w| expand(stage, ins, w)).collect::<Result<Vec<_>>>()?,
            None => {
                let get = |name: &str| stage.var(name);
                Lexer { escape: ins.escape, get: &get }.words(&ins.args)?
            }
        };
        let (Some(dest), false) = (words.pop(), words.is_empty()) else {
            return Err(ins.fail("precisa de uma origem e de um destino"));
        };
        let dest = files::destination(&dest, &stage.config.working_dir()).map_err(|e| ins.fail(e))?;
        let option = |name: &str| ins.flag(name).map(|v| expand(stage, ins, v)).transpose();
        let (chown, chmod) = (option("chown")?, option("chmod")?);
        let mode = chmod.as_deref().map(files::mode).transpose().map_err(|e| ins.fail(e))?;
        let from = ins.flag("from");
        let except = ins.flags.iter().filter(|(n, _)| n == "exclude").map(|(_, v)| expand(stage, ins, v)).collect::<Result<Vec<_>>>()?;
        let on = |name: &str| ins.flag(name).map(|v| !v.eq_ignore_ascii_case("false"));
        let (parents, unpack) = (on("parents") == Some(true), on("unpack"));
        if on("keep-git-dir") == Some(true) {
            return Err(ins.fail("--keep-git-dir ainda não funciona: vêm só os arquivos, sem o histórico"));
        }
        let mut what = format!("COPY {is_add} {words:?} {dest} {chown:?} {mode:?}");
        if parents || !except.is_empty() || unpack.is_some() {
            what.push_str(&format!(" {parents} {except:?} {unpack:?}"));
        }
        let except = Filter::except(&except)?;
        let by = ins.text();

        // Vindo de outra etapa que não mudou, nem é preciso olhar os arquivos.
        let quick = match from {
            Some(from) => self.origin_state(ins, from)?.map(|state| format!("{what} de {state}")),
            None => None,
        };
        let quick = quick.map(|q| self.cache().key(stage, &q));
        if let Some(key) = &quick {
            if stage.repeat(&self.cache(), key, &by) {
                return Ok(true);
            }
        }

        // Cada origem e se, sendo um .tar, deve ser aberta.
        let mut sources = Vec::new();
        let mut docs = ins.docs.iter();
        for word in &words {
            if let Some(doc) = word.starts_with("<<").then(|| docs.next()).flatten() {
                sources.push((self.written(stage, ins, doc)?, false));
            } else if let Some(repo) = Repo::read(word).filter(|_| is_add) {
                sources.push((self.repo(ins, repo?)?, false));
            } else if is_add && (word.starts_with("http://") || word.starts_with("https://")) {
                sources.push((self.download(ins, word)?, unpack == Some(true)));
            } else {
                let (root, found) = self.find(ins, from, word)?;
                for source in found {
                    let source = if parents { source.with_parents(&root, word)? } else { source };
                    sources.push((source, is_add && unpack != Some(false)));
                }
            }
        }
        sources.retain_mut(|(source, _)| source.without(&except));
        if sources.is_empty() {
            return Err(ins.fail(format!("nenhum arquivo combina com {}", words.join(" "))));
        }

        let mut hash = Sha256::new();
        for (source, _) in &sources {
            source.hash(from.is_some(), &mut hash)?;
        }
        let key = self.cache().key(stage, &format!("{what} {} {}", from.is_some(), hex::encode(hash.finalize())));
        if stage.repeat(&self.cache(), &key, &by) {
            if let Some(quick) = quick {
                self.cache().alias(&quick, &key, &by);
            }
            return Ok(true);
        }

        let unpack = self.new_folder()?;
        let keys: Vec<String> = [key].into_iter().chain(quick).collect();
        stage.change(&self.cache(), &keys, &by, &[], |root| {
            if sources.len() > 1 && !dest.ends_with('/') && !files::is_folder(root, Path::new(&dest))? {
                return Err(ins.fail("com várias origens o destino precisa terminar com /"));
            }
            let owner = chown.as_deref().map(|c| files::owner(root, c)).transpose().map_err(|e| ins.fail(e))?;
            let put = Put { owner, mode, keep_owner: from.is_some() };
            for (i, (source, opens)) in sources.iter().enumerate() {
                match if *opens { source.archive().map_err(|e| ins.fail(e))? } else { None } {
                    Some(tar) => {
                        let open = unpack.join(i.to_string());
                        extract_layer(std::fs::File::open(tar).map_err(|e| Error::io(tar, e))?, &open, None)?;
                        Put { keep_owner: true, ..put }.place(&Source::folder(&open)?, root, &dest)
                    }
                    None => put.place(source, root, &dest),
                }
                .map_err(|e| ins.fail(e))?;
            }
            Ok(())
        })?;
        let _ = std::fs::remove_dir_all(unpack);
        Ok(false)
    }

    /// Um arquivo escrito no próprio Dockerfile.
    fn written(&self, stage: &Stage, ins: &Instr, doc: &Heredoc) -> Result<Source> {
        let get = |name: &str| stage.var(name);
        let text = if doc.literal { doc.body.clone() } else { Lexer { escape: ins.escape, get: &get }.variables(&doc.body)? };
        let file = self.work.join(random_hex(6));
        std::fs::write(&file, text).map_err(|e| Error::io(&file, e))?;
        files::adjust(&file, (0, 0), 0o644)?;
        Ok(Source::file(&doc.name, file))
    }

    fn repo(&self, ins: &Instr, mut repo: Repo) -> Result<Source> {
        repo.commit = repo.commit.or_else(|| ins.flag("checksum").map(String::from));
        let folder = self.work.join(random_hex(6));
        clone_repo(self.engine, &repo, self.opts.client.as_deref(), &folder).map_err(|e| ins.fail(e))?;
        Source::folder(&folder)
    }

    fn download(&self, ins: &Instr, url: &str) -> Result<Source> {
        let name = url.split(['?', '#']).next().unwrap_or(url).splitn(4, '/').nth(3).and_then(|p| p.rsplit('/').next()).filter(|n| !n.is_empty());
        let name = name.ok_or_else(|| ins.fail(format!("não dá para saber o nome do arquivo em {url}")))?;
        let file = self.work.join(random_hex(6));
        let digest = self.engine.registry.fetch(url, &file)?;
        if let Some(want) = ins.flag("checksum").filter(|w| *w != digest.encoded()) {
            return Err(ins.fail(format!("o arquivo baixado é {digest}, e não {want}")));
        }
        files::adjust(&file, (0, 0), 0o600)?;
        Ok(Source::file(name, file))
    }
}

/// Os `NOME[=valor]` de um `ARG`. Um pode usar o anterior.
pub(super) fn definitions(ins: &Instr, get: &dyn Fn(&str) -> Option<String>) -> Result<Vec<(String, Option<String>)>> {
    let mut out: Vec<(String, Option<String>)> = Vec::new();
    let raw = Lexer { escape: ins.escape, get: &|n| Some(format!("${{{n}}}")) }.words(&ins.args)?;
    if raw.is_empty() {
        return Err(ins.fail("falta o nome"));
    }
    // Quantas palavras são; o valor de cada uma sai com as anteriores já valendo.
    for i in 0..raw.len() {
        let seen = |n: &str| out.iter().rev().find(|(name, _)| name == n).and_then(|(_, v)| v.clone()).or_else(|| get(n));
        let word = Lexer { escape: ins.escape, get: &seen }.words(&ins.args)?.swap_remove(i);
        let (name, value) = word.split_once('=').map_or((word.as_str(), None), |(n, v)| (n, Some(v.to_string())));
        if !name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return Err(ins.fail(format!("nome inválido: '{name}'")));
        }
        out.push((name.into(), value));
    }
    Ok(out)
}

/// `chave=valor ...` ou a forma antiga, `chave valor com espaços`.
fn pairs(stage: &Stage, ins: &Instr) -> Result<Vec<(String, String)>> {
    let get = |name: &str| stage.var(name);
    let lexer = Lexer { escape: ins.escape, get: &get };
    let (first, rest) = ins.args.split_once(char::is_whitespace).unwrap_or((&ins.args, ""));
    if !first.contains('=') {
        if rest.is_empty() {
            return Err(ins.fail("use nome=valor"));
        }
        return Ok(vec![(lexer.whole(first)?, lexer.whole(rest.trim())?)]);
    }
    let split = |word: String| match word.split_once('=') {
        Some((name, value)) if !name.is_empty() => Ok((name.to_string(), value.to_string())),
        _ => Err(ins.fail(format!("use nome=valor, e não '{word}'"))),
    };
    lexer.words(&ins.args)?.into_iter().map(split).collect()
}

/// `["programa", ...]` ou um comando para o shell da imagem.
fn program(stage: &Stage, ins: &Instr) -> Vec<String> {
    ins.json().unwrap_or_else(|| stage.shell.iter().chain([&ins.args]).cloned().collect())
}

/// Aplica linhas de Dockerfile que só mudam a configuração, como `ENV A=1`.
pub fn with_changes(config: ImageConfig, changes: &[String]) -> Result<ImageConfig> {
    let mut stage = Stage::new(config, Vec::new(), None, Default::default());
    for ins in super::parse::parse(&changes.join("\n"))? {
        if ins.kw == "WORKDIR" {
            let dir = crate::util::clean_container_path(&ins.args).ok_or_else(|| ins.fail("precisa começar com /"))?;
            stage.config.config.working_dir = Some(dir);
            continue;
        }
        settings(&mut stage, &ins)?;
    }
    Ok(stage.config)
}

/// O que só muda a configuração da imagem.
fn settings(stage: &mut Stage, ins: &Instr) -> Result<()> {
    if ins.args.is_empty() {
        return Err(ins.fail("falta o valor"));
    }
    match ins.kw.as_str() {
        "ENV" => {
            for (name, value) in pairs(stage, ins)? {
                stage.set_env(&name, &value);
            }
        }
        "LABEL" => {
            let labels = pairs(stage, ins)?;
            stage.config.config.labels.get_or_insert_default().extend(labels);
        }
        "CMD" => {
            stage.config.config.cmd = Some(program(stage, ins));
            stage.has_cmd = true;
        }
        "ENTRYPOINT" => {
            stage.config.config.entrypoint = Some(program(stage, ins));
            // O CMD herdado era para o programa antigo. O desta etapa fica.
            if !stage.has_cmd {
                stage.config.config.cmd = None;
            }
        }
        "EXPOSE" => {
            for port in expand(stage, ins, &ins.args)?.split_whitespace() {
                let ports = ports(port).ok_or_else(|| ins.fail(format!("porta inválida: '{port}'")))?;
                stage.config.config.exposed_ports.get_or_insert_default().extend(ports.into_iter().map(|p| (p, json!({}))));
            }
        }
        "VOLUME" => {
            let get = |name: &str| stage.var(name);
            let paths = match ins.json() {
                Some(list) => list,
                None => Lexer { escape: ins.escape, get: &get }.words(&ins.args)?,
            };
            for path in paths {
                if !path.starts_with('/') {
                    return Err(ins.fail(format!("'{path}' precisa começar com /")));
                }
                stage.config.config.volumes.get_or_insert_default().insert(path, json!({}));
            }
        }
        "USER" => stage.config.config.user = Some(expand(stage, ins, &ins.args)?),
        "MAINTAINER" => stage.config.author = Some(expand(stage, ins, &ins.args)?),
        "STOPSIGNAL" => {
            let signal = expand(stage, ins, &ins.args)?;
            parse_signal(&signal).ok_or_else(|| ins.fail(format!("sinal desconhecido: '{signal}'")))?;
            stage.config.config.stop_signal = Some(signal);
        }
        "SHELL" => {
            let shell = ins.json().filter(|s| !s.is_empty()).ok_or_else(|| ins.fail(r#"use a forma ["/bin/sh", "-c"]"#))?;
            stage.config.config.shell = Some(shell.clone());
            stage.shell = shell;
        }
        "ONBUILD" => {
            let first = ins.args.split_whitespace().next().unwrap_or_default().to_ascii_uppercase();
            if matches!(first.as_str(), "ONBUILD" | "FROM" | "MAINTAINER") {
                return Err(ins.fail(format!("não aceita {first}")));
            }
            stage.config.config.on_build.get_or_insert_default().push(ins.args.clone());
        }
        other => return Err(ins.fail(format!("'{other}' não é uma instrução do Dockerfile"))),
    }
    Ok(())
}

fn ports(text: &str) -> Option<Vec<String>> {
    let (range, kind) = text.split_once('/').unwrap_or((text, "tcp"));
    let kind = kind.to_ascii_lowercase();
    let (first, last) = range.split_once('-').unwrap_or((range, range));
    let (first, last) = (first.parse::<u16>().ok()?, last.parse::<u16>().ok()?);
    (first > 0 && first <= last && matches!(kind.as_str(), "tcp" | "udp" | "sctp")).then(|| (first..=last).map(|p| format!("{p}/{kind}")).collect())
}

fn healthcheck(ins: &Instr) -> Result<Value> {
    ins.only_flags(&["interval", "timeout", "start-period", "start-interval", "retries"])?;
    let (kind, rest) = ins.args.split_once(char::is_whitespace).unwrap_or((&ins.args, ""));
    let rest = rest.trim();
    if kind.eq_ignore_ascii_case("NONE") && rest.is_empty() {
        return Ok(json!({"Test": ["NONE"]}));
    }
    if !kind.eq_ignore_ascii_case("CMD") || rest.is_empty() {
        return Err(ins.fail("use CMD <comando> ou NONE"));
    }
    let list = Instr { args: rest.into(), ..ins.clone() }.json().filter(|l| !l.is_empty());
    let test = match list {
        Some(list) => ["CMD".to_string()].into_iter().chain(list).collect(),
        None => vec!["CMD-SHELL".to_string(), rest.to_string()],
    };
    let mut out = json!({"Test": test});
    for (flag, field) in [("interval", "Interval"), ("timeout", "Timeout"), ("start-period", "StartPeriod"), ("start-interval", "StartInterval")] {
        if let Some(text) = ins.flag(flag) {
            let time = parse_duration(text).ok_or_else(|| ins.fail(format!("tempo inválido em --{flag}: '{text}' (use algo como 30s)")))?;
            out[field] = json!(time.as_nanos() as u64);
        }
    }
    if let Some(text) = ins.flag("retries") {
        out["Retries"] = json!(text.parse::<u32>().map_err(|_| ins.fail("--retries precisa ser um número"))?);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::super::parse::parse;
    use super::*;
    use std::time::Duration;
    use rd_core::oci::ImageConfig;

    fn apply(text: &str) -> Result<Stage> {
        let mut stage = Stage::new(ImageConfig::default(), Vec::new(), None, "nada".into());
        stage.config.config.cmd = Some(vec!["herdado".into()]);
        for ins in parse(text)? {
            settings(&mut stage, &ins)?;
        }
        Ok(stage)
    }

    #[test]
    fn image_settings() {
        let s = apply("ENV A=1 B=\"x y\"\nENV C $A e  '$B'\nENV A=2 D=$A\nEXPOSE 80 90-91/udp\nLABEL a.b=\"c d\"\nSHELL [\"/bin/bash\",\"-c\"]\nCMD oi $A\nUSER ana\nVOLUME /x /y\nONBUILD RUN ls\n").unwrap();
        let c = &s.config.config;
        assert_eq!(c.env.as_ref().unwrap(), &["A=2", "B=x y", "C=1 e  $B", "D=1"]);
        assert_eq!(c.exposed_ports.as_ref().unwrap().keys().collect::<Vec<_>>(), ["80/tcp", "90/udp", "91/udp"]);
        assert_eq!(c.cmd.as_ref().unwrap(), &["/bin/bash", "-c", "oi $A"]);
        assert_eq!((c.user.as_deref(), c.volumes.as_ref().unwrap().len()), (Some("ana"), 2));
        assert_eq!(c.on_build.as_ref().unwrap(), &["RUN ls"]);
        for bad in ["ENV A", "EXPOSE 0", "EXPOSE x", "EXPOSE 9-8", "STOPSIGNAL NADA", "SHELL sh", "ONBUILD FROM x", "VOLUME x", "NADA x", "CMD"] {
            assert!(apply(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn entrypoint_only_drops_the_inherited_cmd() {
        assert_eq!(apply("ENTRYPOINT [\"a\"]").unwrap().config.cmd(), Vec::<String>::new());
        assert_eq!(apply("CMD [\"b\"]\nENTRYPOINT [\"a\"]").unwrap().config.cmd(), ["b"]);
    }

    #[test]
    fn args_and_health() {
        let one = |text: &str| parse(text).unwrap().remove(0);
        let defs = definitions(&one("ARG A=1 B=${A}2 C D=$X"), &|n| (n == "X").then(|| "fora".into())).unwrap();
        let want = [("A", Some("1")), ("B", Some("12")), ("C", None), ("D", Some("fora"))];
        assert_eq!(defs.iter().map(|(n, v)| (n.as_str(), v.as_deref())).collect::<Vec<_>>(), want);
        assert!(definitions(&one("ARG 1a"), &|_| None).is_err());

        let h = healthcheck(&one("HEALTHCHECK --interval=1m30s --retries=2 CMD curl x")).unwrap();
        assert_eq!(h, json!({"Test": ["CMD-SHELL", "curl x"], "Interval": 90_000_000_000u64, "Retries": 2}));
        assert_eq!(healthcheck(&one("HEALTHCHECK CMD [\"a\"]")).unwrap()["Test"], json!(["CMD", "a"]));
        assert!(healthcheck(&one("HEALTHCHECK curl x")).is_err());
        assert!(parse_duration("5").is_none() && parse_duration("").is_none() && parse_duration("200ms") == Some(Duration::from_millis(200)));
    }
}
