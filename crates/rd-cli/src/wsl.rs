//! No Windows, quem trabalha é o motor que o aplicativo mantém no WSL 2. O
//! comando vai inteiro para lá, na mesma pasta, com as mesmas variáveis e o
//! mesmo terminal; aqui só trocamos os caminhos do Windows pelos de lá.

use std::io;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};

use anyhow::{anyhow, bail, Result};
use serde::Deserialize;
use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::System::Console::{SetConsoleCtrlHandler, CTRL_BREAK_EVENT, CTRL_C_EVENT};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK,
};

use crate::args::{Cmd, CommonRunArgs, ComposeCmd, CpArgs, FlawsCmd, KubeCmd, SecretCmd, SsoArgs, SsoCmd, TeamCmd, TrustCmd};
use crate::context::HERE;
use crate::parse::{self, Source};
use crate::remote::{swap, swap_loose};

/// O Linux que o aplicativo cria só para o motor.
const DISTRO: &str = "open-rustdock";
const PROGRAM: &str = "/usr/bin/rustdock";

/// O que a pessoa escolheu nos Ajustes do aplicativo.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Settings {
    /// Usa um motor instalado por ela em outro Linux.
    wsl: bool,
    distro: String,
    executable: String,
}

fn home() -> PathBuf {
    std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default()
}

/// O começo da linha do `wsl.exe`, ou nada se o motor ainda não foi criado.
fn engine() -> Option<Vec<String>> {
    let ours = home().join(".rustdock");
    let chosen: Settings = std::fs::read(ours.join("desktop.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let words = |list: &[&str]| list.iter().map(ToString::to_string).collect();
    if chosen.wsl {
        let distro = chosen.distro.trim();
        let mut line: Vec<String> = if distro.is_empty() { Vec::new() } else { words(&["-d", distro]) };
        line.extend(["--exec".into(), chosen.executable.trim().into()]);
        return Some(line);
    }
    ours.join("motor").join("disco").is_dir().then(|| words(&["-d", DISTRO, "--exec", PROGRAM]))
}

pub fn ready() -> bool {
    engine().is_some()
}

pub fn run(command: &Cmd, mut args: Vec<String>) -> Result<i32> {
    let missing = || anyhow!("o motor ainda não está pronto neste Windows; abra o aplicativo Open RustDock uma vez, que ele cuida disso");
    let line = engine().ok_or_else(missing)?;
    paths(command, &mut args)?;
    let mut wsl = Command::new("wsl.exe");
    wsl.args(line).args(["--context", HERE]).args(args);
    variables(&mut wsl)?;
    // O Ctrl+C também chega ao `wsl.exe`: quem decide o que fazer é o motor.
    unsafe { SetConsoleCtrlHandler(Some(leave_it), 1) };
    let mut child = wsl.spawn().map_err(|e| if e.kind() == io::ErrorKind::NotFound { missing() } else { anyhow!("abrir o WSL: {e}") })?;
    ends_with_us(&child);
    Ok(child.wait()?.code().unwrap_or(1))
}

unsafe extern "system" fn leave_it(event: u32) -> i32 {
    i32::from(matches!(event, CTRL_C_EVENT | CTRL_BREAK_EVENT))
}

/// Se este programa for encerrado à força, o `wsl.exe` não fica para trás. O
/// que o `wsl.exe` abrir fica de fora, e os contêineres também.
fn ends_with_us(child: &Child) {
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job.is_null() {
            return;
        }
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK;
        let size = std::mem::size_of_val(&limits) as u32;
        let set = SetInformationJobObject(job, JobObjectExtendedLimitInformation, (&raw const limits).cast(), size) != 0;
        // Fica aberto de propósito: fecha sozinho quando sairmos.
        if !set || AssignProcessToJobObject(job, child.as_raw_handle()) == 0 {
            CloseHandle(job);
        }
    }
}

/// As que dizem onde ficam as coisas do Windows só atrapalhariam lá.
fn goes(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    let own = ["HOME", "PATH", "USER", "SHELL", "PWD", "OLDPWD", "TMPDIR", "WSLENV", "SSH_AUTH_SOCK", "RUSTDOCK_HOME", "RUSTDOCK_HOST", "RUSTDOCK_CONTEXT"].contains(&name.as_str());
    let other = ["DOCKER_", "LD_", "SSL_CERT_"].iter().any(|p| name.starts_with(p));
    !own && !other && name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Um `-e NOME` ou um `${NOME}` do Compose vale o que vale aqui.
fn variables(wsl: &mut Command) -> Result<()> {
    let mut names: Vec<String> = std::env::vars_os().filter_map(|(name, _)| name.into_string().ok()).filter(|n| goes(n)).collect();
    // O que a pessoa já pediu ao WSL continua valendo.
    names.extend(std::env::var("WSLENV").ok().filter(|v| !v.is_empty()));
    wsl.env("WSLENV", names.join(":")).env("WSL_UTF8", "1");
    if let Ok(list) = std::env::var("COMPOSE_FILE") {
        let list = list.split(';').filter(|f| !f.is_empty()).map(moved).collect::<Result<Vec<_>>>()?;
        wsl.env("COMPOSE_FILE", list.join(":"));
    }
    Ok(())
}

/// O caminho visto de lá, ou nada se ele já serve como está.
fn there(path: &str) -> Result<Option<String>> {
    let plain = path.strip_prefix(r"\\?\").unwrap_or(path);
    let full = match plain.strip_prefix('~').filter(|rest| rest.is_empty() || rest.starts_with(['/', '\\'])) {
        Some(rest) => format!("{}{rest}", home().display()),
        None => plain.to_string(),
    };
    let drive = |text: &str| {
        let b = text.as_bytes();
        (b.len() > 1 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b.get(2), None | Some(b'\\' | b'/'))).then(|| format!("/mnt/{}", b[0].to_ascii_lowercase() as char))
    };
    let slashes = |text: &str| text.replace('\\', "/");
    if let Some(disk) = drive(&full) {
        let rest = slashes(&full[2..]);
        return Ok(Some(disk + if rest.is_empty() { "/" } else { &rest }));
    }
    if full.starts_with(r"\\") {
        bail!("{path} é uma pasta de rede, que o motor não alcança; copie para um disco deste computador");
    }
    if full.starts_with('\\') {
        let disk = std::env::current_dir().ok().and_then(|d| drive(&d.to_string_lossy()));
        return Ok(Some(disk.ok_or_else(|| anyhow!("escreva {path} com a letra do disco"))? + &slashes(&full)));
    }
    Ok(full.contains('\\').then(|| slashes(&full)))
}

fn moved(path: &str) -> Result<String> {
    Ok(there(path)?.unwrap_or_else(|| path.into()))
}

/// `type=local,dest=C:\saida`, `id=chave,src=.\chave.txt` ou só o caminho.
fn fields(text: &str) -> Result<String> {
    let one = |part: &str| match part.split_once('=') {
        Some((name, value)) => Ok(format!("{name}={}", moved(value)?)),
        None => moved(part),
    };
    Ok(text.split(',').map(one).collect::<Result<Vec<_>>>()?.join(","))
}

/// `C:\dados:/dados:ro`
fn volume(text: &str) -> Result<String> {
    let text = text.trim();
    // Um volume escrito errado segue assim: quem explica é o motor.
    let Ok(parse::Mount { source: Source::Path(source), .. }) = parse::volume(text) else { return Ok(text.into()) };
    Ok(moved(&source)? + &text[source.len()..])
}

/// Troca nos argumentos os caminhos do Windows.
fn paths(command: &Cmd, args: &mut Vec<String>) -> Result<()> {
    let mut change = |flags: &[&str], old: &str, new: String| if new == old { Ok(()) } else { swap(args, flags, old, Some(&new)) };
    let text = |p: &Path| p.to_string_lossy().into_owned();
    macro_rules! files {
        ($flags:expr, $list:expr) => {
            for file in $list {
                change($flags, &text(file), moved(&text(file))?)?;
            }
        };
    }
    macro_rules! each {
        ($flags:expr, $how:expr, $list:expr) => {
            for item in $list {
                change($flags, item, $how(item)?)?;
            }
        };
    }
    let create = |a: &CommonRunArgs, change: &mut dyn FnMut(&[&str], &str, String) -> Result<()>| -> Result<()> {
        for (flag, list) in [("--env-file", &a.env_file), ("--label-file", &a.label_file)] {
            list.iter().try_for_each(|f| change(&[flag], &text(f), moved(&text(f))?))?;
        }
        a.cidfile.iter().try_for_each(|f| change(&["--cidfile"], &text(f), moved(&text(f))?))?;
        a.volume.iter().try_for_each(|v| change(&["--volume", "-v"], v, volume(v)?))?;
        a.mount.iter().try_for_each(|m| change(&["--mount"], m, fields(m)?))?;
        a.security_opt.iter().try_for_each(|o| change(&["--security-opt"], o, fields(o)?))
    };
    match command {
        Cmd::Run(a) => create(&a.common, &mut change),
        Cmd::Create(a) => create(&a.common, &mut change),
        Cmd::Exec(a) => {
            files!(&["--env-file"], &a.env_file);
            Ok(())
        }
        Cmd::Build(a) => {
            files!(&["--file", "-f"], &a.file);
            files!(&["--iidfile"], &a.iidfile);
            each!(&["--secret"], fields, &a.secrets);
            each!(&["--output", "-o"], fields, &a.output);
            each!(&["--build-context"], fields, &a.build_contexts);
            loose(args, &a.context)
        }
        Cmd::Save(a) => {
            files!(&["--output", "-o"], &a.output);
            Ok(())
        }
        Cmd::Export(a) => {
            files!(&["--output", "-o"], &a.output);
            Ok(())
        }
        Cmd::Load(a) => {
            files!(&["--input", "-i"], &a.input);
            Ok(())
        }
        Cmd::Import(a) => first(args, &a.source),
        Cmd::Cp(a) => copy(args, a),
        Cmd::Compose(a) => {
            files!(&["--file", "-f"], &a.file);
            files!(&["--env-file"], &a.env_file);
            files!(&["--project-directory"], &a.project_directory);
            match &a.command {
                ComposeCmd::Run { volumes, .. } => each!(&["--volume", "-v"], volume, volumes),
                ComposeCmd::Cp { copy: a, .. } => copy(args, a)?,
                _ => {}
            }
            Ok(())
        }
        Cmd::Team(TeamCmd::Add { pasta: Some(folder), .. } | TeamCmd::Renew { pasta: Some(folder), .. }) => change(&["--pasta"], &text(folder), moved(&text(folder))?),
        Cmd::Team(TeamCmd::Sso(SsoCmd::Oidc { mais: SsoArgs { ca: Some(file), .. }, .. } | SsoCmd::Ldap { mais: SsoArgs { ca: Some(file), .. }, .. })) => change(&["--ca"], &text(file), moved(&text(file))?),
        Cmd::Secret(SecretCmd::Create { file, .. }) => loose(args, &text(file)),
        Cmd::Flaws(FlawsCmd::Update { de: Some(file), .. }) => change(&["--de"], &text(file), moved(&text(file))?),
        Cmd::Trust(TrustCmd::Sign { chave: Some(file), .. }) => change(&["--chave"], &text(file), moved(&text(file))?),
        Cmd::Trust(TrustCmd::Verify { chaves, .. } | TrustCmd::Require { chaves, .. }) => {
            files!(&["--chave"], chaves);
            Ok(())
        }
        Cmd::Secret(SecretCmd::Key { pasta: Some(folder) }) => loose(args, &text(folder)),
        Cmd::Kube(KubeCmd::Apply { file, .. } | KubeCmd::Delete { file: Some(file), .. }) => change(&["--file", "-f"], file, moved(file)?),
        _ => Ok(()),
    }
}

/// O primeiro argumento igual a este.
fn first(args: &mut [String], old: &str) -> Result<()> {
    if let Some(new) = there(old)? {
        *args.iter_mut().find(|a| *a == old).ok_or_else(|| anyhow!("não entendi o argumento {old}"))? = new;
    }
    Ok(())
}

/// O último.
fn loose(args: &mut [String], old: &str) -> Result<()> {
    there(old)?.map_or(Ok(()), |new| swap_loose(args, old, &new))
}

fn copy(args: &mut [String], a: &CpArgs) -> Result<()> {
    use crate::commands::files::{place, Place};
    if let Place::Here(from) = place(&a.source) {
        first(args, from)?;
    }
    if let Place::Here(to) = place(&a.target) {
        loose(args, to)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::Cli;
    use clap::Parser;

    #[test]
    fn paths_as_seen_from_there() {
        for (here, wanted) in [
            (r"C:\Users\eu", "/mnt/c/Users/eu"),
            ("d:/a b/", "/mnt/d/a b/"),
            ("C:", "/mnt/c/"),
            (r"\\?\C:\x", "/mnt/c/x"),
            (r".\a\b", "./a/b"),
            (r"..\c", "../c"),
        ] {
            assert_eq!(there(here).unwrap().as_deref(), Some(wanted), "{here}");
        }
        for same in [".", "a/b", "/etc", "-", "https://site/x.tar", "~x", "alpine:3.20"] {
            assert_eq!(there(same).unwrap(), None, "{same}");
        }
        assert!(there("~/x").unwrap().unwrap().starts_with("/mnt/"));
        assert!(there(r"\x").unwrap().unwrap().ends_with("/x"));
        assert!(there(r"\\servidor\pasta").is_err());
    }

    #[test]
    fn only_paths_change_in_a_command() {
        for (given, wanted) in [
            (r"run --rm -v C:\a:/a:ro -v .\b:/b -v dados:/c --env-file=x\.env alpine echo C:\a", "run --rm -v /mnt/c/a:/a:ro -v ./b:/b -v dados:/c --env-file=x/.env alpine echo C:\\a"),
            (r"run --mount type=bind,src=C:\a,dst=/a alpine", "run --mount type=bind,src=/mnt/c/a,dst=/a alpine"),
            (r"build -t x -f D:\p\Dockerfile --secret id=a,src=.\s -o type=tar,dest=C:\s.tar D:\p", "build -t x -f /mnt/d/p/Dockerfile --secret id=a,src=./s -o type=tar,dest=/mnt/c/s.tar /mnt/d/p"),
            (r"secret create senha C:\x\s.txt", "secret create senha /mnt/c/x/s.txt"),
            ("secret create senha", "secret create senha"),
            ("build .", "build ."),
            (r"cp C:\a.txt site:/a", "cp /mnt/c/a.txt site:/a"),
            (r"cp site:/a .\b\", "cp site:/a ./b/"),
            (r"compose -f C:\p\c.yaml run -v C:\a:/a web ls", "compose -f /mnt/c/p/c.yaml run -v /mnt/c/a:/a web ls"),
            (r"save -o C:\a.tar alpine", "save -o /mnt/c/a.tar alpine"),
            (r"kube apply -f .\k\a.yaml", "kube apply -f ./k/a.yaml"),
            (r"team add ana --pasta C:\x", "team add ana --pasta /mnt/c/x"),
            (r"trust require * --chave C:\a.pub --chave=C:\b.pub", "trust require * --chave /mnt/c/a.pub --chave=/mnt/c/b.pub"),
            (r"team sso ldap --endereco ldaps://x --base dc=x --grupo *=leitor --ca C:\x", "team sso ldap --endereco ldaps://x --base dc=x --grupo *=leitor --ca /mnt/c/x"),
            (r"exec site type C:\a", r"exec site type C:\a"),
        ] {
            let mut args: Vec<String> = given.split(' ').map(String::from).collect();
            let cli = Cli::parse_from(std::iter::once("rustdock".to_string()).chain(args.iter().cloned()));
            paths(&cli.command, &mut args).unwrap();
            assert_eq!(args.join(" "), wanted);
        }
    }

    #[test]
    fn only_useful_variables_go() {
        for name in ["PORTA", "_x", "USERPROFILE", "COMPOSE_PROFILES", "HTTP_PROXY", "RUSTDOCK_INSECURE_REGISTRIES"] {
            assert!(goes(name), "{name}");
        }
        for name in ["Path", "HOME", "ProgramFiles(x86)", "=C:", "DOCKER_HOST", "RUSTDOCK_CONTEXT", "WSLENV", "SSH_AUTH_SOCK"] {
            assert!(!goes(name), "{name}");
        }
    }
}
