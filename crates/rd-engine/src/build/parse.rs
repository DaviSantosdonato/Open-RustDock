//! Leitura do Dockerfile: instruções, palavras com aspas e variáveis.

use rd_core::error::{Error, Result};

/// Texto de várias linhas dentro do próprio Dockerfile (`<<FIM`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Heredoc {
    pub name: String,
    pub body: String,
    /// Com o nome entre aspas as variáveis ficam como estão.
    pub literal: bool,
}

#[derive(Clone, Debug)]
pub struct Instr {
    /// Em maiúsculas.
    pub kw: String,
    pub flags: Vec<(String, String)>,
    pub args: String,
    pub docs: Vec<Heredoc>,
    pub line: usize,
    pub escape: char,
}

impl Instr {
    /// Como aparece na tela e no histórico da imagem.
    pub fn text(&self) -> String {
        let flags = self.flags.iter().map(|(name, value)| format!("--{name}={value}"));
        [self.kw.clone()].into_iter().chain(flags).chain([self.args.clone()]).filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ")
    }

    pub fn fail(&self, why: impl std::fmt::Display) -> Error {
        Error::other(format!("Dockerfile, linha {}: {}: {why}", self.line, self.kw))
    }

    pub fn flag(&self, name: &str) -> Option<&str> {
        self.flags.iter().rev().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }

    pub fn only_flags(&self, known: &[&str]) -> Result<()> {
        match self.flags.iter().find(|(name, _)| !known.contains(&name.as_str())) {
            Some((name, _)) => Err(self.fail(format!("a opção --{name} ainda não funciona aqui"))),
            None => Ok(()),
        }
    }

    /// A forma `["programa", "opção"]`.
    pub fn json(&self) -> Option<Vec<String>> {
        self.args.starts_with('[').then(|| serde_json::from_str(&self.args).ok()).flatten()
    }
}

const WITH_FLAGS: &[&str] = &["FROM", "RUN", "COPY", "ADD", "HEALTHCHECK"];
const WITH_DOCS: &[&str] = &["RUN", "COPY", "ADD"];

pub fn parse(text: &str) -> Result<Vec<Instr>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let escape = escape_of(text);
    let mut lines = text.lines().enumerate().map(|(i, l)| (i + 1, l));
    let mut out = Vec::new();
    while let Some((line, first)) = lines.next() {
        if is_blank(first) {
            continue;
        }
        let mut full = String::new();
        let mut piece = first.trim_start();
        // A barra no fim emenda a próxima linha; comentários no meio não contam.
        while let Some(start) = continued(piece, escape) {
            full.push_str(start);
            piece = lines.by_ref().map(|(_, l)| l).find(|l| !is_blank(l)).unwrap_or("");
        }
        full.push_str(piece);
        let full = full.trim();
        if full.is_empty() {
            continue;
        }

        let (word, rest) = full.split_once(char::is_whitespace).unwrap_or((full, ""));
        let mut instr = Instr { kw: word.to_ascii_uppercase(), flags: Vec::new(), args: rest.trim().into(), docs: Vec::new(), line, escape };
        if !word.bytes().all(|b| b.is_ascii_alphabetic()) {
            return Err(Error::other(format!("Dockerfile, linha {line}: não entendi '{word}'")));
        }
        if WITH_FLAGS.contains(&instr.kw.as_str()) {
            take_flags(&mut instr);
        }
        if WITH_DOCS.contains(&instr.kw.as_str()) && instr.json().is_none() {
            for word in raw_words(&instr.args, escape) {
                let Some((name, tabs, literal)) = heredoc_start(word) else { continue };
                let mut body = String::new();
                loop {
                    let Some((_, l)) = lines.next() else {
                        return Err(instr.fail(format!("faltou a linha '{name}' que fecha o texto")));
                    };
                    let l = if tabs { l.trim_start_matches('\t') } else { l };
                    if l == name {
                        break;
                    }
                    body.push_str(l);
                    body.push('\n');
                }
                instr.docs.push(Heredoc { name: name.into(), body, literal });
            }
        }
        out.push(instr);
    }
    Ok(out)
}

fn is_blank(line: &str) -> bool {
    let line = line.trim_start();
    line.is_empty() || line.starts_with('#')
}

fn continued(line: &str, escape: char) -> Option<&str> {
    let start = line.trim_end().strip_suffix(escape)?;
    (!start.ends_with(escape)).then_some(start)
}

/// `# escape=` troca a barra invertida. Só vale antes de qualquer outra coisa.
fn escape_of(text: &str) -> char {
    for line in text.lines() {
        let Some((name, value)) = line.trim().strip_prefix('#').and_then(|l| l.split_once('=')) else { break };
        let name = name.trim();
        if name.eq_ignore_ascii_case("escape") && value.trim() == "`" {
            return '`';
        }
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric()) {
            break;
        }
    }
    '\\'
}

fn take_flags(instr: &mut Instr) {
    while instr.args.starts_with("--") {
        let word = raw_words(&instr.args, instr.escape).first().map(|w| w.to_string()).unwrap_or_default();
        instr.args = instr.args[word.len()..].trim_start().to_string();
        let flag = &word[2..];
        if flag.is_empty() {
            break;
        }
        let (name, value) = flag.split_once('=').unwrap_or((flag, "true"));
        instr.flags.push((name.into(), value.into()));
    }
}

fn heredoc_start(word: &str) -> Option<(&str, bool, bool)> {
    let word = word.trim_start_matches(|c: char| c.is_ascii_digit()).strip_prefix("<<")?;
    let (word, tabs) = word.strip_prefix('-').map_or((word, false), |w| (w, true));
    let name = word.trim_matches(['"', '\'']);
    let good = name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') && name.chars().all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c));
    good.then_some((name, tabs, name.len() != word.len()))
}

/// As palavras como foram escritas, com aspas e tudo.
fn raw_words(text: &str, escape: char) -> Vec<&str> {
    let (mut out, mut start, mut quote) = (Vec::new(), None, None);
    let mut chars = text.char_indices();
    while let Some((i, c)) = chars.next() {
        if c.is_whitespace() && quote.is_none() {
            out.extend(start.take().map(|s| &text[s..i]));
            continue;
        }
        start.get_or_insert(i);
        if c == escape && quote != Some('\'') {
            chars.next();
        } else if quote == Some(c) {
            quote = None;
        } else if quote.is_none() && (c == '"' || c == '\'') {
            quote = Some(c);
        }
    }
    out.extend(start.map(|s| &text[s..]));
    out
}

/// Troca variáveis e tira aspas, como um shell.
pub struct Lexer<'a> {
    pub escape: char,
    pub get: &'a dyn Fn(&str) -> Option<String>,
}

impl Lexer<'_> {
    pub fn words(&self, text: &str) -> Result<Vec<String>> {
        self.scan(text, true)
    }

    /// O texto todo como uma palavra só.
    pub fn whole(&self, text: &str) -> Result<String> {
        Ok(self.scan(text, false)?.pop().unwrap_or_default())
    }

    /// Só as variáveis; aspas ficam. Serve para o conteúdo de um arquivo.
    pub fn variables(&self, text: &str) -> Result<String> {
        let chars: Vec<char> = text.chars().collect();
        let (mut out, mut i) = (String::new(), 0);
        while i < chars.len() {
            if chars[i] == self.escape && matches!(chars.get(i + 1), Some(c) if *c == '$' || *c == self.escape) {
                out.push(chars[i + 1]);
                i += 2;
            } else if chars[i] == '$' {
                let (value, used) = self.variable(&chars[i..])?;
                out.push_str(&value);
                i += used;
            } else {
                out.push(chars[i]);
                i += 1;
            }
        }
        Ok(out)
    }

    fn scan(&self, text: &str, split: bool) -> Result<Vec<String>> {
        let chars: Vec<char> = text.chars().collect();
        let (mut out, mut word, mut quote, mut i) = (Vec::new(), None::<String>, None, 0);
        while i < chars.len() {
            let c = chars[i];
            i += 1;
            if split && quote.is_none() && c.is_whitespace() {
                out.extend(word.take());
                continue;
            }
            let word = word.get_or_insert_default();
            if quote == Some(c) {
                quote = None;
            } else if quote == Some('\'') {
                word.push(c);
            } else if quote.is_none() && (c == '"' || c == '\'') {
                quote = Some(c);
            } else if c == self.escape && i < chars.len() {
                let next = chars[i];
                if quote.is_some() && next != '"' && next != '$' && next != self.escape {
                    word.push(c);
                }
                word.push(next);
                i += 1;
            } else if c == '$' {
                let (value, used) = self.variable(&chars[i - 1..])?;
                word.push_str(&value);
                i += used - 1;
            } else {
                word.push(c);
            }
        }
        if quote.is_some() {
            return Err(Error::other(format!("faltou fechar as aspas em: {text}")));
        }
        out.extend(word);
        Ok(out)
    }

    /// `chars` começa no `$`. Devolve o valor e quantas letras foram usadas.
    fn variable(&self, chars: &[char]) -> Result<(String, usize)> {
        let braces = chars.get(1) == Some(&'{');
        let start = if braces { 2 } else { 1 };
        let len = chars[start..].iter().take_while(|c| c.is_ascii_alphanumeric() || **c == '_').count();
        let name: String = chars[start..start + len].iter().collect();
        let mut at = start + len;
        if name.is_empty() || name.starts_with(|c: char| c.is_ascii_digit()) {
            return if braces { Err(Error::other("variável sem nome em ${...}")) } else { Ok(("$".into(), 1)) };
        }
        let value = (self.get)(&name);
        if !braces {
            return Ok((value.unwrap_or_default(), at));
        }

        let from = at;
        let mut open = 1;
        loop {
            match chars.get(at) {
                None => return Err(Error::other(format!("faltou o }} depois de ${{{name}"))),
                Some('{') if chars[at - 1] == '$' => open += 1,
                Some('}') => open -= 1,
                _ => {}
            }
            at += 1;
            if open == 0 {
                break;
            }
        }
        let rule: String = chars[from..at - 1].iter().collect();
        if rule.is_empty() {
            return Ok((value.unwrap_or_default(), at));
        }
        // Com `:`, vazio conta como se não existisse.
        let (value, rule) = match rule.strip_prefix(':') {
            Some(rest) => (value.filter(|v| !v.is_empty()), rest),
            None => (value, rule.as_str()),
        };
        let other = |skip: &str| self.whole(&rule[skip.len()..]);
        let result = match rule.chars().next() {
            Some('-') => value.map_or_else(|| other("-"), Ok)?,
            Some('+') => if value.is_some() { other("+")? } else { String::new() },
            Some('?') => match value {
                Some(value) => value,
                None => return Err(Error::other(format!("{name}: {}", other("?")?))),
            },
            _ => return Err(Error::other(format!("${{{name}{rule}}} ainda não funciona"))),
        };
        Ok((result, at))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lexer(get: &dyn Fn(&str) -> Option<String>) -> Lexer<'_> {
        Lexer { escape: '\\', get }
    }

    fn vars(name: &str) -> Option<String> {
        match name {
            "A" => Some("1".into()),
            "ESPACO" => Some("x y".into()),
            "VAZIA" => Some(String::new()),
            _ => None,
        }
    }

    #[test]
    fn instructions() {
        let text = "\u{feff}# syntax=docker/dockerfile:1\r\nfrom --platform=linux/amd64 alpine AS base\r\n\nRUN apk add \\\n  # no meio\n\n  curl a\\\nb\nCMD [\"a\", \"b c\"]\n";
        let list = parse(text).unwrap();
        assert_eq!(list.iter().map(|i| i.kw.as_str()).collect::<Vec<_>>(), ["FROM", "RUN", "CMD"]);
        assert_eq!(list[0].flag("platform"), Some("linux/amd64"));
        assert_eq!(list[0].args, "alpine AS base");
        assert_eq!((list[1].args.as_str(), list[1].line), ("apk add   curl ab", 4));
        assert_eq!(list[2].json().unwrap(), ["a", "b c"]);
        assert!(parse("1x y").is_err());
        let list = parse("# escape=`\nRUN a `\n  b\\\nCMD x").unwrap();
        assert_eq!((list.len(), list[0].args.as_str()), (2, "a   b\\"));
    }

    #[test]
    fn heredocs() {
        let list = parse("COPY <<A <<-'B' /x/\num $A\nA\n\tdois $A\n\tB\nRUN echo \"<<C\" $((1 << 2)) <<<D\nRUN cat <<E > /f\n# fica\nE\n").unwrap();
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].docs[0], Heredoc { name: "A".into(), body: "um $A\n".into(), literal: false });
        assert_eq!(list[0].docs[1], Heredoc { name: "B".into(), body: "dois $A\n".into(), literal: true });
        assert!(list[1].docs.is_empty());
        assert_eq!(list[2].docs[0].body, "# fica\n");
        assert!(parse("RUN <<A\nsem fim").is_err());
    }

    #[test]
    fn words() {
        let lx = lexer(&vars);
        assert_eq!(lx.words(r#"a "b $A" 'c $A' d\ e "" f$ESPACO"#).unwrap(), ["a", "b 1", "c $A", "d e", "", "fx y"]);
        assert_eq!(lx.words(r#"\$A "\$A \n" $ 5$"#).unwrap(), ["$A", "$A \\n", "$", "5$"]);
        assert_eq!(lx.whole(r#"  um "dois"  três "#).unwrap(), "  um dois  três ");
        assert_eq!(lx.variables("\"$A\" \\$A 'x'\n").unwrap(), "\"1\" $A 'x'\n");
        assert!(lx.words("'aberta").is_err());
    }

    #[test]
    fn variables() {
        let lx = lexer(&vars);
        for (text, want) in [
            ("x${A}y", "x1y"),
            ("${B:-${A}2}", "12"),
            ("${VAZIA:-z}${VAZIA-z}", "z"),
            ("${A:+sim}${VAZIA:+não}${VAZIA+sim}", "simsim"),
            ("$B", ""),
            ("${A:?falta}", "1"),
        ] {
            assert_eq!(lx.whole(text).unwrap(), want, "{text}");
        }
        for bad in ["${B:?falta}", "${A", "${}", "${A/x/y}"] {
            assert!(lx.whole(bad).is_err(), "{bad}");
        }
    }
}
