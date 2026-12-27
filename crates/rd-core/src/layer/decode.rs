//! Abre a camada seja qual for a compactação: gzip, zstd ou nenhuma.

use std::io::{self, BufRead, BufReader, Read};

use bzip2::bufread::MultiBzDecoder;
use flate2::bufread::MultiGzDecoder;
use lzma_rust2::XzReader;
use ruzstd::decoding::{FrameDecoder, StreamingDecoder};

pub fn decoded<'a>(input: impl Read + 'a) -> io::Result<Box<dyn Read + 'a>> {
    let mut input = BufReader::with_capacity(128 * 1024, input);
    Ok(match input.fill_buf()? {
        [0x1f, 0x8b, ..] => Box::new(MultiGzDecoder::new(input)),
        [0x28, 0xb5, 0x2f, 0xfd, ..] => Box::new(Zstd::Between(Some(Peek { head: [0; 4], left: 0, inner: input }))),
        [0xfd, b'7', b'z', b'X', b'Z', 0, ..] => Box::new(XzReader::new(input, true)),
        [b'B', b'Z', b'h', b'1'..=b'9', ..] => Box::new(MultiBzDecoder::new(input)),
        _ => Box::new(input),
    })
}

/// Devolve à leitura os 4 bytes que já foram olhados.
struct Peek<R> {
    head: [u8; 4],
    left: usize,
    inner: R,
}

impl<R: Read> Read for Peek<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.left == 0 {
            return self.inner.read(buf);
        }
        let n = self.left.min(buf.len());
        let start = 4 - self.left;
        buf[..n].copy_from_slice(&self.head[start..start + n]);
        self.left -= n;
        Ok(n)
    }
}

/// Um arquivo zstd pode ter vários blocos seguidos, e alguns só com anotações.
enum Zstd<R: Read> {
    Between(Option<Peek<R>>),
    Inside(Box<StreamingDecoder<Peek<R>, FrameDecoder>>),
}

impl<R: BufRead> Read for Zstd<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            match self {
                Zstd::Inside(frame) => match frame.read(buf)? {
                    0 => {
                        let Zstd::Inside(frame) = std::mem::replace(self, Zstd::Between(None)) else { unreachable!() };
                        *self = Zstd::Between(Some(frame.into_inner()));
                    }
                    n => return Ok(n),
                },
                Zstd::Between(input) => {
                    let Some(mut source) = input.take() else { return Ok(0) };
                    if source.inner.fill_buf()?.is_empty() {
                        return Ok(0);
                    }
                    source.inner.read_exact(&mut source.head)?;
                    if matches!(source.head, [0x50..=0x5f, 0x2a, 0x4d, 0x18]) {
                        let mut len = [0; 4];
                        source.inner.read_exact(&mut len)?;
                        let len = u64::from(u32::from_le_bytes(len));
                        if io::copy(&mut source.inner.by_ref().take(len), &mut io::sink())? < len {
                            return Err(io::ErrorKind::UnexpectedEof.into());
                        }
                        *input = Some(source);
                        continue;
                    }
                    source.left = 4;
                    let frame = StreamingDecoder::new(source).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
                    *self = Zstd::Inside(Box::new(frame));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ruzstd::encoding::{compress_to_vec, CompressionLevel};

    #[test]
    fn zstd_with_many_frames_and_notes() {
        let mut data = compress_to_vec(&b"primeiro "[..], CompressionLevel::Fastest);
        data.extend([0x50, 0x2a, 0x4d, 0x18, 3, 0, 0, 0, 1, 2, 3]);
        data.extend(compress_to_vec(&b"segundo"[..], CompressionLevel::Fastest));
        let mut out = String::new();
        decoded(&data[..]).unwrap().read_to_string(&mut out).unwrap();
        assert_eq!(out, "primeiro segundo");
        data.truncate(data.len() - 3);
        assert!(decoded(&data[..]).unwrap().read_to_end(&mut Vec::new()).is_err());
    }
}
