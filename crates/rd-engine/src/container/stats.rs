//! Quanto cada contêiner gasta e o que roda dentro dele, lido direto do Linux.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::time::Instant;

use rd_core::error::{Error, Result};
use serde::Serialize;

use super::{ContainerRecord, Status};
use crate::Engine;

/// Uma medida. A CPU é a soma desde o começo: para saber o uso, compare duas.
#[derive(Clone, Debug, Serialize)]
pub struct Sample {
    #[serde(skip)]
    pub when: Instant,
    pub cpu_usec: u64,
    pub cpu_user_usec: u64,
    pub cpu_system_usec: u64,
    pub memory: u64,
    pub memory_limit: u64,
    pub memory_cache: u64,
    pub pids: u64,
    pub pids_limit: Option<u64>,
    pub read_bytes: u64,
    pub write_bytes: u64,
    pub networks: BTreeMap<String, Traffic>,
}

#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct Traffic {
    pub rx_bytes: u64,
    pub rx_packets: u64,
    pub rx_errors: u64,
    pub rx_dropped: u64,
    pub tx_bytes: u64,
    pub tx_packets: u64,
    pub tx_errors: u64,
    pub tx_dropped: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct Process {
    pub user: String,
    pub pid: i32,
    pub parent: i32,
    pub started: String,
    pub terminal: String,
    pub cpu_time: String,
    pub command: String,
}

impl Sample {
    /// Porcentagem de uma CPU desde a medida anterior.
    pub fn cpu_percent(&self, before: &Sample) -> f64 {
        let time = self.when.duration_since(before.when).as_micros() as f64;
        if time > 0.0 { self.cpu_usec.saturating_sub(before.cpu_usec) as f64 / time * 100.0 } else { 0.0 }
    }

    pub fn traffic(&self) -> (u64, u64) {
        self.networks.values().fold((0, 0), |(rx, tx), t| (rx + t.rx_bytes, tx + t.tx_bytes))
    }
}

fn field(text: &str, name: &str) -> u64 {
    text.lines().find_map(|l| l.strip_prefix(name)?.trim().parse().ok()).unwrap_or(0)
}

pub fn total_memory() -> u64 {
    let text = fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let line = text.lines().find_map(|l| l.strip_prefix("MemTotal:"));
    line.and_then(|l| l.trim().trim_end_matches("kB").trim().parse::<u64>().ok()).unwrap_or(0) * 1024
}

fn traffic(table: &str) -> BTreeMap<String, Traffic> {
    let row = |line: &str| {
        let (name, numbers) = line.split_once(':')?;
        let n: Vec<u64> = numbers.split_whitespace().filter_map(|v| v.parse().ok()).collect();
        let name = name.trim();
        (n.len() >= 12 && name != "lo").then(|| {
            let t = Traffic { rx_bytes: n[0], rx_packets: n[1], rx_errors: n[2], rx_dropped: n[3], tx_bytes: n[8], tx_packets: n[9], tx_errors: n[10], tx_dropped: n[11] };
            (name.to_string(), t)
        })
    };
    table.lines().skip(2).filter_map(row).collect()
}

/// Os processos do grupo e dos grupos de dentro dele.
fn members(group: &Path, out: &mut BTreeSet<i32>) {
    let text = fs::read_to_string(group.join("cgroup.procs")).unwrap_or_default();
    out.extend(text.lines().filter_map(|l| l.parse::<i32>().ok()));
    for child in fs::read_dir(group).into_iter().flatten().flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())) {
        members(&child.path(), out);
    }
}

/// Os campos de `/proc/<pid>/stat` depois do nome, que pode ter espaços.
fn stat(pid: i32) -> Option<Vec<String>> {
    let text = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    Some(text.rsplit_once(')')?.1.split_whitespace().map(String::from).collect())
}

fn descendants(root: i32) -> BTreeSet<i32> {
    let all = fs::read_dir("/proc").into_iter().flatten().flatten().filter_map(|e| e.file_name().to_str()?.parse::<i32>().ok());
    let parents: Vec<(i32, i32)> = all.filter_map(|pid| Some((pid, stat(pid)?.get(1)?.parse().ok()?))).collect();
    let mut found = BTreeSet::from([root]);
    loop {
        let more: Vec<i32> = parents.iter().filter(|(pid, up)| found.contains(up) && !found.contains(pid)).map(|(pid, _)| *pid).collect();
        if more.is_empty() {
            return found;
        }
        found.extend(more);
    }
}

impl Engine {
    fn running(&self, key: &str) -> Result<(ContainerRecord, i32)> {
        let rec = self.get_container(key)?;
        match rec.state.pid.filter(|_| matches!(rec.state.status, Status::Running | Status::Paused)) {
            Some(pid) => Ok((rec, pid)),
            None => Err(Error::other(format!("o contêiner {} não está em execução", rec.config.name))),
        }
    }

    pub fn container_stats(&self, key: &str) -> Result<Sample> {
        let (rec, pid) = self.running(key)?;
        let group = rec.state.cgroup.as_ref().ok_or_else(|| Error::other("medir o uso precisa de root e de cgroups v2"))?;
        let read = |name: &str| fs::read_to_string(Path::new(group).join(name)).unwrap_or_default();
        let number = |name: &str| read(name).trim().parse::<u64>().ok();
        let (cpu, memory, io) = (read("cpu.stat"), read("memory.stat"), read("io.stat"));
        let disk = |name: &str| -> u64 { io.split_whitespace().filter_map(|w| w.strip_prefix(name)?.parse::<u64>().ok()).sum() };
        let cache = field(&memory, "inactive_file ");
        Ok(Sample {
            when: Instant::now(),
            cpu_usec: field(&cpu, "usage_usec "),
            cpu_user_usec: field(&cpu, "user_usec "),
            cpu_system_usec: field(&cpu, "system_usec "),
            // O que é cache de disco o Linux devolve quando precisar.
            memory: number("memory.current").unwrap_or(0).saturating_sub(cache),
            memory_limit: number("memory.max").unwrap_or_else(total_memory),
            memory_cache: cache,
            // Sem o nosso, que fica do lado de fora esperando o fim.
            pids: number("pids.current").unwrap_or(0).saturating_sub(1),
            pids_limit: number("pids.max").map(|n| n.saturating_sub(1)),
            read_bytes: disk("rbytes="),
            write_bytes: disk("wbytes="),
            networks: traffic(&fs::read_to_string(format!("/proc/{pid}/net/dev")).unwrap_or_default()),
        })
    }

    /// Os processos de um contêiner, com os números que o computador vê.
    pub fn container_processes(&self, key: &str) -> Result<Vec<Process>> {
        let (rec, main) = self.running(key)?;
        let mut pids = BTreeSet::new();
        match &rec.state.cgroup {
            Some(group) => members(Path::new(group), &mut pids),
            None => pids = descendants(main),
        }
        // Este é do motor: fica do lado de fora repassando sinais.
        pids.remove(&main);
        let boot = field(&fs::read_to_string("/proc/stat").unwrap_or_default(), "btime ") as i64;
        let tick = 100;
        let accounts = fs::read_to_string("/etc/passwd").unwrap_or_default();
        let name = |uid: String| accounts.lines().map(|l| l.split(':').collect::<Vec<_>>()).find(|r| r.get(2) == Some(&uid.as_str())).map_or(uid.clone(), |r| r[0].into());
        let row = |pid: i32| {
            let s = stat(pid)?;
            let number = |i: usize| s.get(i)?.parse::<i64>().ok();
            let status = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
            let line = |key: &str| status.lines().find_map(|l| l.strip_prefix(key)).unwrap_or("").trim().to_string();
            let cmd = fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
            let cmd = String::from_utf8_lossy(&cmd).trim_end_matches('\0').replace('\0', " ");
            let seconds = (number(11)? + number(12)?) / tick;
            let start = chrono::DateTime::from_timestamp(boot + number(19)? / tick, 0)?.with_timezone(&chrono::Local);
            let tty = number(4)?;
            Some(Process {
                user: name(line("Uid:").split_whitespace().next().unwrap_or("0").into()),
                pid,
                parent: number(1)? as i32,
                started: start.format("%H:%M").to_string(),
                terminal: if tty == 0 { "?".into() } else { format!("pts/{}", tty & 0xff) },
                cpu_time: format!("{:02}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60),
                command: if cmd.is_empty() { format!("[{}]", line("Name:")) } else { cmd },
            })
        };
        Ok(pids.into_iter().filter_map(row).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn network_table() {
        let table = "Inter-|   Receive |  Transmit\n face |bytes packets\n    lo: 1 1 0 0 0 0 0 0 1 1 0 0 0 0 0 0\n  eth0: 100 2 0 1 0 0 0 0 200 3 0 0 0 0 0 0\n";
        let t = traffic(table);
        assert_eq!(t.len(), 1);
        assert_eq!((t["eth0"].rx_bytes, t["eth0"].rx_dropped, t["eth0"].tx_bytes, t["eth0"].tx_packets), (100, 1, 200, 3));
        assert_eq!(field("usage_usec 12\nuser_usec 5\n", "user_usec "), 5);
    }
}
