//! O que um contêiner pode além do comum: poderes do root, limites, ajustes do
//! kernel e dispositivos. Aqui é só leitura e conferência; quem aplica é o
//! `runtime`.

use std::net::IpAddr;

use rd_core::error::{Error, Result};

use super::{Device, Extra, Ulimit};

/// Na ordem do kernel: o número de cada um é a posição.
const NAMES: [&str; 41] = [
    "CHOWN", "DAC_OVERRIDE", "DAC_READ_SEARCH", "FOWNER", "FSETID", "KILL", "SETGID", "SETUID", "SETPCAP", "LINUX_IMMUTABLE",
    "NET_BIND_SERVICE", "NET_BROADCAST", "NET_ADMIN", "NET_RAW", "IPC_LOCK", "IPC_OWNER", "SYS_MODULE", "SYS_RAWIO", "SYS_CHROOT",
    "SYS_PTRACE", "SYS_PACCT", "SYS_ADMIN", "SYS_BOOT", "SYS_NICE", "SYS_RESOURCE", "SYS_TIME", "SYS_TTY_CONFIG", "MKNOD", "LEASE",
    "AUDIT_WRITE", "AUDIT_CONTROL", "SETFCAP", "MAC_OVERRIDE", "MAC_ADMIN", "SYSLOG", "WAKE_ALARM", "BLOCK_SUSPEND", "AUDIT_READ",
    "PERFMON", "BPF", "CHECKPOINT_RESTORE",
];

/// O que o root do contêiner pode por padrão. É a lista do Docker sem MKNOD:
/// quase nada precisa dele, e criar nós de dispositivo é o caminho mais curto
/// até o disco do computador.
const KEPT: [&str; 13] = [
    "CHOWN", "DAC_OVERRIDE", "FOWNER", "FSETID", "KILL", "SETGID", "SETUID", "SETPCAP", "NET_BIND_SERVICE", "NET_RAW", "SYS_CHROOT",
    "AUDIT_WRITE", "SETFCAP",
];

pub const ULIMITS: [&str; 15] = [
    "core", "cpu", "data", "fsize", "locks", "memlock", "msgqueue", "nice", "nofile", "nproc", "rss", "rtprio", "rttime", "sigpending", "stack",
];

/// `net_admin` ou `CAP_NET_ADMIN` viram `NET_ADMIN`.
fn cap_name(text: &str) -> Result<String> {
    let name = text.trim().to_uppercase();
    let name = name.strip_prefix("CAP_").unwrap_or(&name).to_string();
    if name == "ALL" || NAMES.contains(&name.as_str()) {
        return Ok(name);
    }
    Err(Error::other(format!("o poder {text} não existe (use nomes como NET_ADMIN, ou ALL)")))
}

pub fn number(name: &str) -> Option<u32> {
    NAMES.iter().position(|n| *n == name).map(|n| n as u32)
}

impl Extra {
    /// Os números dos poderes que ficam.
    pub fn caps(&self) -> Result<Vec<u32>> {
        let all = || NAMES.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        let (add, drop) = (self.cap_add.iter().map(|c| cap_name(c)).collect::<Result<Vec<_>>>()?, self.cap_drop.iter().map(|c| cap_name(c)).collect::<Result<Vec<_>>>()?);
        if self.privileged {
            // Também os que um kernel mais novo tiver.
            return Ok((0..64).collect());
        }
        let has = |list: &[String]| list.iter().any(|c| c == "ALL");
        let mut kept: Vec<String> = match (has(&add), has(&drop)) {
            (true, _) => all().into_iter().filter(|c| !drop.contains(c)).collect(),
            (false, true) => Vec::new(),
            (false, false) => KEPT.iter().map(|c| c.to_string()).filter(|c| !drop.contains(c)).collect(),
        };
        kept.extend(add.into_iter().filter(|c| c != "ALL"));
        let mut out: Vec<u32> = kept.iter().filter_map(|n| number(n)).collect();
        out.sort();
        out.dedup();
        Ok(out)
    }

    /// O jeito de guardar os registros. Devolve o que não funciona aqui.
    pub fn set_logging(&mut self, driver: &str, options: &std::collections::BTreeMap<String, String>) -> Result<Vec<String>> {
        let mut ignored = Vec::new();
        if !matches!(driver, "" | "json-file" | "local") {
            ignored.push(format!("registro em {driver} ainda não funciona; eles ficam em arquivo, como no json-file"));
            return Ok(ignored);
        }
        for (name, value) in options {
            let wrong = || Error::other(format!("{name}: '{value}' não serve"));
            match name.as_str() {
                "max-size" if value == "-1" => {}
                "max-size" => self.log_size = Some(crate::util::parse_bytes(value).ok().filter(|n| *n > 0).ok_or_else(wrong)?),
                "max-file" => self.log_files = Some(value.parse().ok().filter(|n| (1..=1000).contains(n)).ok_or_else(wrong)?),
                _ => ignored.push(format!("a opção de registro {name} ainda não funciona e foi ignorada")),
            }
        }
        Ok(ignored)
    }

    /// Tudo o que dá para conferir antes de criar.
    pub fn check(&self, host_network: bool) -> Result<()> {
        self.caps()?;
        let bad = |what: String| Err(Error::other(what));
        if let Some(profile) = self.seccomp.as_ref().filter(|p| !matches!(p.as_str(), "unconfined" | "default")) {
            let valid = serde_json::from_str::<serde_json::Value>(profile).is_ok_and(|p| p["defaultAction"].is_string());
            if !valid {
                return bad("o perfil de seccomp não é um JSON com defaultAction".into());
            }
        }
        if let Some(d) = self.devices.iter().find(|d| !d.container.starts_with('/') || d.access.is_empty() || !d.access.chars().all(|c| "rwm".contains(c))) {
            return bad(format!("dispositivo inválido: {}:{}:{} (use /dev/x:/dev/y:rwm)", d.host, d.container, d.access));
        }
        if let Some(ip) = self.dns.iter().find(|ip| ip.parse::<IpAddr>().is_err()) {
            return bad(format!("o servidor de nomes precisa ser um endereço IP: {ip}"));
        }
        if let Some(text) = self.dns_search.iter().chain(&self.dns_options).find(|t| t.contains(char::is_whitespace)) {
            return bad(format!("valor inválido para dns: {text}"));
        }
        if let Some(u) = self.ulimits.iter().find(|u| !ULIMITS.contains(&u.name.as_str())) {
            return bad(format!("o limite {} não existe; use {}", u.name, ULIMITS.join(", ")));
        }
        for name in self.sysctls.keys() {
            let own_ipc = name.starts_with("kernel.shm") || name.starts_with("kernel.msg") || name == "kernel.sem" || name.starts_with("fs.mqueue.");
            let safe = !name.contains("..") && !name.contains('/');
            if !safe || !(own_ipc || name.starts_with("net.")) {
                return bad(format!("o ajuste {name} vale para o computador inteiro e não pode ser só do contêiner"));
            }
            if name.starts_with("net.") && host_network {
                return bad(format!("na rede host o ajuste {name} mudaria o computador inteiro"));
            }
        }
        for (what, mode) in [("pid", &self.pid_mode), ("ipc", &self.ipc_mode)] {
            if let Some(mode) = mode.as_ref().filter(|m| !(matches!(m.as_str(), "" | "host" | "private" | "shareable" | "none") || m.starts_with("container:"))) {
                return bad(format!("--{what} {mode} não existe; use host ou container:<nome>"));
            }
        }
        if self.oom_score_adj.is_some_and(|n| !(-1000..=1000).contains(&n)) {
            return bad("a nota de falta de memória vai de -1000 a 1000".into());
        }
        if self.cpu_shares.is_some_and(|n| n != 0 && !(2..=262_144).contains(&n)) {
            return bad("o peso de CPU vai de 2 a 262144".into());
        }
        if let Some(set) = self.cpuset.as_ref().filter(|s| !s.chars().all(|c| c.is_ascii_digit() || c == ',' || c == '-')) {
            return bad(format!("lista de CPUs inválida: {set} (use algo como 0-3 ou 0,2)"));
        }
        Ok(())
    }

    /// O processo de quem este contêiner divide algo, em `container:<id>`.
    pub fn shares_with(mode: &Option<String>) -> Option<&str> {
        mode.as_deref()?.strip_prefix("container:")
    }
}

impl std::str::FromStr for Device {
    type Err = Error;

    /// `/dev/x`, `/dev/x:/dev/y`, `/dev/x:rwm` ou `/dev/x:/dev/y:rwm`.
    fn from_str(text: &str) -> Result<Device> {
        let parts: Vec<&str> = text.split(':').collect();
        let is_access = |t: &str| !t.is_empty() && t.chars().all(|c| "rwm".contains(c));
        let (host, container, access) = match parts[..] {
            [host] => (host, host, "rwm"),
            [host, access] if is_access(access) => (host, host, access),
            [host, container] => (host, container, "rwm"),
            [host, container, access] => (host, container, access),
            _ => return Err(Error::other(format!("dispositivo inválido: {text}"))),
        };
        if !host.starts_with('/') || !container.starts_with('/') || !is_access(access) {
            return Err(Error::other(format!("dispositivo inválido: {text} (use /dev/x:/dev/y:rwm)")));
        }
        Ok(Device { host: host.into(), container: container.into(), access: access.into() })
    }
}

impl std::str::FromStr for Ulimit {
    type Err = Error;

    /// `nofile=1024` ou `nofile=1024:2048`.
    fn from_str(text: &str) -> Result<Ulimit> {
        let wrong = || Error::other(format!("limite inválido: {text} (use algo como nofile=1024:2048)"));
        let (name, value) = text.split_once('=').ok_or_else(wrong)?;
        let (soft, hard) = value.split_once(':').unwrap_or((value, value));
        let number = |t: &str| if t == "unlimited" { Ok(-1) } else { t.parse::<i64>().map_err(|_| wrong()) };
        let (soft, hard) = (number(soft)?, number(hard)?);
        if hard != -1 && (soft == -1 || soft > hard) || soft < -1 || hard < -1 {
            return Err(wrong());
        }
        Ok(Ulimit { name: name.to_lowercase(), soft, hard })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capability_lists() {
        let caps = |add: &[&str], drop: &[&str]| Extra { cap_add: add.iter().map(|s| s.to_string()).collect(), cap_drop: drop.iter().map(|s| s.to_string()).collect(), ..Default::default() }.caps();
        assert_eq!(caps(&[], &[]).unwrap(), [0, 1, 3, 4, 5, 6, 7, 8, 10, 13, 18, 29, 31]);
        assert_eq!(caps(&["cap_net_admin"], &["ALL"]).unwrap(), [12]);
        assert_eq!(caps(&["ALL"], &["SYS_ADMIN"]).unwrap().len(), 40);
        assert!(!caps(&["ALL"], &["SYS_ADMIN"]).unwrap().contains(&21));
        assert!(caps(&["VOAR"], &[]).is_err());
    }

    #[test]
    fn devices_and_limits() {
        let d = |t: &str| t.parse::<Device>().map(|d| (d.host, d.container, d.access)).ok();
        assert_eq!(d("/dev/a").unwrap(), ("/dev/a".into(), "/dev/a".into(), "rwm".into()));
        assert_eq!(d("/dev/a:r").unwrap().2, "r");
        assert_eq!(d("/dev/a:/dev/b:rw").unwrap(), ("/dev/a".into(), "/dev/b".into(), "rw".into()));
        assert!(d("dev/a").is_none() && d("/dev/a:/dev/b:x").is_none());
        let u: Ulimit = "nofile=10:20".parse().unwrap();
        assert_eq!((u.name.as_str(), u.soft, u.hard), ("nofile", 10, 20));
        assert!("nofile=20:10".parse::<Ulimit>().is_err() && "nofile".parse::<Ulimit>().is_err());
    }

    #[test]
    fn refuses_what_changes_the_whole_computer() {
        let with = |name: &str| Extra { sysctls: [(name.to_string(), "1".to_string())].into(), ..Default::default() };
        assert!(with("net.core.somaxconn").check(false).is_ok() && with("kernel.shmmax").check(true).is_ok());
        assert!(with("net.core.somaxconn").check(true).is_err() && with("kernel.panic").check(false).is_err() && with("net.../x").check(false).is_err());
    }
}
