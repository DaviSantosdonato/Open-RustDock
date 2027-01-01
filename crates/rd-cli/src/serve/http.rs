//! O pouco de HTTP 1.1 que a API do Docker usa: pedidos com corpo de tamanho
//! certo ou em pedaços, respostas em pedaços e a conexão entregue inteira.

use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;

use anyhow::{Context, Result};
use serde_json::Value;

use crate::team::Who;

const MAX_HEAD: usize = 256 * 1024;
const MAX_JSON: u64 = 16 * 1024 * 1024;

pub struct Request {
    pub method: String,
    /// Sem a versão da API na frente.
    pub path: String,
    query: Vec<(String, String)>,
    headers: BTreeMap<String, String>,
}

impl Request {
    /// Um valor do endereço, ou nada.
    pub fn q(&self, name: &str) -> &str {
        self.query.iter().find(|(k, _)| k == name).map_or("", |(_, v)| v)
    }

    pub fn set(&mut self, name: &str, value: String) {
        self.query.retain(|(k, _)| k != name);
        self.query.push((name.into(), value));
    }

    pub fn all(&self, name: &str) -> Vec<String> {
        self.query.iter().filter(|(k, _)| k == name).map(|(_, v)| v.clone()).collect()
    }

    pub fn yes(&self, name: &str) -> bool {
        !matches!(self.q(name).to_ascii_lowercase().as_str(), "" | "0" | "false" | "no" | "none")
    }

    pub fn some(&self, name: &str) -> Option<String> {
        Some(self.q(name).to_string()).filter(|v| !v.is_empty())
    }

    /// O mesmo pedido, para repassar a outro servidor com a chave dele.
    pub fn again(&self, key: &str) -> String {
        let safe = |text: &str| -> String { text.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { char::from(b).to_string() } else { format!("%{b:02X}") }).collect() };
        let path: Vec<String> = self.path.split('/').map(safe).collect();
        let query: Vec<String> = self.query.iter().map(|(k, v)| format!("{}={}", safe(k), safe(v))).collect();
        let mut out = format!("{} {}?{} HTTP/1.1\r\nHost: rustdock\r\nAuthorization: Bearer {key}\r\n", self.method, path.join("/"), query.join("&"));
        let live = !self.header("upgrade").is_empty();
        for (name, value) in self.headers.iter().filter(|(n, _)| !matches!(n.as_str(), "host" | "authorization" | "content-length" | "transfer-encoding" | "expect") && (live || *n != "connection")) {
            out.push_str(&format!("{name}: {value}\r\n"));
        }
        if !live {
            out.push_str("Connection: close\r\n");
        }
        out + "\r\n"
    }

    pub fn header(&self, name: &str) -> &str {
        self.headers.get(name).map_or("", String::as_str)
    }
}

fn decode(text: &str, plus: bool) -> String {
    let (bytes, mut out, mut i) = (text.as_bytes(), Vec::new(), 0);
    while i < bytes.len() {
        let hex = text.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok());
        match (bytes[i], hex) {
            (b'%', Some(byte)) => {
                out.push(byte);
                i += 2;
            }
            (b'+', _) if plus => out.push(b' '),
            (byte, _) => out.push(byte),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `/v1.47/info` e `/info` são o mesmo.
fn without_version(path: &str) -> &str {
    let rest = path.strip_prefix("/v").and_then(|r| r.split_once('/'));
    match rest {
        Some((version, _)) if !version.is_empty() && version.bytes().all(|b| b.is_ascii_digit() || b == b'.') => &path[2 + version.len()..],
        _ => path,
    }
}

enum Body {
    Exact(u64),
    Chunked { left: u64, over: bool },
}

pub struct Conn {
    pub reader: BufReader<UnixStream>,
    stream: UnixStream,
    body: Body,
    /// A resposta a este pedido já começou.
    pub started: bool,
    pub keep: bool,
    pub who: Who,
    /// De que trata o pedido, quando só o corpo diz. Vai para o histórico.
    pub note: String,
    /// O que deu errado depois de a resposta começar.
    pub trouble: Option<String>,
    /// Nada é respondido antes de isto dizer que sim.
    pub hold: Option<Box<dyn Fn() -> bool + Send>>,
}

/// O outro lado foi embora de vez. Fechar só o que ele manda não conta.
pub fn gone(stream: &UnixStream) -> bool {
    let mut fd = libc::pollfd { fd: stream.as_raw_fd(), events: 0, revents: 0 };
    unsafe { libc::poll(&mut fd, 1, 0) > 0 && fd.revents & (libc::POLLHUP | libc::POLLERR) != 0 }
}

fn bad(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why)
}

impl Conn {
    pub fn new(stream: UnixStream) -> io::Result<Conn> {
        Conn::of(stream, Who::here("programa"))
    }

    pub fn of(stream: UnixStream, who: Who) -> io::Result<Conn> {
        Ok(Conn { reader: BufReader::new(stream.try_clone()?), stream, body: Body::Exact(0), started: false, keep: true, who, note: String::new(), trouble: None, hold: None })
    }

    fn line(&mut self) -> io::Result<String> {
        let mut line = Vec::new();
        (&mut self.reader).take(MAX_HEAD as u64).read_until(b'\n', &mut line)?;
        if line.len() >= MAX_HEAD {
            return Err(bad("cabeçalho grande demais"));
        }
        Ok(String::from_utf8_lossy(&line).trim_end_matches(['\r', '\n']).to_string())
    }

    pub fn next_request(&mut self) -> io::Result<Option<Request>> {
        // O que o pedido passado mandou e ninguém leu.
        io::copy(self, &mut io::sink())?;
        self.started = false;
        self.note.clear();
        self.trouble = None;
        let first = self.line()?;
        let mut words = first.split(' ');
        let (Some(method), Some(target), Some(version)) = (words.next(), words.next(), words.next()) else { return Ok(None) };
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let mut headers = BTreeMap::new();
        loop {
            let line = self.line()?;
            if line.is_empty() {
                break;
            }
            if headers.len() > 200 {
                return Err(bad("cabeçalhos demais"));
            }
            if let Some((name, value)) = line.split_once(':') {
                headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
            }
        }
        let pairs = query.split('&').filter(|p| !p.is_empty()).map(|p| p.split_once('=').unwrap_or((p, "")));
        let request = Request {
            method: method.to_string(),
            path: decode(without_version(path), false),
            query: pairs.map(|(k, v)| (decode(k, true), decode(v, true))).collect(),
            headers,
        };
        self.body = if request.header("transfer-encoding").eq_ignore_ascii_case("chunked") {
            Body::Chunked { left: 0, over: false }
        } else {
            Body::Exact(request.header("content-length").parse().unwrap_or(0))
        };
        self.keep = version == "HTTP/1.1" && !request.header("connection").eq_ignore_ascii_case("close");
        if request.header("expect").eq_ignore_ascii_case("100-continue") {
            self.stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
        }
        Ok(Some(request))
    }

    /// O corpo em JSON; vazio vale como nada.
    pub fn body(&mut self) -> Result<Value> {
        let mut bytes = Vec::new();
        self.take(MAX_JSON).read_to_end(&mut bytes)?;
        if bytes.iter().all(u8::is_ascii_whitespace) {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&bytes).context("pedido inválido")
    }

    pub fn head(&mut self, status: u16, headers: &[(&str, &str)]) -> io::Result<()> {
        if self.hold.as_ref().is_some_and(|ready| !ready()) {
            return Err(io::Error::other("a resposta não vale mais"));
        }
        self.started = true;
        let word = match status {
            101 => "UPGRADED",
            200 => "OK",
            201 => "Created",
            202 => "Accepted",
            204 => "No Content",
            206 => "Partial Content",
            304 => "Not Modified",
            400 => "Bad Request",
            401 => "Unauthorized",
            403 => "Forbidden",
            404 => "Not Found",
            405 => "Method Not Allowed",
            409 => "Conflict",
            410 => "Gone",
            413 => "Content Too Large",
            421 => "Misdirected Request",
            415 => "Unsupported Media Type",
            416 => "Range Not Satisfiable",
            422 => "Unprocessable Entity",
            429 => "Too Many Requests",
            503 => "Service Unavailable",
            _ => "Internal Server Error",
        };
        let mut head = format!("HTTP/1.1 {status} {word}\r\nApi-Version: {}\r\nServer: RustDock/{} (linux)\r\n", super::API, env!("CARGO_PKG_VERSION"));
        for (name, value) in headers {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        head.push_str("\r\n");
        self.stream.write_all(head.as_bytes())
    }

    pub fn json(&mut self, status: u16, value: &Value) -> io::Result<()> {
        let mut bytes = serde_json::to_vec(value)?;
        bytes.push(b'\n');
        self.head(status, &[("Content-Type", "application/json"), ("Content-Length", &bytes.len().to_string())])?;
        self.stream.write_all(&bytes)
    }

    pub fn empty(&mut self, status: u16) -> io::Result<()> {
        self.head(status, if status == 200 || status == 201 { &[("Content-Length", "0")] } else { &[] })
    }

    /// O cabeçalho e o corpo, já com o tamanho dele.
    pub fn reply(&mut self, status: u16, headers: &[(&str, &str)], body: &[u8]) -> io::Result<()> {
        let (size, mut all) = (body.len().to_string(), headers.to_vec());
        if status != 204 && !headers.iter().any(|h| h.0 == "Content-Length") {
            all.push(("Content-Length", &size));
        }
        self.head(status, &all)?;
        self.stream.write_all(body)
    }

    /// Só o cabeçalho, com o que o `HEAD` quer saber.
    pub fn only_head(&mut self, headers: &[(&str, &str)]) -> io::Result<()> {
        self.head(200, headers)
    }

    pub fn text(&mut self, text: &str, headers: &[(&str, &str)]) -> io::Result<()> {
        let size = text.len().to_string();
        self.head(200, &[headers, &[("Content-Type", "text/plain; charset=utf-8"), ("Content-Length", &size)]].concat())?;
        self.stream.write_all(text.as_bytes())
    }

    pub fn typed(&mut self, text: &str, kind: &str) -> io::Result<()> {
        self.head(200, &[("Content-Type", kind), ("Content-Length", &text.len().to_string())])?;
        self.stream.write_all(text.as_bytes())
    }

    /// Resposta em pedaços, cada um enviado na hora.
    pub fn stream(&mut self, headers: &[(&str, &str)]) -> io::Result<Chunks> {
        self.head(200, &[headers, &[("Transfer-Encoding", "chunked")]].concat())?;
        Ok(Chunks { to: self.stream.try_clone()? })
    }

    /// Outro nome para a conexão, para ver se ela ainda está de pé.
    pub fn peer(&self) -> io::Result<UnixStream> {
        self.stream.try_clone()
    }

    /// Entrega a conexão inteira a quem vai responder: o que já chegou e o resto.
    pub fn hand_over(&mut self) -> io::Result<(Vec<u8>, UnixStream)> {
        (self.keep, self.started, self.body) = (false, true, Body::Exact(0));
        Ok((self.reader.buffer().to_vec(), self.stream.try_clone()?))
    }

    /// Passa a falar WebSocket.
    pub fn websocket(&mut self, headers: &[(&str, &str)]) -> io::Result<UnixStream> {
        self.keep = false;
        self.body = Body::Exact(0);
        self.head(101, &[headers, &[("Connection", "Upgrade"), ("Upgrade", "websocket")]].concat())?;
        self.stream.try_clone()
    }

    /// Daqui para a frente a conexão é só bytes, nos dois sentidos.
    pub fn take_over(&mut self, request: &Request, kind: &str) -> io::Result<UnixStream> {
        self.keep = false;
        self.body = Body::Exact(0);
        if request.header("upgrade").is_empty() {
            self.head(200, &[("Content-Type", kind)])?;
        } else {
            self.head(101, &[("Content-Type", kind), ("Connection", "Upgrade"), ("Upgrade", request.header("upgrade"))])?;
        }
        self.stream.try_clone()
    }
}

/// O corpo do pedido, até o fim dele.
impl Read for Conn {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if let Body::Chunked { left: 0, over: false } = self.body {
            let mut line = self.line()?;
            if line.is_empty() {
                line = self.line()?;
            }
            let size = line.split(';').next().unwrap_or("").trim();
            let left = u64::from_str_radix(size, 16).map_err(|_| bad("pedaço sem tamanho"))?;
            if left == 0 {
                while !self.line()?.is_empty() {}
            }
            self.body = Body::Chunked { left, over: left == 0 };
        }
        let left = match &mut self.body {
            Body::Exact(left) | Body::Chunked { left, .. } => left,
        };
        let most = buffer.len().min(usize::try_from(*left).unwrap_or(usize::MAX));
        if most == 0 {
            return Ok(0);
        }
        let n = self.reader.read(&mut buffer[..most])?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        *left -= n as u64;
        Ok(n)
    }
}

pub struct Chunks {
    to: UnixStream,
}

impl Chunks {
    pub fn json(&mut self, value: &Value) -> io::Result<()> {
        let mut bytes = serde_json::to_vec(value)?;
        bytes.extend(b"\r\n");
        self.write_all(&bytes)
    }

    pub fn finish(mut self) -> io::Result<()> {
        self.to.write_all(b"0\r\n\r\n")
    }

    pub fn peer(&self) -> &UnixStream {
        &self.to
    }
}

impl Write for Chunks {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if !bytes.is_empty() {
            let mut packet = format!("{:x}\r\n", bytes.len()).into_bytes();
            packet.extend(bytes);
            packet.extend(b"\r\n");
            self.to.write_all(&packet)?;
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(wire: &[u8]) -> Conn {
        let (mut client, server) = UnixStream::pair().unwrap();
        client.write_all(wire).unwrap();
        Conn::new(server).unwrap()
    }

    #[test]
    fn reads_requests_one_after_the_other() {
        let mut c = ask(b"POST /v1.47/a%2Fb?t=x%20y&t=z+w&f HTTP/1.1\r\nContent-Length: 4\r\n\r\n{\"a\"POST /version HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n3\r\n[1,\r\n2;x=y\r\n2]\r\n0\r\n\r\nGET /_ping HTTP/1.0\r\n\r\n");
        let r = c.next_request().unwrap().unwrap();
        assert_eq!((r.path.as_str(), r.all("t"), r.yes("f")), ("/a/b", vec!["x y".to_string(), "z w".into()], false));
        // O corpo do primeiro ninguém leu.
        let r = c.next_request().unwrap().unwrap();
        assert_eq!((r.path.as_str(), c.body().unwrap()), ("/version", serde_json::json!([1, 2])));
        assert_eq!(c.next_request().unwrap().unwrap().path, "/_ping");
        assert!(!c.keep);
        assert!(c.next_request().unwrap().is_none());
    }

    #[test]
    fn the_same_request_again() {
        let mut c = ask(b"GET /a%2Fb/log?x=a%20b&x=%26 HTTP/1.1\r\nAuthorization: Bearer minha\r\nAccept: z\r\nConnection: keep-alive\r\n\r\n");
        let sent = c.next_request().unwrap().unwrap().again("dele");
        assert!(sent.starts_with("GET /a/b/log?x=a%20b&x=%26 HTTP/1.1\r\n") && sent.ends_with("accept: z\r\nConnection: close\r\n\r\n"), "{sent}");
        assert!(sent.contains("Bearer dele") && !sent.contains("minha"));
    }

    #[test]
    fn versions_and_escapes() {
        assert_eq!((without_version("/v1.24/info"), without_version("/volumes"), without_version("/v1.2")), ("/info", "/volumes", "/v1.2"));
        assert_eq!((decode("a%2", true), decode("%C3%A7+", false)), ("a%2".into(), "ç+".into()));
    }
}
