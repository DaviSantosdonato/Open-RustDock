//! No Windows, o motor mora em um Linux que os outros computadores não veem.
//! O aplicativo atende no endereço do Windows e traz cada conexão para cá.
//! Aqui fica o que os dois combinam: por quais portas, e de onde veio cada um.

use std::io::{BufRead, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::time::Duration;

use anyhow::Result;
use rd_core::store::random_hex;
use rd_engine::Engine;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;

use super::{keep_secret, Team};
use crate::hub::Hub;

/// O começo de uma conexão trazida pelo aplicativo: esta marca, o segredo e o
/// endereço de quem chegou, com espaços até o fim.
const MARK: &[u8] = b"RDNET1";
const SECRET: usize = 64;
const PLACE: usize = 45;
const HEAD: usize = MARK.len() + SECRET + PLACE;

#[derive(Default, Serialize, Deserialize)]
struct Bridge {
    /// Só o aplicativo sabe, então só ele pode dizer de onde alguém veio.
    secret: String,
    /// Os endereços do Windows; o mais usado vem por último.
    ips: Vec<Ipv4Addr>,
    process: u32,
}

fn file(root: &Path) -> PathBuf {
    root.join("bridge.json")
}

fn now(root: &Path) -> Option<Bridge> {
    let bridge: Bridge = serde_json::from_slice(&std::fs::read(file(root)).ok()?).ok()?;
    // O número pode ter ido para outro programa depois de uma queda.
    let words = std::fs::read(format!("/proc/{}/cmdline", bridge.process)).ok()?;
    (bridge.secret.len() == SECRET && words.split(|b| *b == 0).any(|w| w == b"__bridge")).then_some(bridge)
}

/// Os endereços do Windows por onde se chega aqui agora.
pub fn ips(root: &Path) -> Vec<Ipv4Addr> {
    now(root).map(|b| b.ips).unwrap_or_default()
}

/// De onde a pessoa veio de verdade. `None` é quem mentiu sobre isso.
pub async fn origin(root: &Path, stream: &mut TcpStream, from: SocketAddr) -> Option<IpAddr> {
    let from = from.ip().to_canonical();
    if !from.is_loopback() {
        return Some(from);
    }
    // Uma conversa com criptografia nunca começa com a letra da marca.
    let mut first = [0];
    if stream.peek(&mut first).await.ok()? == 0 || first[0] != MARK[0] {
        return Some(from);
    }
    let mut head = [0; HEAD];
    stream.read_exact(&mut head).await.ok()?;
    read(&head, &now(root)?.secret)
}

fn read(head: &[u8; HEAD], secret: &str) -> Option<IpAddr> {
    let (mark, rest) = head.split_at(MARK.len());
    let (said, place) = rest.split_at(SECRET);
    let same = said.len() == secret.len() && said.iter().zip(secret.as_bytes()).fold(0, |all, (a, b)| all | (a ^ b)) == 0;
    (mark == MARK && same).then(|| std::str::from_utf8(place).ok()?.trim_end().parse().ok())?
}

/// As portas que os outros computadores podem usar.
fn ports(team: &Team, hub: &Hub) -> Vec<u16> {
    let (team, hub) = (team.config(), hub.config());
    [(team.on && team.open).then_some(team.port), (hub.on && hub.net).then_some(hub.net_port)].into_iter().flatten().collect()
}

/// O aplicativo manda uma linha com os endereços do Windows sempre que mudam,
/// e recebe uma com o segredo e as portas. Acaba quando ele fecha.
pub fn run(engine: &Engine) -> Result<i32> {
    let (team, hub) = (Team::of(engine), Hub::of(engine));
    let secret = random_hex(SECRET / 2);
    let (tx, lines) = channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                return;
            }
        }
    });
    let mut told = None;
    loop {
        match lines.recv_timeout(Duration::from_millis(if told.is_none() { 30_000 } else { 700 })) {
            Ok(line) => {
                let ips = serde_json::from_str(&line)?;
                keep_secret(&file(&team.root), &serde_json::to_vec(&Bridge { secret: secret.clone(), ips, process: std::process::id() })?)?;
            }
            Err(RecvTimeoutError::Timeout) if told.is_some() => {}
            Err(_) => break,
        }
        let ports = ports(&team, &hub);
        if told.as_ref() != Some(&ports) {
            let mut out = std::io::stdout().lock();
            writeln!(out, "{}", serde_json::json!({"secret": secret, "ports": ports}))?;
            out.flush()?;
            told = Some(ports);
        }
    }
    if now(&team.root).is_some_and(|b| b.secret == secret) {
        let _ = std::fs::remove_file(file(&team.root));
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_application_says_where_from() {
        let secret = random_hex(SECRET / 2);
        assert_eq!(secret.len(), SECRET);
        let head = |mark: &str, secret: &str, place: &str| -> [u8; HEAD] { format!("{mark}{secret}{place:<PLACE$}").into_bytes().try_into().unwrap() };
        assert_eq!(read(&head("RDNET1", &secret, "192.168.0.7"), &secret), Some("192.168.0.7".parse().unwrap()));
        assert_eq!(read(&head("RDNET1", &secret, "fe80::1"), &secret), Some("fe80::1".parse().unwrap()));
        assert_eq!(read(&head("RDNET1", &random_hex(SECRET / 2), "192.168.0.7"), &secret), None);
        assert_eq!(read(&head("RDNET2", &secret, "192.168.0.7"), &secret), None);
        assert_eq!(read(&head("RDNET1", &secret, "casa"), &secret), None);
        assert_eq!(read(&head("RDNET1", &secret, "192.168.0.7"), ""), None);
    }
}
