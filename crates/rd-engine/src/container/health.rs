//! Verificação de saúde: um comando que roda dentro do contêiner de tempos em
//! tempos e diz se o programa está mesmo atendendo, e não só ligado.

use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::Engine;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Health {
    Starting,
    Healthy,
    Unhealthy,
}

impl Health {
    pub fn label(self) -> &'static str {
        match self {
            Health::Starting => "verificando",
            Health::Healthy => "saudável",
            Health::Unhealthy => "com problema",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Healthcheck {
    /// O comando pronto para rodar.
    pub command: Vec<String>,
    pub interval: Duration,
    pub timeout: Duration,
    /// Enquanto o programa abre, falhar não conta.
    pub start_period: Duration,
    /// Falhas seguidas até dar por doente.
    pub retries: u32,
}

/// O que foi pedido; o que faltar vem da imagem e, depois, do padrão.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HealthOptions {
    /// Como no Docker: `["CMD", ...]`, `["CMD-SHELL", "..."]` ou `["NONE"]`.
    pub test: Option<Vec<String>>,
    pub interval: Option<Duration>,
    pub timeout: Option<Duration>,
    pub start_period: Option<Duration>,
    pub retries: Option<u32>,
}

impl HealthOptions {
    /// Do formato do Docker, com os tempos em nanossegundos; zero é o padrão.
    pub fn from_docker(image: &Value) -> HealthOptions {
        let time = |name: &str| image[name].as_u64().filter(|n| *n > 0).map(Duration::from_nanos);
        HealthOptions {
            test: serde_json::from_value(image["Test"].clone()).ok(),
            interval: time("Interval"),
            timeout: time("Timeout"),
            start_period: time("StartPeriod"),
            retries: image["Retries"].as_u64().filter(|n| *n > 0).map(|n| n as u32),
        }
    }

    pub(super) fn over(&self, image: Option<&Value>) -> Option<Healthcheck> {
        const COMMON: Duration = Duration::from_secs(30);
        let image = image.map(Self::from_docker).unwrap_or_default();
        let test = self.test.clone().filter(|t| !t.is_empty()).or(image.test)?;
        let command = match test.split_first()? {
            (kind, rest) if kind == "CMD" => rest.to_vec(),
            (kind, rest) if kind == "CMD-SHELL" => vec!["/bin/sh".into(), "-c".into(), rest.join(" ")],
            _ => return None,
        };
        (!command.is_empty()).then(|| Healthcheck {
            command,
            interval: self.interval.or(image.interval).unwrap_or(COMMON),
            timeout: self.timeout.or(image.timeout).unwrap_or(COMMON),
            start_period: self.start_period.or(image.start_period).unwrap_or_default(),
            retries: self.retries.or(image.retries).unwrap_or(3),
        })
    }
}

/// `true` se o contêiner acabou enquanto esperava.
fn ended_within(ended: &Receiver<()>, time: Duration) -> bool {
    ended.recv_timeout(time) != Err(RecvTimeoutError::Timeout)
}

impl Healthcheck {
    /// Verifica até o contêiner acabar e grava cada mudança.
    pub(crate) fn watch(&self, engine: &Engine, id: &str, ended: &Receiver<()>) {
        // Quem espera o programa ficar pronto não precisa esperar o intervalo
        // inteiro, mas as falhas contam no ritmo combinado.
        let eager = self.interval.min(Duration::from_secs(1));
        let mut counts_from = Instant::now() + self.start_period.max(self.interval);
        let (mut health, mut failures) = (Health::Starting, 0);
        while !ended_within(ended, if health == Health::Starting { eager } else { self.interval }) {
            if engine.read_record(id).is_ok_and(|r| r.state.status == super::Status::Paused) {
                continue;
            }
            let Some(passed) = self.check(engine, id, ended) else { return };
            let now = if passed {
                failures = 0;
                Health::Healthy
            } else if health == Health::Starting && Instant::now() < counts_from {
                health
            } else {
                failures += 1;
                counts_from = Instant::now() + self.interval;
                if failures >= self.retries.max(1) { Health::Unhealthy } else { health }
            };
            if now != health {
                health = now;
                if let Ok(rec) = engine.update_record(id, |r| r.state.health = Some(now)) {
                    let word = if now == Health::Healthy { "healthy" } else { "unhealthy" };
                    engine.container_event(&rec, &format!("health_status: {word}"), &[]);
                }
            }
        }
    }

    /// `None` se o contêiner acabou no meio.
    fn check(&self, engine: &Engine, id: &str, ended: &Receiver<()>) -> Option<bool> {
        let mut cmd = Command::new("/proc/self/exe");
        cmd.args(["exec", id]).args(&self.command).env("RUSTDOCK_HOME", engine.store.root());
        cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        let Ok(child) = cmd.spawn() else { return Some(false) };
        let mut child = Killed(child);
        let limit = Instant::now() + self.timeout;
        loop {
            match child.0.try_wait() {
                Ok(Some(status)) => return Some(status.success()),
                Ok(None) if Instant::now() < limit => {}
                _ => return Some(false),
            }
            if ended_within(ended, Duration::from_millis(50)) {
                return None;
            }
        }
    }
}

/// Uma verificação que não respondeu a tempo não fica para trás.
struct Killed(Child);

impl Drop for Killed {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn asks_the_image_for_what_is_missing() {
        let image = json!({"Test": ["CMD-SHELL", "curl x"], "Interval": 5_000_000_000u64, "Retries": 2});
        let mut mine = HealthOptions { retries: Some(7), ..Default::default() };
        let check = mine.over(Some(&image)).unwrap();
        assert_eq!(check.command, ["/bin/sh", "-c", "curl x"]);
        assert_eq!((check.interval, check.timeout, check.retries), (Duration::from_secs(5), Duration::from_secs(30), 7));
        assert_eq!(mine.over(None), None);
        mine.test = Some(vec!["CMD".into(), "true".into()]);
        assert_eq!(mine.over(Some(&image)).unwrap().command, ["true"]);
        mine.test = Some(vec!["NONE".into()]);
        assert_eq!(mine.over(Some(&image)), None);
    }
}
