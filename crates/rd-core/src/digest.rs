use std::fmt;
use std::io::{self, Read, Write};
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest as _, Sha256};

use crate::error::{Error, Result};

/// Um resumo criptográfico no formato OCI: `sha256:<64 hex>`.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Digest {
    hex: String,
}

impl Digest {
    pub fn sha256_bytes(data: &[u8]) -> Self {
        let out = Sha256::digest(data);
        Digest { hex: hex::encode(out) }
    }

    pub fn from_hex(hex_str: &str) -> Result<Self> {
        let h = hex_str.to_ascii_lowercase();
        if h.len() != 64 || !h.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Error::InvalidDigest(hex_str.to_string()));
        }
        Ok(Digest { hex: h })
    }

    /// Só o hexadecimal, sem o `sha256:`.
    pub fn hex(&self) -> &str {
        &self.hex
    }

    /// Forma canônica: `sha256:<hex>`.
    pub fn encoded(&self) -> String {
        format!("sha256:{}", self.hex)
    }
}

impl fmt::Display for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "sha256:{}", self.hex)
    }
}

impl fmt::Debug for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Digest({})", self)
    }
}

impl FromStr for Digest {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        let (alg, rest) = s
            .split_once(':')
            .ok_or_else(|| Error::InvalidDigest(s.to_string()))?;
        if !alg.eq_ignore_ascii_case("sha256") {
            return Err(Error::UnsupportedDigestAlgorithm(alg.to_string()));
        }
        Digest::from_hex(rest)
    }
}

impl Serialize for Digest {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.encoded())
    }
}

impl<'de> Deserialize<'de> for Digest {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

/// Calcula o sha256 e o tamanho do que passa, lendo ou gravando.
pub struct Hashing<T> {
    inner: T,
    hash: Sha256,
    size: u64,
}

impl<T> Hashing<T> {
    pub fn new(inner: T) -> Self {
        Hashing { inner, hash: Sha256::new(), size: 0 }
    }

    pub fn finish(self) -> (T, Digest, u64) {
        (self.inner, Digest { hex: hex::encode(self.hash.finalize()) }, self.size)
    }

    fn saw(&mut self, bytes: &[u8]) {
        self.hash.update(bytes);
        self.size += bytes.len() as u64;
    }
}

impl<T: Read> Read for Hashing<T> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.saw(&buf[..n]);
        Ok(n)
    }
}

impl<T: Write> Write for Hashing<T> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.saw(&buf[..n]);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_known_vector() {
        let d = Digest::sha256_bytes(b"abc");
        assert_eq!(
            d.encoded(),
            "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn parse_roundtrip_and_reject() {
        let s = "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let d: Digest = s.parse().unwrap();
        assert_eq!(d.to_string(), s);
        assert!("sha256:xyz".parse::<Digest>().is_err());
        assert!("md5:abcd".parse::<Digest>().is_err());
        assert_eq!(
            Digest::from_hex(&d.hex().to_uppercase()).unwrap(),
            d
        );
    }
}
