//! Parser do Dockerfile: instruções lógicas, palavras com aspas, expansão de
//! variáveis (`$VAR`, `${VAR:-alt}`…) e leitura de flags (`--from=`, etc.).
//!
//! É um parser próprio, sem dependência de crates de Dockerfile. Ele não tenta
//! interpretar nada: só separa as instruções e oferece os utilitários que o
//! builder usa para cada instrução.

use std::collections::BTreeMap;

use rd_core::error::{Error, Result};

/// Uma instrução lógica do Dockerfile (já com continuações unidas).
#[derive(Clone, Debug)]
pub(crate) struct Instr {
    /// Palavra-chave em maiúsculas (`RUN`, `COPY`…).
    pub kw: String,
    /// Argumentos crus depois da palavra-chave (espaços das pontas removidos).
    pub args: String,
    /// `PALAVRA argumentos` normalizado (vai no histórico da imagem).
    pub raw: String,
    /// Linha do arquivo onde a instrução começa (1-based, para erros).
    pub line: usize,
}

/// Remove aspas simples/duplas nas pontas de um valor de flag.
pub(crate) fn strip_quotes(s: &str) -> String {
    let t = s.trim();
    if t.len() >= 2 {
        let b = t.as_bytes();
        if (b[0] == b'"' && b[t.len() - 1] == b'"') || (b[0] == b'\'' && b[t.len() - 1] == b'\'') {
            return t[1..t.len() - 1].to_string();
        }
    }
    t.to_string()
}

/// Quebra o Dockerfile em instruções lógicas.
///
/// - linhas em branco e comentários (`#`) são ignorados;
/// - uma linha terminada no caractere de escape (`\` por padrão, ou o definido
///   pelo parser directive `# escape=`) continua na próxima;
/// - suporta o parser directive `# escape=` nas primeiras linhas do arquivo.
pub(crate) fn parse_dockerfile(text: &str) -> Result<Vec<Instr>> {
    let mut lines: Vec<&str> = text.lines().map(|l| l.strip_suffix('\r').unwrap_or(l)).collect();
    // remove BOM, se houver
    if let Some(first) = lines.first_mut() {
        if let Some(stripped) = first.strip_prefix('\u{feff}') {
            *first = stripped;
        }
    }

    // Parser directives ficam no topo (antes de qualquer instrução ou linha em
    // branco). Só `escape` interessa aqui; `syntax`/`check` são ignorados.
    let mut escape = '\\';
    let mut start = 0usize;
    while start < lines.len() {
        let t = lines[start].trim();
        if t.is_empty() {
            // Docker: uma linha em branco encerra o bloco de directives.
            break;
        }
        if !t.starts_with('#') {
            break;
        }
        let directive = t.trim_start_matches('#').trim();
        let lower = directive.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("escape") {
            let rest_trim = rest.trim_start();
            if let Some(val) = rest_trim.strip_prefix('=') {
                let val = val.trim();
                let mut chars = val.chars();
                if let (Some(c), None) = (chars.next(), chars.next()) {
                    if c != ' ' && c != '\t' {
                        escape = c;
                    }
                }
            }
        }
        start += 1;
    }

    let mut out: Vec<Instr> = Vec::new();
    let mut buf = String::new();
    let mut has_buf = false;
    let mut start_line = 0usize;
    let mut continues = false;

    let flush = |buf: &mut String, line: usize, out: &mut Vec<Instr>| -> Result<()> {
        let logical = buf.trim().to_string();
        buf.clear();
        if logical.is_empty() {
            return Ok(());
        }
        let (first, rest) = match logical.split_once(|c: char| c.is_whitespace()) {
            Some((a, b)) => (a, b.trim()),
            None => (logical.as_str(), ""),
        };
        let kw = first.to_ascii_uppercase();
        if kw.is_empty() || !kw.chars().all(|c| c.is_ascii_alphabetic()) {
            return Err(Error::other(format!(
                "Dockerfile linha {line}: instrução inválida: '{first}'"
            )));
        }
        let raw = if rest.is_empty() { kw.clone() } else { format!("{kw} {rest}") };
        out.push(Instr { kw, args: rest.to_string(), raw, line });
        Ok(())
    };

    for (idx, raw_line) in lines.iter().enumerate().skip(start) {
        let line_no = idx + 1;
        let below = raw_line.trim_start();
        if below.starts_with('#') {
            continue;
        }
        if below.trim().is_empty() {
            continue;
        }
        let t = below.trim_end();
        let trailing = t.chars().rev().take_while(|c| *c == escape).count();
        let ends = trailing % 2 == 1;
        let piece = if ends {
            // tira a última ocorrência do escape + espaços antes dela
            let mut s = t.to_string();
            s.pop();
            s.trim_end().to_string()
        } else {
            t.to_string()
        };
        if !continues {
            buf.clear();
            start_line = line_no;
            has_buf = true;
        }
        // desfaz o escape duplo no meio do texto? Não: só o da ponta importa.
        let _ = &piece;
        if has_buf && !buf.is_empty() {
            buf.push(' ');
        }
        buf.push_str(piece.trim());
        if !ends {
            continues = false;
            has_buf = false;
            flush(&mut buf, start_line, &mut out)?;
        } else {
            continues = true;
        }
    }
    if !buf.trim().is_empty() {
        flush(&mut buf, start_line, &mut out)?;
    }
    Ok(out)
}

/// Quebra um texto em palavras respeitando aspas simples/duplas e `\`.
///
/// - aspas simples: tudo literal até a próxima `'`;
/// - aspas duplas: `\"`, `\\`, `\$` e `` \` `` são escapados; o resto literal;
/// - fora de aspas: `\x` vira `x` (como no shell);
/// - palavras vazias entre aspas (`""`) contam como palavra vazia.
pub(crate) fn split_words(s: &str) -> Result<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut has = false;
    let mut quote: Option<char> = None;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match quote {
            Some('\'') => {
                if c == '\'' {
                    quote = None;
                } else {
                    cur.push(c);
                }
            }
            Some('"') => {
                if c == '"' {
                    quote = None;
                } else if c == '\\' {
                    match chars.peek().copied() {
                        Some(n @ ('"' | '\\' | '$' | '`')) => {
                            cur.push(n);
                            chars.next();
                        }
                        _ => cur.push('\\'),
                    }
                } else {
                    cur.push(c);
                }
            }
            Some(_) => unreachable!(),
            None => {
                if c.is_whitespace() {
                    if has {
                        out.push(std::mem::take(&mut cur));
                        has = false;
                    }
                } else if c == '\'' || c == '"' {
                    quote = Some(c);
                    has = true;
                } else if c == '\\' {
                    match chars.next() {
                        Some(n) => {
                            cur.push(n);
                            has = true;
                        }
                        None => cur.push('\\'),
                    }
                } else {
                    cur.push(c);
                    has = true;
                }
            }
        }
    }
    if quote.is_some() {
        return Err(Error::other(format!("aspas sem fechamento em: {s}")));
    }
    if has {
        out.push(cur);
    }
    Ok(out)
}

/// Expande variáveis em `input`.
///
/// Suporta `$NOME`, `${NOME}`, `${NOME:-padrão}`, `${NOME-padrão}`,
/// `${NOME:+alt}` e `${NOME+alt}`. `\$` vira `$` literal. Operadores
/// desconhecidos são preservados como texto (não somem).
pub(crate) fn expand_vars(input: &str, lookup: &dyn Fn(&str) -> Option<String>) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if c == '\\' && i + 1 < chars.len() && chars[i + 1] == '$' {
            out.push('$');
            i += 2;
            continue;
        }
        if c != '$' {
            out.push(c);
            i += 1;
            continue;
        }
        if i + 1 >= chars.len() {
            out.push('$');
            break;
        }
        if chars[i + 1] == '{' {
            // procura o `}` correspondente, aceitando chaves aninhadas
            let mut depth = 1usize;
            let mut j = i + 2;
            while j < chars.len() {
                if chars[j] == '$' && j + 1 < chars.len() && chars[j + 1] == '{' {
                    depth += 1;
                    j += 2;
                    continue;
                }
                if chars[j] == '}' {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                j += 1;
            }
            if j >= chars.len() {
                // chave sem fechamento: literal
                out.push('$');
                i += 1;
                continue;
            }
            let inner: String = chars[i + 2..j].iter().collect();
            let name_end = inner
                .find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
                .unwrap_or(inner.len());
            let name = &inner[..name_end];
            let op_rest = &inner[name_end..];
            if name.is_empty() {
                out.push_str("${");
                out.push_str(&inner);
                out.push('}');
                i = j + 1;
                continue;
            }
            let value = lookup(name);
            match op_rest {
                "" => out.push_str(&value.unwrap_or_default()),
                r if r.starts_with(":-") => match value {
                    Some(v) if !v.is_empty() => out.push_str(&v),
                    _ => out.push_str(&expand_vars(&r[2..], lookup)),
                },
                r if r.starts_with('-') => match value {
                    Some(v) => out.push_str(&v),
                    None => out.push_str(&expand_vars(&r[1..], lookup)),
                },
                r if r.starts_with(":+") => {
                    let set = matches!(&value, Some(v) if !v.is_empty());
                    if set {
                        out.push_str(&expand_vars(&r[2..], lookup));
                    }
                }
                r if r.starts_with('+') => {
                    if value.is_some() {
                        out.push_str(&expand_vars(&r[1..], lookup));
                    }
                }
                _ => {
                    // operador que não conhecemos: preserva literal
                    out.push_str("${");
                    out.push_str(&inner);
                    out.push('}');
                }
            }
            i = j + 1;
            continue;
        }
        // `$NOME`
        let mut j = i + 1;
        if j < chars.len() && (chars[j].is_ascii_alphabetic() || chars[j] == '_') {
            j += 1;
            while j < chars.len() && (chars[j].is_ascii_alphanumeric() || chars[j] == '_') {
                j += 1;
            }
            let name: String = chars[i + 1..j].iter().collect();
            out.push_str(&lookup(&name).unwrap_or_default());
            i = j;
        } else {
            out.push('$');
            i += 1;
        }
    }
    out
}

/// Tenta ler `["a", "b"]` (formato exec). Devolve `None` se não for JSON válido.
pub(crate) fn try_json_array(s: &str) -> Option<Vec<String>> {
    let t = s.trim();
    if !t.starts_with('[') {
        return None;
    }
    serde_json::from_str::<Vec<String>>(t).ok()
}

/// Argumentos de `COPY`/`ADD`/`CMD`/`ENTRYPOINT` etc.: JSON array ou palavras.
pub(crate) fn split_args_or_json(s: &str) -> Result<(Vec<String>, bool)> {
    if let Some(arr) = try_json_array(s) {
        return Ok((arr, true));
    }
    if s.trim_start().starts_with('[') {
        // parece JSON mas está quebrado: erro claro (aspas/paths esquisitos
        // sem JSON válido seriam tratados como palavras, mas aqui avisamos)
        if let Err(e) = serde_json::from_str::<Vec<String>>(s.trim()) {
            let words = split_words(s);
            if let Ok(w) = &words {
                if w.is_empty() {
                    return Err(Error::other(format!("JSON exec inválido: {e}")));
                }
            }
            return words.map(|w| (w, false));
        }
    }
    Ok((split_words(s)?, false))
}

/// Lê `chave=valor` (ou a forma antiga `chave valor`) usada em ENV e LABEL.
pub(crate) fn parse_key_values(args: &str, line: usize, what: &str) -> Result<Vec<(String, String)>> {
    let words = split_words(args)?;
    if words.is_empty() {
        return Err(Error::other(format!("Dockerfile linha {line}: {what} sem argumentos")));
    }
    if words[0].contains('=') {
        let mut out = Vec::new();
        for w in words {
            match w.split_once('=') {
                Some((k, v)) if !k.is_empty() => out.push((k.to_string(), v.to_string())),
                _ => {
                    return Err(Error::other(format!(
                        "Dockerfile linha {line}: {what} espera chave=valor, veio '{w}'"
                    )))
                }
            }
        }
        Ok(out)
    } else {
        // forma antiga: a chave é a primeira palavra e o resto (cru) é o valor
        let key = words[0].clone();
        let rest = args.trim_start();
        let after_key = rest.get(key.len()..).unwrap_or("").trim();
        let value = strip_quotes(after_key);
        Ok(vec![(key, value)])
    }
}

/// `ARG NOME[=padrão]` → `(nome, padrão)`.
pub(crate) fn parse_arg_def(args: &str, line: usize) -> Result<(String, Option<String>)> {
    let words = split_words(args)?;
    if words.len() != 1 {
        return Err(Error::other(format!(
            "Dockerfile linha {line}: ARG espera um nome (e opcionalmente =valor)"
        )));
    }
    let (name, default) = match words[0].split_once('=') {
        Some((n, v)) => (n.to_string(), Some(v.to_string())),
        None => (words[0].clone(), None),
    };
    if !valid_arg_name(&name) {
        return Err(Error::other(format!(
            "Dockerfile linha {line}: nome de ARG inválido: '{name}'"
        )));
    }
    Ok((name, default))
}

pub(crate) fn valid_arg_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Nome de estágio (`AS nome`) aceito.
pub(crate) fn valid_stage_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name.chars().next().map(|c| c.is_ascii_alphanumeric()).unwrap_or(false)
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

/// Lê flags no início de `args` (`--nome=valor` ou `--nome`).
///
/// Devolve o mapa de flags e o resto cru (sem as flags), preservando o texto
/// original do comando (importante para `RUN`).
pub(crate) fn parse_flags(args: &str, allowed: &[&str]) -> Result<(BTreeMap<String, String>, String)> {
    let mut flags: BTreeMap<String, String> = BTreeMap::new();
    let mut rest = args.trim_start();
    loop {
        if !rest.starts_with("--") {
            break;
        }
        // lê um token de flag até espaço fora de aspas
        let mut token = String::new();
        let mut chars = rest.char_indices();
        let mut end = rest.len();
        let mut quote: Option<char> = None;
        while let Some((i, c)) = chars.next() {
            match quote {
                Some(q) => {
                    token.push(c);
                    if c == q {
                        quote = None;
                    } else if c == '\\' && q == '"' {
                        if let Some((_, n)) = chars.next() {
                            token.push(n);
                        }
                    }
                }
                None => {
                    if c.is_whitespace() {
                        end = i;
                        break;
                    }
                    if c == '"' || c == '\'' {
                        quote = Some(c);
                        token.push(c);
                    } else {
                        token.push(c);
                    }
                }
            }
        }
        if !token.starts_with("--") {
            break;
        }
        let body = &token[2..];
        let (name, value) = match body.split_once('=') {
            Some((n, v)) => (n.to_string(), strip_quotes(v)),
            None => (body.to_string(), String::new()),
        };
        if !allowed.contains(&name.as_str()) {
            return Err(Error::other(format!(
                "flag não suportada: --{name} (aceitas aqui: {})",
                allowed.iter().map(|a| format!("--{a}")).collect::<Vec<_>>().join(", ")
            )));
        }
        flags.insert(name, value);
        rest = rest[end..].trim_start();
        if rest.is_empty() {
            break;
        }
    }
    Ok((flags, rest.to_string()))
}

/// `FROM [--platform=...] <imagem> [AS <nome>]` já com variáveis expandidas.
#[derive(Clone, Debug)]
pub(crate) struct FromSpec {
    pub platform: Option<String>,
    pub image: String,
    pub name: Option<String>,
}

pub(crate) fn parse_from(expanded_args: &str, line: usize) -> Result<FromSpec> {
    let (flags, rest) = parse_flags(expanded_args, &["platform"])?;
    let words = split_words(&rest)?;
    let platform = flags.get("platform").cloned().filter(|p| !p.is_empty());
    match words.len() {
        1 => Ok(FromSpec { platform, image: words[0].clone(), name: None }),
        3 if words[1].eq_ignore_ascii_case("AS") => {
            if !valid_stage_name(&words[2]) {
                return Err(Error::other(format!(
                    "Dockerfile linha {line}: nome de estágio inválido: '{}'",
                    words[2]
                )));
            }
            Ok(FromSpec { platform, image: words[0].clone(), name: Some(words[2].clone()) })
        }
        _ => Err(Error::other(format!(
            "Dockerfile linha {line}: FROM inválido (use `FROM imagem [AS nome]`): {expanded_args}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_continuations_and_comments() {
        let df = "# syntax=docker/dockerfile:1\nFROM alpine:3.20 AS base\nRUN apk add --no-cache \\\n  # comentário no meio\n  curl \\\n  git\nENV A=1 B=\"dois\"\n";
        let ins = parse_dockerfile(df).unwrap();
        assert_eq!(ins.len(), 3);
        assert_eq!(ins[0].kw, "FROM");
        assert_eq!(ins[0].args, "alpine:3.20 AS base");
        assert_eq!(ins[1].kw, "RUN");
        assert_eq!(ins[1].args, "apk add --no-cache curl git");
        assert_eq!(ins[1].line, 3);
        assert_eq!(ins[2].raw, "ENV A=1 B=\"dois\"");
    }

    #[test]
    fn words_and_quotes() {
        assert_eq!(split_words("a \"b c\" 'd e' f\\ g").unwrap(), vec!["a", "b c", "d e", "f g"]);
        assert_eq!(split_words("A=\"x y\" B=2").unwrap(), vec!["A=x y", "B=2"]);
        assert_eq!(split_words("\"\" x").unwrap(), vec!["", "x"]);
        assert!(split_words("'sem fim").is_err());
    }

    #[test]
    fn expands_variables() {
        let lk = |n: &str| match n {
            "A" => Some("1".to_string()),
            "EMPTY" => Some(String::new()),
            _ => None,
        };
        assert_eq!(expand_vars("x${A}y", &lk), "x1y");
        assert_eq!(expand_vars("$A-${MISSING:-pad}", &lk), "1-pad");
        assert_eq!(expand_vars("${A:+alt}", &lk), "alt");
        assert_eq!(expand_vars("${EMPTY:-vazio}", &lk), "vazio");
        assert_eq!(expand_vars("${EMPTY-vazio}", &lk), "");
        assert_eq!(expand_vars("\\$A", &lk), "$A");
        assert_eq!(expand_vars("${DESCONHECIDO/x/y}", &lk), "${DESCONHECIDO/x/y}");
    }

    #[test]
    fn flags_and_from() {
        let (f, rest) = parse_flags("--from=0 --chown=10:10 /src /dst", &["from", "chown"]).unwrap();
        assert_eq!(f.get("from").unwrap(), "0");
        assert_eq!(f.get("chown").unwrap(), "10:10");
        assert_eq!(rest, "/src /dst");
        assert!(parse_flags("--mount=type=cache,target=/x RUN y", &["from"]).is_err());

        let from = parse_from("--platform=linux/arm64 alpine:3.20 as build", 4).unwrap();
        assert_eq!(from.platform.as_deref(), Some("linux/arm64"));
        assert_eq!(from.image, "alpine:3.20");
        assert_eq!(from.name.as_deref(), Some("build"));
        assert!(parse_from("alpine AS", 1).is_err());
    }

    #[test]
    fn key_values() {
        let kv = parse_key_values("A=1 B=\"x y\"", 1, "ENV").unwrap();
        assert_eq!(kv, vec![("A".into(), "1".into()), ("B".into(), "x y".into())]);
        let old = parse_key_values("chave \"valor com espaco\"", 1, "LABEL").unwrap();
        assert_eq!(old, vec![("chave".into(), "valor com espaco".into())]);
    }
}
