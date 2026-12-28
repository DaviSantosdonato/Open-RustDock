//! O horário de um CronJob: `minuto hora dia mês dia-da-semana`.

use chrono::{DateTime, Datelike, Duration, Timelike, Utc};

pub struct Schedule {
    minutes: u64,
    hours: u64,
    days: u64,
    months: u64,
    weekdays: u64,
    /// Com os dois preenchidos, basta um deles bater.
    any_day: bool,
}

const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
const WEEK: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];

fn field(text: &str, from: u32, to: u32, names: &[&str]) -> Result<u64, String> {
    let wrong = || format!("não entendi '{text}'");
    let number = |t: &str| {
        let named = names.iter().position(|n| n.eq_ignore_ascii_case(t)).map(|i| i as u32 + from);
        named.or_else(|| t.parse().ok()).filter(|n| (from..=to).contains(n)).ok_or_else(wrong)
    };
    let mut bits = 0;
    for part in text.split(',') {
        let (range, step) = part.split_once('/').unwrap_or((part, "1"));
        let step: usize = step.parse().ok().filter(|s| *s > 0).ok_or_else(wrong)?;
        let (a, b) = match range.split_once('-') {
            Some((a, b)) => (number(a)?, number(b)?),
            None if matches!(range, "*" | "?") => (from, to),
            None if part.contains('/') => (number(range)?, to),
            None => (number(range)?, number(range)?),
        };
        (a..=b).step_by(step).for_each(|n| bits |= 1 << n);
    }
    if bits == 0 { Err(wrong()) } else { Ok(bits) }
}

impl Schedule {
    pub fn parse(text: &str) -> Result<Schedule, String> {
        let text = match text.trim() {
            "@yearly" | "@annually" => "0 0 1 1 *",
            "@monthly" => "0 0 1 * *",
            "@weekly" => "0 0 * * 0",
            "@daily" | "@midnight" => "0 0 * * *",
            "@hourly" => "0 * * * *",
            other => other,
        };
        let parts: Vec<&str> = text.split_whitespace().collect();
        let [minute, hour, day, month, weekday] = parts[..] else { return Err("são cinco campos: minuto, hora, dia, mês e dia da semana".into()) };
        let mut weekdays = field(weekday, 0, 7, &WEEK)?;
        // Domingo é 0 ou 7.
        weekdays |= weekdays >> 7 & 1;
        Ok(Schedule {
            minutes: field(minute, 0, 59, &[])?,
            hours: field(hour, 0, 23, &[])?,
            days: field(day, 1, 31, &[])?,
            months: field(month, 1, 12, &MONTHS)?,
            weekdays,
            any_day: !day.starts_with('*') && !weekday.starts_with('*'),
        })
    }

    fn has(&self, t: &DateTime<Utc>) -> bool {
        let on = |bits: u64, n: u32| bits >> n & 1 == 1;
        let (day, week) = (on(self.days, t.day()), on(self.weekdays, t.weekday().num_days_from_sunday()));
        on(self.minutes, t.minute()) && on(self.hours, t.hour()) && on(self.months, t.month()) && if self.any_day { day || week } else { day && week }
    }

    /// A última vez que passou, depois de `from` e até `now`.
    pub fn last(&self, from: DateTime<Utc>, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let mut t = now.with_second(0)?.with_nanosecond(0)?;
        // Desligado por muito tempo: o que passou há mais de um dia não conta.
        let from = from.max(now - Duration::days(1));
        while t > from {
            if self.has(&t) {
                return Some(t);
            }
            t -= Duration::minutes(1);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_last_time() {
        let at = |t: &str| t.parse::<DateTime<Utc>>().unwrap();
        let last = |s: &str, now: &str| Schedule::parse(s).unwrap().last(at("2026-01-01T00:00:00Z"), at(now)).map(|t| t.format("%d %H:%M").to_string());
        assert_eq!(last("*/15 * * * *", "2026-03-04T10:17:30Z").as_deref(), Some("04 10:15"));
        assert_eq!(last("0 9 * * mon-fri", "2026-03-04T10:17:30Z").as_deref(), Some("04 09:00"));
        assert_eq!(last("0 0 1 1 *", "2026-03-04T10:17:30Z"), None);
        assert_eq!(last("@hourly", "2026-03-04T10:00:00Z").as_deref(), Some("04 10:00"));
        assert!(["* * *", "60 * * * *", "a * * * *", "*/0 * * * *"].iter().all(|s| Schedule::parse(s).is_err()));
    }
}
