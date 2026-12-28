//! Lê as opções escritas em texto: portas, volumes, `CHAVE=VALOR`.

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::Path;

use anyhow::{anyhow, bail, Context, Result};
use rd_engine::container::{Extra, PortSpec};
use rd_engine::network::{Fixed, Pool};
use rd_engine::util::{clean_container_path, parse_bytes};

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
    let (host_ip, host, container) = match ports.rsplitn(3, ':').collect::<Vec<_>>()[..] {
        [container, host] => ("0.0.0.0", host, container),
        [container, host, ip] => (ip, host, container),
        _ => return Err(wrong("informe a do computador e a do contêiner, como 8080:80")),
    };
    let bare = host_ip.strip_prefix('[').and_then(|ip| ip.strip_suffix(']')).unwrap_or(host_ip);
    let host_ip = bare.parse::<IpAddr>().map_err(|_| wrong(&format!("'{host_ip}' não é um endereço IP")))?.to_string();
    let number = |n: &str| n.parse::<u16>().ok().filter(|n| *n > 0).ok_or_else(|| wrong(&format!("'{n}' não é um número de 1 a 65535")));
    Ok(PortSpec { host_ip, host_port: number(host)?, container_port: number(container)?, protocol })
}

/// Onde este motor atende, quando não é no lugar de sempre.
#[cfg(target_os = "linux")]
pub static SOCKET: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

/// Quem monta `/var/run/docker.sock` quer falar com o motor que criou o
/// contêiner: recebe o nosso socket no lugar.
pub fn engine_socket(path: &str) -> Result<Option<String>> {
    if !matches!(format!("/{}", path.trim_start_matches('/')).as_str(), "/var/run/docker.sock" | "/run/docker.sock") {
        return Ok(None);
    }
    #[cfg(target_os = "linux")]
    let socket = SOCKET.get().cloned().unwrap_or_else(crate::serve::default_socket);
    #[cfg(not(target_os = "linux"))]
    let socket = std::path::PathBuf::from("/run/rustdock.sock");
    if !socket.exists() {
        bail!("para um contêiner usar o motor, ele precisa estar atendendo; ligue com: rustdock service install");
    }
    Ok(Some(socket.to_string_lossy().into_owned()))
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

/// `--tmpfs destino[:opções]`, como `/tmp:size=64m,mode=1777`.
pub fn tmpfs(text: &str) -> Result<Mount> {
    let (target, options) = text.split_once(':').unwrap_or((text, ""));
    let target = clean_container_path(target).ok_or_else(|| anyhow!("pasta na memória inválida: {text} (o destino precisa começar com /)"))?;
    let (mut size, mut mode, mut read_only, mut more) = (None, None, false, String::new());
    for option in options.split(',').map(str::trim).filter(|o| !o.is_empty()) {
        match option.split_once('=').unwrap_or((option, "")) {
            ("size", n) => size = Some(parse_bytes(n).map_err(|e| anyhow!("tamanho inválido em {text}: {e}"))?),
            ("mode", n) => mode = Some(u32::from_str_radix(n, 8).map_err(|_| anyhow!("permissão inválida em {text}: {n}"))?),
            ("ro", _) => read_only = true,
            ("uid" | "gid" | "nr_inodes" | "noexec", _) => more.push_str(&format!(",{option}")),
            // Já é assim.
            ("rw" | "exec" | "nosuid" | "nodev", _) => {}
            (other, _) => bail!("a opção {other} não existe em {text}; use size, mode, uid, gid, ro ou noexec"),
        }
    }
    Ok(Mount { source: Source::Memory(memory_options(size, mode) + &more), target, read_only })
}

/// `no-new-privileges`, `seccomp=unconfined` ou `seccomp=perfil.json`, a partir
/// de `dir`. Devolve o que não faz diferença aqui.
pub fn security(items: &[String], dir: &Path, extra: &mut Extra) -> Result<Vec<String>> {
    let mut warnings = Vec::new();
    for item in items {
        let (name, value) = item.split_once(['=', ':']).unwrap_or((item, ""));
        match (name, value) {
            ("no-new-privileges", "" | "true") => extra.no_new_privileges = true,
            ("no-new-privileges", "false") => extra.no_new_privileges = false,
            ("seccomp", "unconfined") => extra.seccomp = Some(value.into()),
            ("seccomp", "builtin" | "default") => extra.seccomp = None,
            ("seccomp", text) if text.trim_start().starts_with('{') => extra.seccomp = Some(text.into()),
            ("seccomp", file) if !file.is_empty() => {
                extra.seccomp = Some(std::fs::read_to_string(dir.join(file)).with_context(|| format!("ler o perfil de seccomp {file}"))?);
            }
            ("apparmor" | "label", _) => warnings.push(format!("{item} não faz diferença: o Open RustDock não usa AppArmor nem SELinux")),
            _ => bail!("opção de segurança desconhecida: {item} (use no-new-privileges, seccomp=unconfined ou seccomp=perfil.json)"),
        }
    }
    Ok(warnings)
}

/// `CHAVE=VALOR` em cada linha; `#` é comentário.
pub fn label_file(path: &Path) -> Result<BTreeMap<String, String>> {
    let text = std::fs::read_to_string(path).with_context(|| format!("ler {}", path.display()))?;
    labels(&text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).map(String::from).collect::<Vec<_>>())
}

/// As faixas de uma rede. Cada gateway, parte e reserva vai para a faixa em
/// que cabe, como no Docker.
pub fn pools(subnets: &[String], gateways: &[String], ranges: &[String], reserved: &[String]) -> Result<Vec<Pool>> {
    let mut pools: Vec<Pool> = subnets.iter().map(|s| Pool { subnet: Some(s.clone()), ..Pool::default() }).collect();
    if pools.is_empty() && !(gateways.is_empty() && ranges.is_empty() && reserved.is_empty()) {
        bail!("diga também a faixa da rede, com --subnet");
    }
    let place = |text: &str| {
        let same = |s: &String| s.contains(':') == text.contains(':');
        subnets.iter().position(same).ok_or_else(|| anyhow!("nenhuma --subnet serve para {text}"))
    };
    for g in gateways {
        pools[place(g)?].gateway = Some(g.clone());
    }
    for r in ranges {
        pools[place(r)?].pool = Some(r.clone());
    }
    for item in reserved {
        let (name, ip) = item.split_once('=').ok_or_else(|| anyhow!("reserva inválida: {item} (use nome=ip)"))?;
        pools[place(ip)?].reserved.insert(name.into(), ip.into());
    }
    Ok(pools)
}

/// Uma rede em `--network`.
#[derive(Debug, Default, PartialEq)]
pub struct Joined {
    pub name: String,
    pub aliases: Vec<String>,
    pub fixed: Fixed,
}

/// `rede` ou `name=rede,ip=...,ip6=...,mac-address=...,alias=...`.
pub fn network(text: &str) -> Result<Joined> {
    if !text.contains('=') {
        return Ok(Joined { name: text.into(), ..Joined::default() });
    }
    let (mut out, mut parts) = (Joined::default(), BTreeMap::new());
    for part in text.split(',') {
        match part.split_once('=') {
            Some(("name", name)) => out.name = name.into(),
            Some(("alias", name)) => out.aliases.push(name.into()),
            Some((key @ ("ip" | "ip6" | "mac-address"), value)) => drop(parts.insert(key, value)),
            _ => bail!("--network {text}: '{part}' não funciona; use name, ip, ip6, mac-address e alias"),
        }
    }
    if out.name.is_empty() {
        bail!("--network {text}: falta name=");
    }
    let part = |name: &str| parts.get(name).copied();
    out.fixed = Fixed::read(part("ip"), part("ip6"), part("mac-address"))?;
    Ok(out)
}

/// `nome:ip` ou `nome=ip`.
pub fn host(text: &str) -> Result<String> {
    let (name, ip) = text.split_once(['=', ':']).ok_or_else(|| anyhow!("nome fixo inválido: {text} (use nome:ip)"))?;
    let ip = ip.trim_start_matches('[').trim_end_matches(']');
    if name.is_empty() || ip != "host-gateway" && ip.parse::<std::net::IpAddr>().is_err() {
        bail!("nome fixo inválido: {text} (use nome:ip, como servidor:10.0.0.5)");
    }
    Ok(format!("{name}:{ip}"))
}

/// Memória mais swap; -1 é sem limite.
pub fn swap(text: &str) -> Result<i64> {
    if text.trim() == "-1" { Ok(-1) } else { parse_bytes(text).map(|n| n as i64).map_err(anyhow::Error::msg) }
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
        assert_eq!(read("[::1]:8080:80").unwrap(), ("::1".into(), 8080, 80, "tcp".into()));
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
    fn memory_folders_and_security() {
        let m = tmpfs("/t:size=1m,mode=700,noexec,rw").unwrap();
        assert_eq!((m.source, m.read_only), (Source::Memory("mode=700,size=1048576,noexec".into()), false));
        assert!(tmpfs("t").is_err() && tmpfs("/t:voar").is_err());
        let mut extra = Extra::default();
        let list = |t: &[&str]| t.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let warnings = security(&list(&["no-new-privileges:true", "seccomp=unconfined", "apparmor=unconfined"]), Path::new("."), &mut extra).unwrap();
        assert!(extra.no_new_privileges && extra.seccomp.as_deref() == Some("unconfined") && warnings.len() == 1);
        assert!(security(&list(&["voar"]), Path::new("."), &mut extra).is_err());
        assert_eq!((host("a:1.2.3.4").unwrap(), host("a=::1").unwrap(), host("a:x").is_err()), ("a:1.2.3.4".into(), "a:::1".into(), true));
        assert_eq!((swap("-1").unwrap(), swap("1k").unwrap()), (-1, 1024));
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

    #[test]
    fn networks() {
        let full = network("name=r,ip=10.0.0.5,alias=a,alias=b").unwrap();
        assert_eq!((full.name.as_str(), full.aliases.len(), full.fixed.ip.unwrap().to_string()), ("r", 2, "10.0.0.5".into()));
        assert_eq!(network("r").unwrap().name, "r");
        assert!(network("ip=10.0.0.5").is_err() && network("name=r,ip=x").is_err() && network("name=r,inventado=1").is_err());
        let list = |items: &[&str]| items.iter().map(ToString::to_string).collect::<Vec<_>>();
        let two = pools(&list(&["10.0.0.0/24", "fd00::/64"]), &list(&["fd00::9"]), &list(&["10.0.0.0/25"]), &list(&["a=10.0.0.3"])).unwrap();
        assert!(two[0].gateway.is_none() && two[1].gateway.is_some() && two[0].pool.is_some() && two[0].reserved.len() == 1);
        assert!(pools(&[], &list(&["10.0.0.1"]), &[], &[]).is_err());
    }
}
