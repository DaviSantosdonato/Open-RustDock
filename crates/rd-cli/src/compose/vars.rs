//! `${VARIAVEL}` dentro do arquivo e os arquivos `.env`.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use anyhow::{anyhow, bail, Result};
use serde_json::Value;

/// As variáveis do terminal valem mais que as do `.env`.
#[derive(Default)]
pub struct Vars {
    file: BTreeMap<String, String>,
    /// Usadas sem existir: viram texto vazio, com um aviso.
    missing: RefCell<BTreeSet<String>>,
}

impl Vars {
    pub fn read_file(&mut self, text: &str) -> Result<()> {
        for (name, value) in dotenv(text, self)? {
            if let Some(value) = value {
                self.file.insert(name, value);
            }
        }
        Ok(())
    }

    pub fn get(&self, name: &str) -> Option<String> {
        std::env::var(name).ok().or_else(|| self.file.get(name).cloned())
    }

    /// Para um arquivo incluído: começa com as mesmas.
    pub fn child(&self) -> Vars {
        Vars { file: self.file.clone(), ..Vars::default() }
    }

    /// Só o que ainda não tem valor.
    pub fn read_defaults(&mut self, text: &str) -> Result<()> {
        for (name, value) in dotenv(text, self)? {
            if let Some(value) = value {
                self.file.entry(name).or_insert(value);
            }
        }
        Ok(())
    }

    pub fn take_missing(&self, other: &Vars) {
        self.missing.borrow_mut().append(&mut other.missing.borrow_mut());
    }

    pub fn missing(&self) -> Vec<String> {
        self.missing.take().into_iter().collect()
    }

    /// Troca as variáveis em todos os textos.
    pub fn fill(&self, value: &mut Value) -> Result<()> {
        match value {
            Value::String(text) if text.contains('$') => *text = self.fill_text(text)?,
            Value::Array(list) => list.iter_mut().try_for_each(|v| self.fill(v))?,
            Value::Object(map) => map.values_mut().try_for_each(|v| self.fill(v))?,
            _ => {}
        }
        Ok(())
    }

    pub fn fill_text(&self, text: &str) -> Result<String> {
        expand(text, &|name| self.get(name), &|name| {
            self.missing.borrow_mut().insert(name.to_string());
        })
    }
}

type Get<'a> = &'a dyn Fn(&str) -> Option<String>;

/// `$X`, `${X}`, `${X:-padrão}`, `${X:?erro}`, `${X:+troca}` e `$$`.
fn expand(text: &str, get: Get, missing: &dyn Fn(&str)) -> Result<String> {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find('$') {
        out.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        if let Some(after) = rest.strip_prefix('$') {
            out.push('$');
            rest = after;
        } else if let Some(after) = rest.strip_prefix('{') {
            let end = closing(after).ok_or_else(|| anyhow!("falta fechar a chave em: {text}"))?;
            out.push_str(&braced(&after[..end], get, missing).map_err(|e| anyhow!("em '{text}': {e}"))?);
            rest = &after[end + 1..];
        } else {
            let name = name_of(rest);
            if name.is_empty() {
                bail!("há um $ solto em '{text}'; para escrever um $ de verdade, use $$");
            }
            out.push_str(&get(name).unwrap_or_else(|| {
                missing(name);
                String::new()
            }));
            rest = &rest[name.len()..];
        }
    }
    out.push_str(rest);
    Ok(out)
}

fn name_of(text: &str) -> &str {
    let end = text.find(|c: char| !c.is_ascii_alphanumeric() && c != '_').unwrap_or(text.len());
    if text.starts_with(|c: char| c.is_ascii_digit()) { "" } else { &text[..end] }
}

/// Onde fecha a chave, contando as de dentro.
fn closing(text: &str) -> Option<usize> {
    let mut depth = 0;
    for (i, c) in text.char_indices() {
        match c {
            '{' if text[..i].ends_with('$') => depth += 1,
            '}' if depth == 0 => return Some(i),
            '}' => depth -= 1,
            _ => {}
        }
    }
    None
}

fn braced(text: &str, get: Get, missing: &dyn Fn(&str)) -> Result<String> {
    let name = name_of(text);
    if name.is_empty() {
        bail!("falta o nome da variável em ${{{text}}}");
    }
    let rest = &text[name.len()..];
    // Com dois pontos, vazia é o mesmo que não existir.
    let (value, rest) = match rest.strip_prefix(':') {
        Some(rest) => (get(name).filter(|v| !v.is_empty()), rest),
        None => (get(name), rest),
    };
    let other = |skip: usize| expand(&rest[skip..], get, missing);
    match (rest.chars().next(), value) {
        (None, value) if text == name => Ok(value.unwrap_or_else(|| {
            missing(name);
            String::new()
        })),
        (Some('-'), value) => value.map_or_else(|| other(1), Ok),
        (Some('+'), value) => value.map_or(Ok(String::new()), |_| other(1)),
        (Some('?'), Some(value)) => Ok(value),
        (Some('?'), None) => match other(1)?.as_str() {
            "" => bail!("a variável {name} precisa ter um valor"),
            why => bail!("a variável {name} precisa ter um valor: {why}"),
        },
        _ => bail!("não entendi ${{{text}}}"),
    }
}

/// `NOME=valor` por linha, com aspas e comentários. Só `NOME` herda o valor de
/// fora, se houver.
pub fn dotenv(text: &str, outer: &Vars) -> Result<Vec<(String, Option<String>)>> {
    let mut out: Vec<(String, Option<String>)> = Vec::new();
    let mut rest = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut number = 0;
    while !rest.is_empty() {
        number += 1;
        let (line, after) = rest.split_once('\n').unwrap_or((rest, ""));
        rest = after;
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line).trim_start();
        let Some((name, value)) = line.split_once('=') else {
            out.push((line.to_string(), outer.get(line)));
            continue;
        };
        let (name, value) = (name.trim_end(), value.trim_start());
        if name.is_empty() || name.contains(char::is_whitespace) {
            bail!("linha {number}: escreva NOME=valor");
        }
        let get = |n: &str| outer.get(n).or_else(|| out.iter().rev().find(|(k, _)| k == n).and_then(|(_, v)| v.clone()));
        let fill = |text: &str| expand(text, &get, &|_| ()).map_err(|e| anyhow!("linha {number}: {e}"));
        let value = match value.chars().next() {
            Some(quote @ ('"' | '\'')) => {
                // Entre aspas o texto pode seguir nas próximas linhas.
                let mut whole = value[1..].to_string();
                let end = loop {
                    if let Some(end) = end_of_quote(&whole, quote) {
                        break end;
                    }
                    if rest.is_empty() {
                        bail!("linha {number}: aspas abertas e não fechadas");
                    }
                    let (next, after) = rest.split_once('\n').unwrap_or((rest, ""));
                    whole.push('\n');
                    whole.push_str(next.trim_end_matches('\r'));
                    rest = after;
                };
                whole.truncate(end);
                if quote == '"' { fill(&unescape(&whole))? } else { whole }
            }
            _ => fill(value.split(" #").next().unwrap_or("").trim_end())?,
        };
        out.push((name.to_string(), Some(value)));
    }
    Ok(out)
}

fn end_of_quote(text: &str, quote: char) -> Option<usize> {
    let mut escaped = false;
    for (i, c) in text.char_indices() {
        if c == quote && !escaped {
            return Some(i);
        }
        escaped = quote == '"' && c == '\\' && !escaped;
    }
    None
}

fn unescape(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            // Na etapa seguinte `$$` volta a ser um cifrão só.
            Some('$') => out.push_str("$$"),
            Some(c @ ('"' | '\\')) => out.push(c),
            Some(c) => out.extend(['\\', c]),
            None => out.push('\\'),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars() -> Vars {
        let mut vars = Vars::default();
        vars.read_file("RD_A=um\nRD_VAZIA=\nRD_B=${RD_A}-dois\n").unwrap();
        vars
    }

    #[test]
    fn fills_like_compose() {
        let v = vars();
        for (text, want) in [
            ("$RD_A.x", "um.x"),
            ("${RD_B}", "um-dois"),
            ("a$$b $${RD_A}", "a$b ${RD_A}"),
            ("${RD_NADA:-${RD_A}}!", "um!"),
            ("${RD_VAZIA-x}|${RD_VAZIA:-x}", "|x"),
            ("${RD_A:+tem}${RD_NADA+tem}", "tem"),
            ("${RD_NADA:-{}}", "{}"),
            ("sem", "sem"),
        ] {
            assert_eq!(v.fill_text(text).unwrap(), want, "{text}");
        }
        assert!(v.missing().is_empty());
        assert_eq!(v.fill_text("[$RD_NADA]").unwrap(), "[]");
        assert_eq!(v.missing(), ["RD_NADA"]);
        for bad in ["${RD_A", "$", "custa $5", "${}", "${RD_A!}", "${RD_NADA:?faltou}", "${RD_VAZIA:?}", "${RD_A:}"] {
            assert!(v.fill_text(bad).is_err(), "{bad}");
        }
        assert!(v.fill_text("${RD_NADA:?faltou}").unwrap_err().to_string().contains("faltou"));
    }

    #[test]
    fn env_files() {
        let text = "# nada\n\nexport A = 1 # um\r\nB='x # $A'\nC=\"l1\\n\\$A $A\"\nD=\"duas\nlinhas\"\nE=a#b\nRD_A\nRD_NADA\n";
        let got = dotenv(text, &vars()).unwrap();
        let got: Vec<_> = got.iter().map(|(k, v)| (k.as_str(), v.as_deref())).collect();
        assert_eq!(
            got,
            [
                ("A", Some("1")),
                ("B", Some("x # $A")),
                ("C", Some("l1\n$A 1")),
                ("D", Some("duas\nlinhas")),
                ("E", Some("a#b")),
                ("RD_A", Some("um")),
                ("RD_NADA", None)
            ]
        );
        assert!(dotenv("A=\"x", &vars()).is_err() && dotenv("=x", &vars()).is_err());
    }
}
