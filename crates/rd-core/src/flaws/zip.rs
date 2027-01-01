//! O necessário para ler um `.zip`, um arquivo de cada vez.

use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};

use crate::error::{Error, Result};

const WHOLE: u32 = u32::MAX;

struct Entry {
    name: String,
    method: u16,
    crc: u32,
    packed: u64,
    at: u64,
}

fn bad(why: &str) -> Error {
    Error::other(format!("o arquivo .zip está estragado: {why}"))
}

fn short(b: &[u8], at: usize) -> Result<u16> {
    Ok(u16::from_le_bytes(b.get(at..at + 2).ok_or_else(|| bad("acaba antes da hora"))?.try_into().unwrap_or_default()))
}

fn int(b: &[u8], at: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(b.get(at..at + 4).ok_or_else(|| bad("acaba antes da hora"))?.try_into().unwrap_or_default()))
}

fn long(b: &[u8], at: usize) -> Result<u64> {
    Ok(u64::from_le_bytes(b.get(at..at + 8).ok_or_else(|| bad("acaba antes da hora"))?.try_into().unwrap_or_default()))
}

fn piece(file: &mut (impl Read + Seek), at: u64, size: u64) -> io::Result<Vec<u8>> {
    file.seek(SeekFrom::Start(at))?;
    let mut bytes = Vec::new();
    file.take(size).read_to_end(&mut bytes)?;
    if (bytes.len() as u64) < size { Err(io::ErrorKind::UnexpectedEof.into()) } else { Ok(bytes) }
}

/// A lista do fim do arquivo, com ou sem a parte para arquivos enormes.
fn entries(file: &mut File) -> Result<Vec<Entry>> {
    let fail = |_: io::Error| bad("não deu para ler o índice");
    let size = file.seek(SeekFrom::End(0)).map_err(fail)?;
    let tail_at = size.saturating_sub(66_000);
    let tail = piece(file, tail_at, size - tail_at).map_err(fail)?;
    let end = tail.windows(4).rposition(|w| w == [0x50, 0x4b, 5, 6]).ok_or_else(|| bad("não é um .zip"))?;
    let (mut length, mut start) = (u64::from(int(&tail, end + 12)?), u64::from(int(&tail, end + 16)?));
    if end >= 20 && int(&tail, end - 20)? == 0x0706_4b50 {
        let head = piece(file, long(&tail, end - 12)?, 56).map_err(fail)?;
        if int(&head, 0)? != 0x0606_4b50 {
            return Err(bad("o índice não está onde deveria"));
        }
        (length, start) = (long(&head, 40)?, long(&head, 48)?);
    }
    if length > 512 << 20 {
        return Err(bad("o índice é grande demais"));
    }
    let index = piece(file, start, length).map_err(fail)?;
    let (mut at, mut found) = (0, Vec::new());
    while at < index.len() {
        if int(&index, at)? != 0x0201_4b50 {
            return Err(bad("o índice não faz sentido"));
        }
        let (name, extra, note) = (short(&index, at + 28)? as usize, short(&index, at + 30)? as usize, short(&index, at + 32)? as usize);
        let (mut packed, full, mut offset) = (u64::from(int(&index, at + 20)?), int(&index, at + 24)?, u64::from(int(&index, at + 42)?));
        let text = index.get(at + 46..at + 46 + name).ok_or_else(|| bad("acaba antes da hora"))?;
        // Os tamanhos que não cabem em 32 bits vêm em um campo à parte.
        let (mut field, fields_end) = (at + 46 + name, at + 46 + name + extra);
        while field + 4 <= fields_end {
            let (kind, mut value) = (short(&index, field)?, field + 4);
            if kind == 1 {
                value += if full == WHOLE { 8 } else { 0 };
                if packed == u64::from(WHOLE) {
                    packed = long(&index, value)?;
                    value += 8;
                }
                if offset == u64::from(WHOLE) {
                    offset = long(&index, value)?;
                }
            }
            field += 4 + short(&index, field + 2)? as usize;
        }
        found.push(Entry { name: String::from_utf8_lossy(text).into_owned(), method: short(&index, at + 10)?, crc: int(&index, at + 16)?, packed, at: offset });
        at = fields_end + note;
    }
    Ok(found)
}

/// Entrega o conteúdo de cada arquivo de até `limit` bytes, já conferido.
pub fn each(mut file: File, limit: u64, mut take: impl FnMut(&str, &[u8]) -> Result<()>) -> Result<()> {
    let mut all = entries(&mut file)?;
    all.sort_by_key(|e| e.at);
    let mut file = BufReader::with_capacity(256 * 1024, file);
    let mut bytes = Vec::new();
    for entry in all.iter().filter(|e| !e.name.ends_with('/')) {
        let fail = |_: io::Error| bad(&entry.name);
        // `seek_relative` aproveita o que já foi lido.
        let here = file.stream_position().map_err(fail)?;
        file.seek_relative(entry.at as i64 - here as i64).map_err(fail)?;
        let mut head = [0; 30];
        file.read_exact(&mut head).map_err(fail)?;
        file.seek_relative(i64::from(short(&head, 26)?) + i64::from(short(&head, 28)?)).map_err(fail)?;
        bytes.clear();
        let packed = (&mut file).take(entry.packed);
        match entry.method {
            0 => packed.take(limit + 1).read_to_end(&mut bytes),
            8 => flate2::bufread::DeflateDecoder::new(packed).take(limit + 1).read_to_end(&mut bytes),
            _ => return Err(bad("usa uma compressão que não conheço")),
        }
        .map_err(fail)?;
        if bytes.len() as u64 > limit {
            return Err(bad(&format!("{} é grande demais", entry.name)));
        }
        let mut sum = flate2::Crc::new();
        sum.update(&bytes);
        if sum.sum() != entry.crc {
            return Err(bad(&format!("{} veio com erro", entry.name)));
        }
        take(&entry.name, &bytes)?;
    }
    Ok(())
}
