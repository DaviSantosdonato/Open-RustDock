//! Um comando em outro computador, por SSH.
//!
//! Quem trabalha é o `rustdock` de lá: aqui só levamos o comando, com o
//! terminal, e os arquivos que ele cita. Eles vão num tar para uma pasta
//! provisória; a do Compose fica, porque os contêineres montam arquivos dela.

mod errand;
pub mod there;

use std::fs::File;
use std::io::{self, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{anyhow, bail, Context, Result};
use rd_engine::container::unpack;

use crate::args::Cmd;
use crate::context::{parts, Host};
use errand::{Brought, Errand};
#[cfg(windows)]
pub use errand::{swap, swap_loose};

/// Troca, lá, pela pasta onde os arquivos chegaram.
const PLACE: &str = "{pasta-do-rustdock}";

/// O que não faz sentido em outro computador: cuida do programa daqui.
pub fn stays_here(command: &Cmd) -> bool {
    match command {
        Cmd::Update(a) => a.containers.is_empty(),
        Cmd::Context(_) | Cmd::Version | Cmd::Serve { .. } | Cmd::Service { .. } | Cmd::Dial { .. } | Cmd::Bridge | Cmd::DesktopApi | Cmd::EngineReplace => true,
        Cmd::Team(crate::args::TeamCmd::Login { .. }) => true,
        Cmd::Remote(_) | Cmd::Supervise { .. } | Cmd::Init | Cmd::ExecInternal => true,
        _ => false,
    }
}

/// Entre aspas simples, para o shell de lá não mexer.
fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

struct Call<'a> {
    host: &'a Host,
    terminal: bool,
    /// Empresta as chaves daqui, para o `--ssh` do build.
    agent: bool,
}

impl Call<'_> {
    fn command(&self, args: &[String]) -> Result<Command> {
        let (to, port) = parts(&self.host.address)?;
        let program = std::env::var_os("RUSTDOCK_SSH").filter(|p| !p.is_empty()).unwrap_or_else(|| "ssh".into());
        let mut ssh = Command::new(program);
        ssh.args(["-o", "ConnectTimeout=15", "-o", "LogLevel=ERROR", if self.terminal { "-t" } else { "-T" }]);
        if self.agent {
            ssh.arg("-A");
        }
        // Os comandos seguintes aproveitam a mesma conexão: a senha é uma só.
        #[cfg(unix)]
        ssh.args(["-o", "ControlMaster=auto", "-o", "ControlPersist=60", "-o"]).arg({
            let home = rd_core::auth::default_home();
            let _ = std::fs::create_dir_all(&home);
            let mut path = std::ffi::OsString::from("ControlPath=");
            path.push(home.join("ssh-%C"));
            path
        });
        if let Some(port) = port {
            ssh.args(["-p", &port.to_string()]);
        }
        let program = self.host.program.as_deref().unwrap_or("rustdock");
        // O contexto de lá não vale: senão um computador passaria a outro.
        let words = [program, "--context", "default"].into_iter().map(String::from).chain(args.iter().cloned());
        ssh.arg("--").arg(to).arg(words.map(|w| quoted(&w)).collect::<Vec<_>>().join(" "));
        Ok(ssh)
    }

    /// Roda e devolve o que ele escreveu. `feed` escreve a entrada dele.
    fn ask(&self, args: &[&str], feed: impl FnOnce(&mut dyn Write) -> Result<()>) -> Result<String> {
        let args: Vec<String> = args.iter().map(ToString::to_string).collect();
        let mut child = self.command(&args)?.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(no_ssh)?;
        let missing = || anyhow!("o ssh não abriu a entrada e a saída");
        let mut to = child.stdin.take().ok_or_else(missing)?;
        let text = gather(child.stdout.take().ok_or_else(missing)?);
        let why = gather(child.stderr.take().ok_or_else(missing)?);
        let fed = feed(&mut to);
        drop(to);
        let status = child.wait()?;
        if !status.success() {
            bail!("{}", problem(self.host, status.code(), &why()));
        }
        fed?;
        Ok(text())
    }
}

/// Junta em segundo plano o que chegar. No fim espera só um pouco: a conexão
/// que o `ssh` deixa aberta pode segurar a saída de erros.
fn gather(mut from: impl Read + Send + 'static) -> impl FnOnce() -> String {
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut piece = [0; 4096];
        while let Ok(n @ 1..) = from.read(&mut piece) {
            if send.send(piece[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    move || {
        let mut all = Vec::new();
        while let Ok(piece) = receive.recv_timeout(std::time::Duration::from_secs(1)) {
            all.extend(piece);
        }
        String::from_utf8_lossy(&all).into_owned()
    }
}

fn no_ssh(e: io::Error) -> anyhow::Error {
    match e.kind() {
        io::ErrorKind::NotFound => anyhow!("falta o programa ssh neste computador; no Windows ele é o \"Cliente OpenSSH\", em Recursos opcionais"),
        _ => anyhow!("abrir o ssh: {e}"),
    }
}

/// Por que o outro computador não fez o que pedimos.
fn problem(host: &Host, code: Option<i32>, said: &str) -> String {
    let said = said.trim();
    let missing = format!("não achei o rustdock em {}; instale lá, ou diga onde está com: rustdock context update NOME --program /caminho/rustdock", host.address);
    match code {
        Some(127) => missing,
        Some(255) => format!("não deu para entrar em {}: {}", host.address, if said.is_empty() { "a conexão caiu" } else { said }),
        _ if said.contains("unrecognized subcommand") || said.contains("unexpected argument") => format!("o Open RustDock de {} é antigo; atualize lá", host.address),
        _ if said.is_empty() => format!("{} parou no meio", host.address),
        _ => said.trim_start_matches("erro: ").to_string(),
    }
}

pub fn version(host: &Host) -> Result<String> {
    let call = Call { host, terminal: false, agent: false };
    let said = call.ask(&["__remote", "version"], |_| Ok(()))?;
    // Antes pode vir a mensagem de boas-vindas do computador.
    said.lines().rev().find_map(|l| l.strip_prefix("rustdock ")).map(|v| v.trim().to_string()).ok_or_else(|| anyhow!("{} respondeu outra coisa", host.address))
}

pub fn run(host: &Host, command: Cmd, args: Vec<String>) -> Result<i32> {
    let mut errand = Errand::new(args);
    errand.read(&command)?;
    let call = Call { host, terminal: false, agent: errand.agent };
    if let Some(project) = &mut errand.project {
        // O que já foi não vai de novo: lá o arquivo pode ter mudado, como o
        // banco de dados de um contêiner.
        let mark = call.ask(&["__remote", "mark", &project.folder], |_| Ok(()))?;
        project.compare(host, mark.lines().rev().find_map(|l| l.strip_prefix("marca ")).unwrap_or_default());
    }
    let staged = errand.staged();
    let folder = errand.folder();
    let outside = |args: &[&str]| args.iter().map(ToString::to_string).collect::<Vec<_>>();
    let mut words = errand.args.clone();
    if staged || !errand.brings.is_empty() {
        errand.tell(host);
        call.ask(&["__remote", "receive", &folder], |to| errand.write(to))?;
        errand.sent(host)?;
        let mut front = outside(&["__remote", "run", &folder]);
        if let Some(project) = &errand.project {
            front.extend(["--inside".into(), project.name.clone()]);
        }
        if !errand.brings.is_empty() {
            front.push("--keep".into());
        }
        front.push("--".into());
        front.append(&mut words);
        words = front;
    }

    let quiet = errand.input.is_some() || errand.output.is_some() || errand.copy.is_some();
    let terminal = !quiet && io::stdin().is_terminal() && io::stdout().is_terminal();
    let mut ssh = Call { host, terminal, agent: errand.agent }.command(&words)?;
    if let Some(path) = &errand.input {
        ssh.stdin(File::open(path).with_context(|| format!("abrir {}", path.display()))?);
    }
    let code = if let Some(copy) = &errand.copy {
        copy.take(ssh)?
    } else if let Some(path) = &errand.output {
        let made = File::create(path).with_context(|| format!("criar {}", path.display()))?;
        let code = finished(ssh.stdout(made))?;
        if code != 0 {
            // Não deixa um arquivo pela metade.
            let _ = std::fs::remove_file(path);
        }
        code
    } else {
        finished(&mut ssh)?
    };
    if !errand.brings.is_empty() {
        let brought = if code == 0 { errand.brings.iter().try_for_each(|b| bring(&call, &folder, b)) } else { Ok(()) };
        let _ = call.ask(&["__remote", "forget", &folder], |_| Ok(()));
        brought?;
    }
    Ok(code)
}

fn finished(ssh: &mut Command) -> Result<i32> {
    let status = ssh.status().map_err(no_ssh)?;
    Ok(status.code().unwrap_or(1))
}

/// Busca o que o comando deixou na pasta provisória.
fn bring(call: &Call, folder: &str, what: &Brought) -> Result<()> {
    let args = ["__remote", "send", folder, &what.name].map(String::from);
    let mut child = call.command(&args)?.stdin(Stdio::null()).stdout(Stdio::piped()).spawn().map_err(no_ssh)?;
    let from = child.stdout.take().ok_or_else(|| anyhow!("o ssh não abriu a saída"))?;
    let (to, rename) = if what.is_folder {
        std::fs::create_dir_all(&what.to).with_context(|| format!("criar {}", what.to.display()))?;
        (what.to.clone(), None)
    } else {
        let name = what.to.file_name().ok_or_else(|| anyhow!("destino inválido: {}", what.to.display()))?;
        (parent(&what.to), Some(name.to_string_lossy().into_owned()))
    };
    let done = unpack(from, &to, rename.as_deref(), false);
    if !child.wait()?.success() {
        bail!("não deu para trazer {}", what.to.display());
    }
    Ok(done?)
}

fn parent(path: &Path) -> PathBuf {
    path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new(".")).to_path_buf()
}

/// `cp` de um contêiner de lá para cá: o tar chega numa pasta ao lado e só
/// depois vai para o lugar, porque é ele que diz se é arquivo ou pasta.
struct Copy {
    from: String,
    to: String,
}

impl Copy {
    fn take(&self, mut ssh: Command) -> Result<i32> {
        let to = PathBuf::from(&self.to);
        let beside = if to.is_dir() { to.clone() } else { parent(&to) };
        if !beside.is_dir() {
            bail!("a pasta não existe: {}", beside.display());
        }
        let work = beside.join(format!(".rustdock-cp-{}", rd_core::store::random_hex(6)));
        std::fs::create_dir(&work).with_context(|| format!("criar {}", work.display()))?;
        let done = self.take_in(&mut ssh, &work, &to);
        let _ = std::fs::remove_dir_all(&work);
        done
    }

    fn take_in(&self, ssh: &mut Command, work: &Path, to: &Path) -> Result<i32> {
        let mut child = ssh.stdin(Stdio::null()).stdout(Stdio::piped()).spawn().map_err(no_ssh)?;
        let from = child.stdout.take().ok_or_else(|| anyhow!("o ssh não abriu a saída"))?;
        let unpacked = unpack(from, work, None, false);
        let code = child.wait()?.code().unwrap_or(1);
        if code != 0 {
            return Ok(code);
        }
        unpacked?;
        if self.from.ends_with("/.") {
            if to.exists() && !to.is_dir() {
                bail!("{} é um arquivo; uma pasta não cabe nele", to.display());
            }
            rd_core::layer::copy_tree(work, to)?;
            return Ok(0);
        }
        let first = std::fs::read_dir(work)?.next().ok_or_else(|| anyhow!("não veio nada de {}", self.from))??;
        let is_dir = first.file_type()?.is_dir();
        let place = if to.is_dir() {
            to.join(first.file_name())
        } else if to.exists() && is_dir {
            bail!("{} é um arquivo; uma pasta não cabe nele", to.display());
        } else if !to.exists() && !is_dir && self.to.ends_with(['/', '\\']) {
            bail!("a pasta não existe: {}", to.display());
        } else {
            to.to_path_buf()
        };
        rd_core::layer::copy_tree(&first.path(), &place)?;
        Ok(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_other_shell_gets_the_same_words() {
        assert_eq!(quoted("a b"), "'a b'");
        assert_eq!(quoted("it's $HOME"), r"'it'\''s $HOME'");
        let host = Host { address: "ssh://ana@casa:2222".into(), description: String::new(), program: None };
        let ssh = Call { host: &host, terminal: false, agent: false }.command(&["ps".into(), "-a".into()]).unwrap();
        let args: Vec<String> = ssh.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(args[args.len() - 5..], ["-p", "2222", "--", "ana@casa", "'rustdock' '--context' 'default' 'ps' '-a'"]);
    }
}
