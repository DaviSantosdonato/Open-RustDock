//! Datas do jeito que a pessoa fala: "há 3 h".

use std::time::{SystemTime, UNIX_EPOCH};

/// Os segundos desde 1970 de um texto como `2026-12-27T10:00:00.123Z`.
pub fn seconds(text: &str) -> Option<i64> {
    let part = |from: usize, to: usize| text.get(from..to)?.parse::<i64>().ok();
    let (year, month, day) = (part(0, 4)?, part(5, 7)?, part(8, 10)?);
    // O Docker usa o ano 1 para "nunca".
    if year < 1971 {
        return None;
    }
    // O ano começa em março: o dia que sobra no bissexto fica no fim.
    let (y, m) = if month > 2 { (year, month - 3) } else { (year - 1, month + 9) };
    let days = y * 365 + y / 4 - y / 100 + y / 400 + (m * 153 + 2) / 5 + day - 1 - 719_468;
    Some(days * 86_400 + part(11, 13)? * 3600 + part(14, 16)? * 60 + part(17, 19)?)
}

pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

fn distance(secs: i64) -> String {
    let (n, one, many) = match secs {
        ..60 => return "agora".into(),
        60..3600 => (secs / 60, "min", "min"),
        3600..86_400 => (secs / 3600, "h", "h"),
        86_400..2_592_000 => (secs / 86_400, "dia", "dias"),
        2_592_000..31_536_000 => (secs / 2_592_000, "mês", "meses"),
        _ => (secs / 31_536_000, "ano", "anos"),
    };
    format!("há {n} {}", if n == 1 { one } else { many })
}

/// Quanto tempo faz, ou um traço se nunca aconteceu.
pub fn ago(time: Option<i64>) -> String {
    time.map_or_else(|| "–".into(), |t| distance(now() - t))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_dates_and_says_how_long_ago() {
        assert_eq!(seconds("1971-01-01T00:00:00Z"), Some(31_536_000));
        assert_eq!(seconds("2024-02-29T12:30:15.5Z"), Some(1_709_209_815));
        assert_eq!(seconds("2026-12-27T00:00:00Z"), Some(1_798_329_600));
        assert_eq!((seconds("0001-01-01T00:00:00Z"), seconds(""), seconds("ontem")), (None, None, None));
        let said: Vec<String> = [5, 60, 7200, 86_400, 200_000, 2_600_000, 70_000_000].map(distance).into();
        assert_eq!(said, ["agora", "há 1 min", "há 2 h", "há 1 dia", "há 2 dias", "há 1 mês", "há 2 anos"]);
        assert_eq!(ago(None), "–");
    }
}
