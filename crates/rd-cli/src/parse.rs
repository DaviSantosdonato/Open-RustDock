//! Conversão das flags da CLI (`-p`, `-v`, `--mount`, `--label`, `--entrypoint`)
//! para os tipos do motor. Tudo aqui é função pura para poder testar sem store.

use std::collections::BTreeMap;
use std::net::Ipv4Addr;

use rd_engine::container::PortSpec;
use rd_engine::util::clean_container_path;

/// O que o usuário pediu para montar; `commands` resolve volumes (garantindo
/// que existam) e caminhos de bind (absolutos) antes de virar `MountSpec`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MountArg {
    Bind {
        source: String,
        target: String,
        read_only: bool,
    },
    Volume {
        /// `None` = volume anônimo (o motor cria um com nome aleatório).
        name: Option<String>,
        target: String,
        read_only: bool,
    },
}

impl MountArg {
    pub fn target(&self) -> &str {
        match self {
            MountArg::Bind { target, .. } | MountArg::Volume { target, .. } => target,
        }
    }
}

/// `[ip:]porta_host:porta_contêiner[/tcp]`.
///
/// Formas aceitas: `8080:80`, `127.0.0.1:8080:80`, `8080:80/tcp`.
/// (Só TCP: o motor ainda não publica UDP — melhor recusar aqui do que fingir.)
pub fn parse_port_spec(spec: &str) -> Result<PortSpec, String> {
    let s = spec.trim();
    if s.is_empty() {
        return Err("porta vazia (use -p 8080:80)".into());
    }
    let (main, proto) = match s.rsplit_once('/') {
        Some((m, p)) => (m, p.to_ascii_lowercase()),
        None => (s, "tcp".to_string()),
    };
    // O protocolo sempre vai em minúsculas no motor; udp é recusado com clareza.
    if proto != "tcp" {
        return Err(format!(
            "protocolo /{proto} ainda não é suportado em -p {s}: por enquanto só publicamos portas TCP"
        ));
    }
    let (host_ip, host_raw, container_raw) = if let Some(rest) = main.strip_prefix('[') {
        // IPv6 no estilo [::1]:8080:80 — o encaminhamento de portas ainda é só IPv4.
        let Some((ip, after)) = rest.split_once(']') else {
            return Err(format!("endereço IPv6 sem ']' em -p {s}"));
        };
        let Some(ports) = after.strip_prefix(':') else {
            return Err(format!("esperava ':' depois de [{ip}] em -p {s}"));
        };
        let (h, c) = ports
            .split_once(':')
            .ok_or_else(|| format!("informe a porta do host e a do contêiner em -p {s} (ex.: 8080:80)"))?;
        (ip.to_string(), h, c)
    } else {
        let parts: Vec<&str> = main.split(':').collect();
        match parts.as_slice() {
            [h, c] => ("0.0.0.0".to_string(), *h, *c),
            [ip, h, c] => (ip.to_string(), *h, *c),
            _ => {
                return Err(format!(
                    "porta inválida em -p {s}: use [ip:]porta_do_host:porta_do_contêiner (ex.: 8080:80)"
                ))
            }
        }
    };
    if host_ip.parse::<Ipv4Addr>().is_err() {
        return Err(format!(
            "endereço de escuta inválido em -p {s}: '{host_ip}' (por enquanto só IPv4, ex.: 127.0.0.1:8080:80)"
        ));
    }
    let host_port = parse_port(host_raw, "do host", s)?;
    let container_port = parse_port(container_raw, "do contêiner", s)?;
    Ok(PortSpec {
        host_ip,
        host_port,
        container_port,
        protocol: "tcp".into(),
    })
}

fn parse_port(raw: &str, which: &str, full: &str) -> Result<u16, String> {
    let n: u16 = raw
        .trim()
        .parse()
        .map_err(|_| format!("porta {which} inválida em -p {full}: '{raw}' não é um número de 1 a 65535"))?;
    if n == 0 {
        return Err(format!(
            "porta {which} inválida em -p {full}: 0 não serve (escolha uma porta fixa de 1 a 65535)"
        ));
    }
    Ok(n)
}

/// `-v [origem:]destino[:opções]`.
///
/// - Sem origem (`-v /dados`): volume anônimo.
/// - Origem com `/`, `\`, `.` ou `~`: pasta/arquivo do host (bind).
/// - Outra origem: volume nomeado do RustDock.
pub fn parse_volume_spec(spec: &str) -> Result<MountArg, String> {
    if spec.trim().is_empty() {
        return Err("volume vazio (use -v origem:destino[:ro])".into());
    }
    // Separa em origem / destino / opções. No Windows um caminho absoluto tem
    // `C:\...`; nesse caso o drive é colado de volta na origem antes de
    // interpretar os `:` como separadores.
    let trimmed = spec.trim();
    let parts: Vec<&str> = trimmed.split(':').collect();
    let clean_target = |t: &str| -> Result<String, String> {
        clean_container_path(t).ok_or_else(|| {
            format!("destino do volume precisa ser um caminho absoluto dentro do contêiner: '{t}' (em {spec})")
        })
    };
    if parts.len() == 1 {
        let target = clean_target(parts[0])?;
        return Ok(MountArg::Volume {
            name: None,
            target,
            read_only: false,
        });
    }
    let drive = parts.len() >= 3
        && parts[0].len() == 1
        && parts[0].chars().next().map(|c| c.is_ascii_alphabetic()).unwrap_or(false)
        && (parts[1].starts_with('\\') || parts[1].starts_with('/'));
    let (source, rest): (String, &[&str]) = if drive {
        (format!("{}:{}", parts[0], parts[1]), &parts[2..])
    } else {
        (parts[0].to_string(), &parts[1..])
    };
    let (target_raw, opts) = match rest {
        [t] => (*t, ""),
        [t, o] => (*t, *o),
        _ => {
            return Err(format!(
                "volume inválido: {spec} (use -v origem:destino[:ro|rw])"
            ))
        }
    };
    if source.is_empty() {
        return Err(format!("origem do volume vazia em -v {spec}"));
    }
    let target = clean_target(target_raw)?;
    let read_only = parse_mount_opts(opts, "volume")?;
    if is_host_path(&source) {
        Ok(MountArg::Bind {
            source,
            target,
            read_only,
        })
    } else {
        Ok(MountArg::Volume {
            name: Some(source),
            target,
            read_only,
        })
    }
}

/// Um caminho do host tem separador ou é relativo explícito (`.`, `..`, `~`).
/// Nome de volume é um nome simples (`meus-dados`).
fn is_host_path(source: &str) -> bool {
    source.starts_with('/')
        || source.starts_with('\\')
        || source.starts_with('.')
        || source.starts_with('~')
        || source.contains('/')
        || source.contains('\\')
}

/// Opções de montagem separadas por vírgula. `ro`/`rw` importam; o resto
/// (`z`, `Z`, `nocopy`, `delegated`, `cached`, `consistent`) é aceito como
/// no-op para não quebrar arquivos de compose comuns.
fn parse_mount_opts(opts: &str, what: &str) -> Result<bool, String> {
    let mut read_only = false;
    for o in opts.split(',') {
        match o.trim() {
            "" => {}
            "ro" => read_only = true,
            "rw" => read_only = false,
            "z" | "Z" | "nocopy" | "delegated" | "cached" | "consistent" => {}
            other => {
                return Err(format!(
                    "opção de {what} não suportada: '{other}' (use ro ou rw)"
                ))
            }
        }
    }
    Ok(read_only)
}

/// `--mount type=bind|volume,source=...,target=...[,readonly]`.
pub fn parse_mount_flag(spec: &str) -> Result<MountArg, String> {
    let mut kind: Option<String> = None;
    let mut source: Option<String> = None;
    let mut target: Option<String> = None;
    let mut read_only = false;
    for field in spec.split(',') {
        let field = field.trim();
        if field.is_empty() {
            continue;
        }
        match field.split_once('=') {
            Some((k, v)) => match k.trim() {
                "type" => kind = Some(v.trim().to_ascii_lowercase()),
                "source" | "src" => source = Some(v.trim().to_string()),
                "target" | "dst" | "destination" => target = Some(v.trim().to_string()),
                "readonly" | "ro" => read_only = matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"),
                "consistency" => {}
                other => return Err(format!("opção desconhecida em --mount: '{other}' ({spec})")),
            },
            None => match field {
                "readonly" | "ro" => read_only = true,
                other => {
                    return Err(format!(
                        "campo inválido em --mount: '{other}' (use type=...,source=...,target=...[,readonly])"
                    ))
                }
            },
        }
    }
    let kind = kind.ok_or_else(|| format!("--mount sem type= (bind ou volume): {spec}"))?;
    let target = target.ok_or_else(|| format!("--mount sem target=: {spec}"))?;
    let target = clean_container_path(&target)
        .ok_or_else(|| format!("destino do --mount precisa ser absoluto: {target}"))?;
    match kind.as_str() {
        "bind" => {
            let source = source.ok_or_else(|| format!("--mount type=bind sem source=: {spec}"))?;
            Ok(MountArg::Bind {
                source,
                target,
                read_only,
            })
        }
        "volume" => Ok(MountArg::Volume {
            name: source.filter(|s| !s.is_empty()),
            target,
            read_only,
        }),
        "tmpfs" => Err("--mount type=tmpfs ainda não é suportado (use -v com um volume)".into()),
        other => Err(format!(
            "tipo de --mount não suportado: '{other}' (use bind ou volume)"
        )),
    }
}

/// `CHAVE=VALOR` repetido vira um mapa ordenado. Exige `=` para não adivinhar.
pub fn parse_key_values(items: &[String], flag: &str) -> Result<BTreeMap<String, String>, String> {
    let mut out = BTreeMap::new();
    for item in items {
        let Some((k, v)) = item.split_once('=') else {
            return Err(format!(
                "valor inválido para {flag}: '{item}' (use CHAVE=VALOR)"
            ));
        };
        let k = k.trim();
        if k.is_empty() {
            return Err(format!("chave vazia em {flag}: '{item}'"));
        }
        out.insert(k.to_string(), v.to_string());
    }
    Ok(out)
}

/// `--build-arg NOME=VALOR` ou `NOME` (pega do ambiente; ausente vira vazio,
/// como no Docker).
pub fn parse_build_args(items: &[String]) -> Result<BTreeMap<String, String>, String> {
    let mut out = BTreeMap::new();
    for item in items {
        match item.split_once('=') {
            Some((k, v)) => {
                let k = k.trim();
                if k.is_empty() {
                    return Err(format!("build-arg inválido: '{item}' (use NOME=VALOR)"));
                }
                out.insert(k.to_string(), v.to_string());
            }
            None => {
                let k = item.trim();
                if k.is_empty() {
                    return Err("build-arg vazio (use NOME=VALOR)".into());
                }
                out.insert(k.to_string(), std::env::var(k).unwrap_or_default());
            }
        }
    }
    Ok(out)
}

/// Quebra uma linha em palavras respeitando aspas simples e duplas e `\`
/// (usado no `--entrypoint "sh -c"`).
pub fn split_words(input: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut has_word = false;
    let mut chars = input.chars().peekable();
    let mut quote: Option<char> = None;
    while let Some(c) = chars.next() {
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                } else if c == '\\' && q == '"' {
                    if let Some(next) = chars.next() {
                        cur.push(next);
                    }
                } else {
                    cur.push(c);
                }
            }
            None => match c {
                '\'' | '"' => {
                    quote = Some(c);
                    has_word = true;
                }
                '\\' => {
                    if let Some(next) = chars.next() {
                        cur.push(next);
                        has_word = true;
                    }
                }
                c if c.is_whitespace() => {
                    if has_word {
                        words.push(std::mem::take(&mut cur));
                        has_word = false;
                    }
                }
                c => {
                    cur.push(c);
                    has_word = true;
                }
            },
        }
    }
    if quote.is_some() {
        return Err(format!("aspas sem fechamento em: {input}"));
    }
    if has_word {
        words.push(cur);
    }
    Ok(words)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ports() {
        let p = parse_port_spec("8080:80").unwrap();
        assert_eq!((p.host_ip.as_str(), p.host_port, p.container_port, p.protocol.as_str()), ("0.0.0.0", 8080, 80, "tcp"));
        let p = parse_port_spec("127.0.0.1:5353:53/tcp").unwrap();
        assert_eq!((p.host_ip.as_str(), p.host_port, p.container_port), ("127.0.0.1", 5353, 53));
        assert!(parse_port_spec("80").unwrap_err().contains("porta do host"));
        assert!(parse_port_spec("8080:80/udp").unwrap_err().contains("TCP"));
        assert!(parse_port_spec("0:80").is_err());
        assert!(parse_port_spec("70000:80").is_err());
        assert!(parse_port_spec("localhost:8080:80").is_err());
        assert!(parse_port_spec("[::1]:8080:80").unwrap_err().contains("IPv4"));
    }

    #[test]
    fn volumes() {
        assert_eq!(
            parse_volume_spec("/host/dados:/dados:ro").unwrap(),
            MountArg::Bind { source: "/host/dados".into(), target: "/dados".into(), read_only: true }
        );
        assert_eq!(
            parse_volume_spec("meu-volume:/var/lib/x").unwrap(),
            MountArg::Volume { name: Some("meu-volume".into()), target: "/var/lib/x".into(), read_only: false }
        );
        assert_eq!(
            parse_volume_spec("/cache").unwrap(),
            MountArg::Volume { name: None, target: "/cache".into(), read_only: false }
        );
        assert_eq!(
            parse_volume_spec("./relativo:/app:rw").unwrap(),
            MountArg::Bind { source: "./relativo".into(), target: "/app".into(), read_only: false }
        );
        assert!(parse_volume_spec("volume:relativo").is_err());
        assert!(parse_volume_spec("/a:/b:xx").unwrap_err().contains("xx"));
        // caminho de drive do Windows
        assert_eq!(
            parse_volume_spec(r"C:\Users\eu\dados:/dados").unwrap(),
            MountArg::Bind { source: r"C:\Users\eu\dados".into(), target: "/dados".into(), read_only: false }
        );
        assert_eq!(
            parse_volume_spec(r"C:\Users\eu\dados:/dados:ro").unwrap(),
            MountArg::Bind { source: r"C:\Users\eu\dados".into(), target: "/dados".into(), read_only: true }
        );
    }

    #[test]
    fn mount_flag() {
        assert_eq!(
            parse_mount_flag("type=volume,source=dados,target=/dados,readonly").unwrap(),
            MountArg::Volume { name: Some("dados".into()), target: "/dados".into(), read_only: true }
        );
        assert_eq!(
            parse_mount_flag("type=bind,src=/tmp/a,dst=/a").unwrap(),
            MountArg::Bind { source: "/tmp/a".into(), target: "/a".into(), read_only: false }
        );
        assert!(parse_mount_flag("type=tmpfs,target=/tmp").unwrap_err().contains("tmpfs"));
        assert!(parse_mount_flag("source=x,target=/x").is_err());
        assert!(parse_mount_flag("type=bind,source=/x,target=rel").is_err());
    }

    #[test]
    fn labels_and_args() {
        let l = parse_key_values(&["a=1".into(), "b=dois=3".into()], "--label").unwrap();
        assert_eq!(l.get("a").map(String::as_str), Some("1"));
        assert_eq!(l.get("b").map(String::as_str), Some("dois=3"));
        assert!(parse_key_values(&["semigual".into()], "--label").is_err());
        let a = parse_build_args(&["X=1".into(), "PATH".into()]).unwrap();
        assert_eq!(a.get("X").map(String::as_str), Some("1"));
        assert!(a.contains_key("PATH"));
    }

    #[test]
    fn shell_words() {
        assert_eq!(split_words("sh -c").unwrap(), vec!["sh", "-c"]);
        assert_eq!(split_words("echo 'oi mundo' \"a b\"").unwrap(), vec!["echo", "oi mundo", "a b"]);
        assert_eq!(split_words("/bin/app").unwrap(), vec!["/bin/app"]);
        assert!(split_words("'aberto").is_err());
        assert!(split_words("").unwrap().is_empty());
    }
}
