//! Quem o programa é dentro do contêiner: usuário, grupos e poderes.

use std::collections::BTreeMap;
use std::fs;
use std::io;

use super::seccomp;
use super::sys::{check, invalid, Doing};
use crate::container::Ulimit;
use crate::runtime::Guard;

#[derive(Debug, PartialEq)]
pub struct User {
    pub uid: u32,
    pub gid: u32,
    pub groups: Vec<u32>,
    pub name: Option<String>,
    pub home: String,
}

/// Entende `usuario`, `uid`, `usuario:grupo` e `uid:gid` com os arquivos da
/// própria imagem.
pub fn find_user(spec: &str) -> io::Result<User> {
    let read = |path| fs::read_to_string(path).unwrap_or_default();
    resolve(spec, &read("/etc/passwd"), &read("/etc/group"))
}

fn resolve(spec: &str, passwd: &str, group: &str) -> io::Result<User> {
    let (user, wanted_group) = match spec.trim().split_once(':') {
        Some((u, g)) => (u, Some(g).filter(|g| !g.is_empty())),
        None => (spec.trim(), None),
    };
    let user = if user.is_empty() { "0" } else { user };
    let rows = |text: &str| -> Vec<Vec<String>> { text.lines().map(|l| l.split(':').map(str::to_string).collect()).collect() };
    let number = |row: &[String], i: usize| row.get(i).and_then(|v| v.parse::<u32>().ok());

    let accounts = rows(passwd);
    let account = accounts.iter().find(|r| r[0] == user || r.get(2).is_some_and(|uid| uid == user));
    let uid = account
        .and_then(|r| number(r, 2))
        .or_else(|| user.parse().ok())
        .ok_or_else(|| invalid(format!("a imagem não tem o usuário {user}")))?;

    let teams = rows(group);
    let gid = match wanted_group {
        Some(g) => teams
            .iter()
            .find(|r| r[0] == g)
            .and_then(|r| number(r, 2))
            .or_else(|| g.parse().ok())
            .ok_or_else(|| invalid(format!("a imagem não tem o grupo {g}")))?,
        None => account.and_then(|r| number(r, 3)).unwrap_or(0),
    };
    let name = account.map(|r| r[0].clone());
    let mut groups = vec![gid];
    for row in &teams {
        let member = name.as_ref().is_some_and(|n| row.get(3).is_some_and(|list| list.split(',').any(|m| m == n)));
        if let Some(id) = number(row, 2).filter(|id| member && !groups.contains(id)) {
            groups.push(id);
        }
    }
    let home = account.and_then(|r| r.get(5)).filter(|h| !h.is_empty()).cloned();
    Ok(User { uid, gid, groups, name, home: home.unwrap_or_else(|| "/".into()) })
}

impl User {
    /// Preenche o que os programas esperam, sem passar por cima da imagem.
    pub fn complete_env(&self, mut env: BTreeMap<String, String>) -> BTreeMap<String, String> {
        env.entry("HOME".into()).or_insert_with(|| self.home.clone());
        if let Some(name) = &self.name {
            env.entry("USER".into()).or_insert_with(|| name.clone());
        }
        env
    }

    /// Mais grupos, pelo nome ou pelo número.
    pub fn join_groups(&mut self, names: &[String]) -> io::Result<()> {
        let table = fs::read_to_string("/etc/group").unwrap_or_default();
        for name in names {
            let known = table.lines().find_map(|l| l.strip_prefix(name.as_str())?.strip_prefix(':')?.split(':').nth(1)?.parse().ok());
            let id = known.or_else(|| name.parse().ok()).ok_or_else(|| invalid(format!("a imagem não tem o grupo {name}")))?;
            if !self.groups.contains(&id) {
                self.groups.push(id);
            }
        }
        Ok(())
    }

    /// Vira este usuário. Não tem volta: os poderes extras saem de vez.
    pub fn become_it(&self, guard: &Guard) -> io::Result<()> {
        guard.ulimits.iter().try_for_each(limit)?;
        let filter = || seccomp::apply(guard.seccomp.as_deref(), &guard.caps);
        if !guard.no_new_privileges {
            // Ligar o filtro pede um poder que vai embora logo abaixo.
            filter()?;
        }
        drop_capabilities(&guard.caps).doing("reduzir os poderes de root")?;
        // Sem root, o kernel não deixa mudar os grupos e só existe um usuário.
        if fs::read_to_string("/proc/self/setgroups").is_ok_and(|s| s.trim() == "allow") {
            check(unsafe { libc::setgroups(self.groups.len(), self.groups.as_ptr()) }).doing("trocar os grupos")?;
        }
        check(unsafe { libc::setgid(self.gid) }).doing(format_args!("trocar para o grupo {}", self.gid))?;
        check(unsafe { libc::setuid(self.uid) }).doing(format_args!("trocar para o usuário {}", self.uid))?;
        if guard.no_new_privileges {
            check(unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) })?;
            filter()?;
        }
        Ok(())
    }
}

fn limit(u: &Ulimit) -> io::Result<()> {
    let kind = match u.name.as_str() {
        "core" => libc::RLIMIT_CORE,
        "cpu" => libc::RLIMIT_CPU,
        "data" => libc::RLIMIT_DATA,
        "fsize" => libc::RLIMIT_FSIZE,
        "locks" => libc::RLIMIT_LOCKS,
        "memlock" => libc::RLIMIT_MEMLOCK,
        "msgqueue" => libc::RLIMIT_MSGQUEUE,
        "nice" => libc::RLIMIT_NICE,
        "nofile" => libc::RLIMIT_NOFILE,
        "nproc" => libc::RLIMIT_NPROC,
        "rss" => libc::RLIMIT_RSS,
        "rtprio" => libc::RLIMIT_RTPRIO,
        "rttime" => libc::RLIMIT_RTTIME,
        "sigpending" => libc::RLIMIT_SIGPENDING,
        "stack" => libc::RLIMIT_STACK,
        other => return Err(invalid(format!("o limite {other} não existe"))),
    };
    // -1 vira o maior número, que é o "sem limite" do kernel.
    let value = libc::rlimit { rlim_cur: u.soft as libc::rlim_t, rlim_max: u.hard as libc::rlim_t };
    check(unsafe { libc::setrlimit(kind, &value) }).map(drop).doing(format_args!("aplicar o limite {}", u.name))
}

fn drop_capabilities(kept: &[u32]) -> io::Result<()> {
    for cap in (0..64).filter(|c| !kept.contains(c)) {
        match check(unsafe { libc::prctl(libc::PR_CAPBSET_DROP, cap as libc::c_ulong, 0, 0, 0) }) {
            // Passou do último poder que este kernel conhece.
            Err(e) if e.raw_os_error() == Some(libc::EINVAL) => break,
            other => other?,
        };
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PASSWD: &str = "root:x:0:0:root:/root:/bin/sh\nweb:x:101:102:web:/var/web:/bin/false\n";
    const GROUP: &str = "root:x:0:\nweb:x:102:\nlogs:x:4:web,root\n";

    #[test]
    fn users_by_name_number_and_group() {
        let get = |s| resolve(s, PASSWD, GROUP).unwrap();
        assert_eq!(get("").uid, 0);
        assert_eq!(get("").home, "/root");
        let web = User { uid: 101, gid: 102, groups: vec![102, 4], name: Some("web".into()), home: "/var/web".into() };
        assert_eq!(get("web"), web);
        assert_eq!(get("101"), web);
        assert_eq!(get("web:logs").gid, 4);
        assert_eq!(get("5000"), User { uid: 5000, gid: 0, groups: vec![0], name: None, home: "/".into() });
        assert_eq!(get("5000:6000").gid, 6000);
        assert!(resolve("ninguem", PASSWD, GROUP).is_err());
        assert!(resolve("web:nada", PASSWD, GROUP).is_err());
    }
}
