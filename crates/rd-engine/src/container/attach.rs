//! Acompanhar um contêiner ligado: ver o que ele escreve na hora e mandar o
//! que for digitado.
//!
//! Quem cuida do contêiner atende em `attach.sock`, na pasta dele. O que sai
//! vem em pacotes com a saída, três zeros e o tamanho, como no Docker. O que
//! entra vai em pacotes iguais, com o tipo no lugar da saída.

use std::io::{self, Read, Write};

pub const INPUT: u8 = 0;
/// Não vem mais nada do teclado.
pub const END: u8 = 1;
/// Linhas e colunas da janela, dois números de 16 bits.
pub const RESIZE: u8 = 2;

pub const SOCKET: &str = "attach.sock";
/// Quem quer acompanhar desde a primeira letra espera aqui antes de ligar.
pub const WAITING: &str = "waiting";

pub fn frame(kind: u8, bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() + 8);
    out.extend([kind, 0, 0, 0]);
    out.extend((bytes.len() as u32).to_be_bytes());
    out.extend(bytes);
    out
}

pub fn write_frame(to: &mut impl Write, kind: u8, bytes: &[u8]) -> io::Result<()> {
    to.write_all(&frame(kind, bytes))
}

/// `None` quando o outro lado fechou.
pub fn read_frame(from: &mut impl Read) -> io::Result<Option<(u8, Vec<u8>)>> {
    let mut head = [0; 8];
    match from.read_exact(&mut head) {
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        other => other?,
    }
    let size = u32::from_be_bytes([head[4], head[5], head[6], head[7]]) as usize;
    if size > 16 * 1024 * 1024 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "pacote grande demais"));
    }
    let mut bytes = vec![0; size];
    from.read_exact(&mut bytes)?;
    Ok(Some((head[0], bytes)))
}

pub fn size_bytes(rows: u16, cols: u16) -> [u8; 4] {
    let (r, c) = (rows.to_be_bytes(), cols.to_be_bytes());
    [r[0], r[1], c[0], c[1]]
}

/// As teclas de soltar o terminal sem parar o contêiner: Ctrl+P e Ctrl+Q.
#[derive(Default)]
pub struct Detach {
    armed: bool,
}

impl Detach {
    /// O que passar adiante, e se é para soltar.
    pub fn filter(&mut self, keys: &[u8]) -> (Vec<u8>, bool) {
        const P: u8 = 0x10;
        const Q: u8 = 0x11;
        let mut out = Vec::with_capacity(keys.len() + 1);
        for &key in keys {
            match (self.armed, key) {
                (true, Q) => return (out, true),
                (true, _) => {
                    self.armed = key == P;
                    out.push(P);
                    if key != P {
                        out.push(key);
                    }
                }
                (false, P) => self.armed = true,
                _ => out.push(key),
            }
        }
        (out, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_go_and_come_back() {
        let mut wire = frame(2, b"erro");
        wire.extend(frame(1, b""));
        let mut from = &wire[..];
        assert_eq!(read_frame(&mut from).unwrap(), Some((2, b"erro".to_vec())));
        assert_eq!(read_frame(&mut from).unwrap(), Some((1, Vec::new())));
        assert_eq!(read_frame(&mut from).unwrap(), None);
    }

    #[test]
    fn detach_keys() {
        let mut d = Detach::default();
        assert_eq!(d.filter(b"a\x10"), (b"a".to_vec(), false));
        assert_eq!(d.filter(b"b"), (b"\x10b".to_vec(), false));
        assert_eq!(d.filter(b"\x10\x11x"), (Vec::new(), true));
    }
}
