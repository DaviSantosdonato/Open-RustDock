//! gRPC dos dois lados: cada mensagem vai com 5 bytes na frente, em cima do
//! HTTP/2, e o resultado vem nos cabeçalhos do fim.

use std::future::poll_fn;
use std::sync::OnceLock;

use bytes::{Buf, Bytes, BytesMut};
use h2::client::ResponseFuture;
use h2::{Reason, RecvStream, SendStream};
use http::{HeaderMap, HeaderValue, Request, Response};
use prost::Message;
use tokio::runtime::Runtime;

pub const UNKNOWN: i32 = 2;
pub const NOT_FOUND: i32 = 5;
pub const UNIMPLEMENTED: i32 = 12;
const CANCELED: i32 = 1;
const UNAVAILABLE: i32 = 14;
const MAX_MESSAGE: usize = 64 * 1024 * 1024;

#[derive(Clone, Debug)]
pub struct Fault {
    pub code: i32,
    pub text: String,
}

pub type Result<T> = std::result::Result<T, Fault>;

pub fn fault(code: i32, text: impl Into<String>) -> Fault {
    Fault { code, text: text.into() }
}

impl From<h2::Error> for Fault {
    fn from(e: h2::Error) -> Fault {
        let code = if e.reason() == Some(Reason::CANCEL) { CANCELED } else { UNAVAILABLE };
        fault(code, format!("a conversa caiu: {e}"))
    }
}

impl From<Fault> for rd_core::Error {
    fn from(f: Fault) -> Self {
        rd_core::Error::other(f.text)
    }
}

/// Onde rodam as conversas. O build em si fica em uma thread comum.
pub fn runtime() -> &'static Runtime {
    static RUNTIME: OnceLock<Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        let made = tokio::runtime::Builder::new_multi_thread().worker_threads(2).thread_name("grpc").enable_all().build();
        made.expect("o sistema não deixou abrir threads")
    })
}

/// As mensagens que chegam.
pub struct Input {
    /// A resposta pode só começar depois de tudo o que vamos mandar.
    waiting: Option<ResponseFuture>,
    body: Option<RecvStream>,
    buffer: BytesMut,
    trailers: Option<HeaderMap>,
}

impl Input {
    pub fn new(body: RecvStream) -> Input {
        Input { waiting: None, body: Some(body), buffer: BytesMut::new(), trailers: None }
    }

    async fn chunk(&mut self) -> Result<Option<Bytes>> {
        if let Some(response) = self.waiting.take() {
            let (head, body) = response.await?.into_parts();
            // Um erro logo de cara vem sem corpo, e o motivo no começo.
            outcome(&head.headers)?;
            self.body = Some(body);
        }
        let Some(body) = &mut self.body else { return Ok(None) };
        if let Some(chunk) = body.data().await {
            let chunk = chunk?;
            let _ = body.flow_control().release_capacity(chunk.len());
            return Ok(Some(chunk));
        }
        if self.trailers.is_none() {
            self.trailers = Some(body.trailers().await?.unwrap_or_default());
        }
        Ok(None)
    }

    /// A próxima, ou nada quando o outro lado terminou bem.
    pub async fn next<M: Message + Default>(&mut self) -> Result<Option<M>> {
        loop {
            if self.buffer.len() >= 5 {
                let size = u32::from_be_bytes([self.buffer[1], self.buffer[2], self.buffer[3], self.buffer[4]]) as usize;
                if self.buffer[0] != 0 || size > MAX_MESSAGE {
                    return Err(fault(UNKNOWN, "mensagem compactada ou grande demais"));
                }
                if self.buffer.len() >= 5 + size {
                    self.buffer.advance(5);
                    let message = M::decode(self.buffer.split_to(size)).map_err(|e| fault(UNKNOWN, format!("mensagem estragada: {e}")))?;
                    return Ok(Some(message));
                }
            }
            match self.chunk().await? {
                Some(chunk) => self.buffer.extend_from_slice(&chunk),
                None => return self.trailers.as_ref().map_or(Ok(None), |t| outcome(t).map(|()| None)),
            }
        }
    }

    /// Quando só pode vir uma.
    pub async fn one<M: Message + Default>(&mut self) -> Result<M> {
        self.next().await?.ok_or_else(|| fault(UNKNOWN, "faltou a mensagem"))
    }
}

/// O que os cabeçalhos do fim dizem. Um pedido não traz nenhum.
fn outcome(headers: &HeaderMap) -> Result<()> {
    let get = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    match get("grpc-status").and_then(|c| c.parse().ok()) {
        None | Some(0) => Ok(()),
        Some(code) => Err(fault(code, unescape(get("grpc-message").unwrap_or("erro sem explicação")))),
    }
}

/// As mensagens que saem.
pub struct Output(SendStream<Bytes>);

impl Output {
    pub async fn send(&mut self, message: &impl Message) -> Result<()> {
        let size = message.encoded_len();
        let mut all = BytesMut::with_capacity(5 + size);
        all.extend_from_slice(&[0]);
        all.extend_from_slice(&(size as u32).to_be_bytes());
        message.encode(&mut all).map_err(|e| fault(UNKNOWN, e.to_string()))?;
        let mut all = all.freeze();
        while !all.is_empty() {
            self.0.reserve_capacity(all.len().min(256 * 1024));
            let room = poll_fn(|cx| self.0.poll_capacity(cx)).await.ok_or_else(|| fault(CANCELED, "o outro lado desistiu"))??;
            self.0.send_data(all.split_to(room.min(all.len())), false)?;
        }
        Ok(())
    }

    /// Não vou mandar mais nada.
    pub fn finish(&mut self) -> Result<()> {
        Ok(self.0.send_data(Bytes::new(), true)?)
    }

    /// Termina a resposta de um pedido.
    pub fn end(mut self, result: Result<()>) {
        let _ = self.0.send_trailers(status(&result));
    }

    /// Espera quem pediu desistir.
    pub async fn dropped(&mut self) {
        let _ = poll_fn(|cx| self.0.poll_reset(cx)).await;
    }
}

fn status(result: &Result<()>) -> HeaderMap {
    let (code, text) = result.as_ref().err().map_or((0, ""), |f| (f.code, f.text.as_str()));
    let mut headers = HeaderMap::new();
    headers.insert("grpc-status", HeaderValue::from(code));
    if let Ok(text) = HeaderValue::from_str(&escape(text)) {
        headers.insert("grpc-message", text);
    }
    headers
}

/// O texto do erro vai em um cabeçalho, que só aceita letras simples.
fn escape(text: &str) -> String {
    let plain = |b: u8| (b' '..=b'~').contains(&b) && b != b'%';
    text.bytes().take(8000).map(|b| if plain(b) { char::from(b).to_string() } else { format!("%{b:02X}") }).collect()
}

fn unescape(text: &str) -> String {
    let (bytes, mut out, mut i) = (text.as_bytes(), Vec::new(), 0);
    while i < bytes.len() {
        let hex = text.get(i + 1..i + 3).filter(|_| bytes[i] == b'%').and_then(|h| u8::from_str_radix(h, 16).ok());
        out.push(hex.unwrap_or(bytes[i]));
        i += if hex.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Começa a resposta a um pedido.
pub fn accept(respond: &mut h2::server::SendResponse<Bytes>) -> Result<Output> {
    let head = Response::builder().header("content-type", "application/grpc").body(()).map_err(|e| fault(UNKNOWN, e.to_string()))?;
    Ok(Output(respond.send_response(head, false)?))
}

/// Faz um pedido no programa do outro lado: devolve por onde mandar e receber.
pub async fn call(to: &h2::client::SendRequest<Bytes>, method: &str, headers: HeaderMap) -> Result<(Output, Input)> {
    let mut request = Request::post(format!("http://localhost/{method}")).header("content-type", "application/grpc").header("te", "trailers");
    if let Some(all) = request.headers_mut() {
        all.extend(headers);
    }
    let request = request.body(()).map_err(|e| fault(UNKNOWN, e.to_string()))?;
    let (response, output) = to.clone().ready().await?.send_request(request, false)?;
    Ok((Output(output), Input { waiting: Some(response), body: None, buffer: BytesMut::new(), trailers: None }))
}

/// Um pedido com uma mensagem de cada lado.
pub async fn ask<A: Message + Default>(to: &h2::client::SendRequest<Bytes>, method: &str, headers: HeaderMap, message: &impl Message) -> Result<A> {
    let (mut output, mut input) = call(to, method, headers).await?;
    // Quem recusa o pedido pode nem ler a mensagem: o motivo vem na resposta.
    let sent = output.send(message).await.and_then(|()| output.finish());
    let answer = input.one().await;
    let answer = if answer.is_err() { answer } else { sent.and(answer) }?;
    input.next::<A>().await?;
    Ok(answer)
}

#[cfg(test)]
mod tests {
    use super::super::wire::{Bytes as Piece, Name};
    use super::*;

    #[test]
    fn error_texts_survive() {
        for text in ["", "não achei 100% disso\n", "ok"] {
            assert_eq!(unescape(&escape(text)), text);
        }
    }

    #[test]
    fn talks_both_ways() {
        runtime().block_on(async {
            let (here, there) = tokio::io::duplex(4096);
            tokio::spawn(async move {
                let mut conn = h2::server::handshake(there).await.unwrap();
                while let Some(Ok((request, mut respond))) = conn.accept().await {
                    tokio::spawn(async move {
                        let path = request.uri().path().to_string();
                        let mut input = Input::new(request.into_body());
                        let mut output = accept(&mut respond).unwrap();
                        if path == "/nao" {
                            return output.end(Err(fault(NOT_FOUND, "não tem")));
                        }
                        // Só responde depois de ler tudo.
                        let mut all = Vec::new();
                        while let Some(piece) = input.next::<Piece>().await.unwrap() {
                            all.extend(piece.data);
                        }
                        output.send(&Name { name: all.len().to_string() }).await.unwrap();
                        output.end(Ok(()));
                    });
                }
            });
            let (client, conn) = h2::client::handshake(here).await.unwrap();
            tokio::spawn(conn);
            let (mut output, mut input) = call(&client, "soma", HeaderMap::new()).await.unwrap();
            for _ in 0..5 {
                output.send(&Piece { data: vec![7; 100_000] }).await.unwrap();
            }
            output.finish().unwrap();
            assert_eq!(input.one::<Name>().await.unwrap().name, "500000");
            assert!(input.next::<Name>().await.unwrap().is_none());
            let refused = ask::<Name>(&client, "nao", HeaderMap::new(), &Name::default()).await.unwrap_err();
            assert_eq!((refused.code, refused.text.as_str()), (NOT_FOUND, "não tem"));
        });
    }
}
