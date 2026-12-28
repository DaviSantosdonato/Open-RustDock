//! Utilidades pequenas do motor.

use std::time::Duration;

use chrono::{SecondsFormat, Utc};

/// Agora em RFC 3339 com milissegundos (UTC).
pub fn rfc3339(at: std::time::SystemTime) -> String {
    chrono::DateTime::<Utc>::from(at).to_rfc3339_opts(SecondsFormat::Millis, true)
}

pub fn now_rfc3339() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// Converte um nome de sinal (`SIGTERM`, `TERM`, `15`) para número.
pub fn parse_signal(s: &str) -> Option<i32> {
    let t = s.trim();
    if let Ok(n) = t.parse::<i32>() {
        return if (1..=64).contains(&n) { Some(n) } else { None };
    }
    let name = t.to_ascii_uppercase();
    let name = name.strip_prefix("SIG").unwrap_or(&name);
    if let Some(n) = name.strip_prefix("RTMIN+") {
        return n.parse().ok().map(|n: i32| 34 + n).filter(|n| (34..=64).contains(n));
    }
    Some(match name {
        "HUP" => 1,
        "INT" => 2,
        "QUIT" => 3,
        "ILL" => 4,
        "TRAP" => 5,
        "ABRT" | "IOT" => 6,
        "BUS" => 7,
        "FPE" => 8,
        "KILL" => 9,
        "USR1" => 10,
        "SEGV" => 11,
        "USR2" => 12,
        "PIPE" => 13,
        "ALRM" => 14,
        "TERM" => 15,
        "STKFLT" => 16,
        "CHLD" => 17,
        "CONT" => 18,
        "STOP" => 19,
        "TSTP" => 20,
        "TTIN" => 21,
        "TTOU" => 22,
        "URG" => 23,
        "XCPU" => 24,
        "XFSZ" => 25,
        "VTALRM" => 26,
        "PROF" => 27,
        "WINCH" => 28,
        "IO" => 29,
        "PWR" => 30,
        "SYS" => 31,
        _ => return None,
    })
}

/// Valida nome de contêiner/rede/volume (mesma regra do Docker).
pub fn valid_name(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphanumeric() => {}
        _ => return false,
    }
    s.len() <= 128
        && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

/// Normaliza um caminho absoluto do contêiner (sem `//`, sem `/./`, sem barra final).
pub fn clean_container_path(p: &str) -> Option<String> {
    if !p.starts_with('/') {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    for part in p.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    Some(format!("/{}", parts.join("/")))
}

/// Tamanho legível: `1.2 MB` (base 1000, como o Docker mostra).
pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "kB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1000.0 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else if value >= 100.0 {
        format!("{value:.0} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// Data amigável a partir de RFC 3339: `20/12/2026 14:03`.
pub fn friendly_time(iso: &str) -> String {
    match chrono::DateTime::parse_from_rfc3339(iso) {
        Ok(dt) => dt.with_timezone(&chrono::Local).format("%d/%m/%Y %H:%M").to_string(),
        Err(_) => iso.to_string(),
    }
}

/// Tempo relativo curto: `há 2 min`, `há 3 h`, `há 5 dias`.
pub fn relative_time(iso: &str) -> String {
    let Ok(dt) = chrono::DateTime::parse_from_rfc3339(iso) else { return iso.to_string() };
    let secs = (Utc::now() - dt.with_timezone(&Utc)).num_seconds();
    if secs < 0 {
        return "agora".into();
    }
    if secs < 60 {
        format!("há {secs} s")
    } else if secs < 3600 {
        format!("há {} min", secs / 60)
    } else if secs < 86400 {
        format!("há {} h", secs / 3600)
    } else {
        format!("há {} dias", secs / 86400)
    }
}

/// Há quanto tempo foi, com as palavras do Docker: `3 minutes`.
pub fn uptime_words(iso: &str) -> String {
    let Ok(then) = chrono::DateTime::parse_from_rfc3339(iso) else { return "Less than a second".into() };
    let secs = (Utc::now() - then.with_timezone(&Utc)).num_seconds();
    match secs {
        ..1 => "Less than a second".into(),
        1 => "1 second".into(),
        2..60 => format!("{secs} seconds"),
        60..120 => "About a minute".into(),
        120..3600 => format!("{} minutes", secs / 60),
        3600..7200 => "About an hour".into(),
        7200..172_800 => format!("{} hours", secs / 3600),
        172_800..1_209_600 => format!("{} days", secs / 86400),
        1_209_600..5_184_000 => format!("{} weeks", secs / 604_800),
        _ => format!("{} months", secs / 2_592_000),
    }
}

pub type Moment = chrono::DateTime<Utc>;

/// Como o Docker escreve datas nas listas, na hora deste computador.
pub fn docker_time(iso: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(iso).map_or_else(|_| iso.into(), |t| t.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M:%S %z %Z").to_string())
}

/// Um momento: `2026-01-31T10:00:00Z`, `2026-01-31`, segundos desde 1970 ou há
/// quanto tempo foi, como `10m`.
pub fn parse_when(text: &str) -> Option<chrono::DateTime<Utc>> {
    use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, TimeZone};
    let text = text.trim();
    if let Ok(t) = DateTime::parse_from_rfc3339(text) {
        return Some(t.with_timezone(&Utc));
    }
    let local = |t: NaiveDateTime| Local.from_local_datetime(&t).earliest().map(|t| t.with_timezone(&Utc));
    for form in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M:%S", "%Y-%m-%dT%H:%M"] {
        if let Ok(t) = NaiveDateTime::parse_from_str(text, form) {
            return local(t);
        }
    }
    if let Ok(day) = NaiveDate::parse_from_str(text, "%Y-%m-%d") {
        return local(day.and_hms_opt(0, 0, 0)?);
    }
    let (secs, part) = text.split_once('.').unwrap_or((text, "0"));
    if let (Ok(secs), true) = (secs.parse::<i64>(), part.bytes().all(|b| b.is_ascii_digit())) {
        let nanos = format!("{part:0<9}")[..9].parse().ok()?;
        return DateTime::from_timestamp(secs, nanos);
    }
    Some(Utc::now() - chrono::Duration::from_std(parse_duration(text)?).ok()?)
}

/// Duração curta a partir de dois RFC 3339: `2 min 5 s`.
pub fn uptime_between(start: &str, end: Option<&str>) -> String {
    let Ok(s) = chrono::DateTime::parse_from_rfc3339(start) else { return "-".into() };
    let e = end
        .and_then(|x| chrono::DateTime::parse_from_rfc3339(x).ok())
        .unwrap_or_else(|| Utc::now().fixed_offset());
    let secs = (e - s).num_seconds().max(0);
    if secs < 60 {
        format!("{secs} s")
    } else if secs < 3600 {
        format!("{} min {} s", secs / 60, secs % 60)
    } else if secs < 86400 {
        format!("{} h {} min", secs / 3600, (secs % 3600) / 60)
    } else {
        format!("{} dias {} h", secs / 86400, (secs % 86400) / 3600)
    }
}

/// `1g`, `512m`, `1024k`, `1073741824` -> bytes.
pub fn parse_bytes(s: &str) -> Result<u64, String> {
    let t = s.trim().to_ascii_lowercase();
    if t.is_empty() {
        return Err("valor de memória vazio".into());
    }
    let (num, mult) = if let Some(n) = t.strip_suffix("gb").or_else(|| t.strip_suffix("g")) {
        (n, 1024 * 1024 * 1024)
    } else if let Some(n) = t.strip_suffix("mb").or_else(|| t.strip_suffix("m")) {
        (n, 1024 * 1024)
    } else if let Some(n) = t.strip_suffix("kb").or_else(|| t.strip_suffix("k")) {
        (n, 1024)
    } else if let Some(n) = t.strip_suffix("b") {
        (n, 1)
    } else {
        (t.as_str(), 1)
    };
    let v: f64 = num.parse().map_err(|_| format!("memória inválida: {s} (ex.: 512m, 1g)"))?;
    if !v.is_finite() || v <= 0.0 {
        return Err(format!("memória inválida: {s}"));
    }
    Ok((v * mult as f64) as u64)
}

/// `1h30m`, `1.5s`, `200ms`.
pub fn parse_duration(text: &str) -> Option<Duration> {
    let (mut total, mut rest) = (0.0, text);
    while !rest.is_empty() {
        let digits = rest.find(|c: char| !c.is_ascii_digit() && c != '.')?;
        let unit_len = rest[digits..].find(|c: char| c.is_ascii_digit()).unwrap_or(rest.len() - digits);
        let unit = match &rest[digits..digits + unit_len] {
            "h" => 3600.0,
            "m" => 60.0,
            "s" => 1.0,
            "ms" => 1e-3,
            "us" | "µs" => 1e-6,
            "ns" => 1e-9,
            _ => return None,
        };
        total += rest[..digits].parse::<f64>().ok()? * unit;
        rest = &rest[digits + unit_len..];
    }
    Duration::try_from_secs_f64(total).ok().filter(|_| !text.is_empty())
}

/// Um arquivo de `/etc` que o sistema refaz de vez em quando. O WSL apaga e
/// cria o `resolv.conf` a cada programa que abre: por um instante, ele some.
pub fn read_system_file(path: &str) -> Option<String> {
    for _ in 0..10 {
        match std::fs::read_to_string(path) {
            Ok(text) if !text.is_empty() => return Some(text),
            _ => std::thread::sleep(std::time::Duration::from_millis(10)),
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signals() {
        assert_eq!(parse_signal("SIGTERM"), Some(15));
        assert_eq!(parse_signal("term"), Some(15));
        assert_eq!(parse_signal("9"), Some(9));
        assert_eq!(parse_signal("KILL"), Some(9));
        assert_eq!(parse_signal("nada"), None);
        assert_eq!(parse_signal("SIGRTMIN+3"), Some(37));
        assert_eq!(parse_signal("RTMIN+99"), None);
    }

    #[test]
    fn paths_and_names() {
        assert_eq!(clean_container_path("/a//b/./c/").as_deref(), Some("/a/b/c"));
        assert_eq!(clean_container_path("/a/../b").as_deref(), Some("/b"));
        assert_eq!(clean_container_path("relativo"), None);
        assert_eq!(clean_container_path("/").as_deref(), Some("/"));
        assert!(valid_name("meu-app_1.0"));
        assert!(!valid_name("-ruim"));
        assert!(!valid_name("com espaço"));
    }

    #[test]
    fn bytes() {
        assert_eq!(parse_bytes("512m").unwrap(), 512 * 1024 * 1024);
        assert_eq!(parse_bytes("2g").unwrap(), 2 * 1024 * 1024 * 1024);
        assert_eq!(parse_bytes("1024k").unwrap(), 1024 * 1024);
        assert_eq!(parse_bytes("123").unwrap(), 123);
        assert!(parse_bytes("abc").is_err());
        assert!(parse_bytes("0").is_err() && parse_bytes("nan").is_err());
    }

    #[test]
    fn formats() {
        assert_eq!(human_size(999), "999 B");
        assert_eq!(human_size(1500), "1.5 kB");
        assert_eq!(human_size(12_300_000), "12.3 MB");
        assert_eq!(human_size(150_000_000), "150 MB");
    }
}
