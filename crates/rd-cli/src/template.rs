//! `--format`: os modelos de texto do Docker, como `{{.Names}}` ou
//! `{{range .Mounts}}{{.Source}} {{end}}`. É a parte da linguagem de modelos
//! do Go que aparece em scripts.

use anyhow::{anyhow, bail, Result};
use serde_json::Value;

enum Node {
    Text(String),
    Show(Vec<String>),
    /// O laço ou a condição, o que fazer e o que fazer se não houver nada.
    Range(Vec<String>, Vec<Node>, Vec<Node>),
    If(Vec<String>, Vec<Node>, Vec<Node>),
    With(Vec<String>, Vec<Node>, Vec<Node>),
}

pub struct Template {
    nodes: Vec<Node>,
    /// Começa com `table`: os títulos vão na primeira linha.
    pub table: bool,
}

enum Token {
    Text(String),
    Action(String),
}

fn tokens(text: &str) -> Result<Vec<Token>> {
    let (mut out, mut rest) = (Vec::new(), text);
    let mut trim = false;
    while let Some(at) = rest.find("{{") {
        let mut before = &rest[..at];
        let end = rest[at..].find("}}").ok_or_else(|| anyhow!("modelo inválido em --format: falta fechar com }}}}"))? + at;
        let mut action = &rest[at + 2..end];
        if trim {
            before = before.trim_start();
        }
        if let Some(a) = action.strip_prefix("- ") {
            (action, before) = (a, before.trim_end());
        }
        trim = action.ends_with(" -");
        let action = action.strip_suffix(" -").unwrap_or(action).trim();
        out.push(Token::Text(before.into()));
        if !action.starts_with("/*") {
            out.push(Token::Action(action.into()));
        }
        rest = &rest[end + 2..];
    }
    out.push(Token::Text(if trim { rest.trim_start() } else { rest }.into()));
    Ok(out)
}

/// Palavras, textos entre aspas, parênteses e `|`.
fn words(text: &str) -> Result<Vec<String>> {
    let (mut out, mut chars) = (Vec::new(), text.chars().peekable());
    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => {}
            '(' | ')' | '|' => out.push(c.to_string()),
            '"' | '`' => {
                let mut word = String::from("\"");
                loop {
                    match chars.next() {
                        Some(e) if e == c => break,
                        Some('\\') if c == '"' => word.push(match chars.next() {
                            Some('n') => '\n',
                            Some('t') => '\t',
                            Some(other) => other,
                            None => bail!("aspas abertas em --format"),
                        }),
                        Some(other) => word.push(other),
                        None => bail!("aspas abertas em --format"),
                    }
                }
                out.push(word);
            }
            _ => {
                let mut word = c.to_string();
                while let Some(n) = chars.next_if(|n| !n.is_whitespace() && !matches!(n, '(' | ')' | '|')) {
                    word.push(n);
                }
                out.push(word);
            }
        }
    }
    Ok(out)
}

type Tokens<'a> = std::iter::Peekable<std::vec::IntoIter<Token>>;

/// Lê até um `end` ou `else`, que devolve.
fn parse(tokens: &mut Tokens, inside: bool) -> Result<(Vec<Node>, Option<Vec<String>>)> {
    let mut out = Vec::new();
    while let Some(token) = tokens.next() {
        let action = match token {
            Token::Text(t) => {
                out.push(Node::Text(t));
                continue;
            }
            Token::Action(a) => words(&a)?,
        };
        match action.first().map(String::as_str) {
            Some("end") if inside => return Ok((out, None)),
            Some("else") if inside => return Ok((out, Some(action[1..].to_vec()))),
            Some(kind @ ("range" | "if" | "with")) => {
                let node = block(tokens, kind, action[1..].to_vec())?;
                out.push(node);
            }
            Some("end" | "else") => bail!("modelo inválido em --format: {} sem começo", action[0]),
            Some(_) => out.push(Node::Show(action)),
            None => bail!("modelo inválido em --format: {{{{}}}} vazio"),
        }
    }
    if inside {
        bail!("modelo inválido em --format: falta {{{{end}}}}");
    }
    Ok((out, None))
}

fn block(tokens: &mut Tokens, kind: &str, what: Vec<String>) -> Result<Node> {
    let (then, other) = parse(tokens, true)?;
    let otherwise = match other {
        None => Vec::new(),
        Some(more) if more.is_empty() => parse(tokens, true)?.0,
        // `else if ...` termina com o mesmo `end`.
        Some(more) => vec![block(tokens, &more[0], more[1..].to_vec())?],
    };
    Ok(match kind {
        "range" => Node::Range(what, then, otherwise),
        "if" => Node::If(what, then, otherwise),
        _ => Node::With(what, then, otherwise),
    })
}

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// Como o Go escreve um valor.
fn show(v: &Value) -> String {
    match v {
        Value::Null => "<no value>".into(),
        Value::String(s) => s.clone(),
        Value::Array(a) => format!("[{}]", a.iter().map(show).collect::<Vec<_>>().join(" ")),
        Value::Object(o) => format!("map[{}]", o.iter().map(|(k, v)| format!("{k}:{}", show(v))).collect::<Vec<_>>().join(" ")),
        other => other.to_string(),
    }
}

struct Scope<'a> {
    root: &'a Value,
    dot: Value,
    vars: Vec<(String, Value)>,
}

impl Scope<'_> {
    fn path(&self, from: &Value, path: &str) -> Result<Value> {
        let mut here = from.clone();
        for name in path.split('.').filter(|p| !p.is_empty()) {
            here = match &here {
                Value::Object(map) => match map.get(name).or_else(|| map.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v)) {
                    Some(v) => v.clone(),
                    None => bail!("o campo .{name} não existe em --format; use '{{{{json .}}}}' para ver todos"),
                },
                _ => bail!("o campo .{name} não existe em --format"),
            };
        }
        Ok(here)
    }

    fn atom(&self, word: &str) -> Result<Value> {
        if let Some(text) = word.strip_prefix('"') {
            return Ok(text.into());
        }
        if let Some(rest) = word.strip_prefix('$') {
            let (name, path) = rest.split_once('.').unwrap_or((rest, ""));
            let base = if name.is_empty() { self.root } else { &self.vars.iter().rev().find(|(n, _)| n == name).ok_or_else(|| anyhow!("${name} não existe em --format"))?.1 };
            return self.path(base, path);
        }
        if word.starts_with('.') {
            return self.path(&self.dot, word);
        }
        serde_json::from_str(word).map_err(|_| anyhow!("não entendi '{word}' em --format"))
    }

    /// Uma expressão com funções, parênteses e `|`.
    fn eval(&self, words: &[String]) -> Result<Value> {
        let mut depth = 0;
        for (i, word) in words.iter().enumerate().rev() {
            match word.as_str() {
                ")" => depth += 1,
                "(" => depth -= 1,
                "|" if depth == 0 => {
                    let value = self.eval(&words[..i])?;
                    return self.call(&words[i + 1..], Some(value));
                }
                _ => {}
            }
        }
        self.call(words, None)
    }

    /// `.Label "x"`: um só, tirado de `a=1,b=2`.
    fn label(&self, name: &str) -> Result<Value> {
        let all = self.path(&self.dot, "Labels")?;
        let mut parts = all.as_str().unwrap_or_default().split(',').skip_while(|p| p.split_once('=').map_or(*p, |(k, _)| k) != name);
        let first = parts.next().and_then(|p| p.split_once('=')).map_or("", |(_, v)| v);
        // Um valor também pode ter vírgulas.
        Ok(std::iter::once(first).chain(parts.take_while(|p| !p.contains('='))).collect::<Vec<_>>().join(",").into())
    }

    fn call(&self, words: &[String], last: Option<Value>) -> Result<Value> {
        if let [name, wanted] = words {
            if name == ".Label" {
                return self.label(self.atom(wanted)?.as_str().unwrap_or_default());
            }
        }
        let mut args = Vec::new();
        let mut i = 0;
        let name = words.first().cloned().unwrap_or_default();
        let is_function = !name.starts_with(['.', '$', '"', '(']) && serde_json::from_str::<Value>(&name).is_err();
        if is_function {
            i = 1;
        }
        while i < words.len() {
            if words[i] != "(" {
                args.push(self.atom(&words[i])?);
                i += 1;
                continue;
            }
            let (start, mut depth) = (i + 1, 1);
            while depth > 0 {
                i += 1;
                match words.get(i).map(String::as_str) {
                    Some("(") => depth += 1,
                    Some(")") => depth -= 1,
                    None => bail!("falta fechar um parêntese em --format"),
                    _ => {}
                }
            }
            args.push(self.eval(&words[start..i])?);
            i += 1;
        }
        args.extend(last);
        if !is_function {
            return args.into_iter().next().ok_or_else(|| anyhow!("modelo vazio em --format"));
        }
        let arg = |i: usize| args.get(i).ok_or_else(|| anyhow!("falta um valor para {name} em --format"));
        let text = |i: usize| arg(i).map(show);
        let number = |i: usize| -> Result<f64> { Ok(arg(i)?.as_f64().unwrap_or_default()) };
        Ok(match name.as_str() {
            "json" => serde_json::to_string(arg(0)?)?.into(),
            "len" => match arg(0)? {
                Value::Array(a) => a.len().into(),
                Value::Object(o) => o.len().into(),
                Value::String(s) => s.len().into(),
                _ => 0.into(),
            },
            "index" => {
                let mut here = arg(0)?.clone();
                for key in &args[1..] {
                    here = match key {
                        Value::Number(n) => here.get(n.as_u64().unwrap_or(0) as usize).cloned(),
                        key => here.get(show(key)).cloned(),
                    }
                    .unwrap_or(Value::String(String::new()));
                }
                here
            }
            "join" => arg(0)?.as_array().map(|a| a.iter().map(show).collect::<Vec<_>>().join(&text(1).unwrap_or_default())).unwrap_or_default().into(),
            "split" => text(0)?.split(&text(1)?).map(Value::from).collect::<Vec<_>>().into(),
            "lower" => text(0)?.to_lowercase().into(),
            "upper" => text(0)?.to_uppercase().into(),
            "title" => {
                let word = text(0)?;
                let mut letters = word.chars();
                letters.next().into_iter().flat_map(char::to_uppercase).chain(letters).collect::<String>().into()
            }
            "print" => args.iter().map(show).collect::<String>().into(),
            "println" => format!("{}\n", args.iter().map(show).collect::<Vec<_>>().join(" ")).into(),
            "printf" => {
                let (mut out, mut next, pattern) = (String::new(), 1, text(0)?);
                let mut chars = pattern.chars();
                while let Some(c) = chars.next() {
                    if c != '%' {
                        out.push(c);
                        continue;
                    }
                    let (mut width, mut kind) = (String::new(), '%');
                    for c in chars.by_ref() {
                        if c.is_ascii_alphabetic() || c == '%' {
                            kind = c;
                            break;
                        }
                        width.push(c);
                    }
                    if kind == '%' {
                        out.push('%');
                        continue;
                    }
                    let value = arg(next)?;
                    next += 1;
                    let shown = if kind == 'q' { serde_json::to_string(&show(value))? } else { show(value) };
                    let shown = width.trim_start_matches('-').strip_prefix('.').and_then(|n| n.parse().ok()).map_or(shown.clone(), |n: usize| shown.chars().take(n).collect());
                    let pad: usize = width.trim_start_matches('-').parse().unwrap_or(0);
                    out.push_str(&if width.starts_with('-') { format!("{shown:<pad$}") } else { format!("{shown:>pad$}") });
                }
                out.into()
            }
            "eq" => args[1..].iter().any(|a| Some(a) == args.first()).into(),
            "ne" => (arg(0)? != arg(1)?).into(),
            "lt" => (number(0)? < number(1)?).into(),
            "le" => (number(0)? <= number(1)?).into(),
            "gt" => (number(0)? > number(1)?).into(),
            "ge" => (number(0)? >= number(1)?).into(),
            "not" => (!truthy(arg(0)?)).into(),
            "and" => args.iter().find(|a| !truthy(a)).or(args.last()).cloned().unwrap_or_default(),
            "or" => args.iter().find(|a| truthy(a)).or(args.last()).cloned().unwrap_or_default(),
            other => bail!("a função {other} não existe em --format"),
        })
    }

    /// Separa `$i, $v := expressão`.
    fn names(words: &[String]) -> (Vec<String>, &[String]) {
        let Some(at) = words.iter().position(|w| w == ":=" || w == "=") else { return (Vec::new(), words) };
        (words[..at].iter().map(|w| w.trim_matches(['$', ',']).to_string()).filter(|w| !w.is_empty()).collect(), &words[at + 1..])
    }

    fn run(&mut self, nodes: &[Node], out: &mut String) -> Result<()> {
        let depth = self.vars.len();
        for node in nodes {
            match node {
                Node::Text(t) => out.push_str(t),
                Node::Show(words) => {
                    let (names, words) = Self::names(words);
                    let value = self.eval(words)?;
                    match names.into_iter().next() {
                        Some(name) => self.vars.push((name, value)),
                        None => out.push_str(&show(&value)),
                    }
                }
                Node::If(what, then, other) => {
                    let yes = truthy(&self.eval(what)?);
                    self.run(if yes { then } else { other }, out)?;
                }
                Node::With(what, then, other) => {
                    let value = self.eval(what)?;
                    if truthy(&value) {
                        let before = std::mem::replace(&mut self.dot, value);
                        self.run(then, out)?;
                        self.dot = before;
                    } else {
                        self.run(other, out)?;
                    }
                }
                Node::Range(what, then, other) => {
                    let (names, words) = Self::names(what);
                    let items: Vec<(Value, Value)> = match self.eval(words)? {
                        Value::Array(a) => a.into_iter().enumerate().map(|(i, v)| (i.into(), v)).collect(),
                        Value::Object(o) => o.into_iter().map(|(k, v)| (k.into(), v)).collect(),
                        _ => Vec::new(),
                    };
                    if items.is_empty() {
                        self.run(other, out)?;
                    }
                    for (key, value) in items {
                        let before = std::mem::replace(&mut self.dot, value.clone());
                        let depth = self.vars.len();
                        match &names[..] {
                            [one] => self.vars.push((one.clone(), value)),
                            [k, v, ..] => self.vars.extend([(k.clone(), key), (v.clone(), value)]),
                            [] => {}
                        }
                        self.run(then, out)?;
                        self.vars.truncate(depth);
                        self.dot = before;
                    }
                }
            }
        }
        self.vars.truncate(depth);
        Ok(())
    }
}

impl Template {
    pub fn new(text: &str) -> Result<Template> {
        let (table, text) = match text.strip_prefix("table ") {
            Some(rest) => (true, rest),
            None => (false, text),
        };
        // Scripts escrevem `\t` com a barra: o Docker também aceita assim.
        let text = if text == "json" { "{{json .}}".into() } else { text.replace("\\t", "\t").replace("\\n", "\n") };
        Ok(Template { nodes: parse(&mut tokens(&text)?.into_iter().peekable(), false)?.0, table })
    }

    pub fn text(&self, value: &Value) -> Result<String> {
        let mut out = String::new();
        Scope { root: value, dot: value.clone(), vars: Vec::new() }.run(&self.nodes, &mut out)?;
        Ok(out)
    }

    /// Uma linha por item, ou uma tabela com os títulos de `titles`.
    pub fn print(&self, rows: &[Value], titles: &Value) -> Result<()> {
        if !self.table {
            for row in rows {
                println!("{}", self.text(row)?);
            }
            return Ok(());
        }
        let mut lines: Vec<Vec<String>> = Vec::new();
        for row in std::iter::once(titles).chain(rows) {
            lines.push(self.text(row)?.split('\t').map(String::from).collect());
        }
        let columns = lines.iter().map(Vec::len).max().unwrap_or(0);
        let widths: Vec<usize> = (0..columns).map(|i| lines.iter().filter_map(|l| l.get(i)).map(|c| c.chars().count()).max().unwrap_or(0)).collect();
        for line in lines {
            let cells: Vec<String> = line.iter().zip(&widths).map(|(c, w)| format!("{c:<w$}")).collect();
            println!("{}", cells.join("   ").trim_end());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn one_label() {
        let row = json!({"Labels": "a=1,b=x,y,c=3"});
        let get = |n: &str| Template::new(&format!("{{{{.Label \"{n}\"}}}}")).unwrap().text(&row).unwrap();
        assert_eq!((get("a"), get("b"), get("c"), get("d")), ("1".into(), "x,y".into(), "3".into(), String::new()));
    }

    #[test]
    fn docker_formats() {
        let data = json!({"Name": "/a", "State": {"Running": true, "Pid": 7}, "Env": ["A=1", "B=2"], "Labels": {"com.x": "y"},
            "NetworkSettings": {"Networks": {"n1": {"IPAddress": "1.2.3.4"}, "n2": {"IPAddress": "5.6.7.8"}}}});
        let say = |t: &str| Template::new(t).and_then(|t| t.text(&data));
        for (template, wanted) in [
            ("{{.Name}}", "/a"),
            ("{{.State.Running}}-{{.State.Pid}}", "true-7"),
            ("{{json .Env}}", r#"["A=1","B=2"]"#),
            ("{{range .Env}}{{.}};{{end}}", "A=1;B=2;"),
            ("{{range .NetworkSettings.Networks}}{{.IPAddress}} {{end}}", "1.2.3.4 5.6.7.8 "),
            ("{{range $k, $v := .NetworkSettings.Networks}}{{$k}}={{$v.IPAddress}},{{end}}", "n1=1.2.3.4,n2=5.6.7.8,"),
            (r#"{{index .Labels "com.x"}}"#, "y"),
            ("{{.NetworkSettings.Networks.n1.IPAddress}}", "1.2.3.4"),
            (r#"{{if eq .Name "/a"}}sim{{else}}nao{{end}}"#, "sim"),
            (r#"{{if not .State.Running}}a{{else if gt .State.Pid 5}}b{{else}}c{{end}}"#, "b"),
            (r#"{{join .Env ","}}"#, "A=1,B=2"),
            (r#"{{printf "%s|%-4d|%.2s" .Name .State.Pid "abc"}}"#, "/a|7   |ab"),
            ("{{len .Env}} {{.Name | json}}", r#"2 "/a""#),
            ("{{with .State}}{{.Pid}}{{end}} {{ $.Name }}", "7 /a"),
            ("a {{- .Name -}} b", "a/ab"),
            (r#"{{(index .Env 0)}}"#, "A=1"),
        ] {
            assert_eq!(say(template).unwrap(), wanted, "{template}");
        }
        for bad in ["{{.Nada}}", "{{range .Env}}", "{{.Name", "{{end}}", "{{foo .}}"] {
            assert!(say(bad).is_err(), "{bad}");
        }
    }
}
