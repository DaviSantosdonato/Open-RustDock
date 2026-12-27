//! O que o contêiner escreveu na tela.

use std::fs::{self, File};
use std::io::Read;
use std::path::PathBuf;
use std::time::Duration;

use rd_core::error::Result;

use crate::Engine;

/// Junta os pedaços que chegam em linhas inteiras.
#[derive(Default)]
struct Lines(Vec<u8>);

impl Lines {
    fn push(&mut self, bytes: &[u8], on_line: &mut dyn FnMut(&str)) {
        self.0.extend_from_slice(bytes);
        let Some(end) = self.0.iter().rposition(|b| *b == b'\n') else { return };
        let rest = self.0.split_off(end + 1);
        for line in self.0[..end].split(|b| *b == b'\n') {
            on_line(&text(line));
        }
        self.0 = rest;
    }

    fn finish(self, on_line: &mut dyn FnMut(&str)) {
        if !self.0.is_empty() {
            on_line(&text(&self.0));
        }
    }
}

fn text(line: &[u8]) -> std::borrow::Cow<'_, str> {
    String::from_utf8_lossy(line.strip_suffix(b"\r").unwrap_or(line))
}

/// Lê o arquivo até o fim, quantas vezes pedirem, e percebe quando o
/// supervisor o troca por um novo.
struct Tail {
    path: PathBuf,
    file: Option<File>,
    read: u64,
}

impl Tail {
    fn more(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        if self.file.is_none() {
            self.file = File::open(&self.path).ok();
        }
        if let Some(file) = &mut self.file {
            let _ = file.read_to_end(&mut out);
            self.read += out.len() as u64;
        }
        if fs::metadata(&self.path).is_ok_and(|m| m.len() < self.read) {
            *self = Tail { path: std::mem::take(&mut self.path), file: None, read: 0 };
            out.extend(self.more());
        }
        out
    }
}

impl Engine {
    /// Mostra as últimas `tail` linhas (todas, se não disserem quantas) e, com
    /// `follow`, continua até o contêiner parar.
    pub fn container_logs(&self, key: &str, tail: Option<usize>, follow: bool, on_line: &mut dyn FnMut(&str)) -> Result<()> {
        let id = self.resolve_container(key)?;
        let path = self.container_log_path(&id);
        let older = fs::read(path.with_extension("log.1")).unwrap_or_default();
        let mut file = Tail { path, file: None, read: 0 };

        let mut lines = Lines::default();
        let mut past = Vec::new();
        for part in [older, file.more()] {
            lines.push(&part, &mut |l| past.push(l.to_string()));
        }
        if !follow {
            std::mem::take(&mut lines).finish(&mut |l| past.push(l.to_string()));
        }
        let skip = tail.map_or(0, |n| past.len().saturating_sub(n));
        past[skip..].iter().for_each(|l| on_line(l));

        let mut live = follow;
        while live {
            // Confere antes de ler: assim a última leitura pega o finalzinho.
            live = self.has_owner(&id);
            lines.push(&file.more(), on_line);
            if live {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        lines.finish(on_line);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_survive_any_cut() {
        let input = "olá\r\nção\n\nfim".as_bytes();
        for cut in 0..input.len() {
            let mut got = Vec::new();
            let mut lines = Lines::default();
            for part in [&input[..cut], &input[cut..]] {
                lines.push(part, &mut |l| got.push(l.to_string()));
            }
            lines.finish(&mut |l| got.push(l.to_string()));
            assert_eq!(got, ["olá", "ção", "", "fim"]);
        }
    }

    #[test]
    fn follows_a_file_that_starts_over() {
        let path = std::env::temp_dir().join(format!("rd-log-{}", rd_core::store::random_hex(4)));
        fs::write(&path, "um\ndois\n").unwrap();
        let mut tail = Tail { path: path.clone(), file: None, read: 0 };
        assert_eq!(tail.more(), b"um\ndois\n");
        assert_eq!(tail.more(), b"");
        fs::write(&path, "x\n").unwrap();
        assert_eq!(tail.more(), b"x\n");
        fs::remove_file(&path).unwrap();
    }
}
