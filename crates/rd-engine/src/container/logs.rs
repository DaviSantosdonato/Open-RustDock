//! O que o contêiner escreveu na tela.
//!
//! Uma linha por pedaço, no mesmo formato que o Kubernetes usa:
//!
//! ```text
//! 2026-12-27T10:00:00.123456789Z stdout F texto
//! ```
//!
//! `F` fecha a linha e `P` diz que ela continua no próximo pedaço.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::time::Duration;

use chrono::{DateTime, SecondsFormat, Utc};
use rd_core::error::Result;

use crate::Engine;

/// Um pedaço que saiu de uma vez.
#[derive(Clone, Debug, PartialEq)]
pub struct LogPiece {
    /// Os registros de versões antigas não guardavam a hora.
    pub time: Option<String>,
    /// 1 é a saída normal e 2 a de erros.
    pub stream: u8,
    /// Com a quebra de linha, se a linha terminou aqui.
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug, Default)]
pub struct LogOptions {
    /// Só as últimas linhas.
    pub tail: Option<usize>,
    /// Continua até o contêiner parar.
    pub follow: bool,
    pub since: Option<DateTime<Utc>>,
    pub until: Option<DateTime<Utc>>,
    /// Só uma das saídas.
    pub stream: Option<u8>,
}

/// Grava o que saiu, dividido em linhas.
pub(crate) fn write_piece(out: &mut impl Write, stream: u8, bytes: &[u8]) -> std::io::Result<()> {
    let time = Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true);
    let name = if stream == 2 { "stderr" } else { "stdout" };
    let mut text = Vec::with_capacity(bytes.len() + 64);
    for part in bytes.split_inclusive(|b| *b == b'\n') {
        let (line, end) = part.strip_suffix(b"\n").map_or((part, 'P'), |line| (line, 'F'));
        text.extend(format!("{time} {name} {end} ").bytes());
        text.extend(line);
        text.push(b'\n');
    }
    out.write_all(&text)
}

fn read_piece(line: &[u8]) -> LogPiece {
    let mut parts = line.splitn(4, |b| *b == b' ');
    let mut next = || parts.next().and_then(|p| std::str::from_utf8(p).ok());
    if let (Some(time), Some(name @ ("stdout" | "stderr")), Some(end @ ("F" | "P"))) = (next(), next(), next()) {
        let mut bytes = parts.next().unwrap_or_default().to_vec();
        if end == "F" {
            bytes.push(b'\n');
        }
        return LogPiece { time: Some(time.into()), stream: if name == "stderr" { 2 } else { 1 }, bytes };
    }
    LogPiece { time: None, stream: 1, bytes: [line, b"\n"].concat() }
}

/// Junta os bytes que chegam em linhas inteiras.
#[derive(Default)]
struct Lines(Vec<u8>);

impl Lines {
    fn push(&mut self, bytes: &[u8], on_line: &mut dyn FnMut(&[u8])) {
        self.0.extend_from_slice(bytes);
        let Some(end) = self.0.iter().rposition(|b| *b == b'\n') else { return };
        let rest = self.0.split_off(end + 1);
        self.0[..end].split(|b| *b == b'\n').for_each(on_line);
        self.0 = rest;
    }
}

fn text(line: &[u8]) -> std::borrow::Cow<'_, str> {
    String::from_utf8_lossy(line.strip_suffix(b"\r").unwrap_or(line))
}

/// Lê o arquivo até o fim, quantas vezes pedirem, e percebe quando o
/// supervisor o troca por um novo.
pub(crate) struct Tail {
    path: PathBuf,
    file: Option<File>,
    read: u64,
}

impl Tail {
    pub(crate) fn new(path: PathBuf) -> Tail {
        Tail { path, file: None, read: 0 }
    }

    pub(crate) fn more(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        if self.file.is_none() {
            self.file = File::open(&self.path).ok();
        }
        if let Some(file) = &mut self.file {
            let _ = file.read_to_end(&mut out);
            self.read += out.len() as u64;
        }
        if fs::metadata(&self.path).is_ok_and(|m| m.len() < self.read) {
            *self = Tail::new(std::mem::take(&mut self.path));
            out.extend(self.more());
        }
        out
    }
}

/// Um filtro que mantém os pedaços da mesma linha juntos.
fn wanted(piece: &LogPiece, options: &LogOptions) -> bool {
    let when = piece.time.as_deref().filter(|_| options.since.is_some() || options.until.is_some());
    let when = when.and_then(|t| t.parse::<DateTime<Utc>>().ok());
    options.stream.is_none_or(|s| s == piece.stream)
        && when.is_none_or(|t| options.since.is_none_or(|s| t >= s) && options.until.is_none_or(|u| t <= u))
}

impl Engine {
    /// Entrega os pedaços como saíram. `on_piece` devolve `false` para parar.
    pub fn log_pieces(&self, key: &str, options: &LogOptions, on_piece: &mut dyn FnMut(&LogPiece) -> bool) -> Result<()> {
        let id = self.resolve_container(key)?;
        let path = self.container_log_path(&id);
        // O registro de antes desta versão, se houver, vem primeiro.
        let old = path.with_file_name("console.log");
        let mut file = Tail::new(path.clone());
        let mut lines = Lines::default();
        let mut past = Vec::new();
        let mut full: Vec<PathBuf> = (1..).map(|n| path.with_extension(format!("log.{n}"))).take_while(|p| p.is_file()).collect();
        full.reverse();
        for part in [old.with_extension("log.1"), old].into_iter().chain(full).map(|p| fs::read(p).unwrap_or_default()).chain([file.more()]) {
            lines.push(&part, &mut |l| past.push(read_piece(l)));
        }
        past.retain(|p| wanted(p, options));
        let mut skip = 0;
        if let Some(n) = options.tail {
            let ends: Vec<usize> = past.iter().enumerate().filter(|(_, p)| p.bytes.ends_with(b"\n")).map(|(i, _)| i).collect();
            // Uma linha ainda aberta no final também conta.
            let open = usize::from(past.last().is_some_and(|p| !p.bytes.ends_with(b"\n")));
            skip = match (ends.len() + open).checked_sub(n) {
                Some(0) | None => 0,
                Some(cut) => ends.get(cut - 1).map_or(past.len(), |e| e + 1),
            };
        }
        if !past[skip..].iter().all(&mut *on_piece) {
            return Ok(());
        }
        let mut live = options.follow;
        while live {
            // Confere antes de ler: assim a última leitura pega o finalzinho.
            live = self.has_owner(&id) && options.until.is_none_or(|u| Utc::now() < u);
            let mut go = true;
            lines.push(&file.more(), &mut |l| {
                let piece = read_piece(l);
                go = go && (!wanted(&piece, options) || on_piece(&piece));
            });
            if !go {
                return Ok(());
            }
            if live {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        Ok(())
    }

    /// Mostra as últimas `tail` linhas (todas, se não disserem quantas) e, com
    /// `follow`, continua até o contêiner parar.
    pub fn container_logs(&self, key: &str, tail: Option<usize>, follow: bool, on_line: &mut dyn FnMut(&str)) -> Result<()> {
        // Cada saída monta as suas linhas: as duas podem se alternar.
        let mut open = [Lines::default(), Lines::default()];
        self.log_pieces(key, &LogOptions { tail, follow, ..Default::default() }, &mut |piece| {
            open[usize::from(piece.stream == 2)].push(&piece.bytes, &mut |l| on_line(&text(l)));
            true
        })?;
        open.iter().filter(|l| !l.0.is_empty()).for_each(|l| on_line(&text(&l.0)));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_goes_in_comes_out() {
        let input = "olá\r\nção\n\nfim".as_bytes();
        for cut in 0..input.len() {
            let mut file = Vec::new();
            write_piece(&mut file, 1, &input[..cut]).unwrap();
            write_piece(&mut file, 1, &input[cut..]).unwrap();
            let (mut lines, mut back, mut shown) = (Lines::default(), Vec::new(), Vec::new());
            lines.push(&file, &mut |l| back.extend(read_piece(l).bytes));
            assert_eq!(back, input);
            let mut whole = Lines::default();
            whole.push(&back, &mut |l| shown.push(text(l).into_owned()));
            assert_eq!((shown.join("|").as_str(), &whole.0[..]), ("olá|ção|", &b"fim"[..]));
        }
        assert_eq!(read_piece(b"linha antiga"), LogPiece { time: None, stream: 1, bytes: b"linha antiga\n".to_vec() });
    }

    #[test]
    fn follows_a_file_that_starts_over() {
        let path = std::env::temp_dir().join(format!("rd-log-{}", rd_core::store::random_hex(4)));
        fs::write(&path, "um\ndois\n").unwrap();
        let mut tail = Tail::new(path.clone());
        assert_eq!(tail.more(), b"um\ndois\n");
        assert_eq!(tail.more(), b"");
        fs::write(&path, "x\n").unwrap();
        assert_eq!(tail.more(), b"x\n");
        fs::remove_file(&path).unwrap();
    }
}
