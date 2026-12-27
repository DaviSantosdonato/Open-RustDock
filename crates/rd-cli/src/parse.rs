//! Lê as opções escritas em texto: portas, volumes, `CHAVE=VALOR`.

use std::collections::BTreeMap;
use std::net::Ipv4Addr;

use anyhow::{anyhow, bail, Result};
use rd_engine::container::PortSpec;
use rd_engine::util::clean_container_path;

#[derive(Debug, PartialEq, Eq)]
pub enum Source {
    /// Uma pasta ou arquivo do computador.
    Path(String),
    /// Um volume. Sem nome, é criado só para o contêiner.
    Volume(Option<String>),
    /// Uma pasta na memória, com as opções dela.
    Memory(String),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Mount {
    pub source: Source,
    pub target: String,
    pub read_only: bool,
}

/// `[ip:]porta_do_computador:porta_do_contêiner[/tcp|/udp]`
pub fn port(text: &str) -> Result<PortSpec> {
    let wrong = |why: &str| anyhow!("porta inválida em -p {text}: {why}");
    let (ports, protocol) = text.trim().rsplit_once('/').unwrap_or((text.trim(), "tcp"));
    let protocol = protocol.to_ascii_lowercase();
    if protocol != "tcp" && protocol != "udp" {
        return Err(wrong("use /tcp ou /udp"));
    }
    if ports.starts_with('[') {
        return Err(wrong("por enquanto só IPv4"));
    }
    let (host_ip, host, container) = match ports.split(':').collect::<Vec<_>>()[..] {
        [host, container] => ("0.0.0.0", host, container),
        [ip, host, container] => (ip, host, container),
        _ => return Err(wrong("informe a do computador e a do contêiner, como 8080:80")),
    };
    if host_ip.parse::<Ipv4Addr>().is_err() {
        return Err(wrong(&format!("'{host_ip}' não é um endereço IPv4")));
    }
    let number = |n: &str| n.parse::<u16>().ok().filter(|n| *n > 0).ok_or_else(|| wrong(&format!("'{n}' não é um número de 1 a 65535")));
    Ok(PortSpec { host_ip: host_ip.into(), host_port: number(host)?, container_port: number(container)?, protocol })
}

/// `-v [origem:]destino[:ro]`. A origem com barra ou começando com ponto é um
/// caminho do computador; as outras são nomes de volume.
pub fn volume(text: &str) -> Result<Mount> {
    let text = text.trim();
    let wrong = |why: &str| anyhow!("volume inválido em -v {text}: {why}");
    // Em `C:\dados:/dados` os primeiros dois pontos fazem parte do caminho.
    let bytes = text.as_bytes();
    let is_drive = bytes.len() > 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/' && text[2..].contains(":/"));
    let skip = if is_drive { 2 } else { 0 };
    let (source, rest) = match text[skip..].find(':') {
        Some(at) => (Some(&text[..skip + at]), &text[skip + at + 1..]),
        None => (None, text),
    };
    let (target, options) = rest.split_once(':').unwrap_or((rest, ""));
    let target = clean_container_path(target).ok_or_else(|| wrong("o destino precisa começar com /"))?;
    let mut read_only = false;
    for option in options.split(',') {
        match option.trim() {
            "ro" => read_only = true,
            "rw" => read_only = false,
            // Só fazem diferença em outros sistemas.
            "" | "z" | "Z" | "nocopy" | "delegated" | "cached" | "consistent" => {}
            other => return Err(wrong(&format!("a opção '{other}' não existe; use ro ou rw"))),
        }
    }
    let source = match source {
        None => Source::Volume(None),
        Some("") => return Err(wrong("a origem ficou vazia")),
        Some(s) if s.starts_with(['.', '~']) || s.contains(['/', '\\']) => Source::Path(s.into()),
        Some(s) => Source::Volume(Some(s.into())),
    };
    Ok(Mount { source, target, read_only })
}

/// `--mount type=bind|volume,source=...,target=...[,readonly]`
pub fn mount(text: &str) -> Result<Mount> {
    let wrong = |why: String| anyhow!("opção inválida em --mount {text}: {why}");
    let (mut kind, mut source, mut target, mut read_only) = ("volume", None, None, false);
    for field in text.split(',').map(str::trim).filter(|f| !f.is_empty()) {
        let (name, value) = field.split_once('=').map_or((field, "true"), |(n, v)| (n.trim(), v.trim()));
        match name {
            "type" => kind = value,
            "source" | "src" => source = Some(value.to_string()).filter(|s| !s.is_empty()),
            "target" | "dst" | "destination" => target = Some(value),
            "readonly" | "ro" => read_only = matches!(value, "true" | "1" | "yes"),
            "consistency" => {}
            other => return Err(wrong(format!("'{other}' não existe"))),
        }
    }
    let target = target.and_then(clean_container_path).ok_or_else(|| wrong("falta um target= que comece com /".into()))?;
    let source = match kind {
        "bind" => Source::Path(source.ok_or_else(|| wrong("falta source=".into()))?),
        "volume" => Source::Volume(source),
        "tmpfs" => Source::Memory(memory_options(None, None)),
        other => return Err(wrong(format!("type={other} não existe; use bind, volume ou tmpfs"))),
    };
    Ok(Mount { source, target, read_only })
}

pub fn memory_options(size: Option<u64>, mode: Option<u32>) -> String {
    let size = size.map_or(String::new(), |n| format!(",size={n}"));
    format!("mode={:o}{size}", mode.unwrap_or(0o1777))
}

/// `CHAVE=VALOR`. Só a chave quer dizer valor vazio.
pub fn labels(items: &[String]) -> Result<BTreeMap<String, String>> {
    let pair = |item: &String| match item.split_once('=').unwrap_or((item, "")) {
        ("", _) => bail!("rótulo sem nome em --label {item}"),
        (name, value) => Ok((name.to_string(), value.to_string())),
    };
    items.iter().map(pair).collect()
}

/// `NOME=VALOR`, ou só `NOME` para usar o valor que está no ambiente. Se lá
/// não houver, fica valendo o padrão do Dockerfile.
pub fn build_args(items: &[String]) -> Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    for item in items {
        let (name, value) = match item.split_once('=') {
            Some((name, value)) => (name, Some(value.to_string())),
            None => (item.as_str(), std::env::var(item).ok()),
        };
        if name.is_empty() {
            bail!("argumento sem nome em --build-arg {item}");
        }
        if let Some(value) = value {
            out.insert(name.to_string(), value);
        }
    }
    Ok(out)
}

/// Separa em palavras como o shell, com aspas e `\`.
pub fn words(text: &str) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let mut word: Option<String> = None;
    let mut quote = None;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (None, '"' | '\'') => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            (None | Some('"'), '\\') => word.get_or_insert_default().extend(chars.next()),
            (None, c) if c.is_whitespace() => out.extend(word.take()),
            _ => word.get_or_insert_default().push(c),
        }
    }
    if quote.is_some() {
        bail!("aspas abertas e não fechadas em: {text}");
    }
    out.extend(word);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ports() {
        let read = |t: &str| port(t).map(|p| (p.host_ip, p.host_port, p.container_port, p.protocol));
        assert_eq!(read("8080:80").unwrap(), ("0.0.0.0".into(), 8080, 80, "tcp".into()));
        assert_eq!(read("127.0.0.1:5353:53/UDP").unwrap(), ("127.0.0.1".into(), 5353, 53, "udp".into()));
        for bad in ["", "80", "0:80", "70000:80", "a:80", "localhost:8080:80", "1:2:3:4", "80:80/x"] {
            assert!(read(bad).is_err(), "{bad}");
        }
        assert!(read("[::1]:8080:80").unwrap_err().to_string().contains("IPv4"));
    }

    #[test]
    fn volumes() {
        let path = |s: &str| Source::Path(s.into());
        let named = |s: &str| Source::Volume(Some(s.into()));
        for (text, source, target, read_only) in [
            ("/host/dados:/dados:ro", path("/host/dados"), "/dados", true),
            ("./aqui:/app:rw", path("./aqui"), "/app", false),
            ("meu-volume:/var//lib/x/", named("meu-volume"), "/var/lib/x", false),
            ("/cache", Source::Volume(None), "/cache", false),
            (r"C:\Users\eu:/dados", path(r"C:\Users\eu"), "/dados", false),
            (r"C:\Users\eu:/dados:ro", path(r"C:\Users\eu"), "/dados", true),
            ("C:/Users/eu:/dados", path("C:/Users/eu"), "/dados", false),
            ("a:/dados", named("a"), "/dados", false),
            ("a:/dados:ro", named("a"), "/dados", true),
        ] {
            assert_eq!(volume(text).unwrap(), Mount { source, target: target.into(), read_only }, "{text}");
        }
        for bad in ["", "volume:relativo", "/a:/b:xx", ":/b", "/a:/b:ro:ro", "C:\\x"] {
            assert!(volume(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn mounts() {
        let full = mount("type=volume,source=dados,target=/dados,readonly").unwrap();
        assert_eq!(full, Mount { source: Source::Volume(Some("dados".into())), target: "/dados".into(), read_only: true });
        assert_eq!(mount("type=bind,src=/tmp/a,dst=/a").unwrap().source, Source::Path("/tmp/a".into()));
        assert_eq!(mount("target=/x").unwrap().source, Source::Volume(None));
        assert_eq!(mount("type=tmpfs,target=/t").unwrap().source, Source::Memory("mode=1777".into()));
        for bad in ["type=bind,target=/x", "type=bind,source=/x,target=rel", "source=x", "target=/x,nada=1"] {
            assert!(mount(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn names_and_values() {
        let list = |items: &[&str]| items.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let l = labels(&list(&["a=1", "b=dois=3", "c"])).unwrap();
        assert_eq!((l["a"].as_str(), l["b"].as_str(), l["c"].as_str()), ("1", "dois=3", ""));
        assert!(labels(&list(&["=x"])).is_err());
        let a = build_args(&list(&["X=1", "PATH", "RUSTDOCK_NAO_EXISTE"])).unwrap();
        assert!(a["X"] == "1" && a.contains_key("PATH") && !a.contains_key("RUSTDOCK_NAO_EXISTE"));
    }

    #[test]
    fn shell_words() {
        assert_eq!(words(r#"echo 'oi  mundo' "a \"b" c\ d ''"#).unwrap(), ["echo", "oi  mundo", "a \"b", "c d", ""]);
        assert_eq!(words(r"'a\b'").unwrap(), [r"a\b"]);
        assert!(words("  ").unwrap().is_empty());
        assert!(words("'aberto").is_err());
    }
}
