//! O pouco de SPDY 3.1 que o `kubectl port-forward` ainda usa por dentro do
//! WebSocket: vários canais em uma conexão só.

use std::collections::HashMap;
use std::io::{self, Read};

use miniz_oxide::inflate::core::{decompress, inflate_flags, DecompressorOxide};
use miniz_oxide::inflate::TINFLStatus;

const FIN: u8 = 1;
const WINDOW: usize = 32 * 1024;

pub enum Frame {
    Open { id: u32, headers: HashMap<String, String> },
    Data { id: u32, bytes: Vec<u8>, last: bool },
    Reset { id: u32 },
    /// O que mandar de volta.
    Ping(Vec<u8>),
    Other,
}

/// Os cabeçalhos vêm comprimidos em um fio só, do começo ao fim da conexão.
pub struct Session {
    state: Box<DecompressorOxide>,
    /// O que já saiu, que o próximo pedaço pode repetir.
    seen: Vec<u8>,
    started: bool,
    answered: bool,
}

impl Default for Session {
    fn default() -> Session {
        Session { state: Box::default(), seen: dictionary(), started: false, answered: false }
    }
}

/// As palavras que os dois lados já conhecem.
fn dictionary() -> Vec<u8> {
    const WORDS: &str = "options head post put delete trace accept accept-charset accept-encoding accept-language accept-ranges age allow authorization cache-control connection content-base content-encoding content-language content-length content-location content-md5 content-range content-type date etag expect expires from host if-match if-modified-since if-none-match if-range if-unmodified-since last-modified location max-forwards pragma proxy-authenticate proxy-authorization range referer retry-after server te trailer transfer-encoding upgrade user-agent vary via warning www-authenticate method get status 200_OK version HTTP/1.1 url public set-cookie keep-alive origin";
    const REST: &str = "100101201202205206300302303304305306307402405406407408409410411412413414415416417502504505203 Non-Authoritative Information204 No Content301 Moved Permanently400 Bad Request401 Unauthorized403 Forbidden404 Not Found500 Internal Server Error501 Not Implemented503 Service UnavailableJan Feb Mar Apr May Jun Jul Aug Sept Oct Nov Dec 00:00:00 Mon, Tue, Wed, Thu, Fri, Sat, Sun, GMTchunked,text/html,image/png,image/jpg,image/gif,application/xml,application/xhtml+xml,text/plain,text/javascript,publicprivatemax-age=gzip,deflate,sdchcharset=utf-8charset=iso-8859-1,utf-,*,enq=0.";
    let sized = |w: &str| [&(w.len() as u32).to_be_bytes()[..], w.replace('_', " ").as_bytes()].concat();
    WORDS.split(' ').flat_map(sized).chain(REST.bytes()).collect()
}

fn broken(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why)
}

impl Session {
    fn inflate(&mut self, mut bytes: &[u8]) -> io::Result<Vec<u8>> {
        if !std::mem::replace(&mut self.started, true) {
            // Dois bytes do zlib e, se combinaram um dicionário, o número dele.
            let skip = if bytes.get(1).is_some_and(|b| b & 0x20 != 0) { 6 } else { 2 };
            bytes = bytes.get(skip..).ok_or_else(|| broken("cabeçalho curto"))?;
        }
        if self.seen.len() > 4 * WINDOW {
            self.seen.drain(..self.seen.len() - WINDOW);
        }
        let start = self.seen.len();
        let mut at = start;
        loop {
            self.seen.resize(at + 16 * 1024, 0);
            let flags = inflate_flags::TINFL_FLAG_HAS_MORE_INPUT | inflate_flags::TINFL_FLAG_USING_NON_WRAPPING_OUTPUT_BUF;
            let (status, read, wrote) = decompress(&mut self.state, bytes, &mut self.seen, at, flags);
            bytes = &bytes[read..];
            at += wrote;
            match status {
                TINFLStatus::HasMoreOutput if at - start < 1 << 20 => {}
                TINFLStatus::NeedsMoreInput | TINFLStatus::Done => break,
                _ => return Err(broken("cabeçalho corrompido")),
            }
        }
        self.seen.truncate(at);
        Ok(self.seen[start..].to_vec())
    }

    /// O próximo quadro; nada quando a conexão acabou.
    pub fn read(&mut self, from: &mut impl Read) -> io::Result<Option<Frame>> {
        let mut head = [0; 8];
        match from.read_exact(&mut head) {
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
            other => other?,
        }
        let number = |b: &[u8]| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) & 0x7fff_ffff;
        let (first, last) = (number(&head[..4]), head[4] & FIN != 0);
        let mut bytes = vec![0; (number(&head[4..]) & 0x00ff_ffff) as usize];
        from.read_exact(&mut bytes)?;
        if head[0] & 0x80 == 0 {
            return Ok(Some(Frame::Data { id: first, bytes, last }));
        }
        let id = if bytes.len() >= 4 { number(&bytes) } else { 0 };
        Ok(Some(match first & 0xffff {
            1 if bytes.len() > 10 => Frame::Open { id, headers: pairs(&self.inflate(&bytes[10..])?)? },
            // Precisa passar pelo descompressor mesmo sem interessar.
            8 if bytes.len() > 4 => {
                self.inflate(&bytes[4..])?;
                Frame::Other
            }
            3 => Frame::Reset { id },
            6 => Frame::Ping([&head[..], &bytes].concat()),
            _ => Frame::Other,
        }))
    }

    /// Aceita um canal, com zero cabeçalhos na resposta.
    pub fn accept(&mut self, id: u32) -> Vec<u8> {
        // Sem compressão de verdade: um bloco guardado e outro vazio, que
        // manda quem lê entregar o que já tem.
        let mut body = id.to_be_bytes().to_vec();
        if !std::mem::replace(&mut self.answered, true) {
            body.extend([0x78, 0x01]);
        }
        body.extend([0, 4, 0, 0xfb, 0xff, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff]);
        [&[0x80, 3, 0, 2][..], &(body.len() as u32).to_be_bytes(), &body].concat()
    }
}

fn pairs(bytes: &[u8]) -> io::Result<HashMap<String, String>> {
    let mut at = 0;
    let mut take = |n: usize| {
        let piece = bytes.get(at..at + n).ok_or_else(|| broken("cabeçalho cortado"))?;
        at += n;
        Ok::<_, io::Error>(piece)
    };
    let size = |b: &[u8]| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize;
    let count = size(take(4)?);
    let mut out = HashMap::new();
    for _ in 0..count.min(100) {
        let mut word = || -> io::Result<String> {
            let n = size(take(4)?).min(bytes.len());
            Ok(String::from_utf8_lossy(take(n)?).into_owned())
        };
        let (name, value) = (word()?, word()?);
        out.insert(name.to_ascii_lowercase(), value);
    }
    Ok(out)
}

pub fn data(id: u32, bytes: &[u8], last: bool) -> Vec<u8> {
    let size = (bytes.len() as u32) | u32::from(last) << 24;
    [&id.to_be_bytes()[..], &size.to_be_bytes(), bytes].concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shared_words_are_the_right_ones() {
        let (mut a, mut b) = (1u32, 0u32);
        for byte in dictionary() {
            a = (a + u32::from(byte)) % 65521;
            b = (b + a) % 65521;
        }
        // O número que o SPDY 3 dá para esta lista.
        assert_eq!(b << 16 | a, 0xe3c6_a7c2);
    }

    #[test]
    fn opens_and_carries() {
        // Dois canais abertos seguidos, comprimidos com o dicionário pelo zlib.
        let wire = include_bytes!("spdy-teste.bin");
        let (mut s, mut from) = (Session::default(), &wire[..]);
        for (id, port) in [(1, "80"), (3, "8080")] {
            let Some(Frame::Open { id: got, headers }) = s.read(&mut from).unwrap() else { panic!("não abriu") };
            assert_eq!((got, headers["port"].as_str(), headers["streamtype"].as_str()), (id, port, "data"));
        }
        let bytes = data(3, b"oi", true);
        assert!(matches!(s.read(&mut &bytes[..]).unwrap(), Some(Frame::Data { id: 3, bytes, last: true }) if bytes == b"oi"));
        assert!(s.read(&mut &[][..]).unwrap().is_none());
    }
}
