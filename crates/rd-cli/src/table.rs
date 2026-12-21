//! Tabela simples alinhada por colunas, sem molduras (estilo terminal).

pub struct Table {
    headers: Vec<String>,
    rows: Vec<Vec<String>>,
    right: Vec<usize>,
    gap: usize,
}

impl Table {
    pub fn new(headers: &[&str]) -> Self {
        Table {
            headers: headers.iter().map(|h| h.to_string()).collect(),
            rows: Vec::new(),
            right: Vec::new(),
            gap: 3,
        }
    }

    /// Alinha a coluna `col` à direita (números).
    pub fn right(mut self, col: usize) -> Self {
        self.right.push(col);
        self
    }

    pub fn row(&mut self, cells: Vec<String>) {
        debug_assert_eq!(cells.len(), self.headers.len(), "tabela com colunas diferentes do cabeçalho");
        self.rows.push(cells);
    }

    fn widths(&self) -> Vec<usize> {
        let mut w: Vec<usize> = self.headers.iter().map(|h| width(h)).collect();
        for row in &self.rows {
            for (i, cell) in row.iter().enumerate() {
                if i < w.len() {
                    w[i] = w[i].max(width(cell));
                }
            }
        }
        w
    }

    fn line(&self, cells: &[String], widths: &[usize]) -> String {
        let mut out = String::new();
        for (i, cell) in cells.iter().enumerate() {
            if i > 0 {
                out.push_str(&" ".repeat(self.gap));
            }
            let pad = widths[i].saturating_sub(width(cell));
            if self.right.contains(&i) {
                out.push_str(&" ".repeat(pad));
                out.push_str(cell);
            } else {
                out.push_str(cell);
                if i + 1 < cells.len() {
                    out.push_str(&" ".repeat(pad));
                }
            }
        }
        out.trim_end().to_string()
    }

    pub fn print(&self) {
        let widths = self.widths();
        println!("{}", self.line(&self.headers, &widths));
        for row in &self.rows {
            println!("{}", self.line(row, &widths));
        }
    }
}

fn width(s: &str) -> usize {
    s.chars().count()
}

/// Corta `s` em `max` caracteres (contando `…`), sem quebrar caracteres UTF-8.
pub fn truncate(s: &str, max: usize) -> String {
    let count = s.chars().count();
    if count <= max {
        return s.to_string();
    }
    if max == 0 {
        return String::new();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Escapa caracteres de controle para caber numa linha de tabela.
pub fn one_line(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\n' | '\r' | '\t' => ' ',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncates_by_chars() {
        assert_eq!(truncate("ações", 10), "ações");
        assert_eq!(truncate("abcdef", 4), "abc…");
        assert_eq!(truncate("abc", 0), "");
    }

    #[test]
    fn flattens_control_chars() {
        assert_eq!(one_line("a\nb\tc\r\nd"), "a b c d");
        assert_eq!(one_line("  oi   mundo "), "oi mundo");
    }
}
