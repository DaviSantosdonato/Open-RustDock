//! Mais um programa dentro de um contêiner, pela API. Cada um é um
//! `rustdock exec` com um terminal de verdade, se foi pedido.

use std::fs::File;
use std::io::{Read, Write};
use std::net::Shutdown;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

use anyhow::{anyhow, Result};
use rd_engine::container::attach::write_frame;
use rd_engine::container::{exit_code_of, Status};
use serde_json::{json, Value};

use super::create::{text, texts};
use super::http::{Conn, Request};
use super::{wrong, Api};

pub struct Exec {
    id: String,
    container: String,
    config: Value,
    now: Mutex<Now>,
}

#[derive(Default)]
struct Now {
    started: bool,
    running: bool,
    code: Option<i32>,
    pid: u32,
    /// O nosso lado do terminal, para mudar o tamanho.
    terminal: Option<File>,
}

fn find(api: &Api, id: &str) -> Result<Arc<Exec>> {
    api.execs.lock().unwrap().get(id).cloned().ok_or_else(|| wrong(404, format!("não há execução com o ID {id}")))
}

/// O contêiner e se foi pedido com todos os poderes.
pub fn about(api: &Api, id: &str) -> Result<(String, bool)> {
    let exec = find(api, id)?;
    Ok((exec.container.clone(), exec.yes("Privileged")))
}

pub fn create(api: &Api, container: &str, c: &mut Conn) -> Result<()> {
    let config = c.body()?;
    // Só o nome do programa: o resto pode ter uma senha.
    c.note = format!("{}: {}", container, texts(&config, "Cmd").first().map_or("", String::as_str));
    if config["Privileged"].as_bool() == Some(true) && !super::permit::is_free(&c.who) {
        return Err(wrong(403, "só um administrador pode usar --privileged"));
    }
    let rec = api.engine_for(&c.who)?.get_container(container)?;
    if rec.state.status != Status::Running {
        let why = if rec.state.status == Status::Paused { "está pausado" } else { "não está em execução" };
        return Err(wrong(409, format!("o contêiner {} {why}", rec.config.name)));
    }
    if texts(&config, "Cmd").is_empty() {
        return Err(wrong(400, "falta o comando"));
    }
    c.note = format!("{}: {}", rec.config.name, texts(&config, "Cmd")[0]);
    let id = rd_core::store::random_hex(32);
    let exec = Exec { id: id.clone(), container: rec.config.id, config, now: Mutex::default() };
    let mut all = api.execs.lock().unwrap();
    if all.len() > 1000 {
        // Quem ainda pergunta por eles pergunta logo depois.
        all.retain(|_, e| e.now.lock().unwrap().code.is_none());
    }
    all.insert(id.clone(), Arc::new(exec));
    drop(all);
    Ok(c.json(201, &json!({"Id": id}))?)
}

impl Exec {
    fn yes(&self, name: &str) -> bool {
        self.config[name].as_bool().unwrap_or(false)
    }

    fn command(&self, api: &Api, tty: bool) -> Command {
        let mut cmd = Command::new("/proc/self/exe");
        cmd.arg("exec").env("RUSTDOCK_HOME", api.engine.store.root()).env(crate::team::record::TOLD, "1");
        for env in texts(&self.config, "Env") {
            cmd.arg(format!("--env={env}"));
        }
        for (flag, name) in [("--workdir", "WorkingDir"), ("--user", "User")] {
            cmd.args(text(&self.config, name).map(|v| format!("{flag}={v}")));
        }
        cmd.args(self.yes("Privileged").then_some("--privileged")).args(tty.then_some("--tty"));
        cmd.arg(&self.container).args(texts(&self.config, "Cmd"));
        cmd
    }

    fn ended(&self, child: &mut Child) {
        let code = child.wait().map_or(1, exit_code_of);
        let mut now = self.now.lock().unwrap();
        (now.running, now.code, now.terminal) = (false, Some(code), None);
    }
}

pub fn set_size(terminal: &File, rows: u16, cols: u16) {
    let size = libc::winsize { ws_row: rows, ws_col: cols, ws_xpixel: 0, ws_ypixel: 0 };
    unsafe { libc::ioctl(terminal.as_raw_fd(), libc::TIOCSWINSZ as _, &size) };
}

/// Um terminal: o nosso lado e o do programa.
pub fn open_terminal() -> std::io::Result<(File, OwnedFd)> {
    let (mut ours, mut theirs) = (0, 0);
    if unsafe { libc::openpty(&mut ours, &mut theirs, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    for fd in [ours, theirs] {
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    Ok(unsafe { (File::from_raw_fd(ours), OwnedFd::from_raw_fd(theirs)) })
}

/// Sem sessão própria, um Ctrl+C em quem nos abriu chegaria no programa.
pub fn own_session(cmd: &mut Command, tty: bool) {
    unsafe {
        cmd.pre_exec(move || {
            libc::setsid();
            if tty {
                libc::ioctl(0, libc::TIOCSCTTY as _, 0);
            }
            Ok(())
        });
    }
}

pub fn start(api: &Api, id: &str, r: &Request, c: &mut Conn) -> Result<()> {
    let exec = find(api, id)?;
    let body = c.body()?;
    if std::mem::replace(&mut exec.now.lock().unwrap().started, true) {
        return Err(wrong(409, "este comando já foi iniciado"));
    }
    let tty = exec.yes("Tty");
    let detached = body["Detach"].as_bool().unwrap_or(false);
    let mut cmd = exec.command(api, tty && !detached);
    let begin = |child: &Child, terminal: Option<File>| {
        let mut now = exec.now.lock().unwrap();
        (now.running, now.pid, now.terminal) = (true, child.id(), terminal);
    };
    if detached {
        own_session(&mut cmd, false);
        let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
        begin(&child, None);
        let exec = exec.clone();
        std::thread::spawn(move || exec.ended(&mut child));
        return Ok(c.empty(200)?);
    }
    let input = exec.yes("AttachStdin");
    if tty {
        let (mut master, slave) = open_terminal()?;
        let number = |i: usize| body["ConsoleSize"][i].as_u64().or(exec.config["ConsoleSize"][i].as_u64()).map(|n| n as u16);
        set_size(&master, number(0).filter(|n| *n > 0).unwrap_or(24), number(1).filter(|n| *n > 0).unwrap_or(80));
        own_session(&mut cmd, true);
        let mut child = cmd.stdin(slave.try_clone()?).stdout(slave.try_clone()?).stderr(slave).spawn()?;
        // O comando guarda o outro lado do terminal, que precisa fechar.
        drop(cmd);
        begin(&child, Some(master.try_clone()?));
        let mut out = c.take_over(r, "application/vnd.docker.raw-stream")?;
        let (mut keys, client, reader) = (master.try_clone()?, out.try_clone()?, &mut c.reader);
        std::thread::scope(|scope| {
            scope.spawn(move || {
                let mut buffer = [0; 4096];
                while let Ok(n @ 1..) = reader.read(&mut buffer) {
                    if input && keys.write_all(&buffer[..n]).is_err() {
                        break;
                    }
                }
            });
            let mut buffer = [0; 16 * 1024];
            while let Ok(n @ 1..) = master.read(&mut buffer) {
                if out.write_all(&buffer[..n]).is_err() {
                    break;
                }
            }
            exec.ended(&mut child);
            let _ = client.shutdown(Shutdown::Both);
        });
        return Ok(());
    }
    own_session(&mut cmd, false);
    let mut child = cmd.stdin(if input { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    begin(&child, None);
    let (stdin, stdout, stderr) = (child.stdin.take(), child.stdout.take(), child.stderr.take());
    let out = Mutex::new(c.take_over(r, "application/vnd.docker.multiplexed-stream")?);
    let (client, reader) = (out.lock().unwrap().try_clone()?, &mut c.reader);
    std::thread::scope(|scope| {
        if let Some(mut to) = stdin {
            scope.spawn(move || {
                // Não com `io::copy`: ele trava o cano enquanto espera mais, e o
                // programa só veria o que já chegou quando a entrada fechasse.
                let mut buffer = [0; 16 * 1024];
                while let Ok(n @ 1..) = reader.read(&mut buffer) {
                    if to.write_all(&buffer[..n]).is_err() {
                        break;
                    }
                }
            });
        }
        let copies = [(1, stdout.map(|s| Box::new(s) as Box<dyn Read + Send>)), (2, stderr.map(|s| Box::new(s) as Box<dyn Read + Send>))].map(|(stream, from)| {
            let out = &out;
            scope.spawn(move || {
                let (Some(mut from), mut buffer) = (from, [0; 16 * 1024]) else { return };
                while let Ok(n @ 1..) = from.read(&mut buffer) {
                    if write_frame(&mut *out.lock().unwrap(), stream, &buffer[..n]).is_err() {
                        break;
                    }
                }
            })
        });
        copies.into_iter().for_each(|c| drop(c.join()));
        exec.ended(&mut child);
        let _ = client.shutdown(Shutdown::Both);
    });
    Ok(())
}

pub fn resize(api: &Api, id: &str, r: &Request, c: &mut Conn) -> Result<()> {
    let exec = find(api, id)?;
    if let Some(terminal) = &exec.now.lock().unwrap().terminal {
        set_size(terminal, r.q("h").parse().unwrap_or(24), r.q("w").parse().unwrap_or(80));
    }
    Ok(c.empty(200)?)
}

pub fn inspect(api: &Api, id: &str, c: &mut Conn) -> Result<()> {
    let exec = find(api, id)?;
    api.engine_for(&c.who)?.get_container(&exec.container)?;
    let now = exec.now.lock().map_err(|_| anyhow!("a execução se perdeu"))?;
    let argv = texts(&exec.config, "Cmd");
    let view = json!({
        "ID": exec.id, "ContainerID": exec.container, "Running": now.running, "ExitCode": now.code, "Pid": now.pid,
        "OpenStdin": exec.yes("AttachStdin"), "OpenStdout": exec.yes("AttachStdout"), "OpenStderr": exec.yes("AttachStderr"),
        "CanRemove": false, "DetachKeys": "",
        "ProcessConfig": {"tty": exec.yes("Tty"), "entrypoint": argv.first(), "arguments": argv.get(1..), "privileged": exec.yes("Privileged"), "user": text(&exec.config, "User")},
    });
    drop(now);
    Ok(c.json(200, &view)?)
}
