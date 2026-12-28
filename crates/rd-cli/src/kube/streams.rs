//! O que o `kubectl` faz ao vivo em um pod: registros, comandos, conversa com
//! o programa e portas trazidas para o computador.

use std::io::{self, BufReader, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::os::unix::net::UnixStream;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rd_engine::container::attach;
use rd_engine::container::{exit_code_of, LogOptions};
use rd_engine::runtime;
use rd_engine::{ContainerRecord, Status};
use serde_json::{json, Value};
use sha1::{Digest, Sha1};

use super::api::{fail, Answer};
use super::store::{list, name, text};
use super::{base64, pods, probes, spdy, Cluster};
use crate::serve::exec::{open_terminal, own_session, set_size};
use crate::serve::http::{Conn, Request};

const STDIN: u8 = 0;
const STDOUT: u8 = 1;
const STDERR: u8 = 2;
const ERROR: u8 = 3;
const RESIZE: u8 = 4;
const CLOSE: u8 = 255;

/// O contêiner pedido, ou o principal.
fn chosen<'a>(pod: &'a Value, r: &'a Request) -> Answer<&'a str> {
    let all = || list(pod, "/spec/containers").iter().chain(list(pod, "/spec/initContainers")).map(|c| text(c, "/name"));
    let wanted = [r.q("container"), pod["metadata"]["annotations"]["kubectl.kubernetes.io/default-container"].as_str().unwrap_or("")].into_iter().find(|n| !n.is_empty());
    let found = wanted.map_or_else(|| all().next(), |w| all().find(|n| *n == w));
    found.ok_or_else(|| fail(400, "BadRequest", format!("container {} is not valid for pod {}", wanted.unwrap_or(""), name(pod))))
}

pub fn serve(c: &Cluster, pod: &Value, what: &str, r: &Request, conn: &mut Conn) -> Answer<()> {
    if what == "portforward" {
        return forward(c, pod, r, conn);
    }
    let wanted = chosen(pod, r)?;
    let previous = what == "log" && r.yes("previous");
    let Some(found) = pods::container_of(c, pod, wanted, previous) else {
        if previous {
            return Err(fail(400, "BadRequest", format!("previous terminated container \"{wanted}\" in pod \"{}\" not found", name(pod))));
        }
        let state = |s: &Value| (text(s, "/name") == wanted).then(|| text(s, "/state/waiting/reason").to_string());
        let why = list(pod, "/status/containerStatuses").iter().chain(list(pod, "/status/initContainerStatuses")).find_map(state).filter(|w| !w.is_empty());
        return Err(fail(400, "BadRequest", format!("container \"{wanted}\" in pod \"{}\" is waiting to start: {}", name(pod), why.unwrap_or_else(|| "ContainerCreating".into()))));
    };
    if what == "log" {
        return log(c, &found, r, conn);
    }
    if found.state.status != Status::Running {
        return Err(fail(500, "InternalError", format!("container \"{wanted}\" in pod \"{}\" is not running", name(pod))));
    }
    if !r.header("upgrade").eq_ignore_ascii_case("websocket") {
        return Err(fail(400, "BadRequest", "este kubectl é antigo demais para entrar em pods do Open RustDock; use a versão 1.31 ou mais nova"));
    }
    let protocol = r.header("sec-websocket-protocol").split(',').map(str::trim).find(|p| matches!(*p, "v5.channel.k8s.io" | "v4.channel.k8s.io"));
    let protocol = protocol.ok_or_else(|| fail(400, "BadRequest", "unable to upgrade: unsupported subprotocol"))?.to_string();
    let socket = open(r, conn, &protocol)?;
    let end = if what == "exec" { exec(c, &found, r, conn, &socket) } else { attach_to(c, &found, r, conn, &socket) };
    let status = match end {
        Ok(0) => json!({"metadata": {}, "status": "Success"}),
        Ok(code) => json!({"metadata": {}, "status": "Failure", "message": format!("command terminated with non-zero exit code: exit status {code}"), "reason": "NonZeroExitCode", "details": {"causes": [{"reason": "ExitCode", "message": code.to_string()}]}}),
        Err(e) => json!({"metadata": {}, "status": "Failure", "message": e.to_string(), "reason": "InternalError", "code": 500}),
    };
    let _ = socket.send(ERROR, status.to_string().as_bytes());
    socket.close();
    Ok(())
}

fn log(c: &Cluster, found: &ContainerRecord, r: &Request, conn: &mut Conn) -> Answer<()> {
    let ago = r.q("sinceSeconds").parse::<i64>().ok().map(|s| chrono::Utc::now() - chrono::Duration::seconds(s));
    let options = LogOptions { tail: r.q("tailLines").parse().ok(), follow: r.yes("follow"), since: ago.or_else(|| r.q("sinceTime").parse().ok()), ..Default::default() };
    let mut left = r.q("limitBytes").parse::<usize>().unwrap_or(usize::MAX);
    let stamps = r.yes("timestamps");
    let mut out = conn.stream(&[("Content-Type", "text/plain")])?;
    let mut fresh = true;
    let sent = c.engine.log_pieces(&found.config.id, &options, &mut |p| {
        let mut bytes = Vec::new();
        if stamps && fresh {
            bytes.extend(format!("{} ", p.time.as_deref().unwrap_or("-")).as_bytes());
        }
        bytes.extend(&p.bytes);
        bytes.truncate(left);
        left -= bytes.len();
        fresh = p.bytes.ends_with(b"\n");
        out.write_all(&bytes).is_ok() && left > 0 && !c.stopping()
    });
    sent.map_err(|e| fail(500, "InternalError", e.to_string()))?;
    Ok(out.finish()?)
}

/// Um WebSocket do nosso lado. Só mensagens de bytes.
struct Socket(Mutex<UnixStream>);

fn open(r: &Request, conn: &mut Conn, protocol: &str) -> Answer<Socket> {
    let key = r.header("sec-websocket-key");
    let accept = base64::encode(&Sha1::digest(format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11")));
    let stream = conn.websocket(&[("Sec-WebSocket-Accept", &accept), ("Sec-WebSocket-Protocol", protocol)])?;
    Ok(Socket(Mutex::new(stream)))
}

impl Socket {
    fn frame(&self, kind: u8, parts: &[&[u8]]) -> io::Result<()> {
        let size: usize = parts.iter().map(|p| p.len()).sum();
        let mut out = vec![0x80 | kind];
        match size {
            0..=125 => out.push(size as u8),
            126..=65535 => {
                out.push(126);
                out.extend((size as u16).to_be_bytes());
            }
            _ => {
                out.push(127);
                out.extend((size as u64).to_be_bytes());
            }
        }
        parts.iter().for_each(|p| out.extend(*p));
        self.0.lock().unwrap().write_all(&out)
    }

    /// Um pedaço de um dos canais.
    fn send(&self, channel: u8, bytes: &[u8]) -> io::Result<()> {
        self.frame(2, &[&[channel], bytes])
    }

    fn close(&self) {
        let _ = self.frame(8, &[&1000u16.to_be_bytes()]);
        let _ = self.0.lock().unwrap().shutdown(Shutdown::Write);
    }

    /// A próxima mensagem inteira; nada quando o outro lado saiu.
    fn next(&self, from: &mut impl Read) -> io::Result<Option<Vec<u8>>> {
        let mut message = Vec::new();
        loop {
            let mut head = [0; 2];
            if from.read_exact(&mut head).is_err() {
                return Ok(None);
            }
            let (last, kind) = (head[0] & 0x80 != 0, head[0] & 15);
            let size = match head[1] & 127 {
                126 => {
                    let mut n = [0; 2];
                    from.read_exact(&mut n)?;
                    u64::from(u16::from_be_bytes(n))
                }
                127 => {
                    let mut n = [0; 8];
                    from.read_exact(&mut n)?;
                    u64::from_be_bytes(n)
                }
                n => u64::from(n),
            };
            if size + message.len() as u64 > 32 << 20 {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "mensagem grande demais"));
            }
            let mut mask = [0; 4];
            if head[1] & 0x80 != 0 {
                from.read_exact(&mut mask)?;
            }
            let mut bytes = vec![0; size as usize];
            from.read_exact(&mut bytes)?;
            bytes.iter_mut().enumerate().for_each(|(i, b)| *b ^= mask[i % 4]);
            match kind {
                8 => return Ok(None),
                9 => self.frame(10, &[&bytes])?,
                10 => {}
                _ => {
                    message.extend(bytes);
                    if last {
                        return Ok(Some(message));
                    }
                }
            }
        }
    }
}

fn size_of(bytes: &[u8]) -> Option<(u16, u16)> {
    let v: Value = serde_json::from_slice(bytes).ok()?;
    Some((v["Height"].as_u64()? as u16, v["Width"].as_u64()? as u16))
}

fn exec(c: &Cluster, found: &ContainerRecord, r: &Request, conn: &mut Conn, socket: &Socket) -> io::Result<i32> {
    let (tty, input) = (r.yes("tty"), r.yes("stdin"));
    let argv = r.all("command");
    let mut cmd = std::process::Command::new("/proc/self/exe");
    cmd.arg("exec").env("RUSTDOCK_HOME", c.engine.store.root()).args(tty.then_some("--tty")).arg(&found.config.id).args(&argv);
    own_session(&mut cmd, tty);
    let reader: &mut BufReader<UnixStream> = &mut conn.reader;
    let peer = reader.get_ref().try_clone()?;
    if tty {
        let (mut master, slave) = open_terminal()?;
        let mut child = cmd.stdin(slave.try_clone()?).stdout(slave.try_clone()?).stderr(slave).spawn()?;
        // O comando guarda o outro lado do terminal, que precisa fechar.
        drop(cmd);
        let mut keys = master.try_clone()?;
        let pid = child.id() as i32;
        return std::thread::scope(|scope| {
            scope.spawn(move || {
                while let Ok(Some(message)) = socket.next(reader) {
                    match message.split_first() {
                        Some((&STDIN, bytes)) if input => drop(keys.write_all(bytes)),
                        Some((&RESIZE, bytes)) => drop(size_of(bytes).map(|(rows, cols)| set_size(&keys, rows, cols))),
                        _ => {}
                    }
                }
                // Fecharam a janela: o programa recebe o mesmo aviso.
                unsafe { libc::kill(pid, libc::SIGHUP) };
            });
            let mut buffer = [0; 16 * 1024];
            while let Ok(n @ 1..) = master.read(&mut buffer) {
                if socket.send(STDOUT, &buffer[..n]).is_err() {
                    break;
                }
            }
            let code = child.wait().map(exit_code_of);
            let _ = peer.shutdown(Shutdown::Read);
            code
        });
    }
    let mut child = cmd.stdin(if input { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let (mut stdin, stdout, stderr) = (child.stdin.take(), child.stdout.take(), child.stderr.take());
    let pid = child.id() as i32;
    std::thread::scope(|scope| {
        scope.spawn(move || {
            while let Ok(Some(message)) = socket.next(reader) {
                match message.split_first() {
                    Some((&STDIN, bytes)) => {
                        if stdin.as_mut().is_some_and(|s| s.write_all(bytes).is_err()) {
                            stdin = None;
                        }
                    }
                    Some((&CLOSE, [STDIN])) => stdin = None,
                    _ => {}
                }
            }
            drop(stdin);
            unsafe { libc::kill(pid, libc::SIGHUP) };
        });
        let copy = |channel: u8, from: Option<Box<dyn Read + Send>>| {
            scope.spawn(move || {
                let (Some(mut from), mut buffer) = (from, [0; 16 * 1024]) else { return };
                while let Ok(n @ 1..) = from.read(&mut buffer) {
                    if socket.send(channel, &buffer[..n]).is_err() {
                        break;
                    }
                }
            })
        };
        let copies = [copy(STDOUT, stdout.map(|s| Box::new(s) as _)), copy(STDERR, stderr.map(|s| Box::new(s) as _))];
        copies.into_iter().for_each(|c| drop(c.join()));
        let code = child.wait().map(exit_code_of);
        let _ = peer.shutdown(Shutdown::Read);
        code
    })
}

fn attach_to(c: &Cluster, found: &ContainerRecord, r: &Request, conn: &mut Conn, socket: &Socket) -> io::Result<i32> {
    let mut hub = runtime::attach(&c.engine, &found.config.id).map_err(io::Error::other)?;
    let (mut keys, reader) = (hub.try_clone()?, &mut conn.reader);
    let peer = reader.get_ref().try_clone()?;
    let input = r.yes("stdin");
    std::thread::scope(|scope| {
        scope.spawn(move || {
            while let Ok(Some(message)) = socket.next(reader) {
                let sent = match message.split_first() {
                    Some((&STDIN, bytes)) if input => attach::write_frame(&mut keys, attach::INPUT, bytes),
                    Some((&RESIZE, bytes)) => size_of(bytes).map_or(Ok(()), |(rows, cols)| attach::write_frame(&mut keys, attach::RESIZE, &attach::size_bytes(rows, cols))),
                    Some((&CLOSE, [STDIN])) if input => attach::write_frame(&mut keys, attach::END, &[]),
                    _ => Ok(()),
                };
                if sent.is_err() {
                    break;
                }
            }
            let _ = keys.shutdown(Shutdown::Both);
        });
        while let Ok(Some((stream, bytes))) = attach::read_frame(&mut hub) {
            if socket.send(if stream == 2 { STDERR } else { STDOUT }, &bytes).is_err() {
                break;
            }
        }
        let _ = hub.shutdown(Shutdown::Both);
        let _ = peer.shutdown(Shutdown::Read);
    });
    Ok(0)
}

/// Mensagens de um WebSocket lidas como um fio só de bytes.
struct Wire<'a, R> {
    socket: &'a Socket,
    from: R,
    rest: io::Cursor<Vec<u8>>,
}

impl<R: Read> Read for Wire<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            let n = self.rest.read(buffer)?;
            if n > 0 || buffer.is_empty() {
                return Ok(n);
            }
            match self.socket.next(&mut self.from)? {
                Some(message) => self.rest = io::Cursor::new(message),
                None => return Ok(0),
            }
        }
    }
}

/// A porta como ela é lá dentro, até as que só atendem em `localhost`.
fn connect(pid: i32, port: u16) -> io::Result<TcpStream> {
    let try_one = |host: &'static str| move || TcpStream::connect_timeout(&(host.parse::<std::net::IpAddr>().map_err(io::Error::other)?, port).into(), Duration::from_secs(5));
    runtime::in_net(pid, try_one("127.0.0.1")).or_else(|first| runtime::in_net(pid, try_one("::1")).map_err(|_| first))
}

fn forward(c: &Cluster, pod: &Value, r: &Request, conn: &mut Conn) -> Answer<()> {
    const PROTOCOL: &str = "SPDY/3.1+portforward.k8s.io";
    let first = list(pod, "/spec/containers").iter().find_map(|s| pods::container_of(c, pod, text(s, "/name"), false)).and_then(|r| r.state.pid.filter(|_| r.state.status.is_active()));
    let pid = first.ok_or_else(|| fail(500, "InternalError", format!("unable to forward port because pod is not running. Current status={}", text(pod, "/status/phase"))))?;
    if !r.header("sec-websocket-protocol").contains(PROTOCOL) {
        return Err(fail(400, "BadRequest", "este kubectl é antigo demais para trazer portas do Open RustDock; use a versão 1.31 ou mais nova"));
    }
    let socket = open(r, conn, PROTOCOL)?;
    let send = |bytes: &[u8]| socket.frame(2, &[bytes]);
    let mut wire = Wire { socket: &socket, from: &mut conn.reader, rest: io::Cursor::default() };
    let known = list(pod, "/spec/containers").first().cloned().unwrap_or_default();
    std::thread::scope(|scope| {
        let mut session = spdy::Session::default();
        let mut errors: std::collections::HashMap<String, u32> = Default::default();
        let mut open: std::collections::HashMap<u32, Arc<TcpStream>> = Default::default();
        // Todos os que ainda respondem, mesmo os que já ouviram tudo.
        let mut alive: Vec<std::sync::Weak<TcpStream>> = Vec::new();
        while let Ok(Some(frame)) = session.read(&mut wire) {
            match frame {
                spdy::Frame::Open { id, headers } => {
                    let of = |k: &str| headers.get(k).cloned().unwrap_or_default();
                    if send(&session.accept(id)).is_err() {
                        break;
                    }
                    if of("streamtype") == "error" {
                        errors.insert(of("requestid"), id);
                        continue;
                    }
                    let error = errors.remove(&of("requestid")).unwrap_or(0);
                    let port = probes::port(&known, &json!(of("port"))).unwrap_or(0);
                    match connect(pid, port) {
                        Ok(stream) => {
                            let stream = Arc::new(stream);
                            let _ = stream.set_nodelay(true);
                            open.insert(id, stream.clone());
                            alive.retain(|s| s.strong_count() > 0);
                            alive.push(Arc::downgrade(&stream));
                            scope.spawn(move || {
                                let mut buffer = [0; 16 * 1024];
                                while let Ok(n @ 1..) = (&*stream).read(&mut buffer) {
                                    if send(&spdy::data(id, &buffer[..n], false)).is_err() {
                                        break;
                                    }
                                }
                                let _ = send(&spdy::data(id, &[], true));
                                let _ = send(&spdy::data(error, &[], true));
                            });
                        }
                        Err(e) => {
                            let _ = send(&spdy::data(error, format!("não deu para falar com a porta {port} do pod: {e}").as_bytes(), true));
                            let _ = send(&spdy::data(id, &[], true));
                        }
                    }
                }
                spdy::Frame::Data { id, bytes, last } => {
                    let Some(stream) = open.get(&id) else { continue };
                    let lost = (&**stream).write_all(&bytes).is_err();
                    if last || lost {
                        let _ = stream.shutdown(if lost { Shutdown::Both } else { Shutdown::Write });
                        open.remove(&id);
                    }
                }
                spdy::Frame::Reset { id } => drop(open.remove(&id).map(|s| s.shutdown(Shutdown::Both))),
                spdy::Frame::Ping(echo) => drop(send(&echo)),
                spdy::Frame::Other => {}
            }
        }
        alive.iter().filter_map(std::sync::Weak::upgrade).for_each(|s| drop(s.shutdown(Shutdown::Both)));
    });
    socket.close();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_in_pieces() {
        let (ours, mut theirs) = UnixStream::pair().unwrap();
        let socket = Socket(Mutex::new(ours));
        // `abc` com máscara, em dois pedaços e com um ping no meio.
        let wire = [0x02, 0x82, 1, 2, 3, 4, b'a' ^ 1, b'b' ^ 2, 0x89, 0x80, 0, 0, 0, 0, 0x80, 0x81, 9, 9, 9, 9, b'c' ^ 9, 0x88, 0x80, 0, 0, 0, 0];
        let mut from = &wire[..];
        assert_eq!(socket.next(&mut from).unwrap().as_deref(), Some(&b"abc"[..]));
        assert_eq!(socket.next(&mut from).unwrap(), None);
        socket.send(STDOUT, b"oi").unwrap();
        let mut got = [0; 7];
        theirs.read_exact(&mut got).unwrap();
        assert_eq!(got, [0x8a, 0, 0x82, 3, 1, b'o', b'i']);
    }
}
