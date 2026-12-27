//! O que aparece no terminal: tabelas, andamento, perguntas e erros.

use std::io::{IsTerminal, Write};
use std::time::Duration;

use anyhow::{anyhow, Result};
use indicatif::{ProgressBar, ProgressStyle};
use rd_core::registry::ProgressEvent;
use rd_engine::util::human_size;

/// Colunas alinhadas, sem moldura.
pub struct Table {
    rows: Vec<Vec<String>>,
    /// Colunas de números, encostadas à direita.
    right: &'static [usize],
}

impl Table {
    pub fn new<const N: usize>(titles: [&str; N], right: &'static [usize]) -> Table {
        Table { rows: vec![titles.map(String::from).to_vec()], right }
    }

    pub fn row<const N: usize>(&mut self, cells: [String; N]) {
        debug_assert_eq!(N, self.rows[0].len());
        self.rows.push(cells.to_vec());
    }

    fn text(&self) -> String {
        let width = |i: usize| self.rows.iter().map(|r| r[i].chars().count()).max().unwrap_or(0);
        let widths: Vec<usize> = (0..self.rows[0].len()).map(width).collect();
        let mut out = String::new();
        for row in &self.rows {
            let cells = row.iter().zip(&widths).enumerate().map(|(i, (cell, &width))| match self.right.contains(&i) {
                true => format!("{cell:>width$}"),
                false => format!("{cell:<width$}"),
            });
            out.push_str(cells.collect::<Vec<_>>().join("   ").trim_end());
            out.push('\n');
        }
        out
    }

    pub fn print(&self) {
        print!("{}", self.text());
    }
}

/// Numa linha só e com no máximo `max` letras.
pub fn short_line(text: &str, max: usize) -> String {
    let clean: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let line = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= max {
        return line;
    }
    line.chars().take(max.saturating_sub(1)).chain(['…']).collect()
}

pub fn short_id(id: &str) -> String {
    id.chars().take(12).collect()
}

pub fn yes_no(yes: bool) -> String {
    if yes { "sim" } else { "não" }.into()
}

/// O erro e suas causas, sem repetir a causa que a frase já contou.
pub fn explain(error: &anyhow::Error) -> String {
    let mut text = String::new();
    for part in error.chain().map(ToString::to_string) {
        if text.is_empty() {
            text = part;
        } else if !text.contains(&part) {
            text.push_str(&format!(": {part}"));
        }
    }
    text
}

/// Faz `act` com cada item e mostra o que ela devolve. Um erro não impede os
/// próximos.
pub fn each(items: &[String], mut act: impl FnMut(&str) -> Result<String>) -> Result<i32> {
    let mut code = 0;
    for item in items {
        match act(item) {
            Ok(text) => println!("{text}"),
            Err(e) => {
                eprintln!("erro: {}", explain(&e));
                code = 1;
            }
        }
    }
    Ok(code)
}

pub fn read_line() -> Result<String> {
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).map_err(|e| anyhow!("não deu para ler a entrada: {e}"))?;
    Ok(line.trim_end_matches(['\r', '\n']).to_string())
}

pub fn ask(question: &str) -> Result<String> {
    print!("{question}");
    std::io::stdout().flush()?;
    read_line()
}

/// Sem resposta, é não.
pub fn confirm(question: &str) -> Result<bool> {
    let answer = ask(&format!("{question} [s/N] "))?;
    let yes = matches!(answer.trim().to_lowercase().as_str(), "s" | "sim" | "y" | "yes");
    if !yes {
        println!("cancelado");
    }
    Ok(yes)
}

/// Em `rustdock logs x | head`, termina quando o `head` termina, em vez de
/// mostrar um erro.
pub fn end_quietly_when_nobody_reads() {
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
}

/// Andamento de um download ou envio. No terminal é uma barra; fora dele, uma
/// linha por etapa. Só aparece se houver o que mostrar.
#[derive(Default)]
pub struct Progress {
    bar: Option<ProgressBar>,
    step: &'static str,
}

impl Progress {
    pub fn event(&mut self, event: ProgressEvent) {
        const WAIT: &str = "{spinner:.cyan} {msg}";
        const BYTES: &str = "{msg} [{wide_bar:.cyan/dim}] {bytes} de {total_bytes}, {bytes_per_sec}";
        const STEPS: &str = "{msg} [{wide_bar:.cyan/dim}] {pos} de {len}";
        match event {
            ProgressEvent::Resolving { .. } => self.show("procurando a imagem", WAIT, 0, 0),
            ProgressEvent::Downloading { done, total } => self.show("baixando", BYTES, done, total),
            ProgressEvent::Extracting { done, total } => self.show("abrindo as camadas", STEPS, done as u64, total as u64),
            ProgressEvent::Uploading { done, total } => self.show("enviando", BYTES, done, total),
            ProgressEvent::Done => self.clear(),
        }
    }

    fn show(&mut self, step: &'static str, template: &str, done: u64, total: u64) {
        let is_new = self.step != step;
        self.step = step;
        if !std::io::stderr().is_terminal() {
            if is_new {
                let size = if template.contains("bytes") { format!(" ({})", human_size(total)) } else { String::new() };
                eprintln!("{step}{size}");
            }
            return;
        }
        let bar = self.bar.get_or_insert_with(|| {
            let bar = ProgressBar::new_spinner();
            bar.enable_steady_tick(Duration::from_millis(120));
            bar
        });
        if is_new {
            if let Ok(style) = ProgressStyle::with_template(template) {
                bar.set_style(style.progress_chars("█▉░"));
            }
            bar.set_message(step);
        }
        bar.set_length(total);
        bar.set_position(done);
    }

    fn clear(&mut self) {
        self.step = "";
        if let Some(bar) = self.bar.take() {
            bar.finish_and_clear();
        }
    }
}

/// Um erro no meio também tira a barra da tela.
impl Drop for Progress {
    fn drop(&mut self) {
        self.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aligns_columns() {
        let mut t = Table::new(["NOME", "Nº", "FIM"], &[1]);
        t.row(["ação".into(), "7".into(), String::new()]);
        t.row(["b".into(), "123".into(), "x".into()]);
        assert_eq!(t.text(), "NOME    Nº   FIM\nação     7\nb      123   x\n");
    }

    #[test]
    fn shortens_text() {
        assert_eq!(short_line("  oi\n\tações  ", 10), "oi ações");
        assert_eq!(short_line("abcdef", 4), "abc…");
        assert_eq!(short_id("sha"), "sha");
    }

    #[test]
    fn explains_without_repeating() {
        let cause = rd_core::Error::io("/x", std::io::Error::other("cheio"));
        assert_eq!(explain(&cause.into()), "não deu para ler ou gravar /x: cheio");
        assert_eq!(explain(&anyhow!("b").context("a")), "a: b");
    }
}
