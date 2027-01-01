//! O que cada papel pode. Quem está neste computador e o administrador fazem
//! tudo; para os outros, o que não está escrito aqui é negado.

use std::collections::BTreeMap;

use anyhow::{bail, Result};
use rd_engine::container::{ContainerConfig, CreateOptions, Extra, MountSpec};
use rd_engine::Engine;
use serde_json::{json, Value};

use super::http::{Conn, Request};
use super::{exec, name, wrong, Api};
use crate::team::{Role, Who};

/// Os rótulos que o próprio motor entende.
const OURS: &str = "openworld.rustdock.";

/// O da equipe só diz de quem é: quem o escreve é o motor.
fn is_ours(label: &str) -> bool {
    label.starts_with(OURS) && label != rd_engine::TEAM
}

fn no(text: impl Into<String>) -> anyhow::Error {
    wrong(403, text)
}

fn only_admin(what: &str) -> anyhow::Error {
    no(format!("só um administrador pode usar {what}"))
}

/// Por que isto alcança o computador, e não só o contêiner.
fn reaches(mounts: &[MountSpec], networks: &[&str], extra: &Extra, labels: &BTreeMap<String, String>) -> Option<&'static str> {
    let joins = |mode: &Option<String>| mode.as_deref().is_some_and(|m| m != "none");
    let all = [
        (mounts.iter().any(|m| !matches!(m.kind.as_str(), "volume" | "tmpfs")), "pastas e arquivos do computador"),
        (extra.privileged, "--privileged"),
        (!extra.cap_add.is_empty(), "--cap-add"),
        (!extra.devices.is_empty(), "--device"),
        (extra.seccomp.is_some(), "--security-opt seccomp"),
        (!extra.sysctls.is_empty(), "--sysctl"),
        (networks.iter().any(|n| *n == "host" || n.starts_with("container:")), "a rede do computador ou a de outro contêiner"),
        (joins(&extra.pid_mode), "--pid"),
        (joins(&extra.ipc_mode), "--ipc"),
        (extra.oom_score_adj.is_some_and(|n| n < 0), "--oom-score-adj negativo"),
        (labels.keys().any(|l| is_ours(l)), "rótulos do próprio motor"),
    ];
    all.into_iter().find(|(yes, _)| *yes).map(|(_, what)| what)
}

/// Um contêiner que alcança o computador: entrar nele é sair do papel.
pub fn is_strong(c: &ContainerConfig) -> bool {
    let networks: Vec<&str> = std::iter::once(&c.network).chain(&c.extra_networks).map(String::as_str).collect();
    reaches(&c.mounts, &networks, &c.extra, &c.labels).is_some()
}

pub fn is_free(who: &Who) -> bool {
    who.role == Role::Administrador
}

/// Um volume do cluster ou de um contêiner forte leva até eles.
fn volume(engine: &Engine, volume: &str) -> Result<()> {
    let claimed = engine.get_volume(volume).is_ok_and(|v| v.labels.keys().any(|l| is_ours(l)));
    let uses = |c: &ContainerConfig| c.mounts.iter().any(|m| m.kind == "volume" && m.source == volume);
    if claimed || engine.every_container(true)?.iter().any(|c| uses(&c.config) && is_strong(&c.config)) {
        bail!(only_admin(&format!("o volume {volume}, que é de um contêiner com poderes sobre o computador")));
    }
    Ok(())
}

fn network(engine: &Engine, key: &str) -> Result<String> {
    let net = engine.get_network(key)?;
    if net.name == "host" || net.labels.keys().any(|l| is_ours(l)) {
        return Err(only_admin(&format!("a rede {}", net.name)));
    }
    Ok(net.name)
}

pub fn labels(who: &Who, labels: &Value) -> Result<()> {
    if !is_free(who) && labels.as_object().is_some_and(|l| l.keys().any(|k| k.starts_with(OURS))) {
        return Err(only_admin("rótulos do próprio motor"));
    }
    Ok(())
}

/// O nome vira o ID inteiro: entre conferir e fazer, o nome podia trocar de dono.
pub fn touch(engine: &Engine, who: &Who, key: &str) -> Result<String> {
    let found = engine.get_container(name(key))?.config;
    if !is_free(who) && is_strong(&found) {
        return Err(no(format!("o contêiner {} tem poderes sobre o computador; só um administrador pode fazer isso nele", found.name)));
    }
    Ok(found.id)
}

/// O contêiner pronto para ser criado, com tudo já traduzido.
pub fn creation(engine: &Engine, who: &Who, o: &CreateOptions) -> Result<()> {
    if is_free(who) {
        return Ok(());
    }
    let networks: Vec<&str> = o.network.iter().chain(&o.extra_networks).map(String::as_str).collect();
    let mut labels = o.image_config.config.labels.clone().unwrap_or_default().into_iter().collect::<BTreeMap<_, _>>();
    labels.extend(o.labels.clone());
    if let Some(what) = reaches(&o.mounts, &networks, &o.extra, &labels) {
        return Err(only_admin(what));
    }
    networks.iter().filter(|n| **n != "none").try_for_each(|n| network(engine, n).map(drop))?;
    o.mounts.iter().filter(|m| m.kind == "volume").try_for_each(|m| volume(engine, &m.source))
}

/// Confere o pedido antes de ele ser atendido.
pub fn check(api: &Api, r: &mut Request, c: &Conn) -> Result<()> {
    if is_free(&c.who) {
        return Ok(());
    }
    let path = r.path.clone();
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    let method = r.method.as_str();
    let looks = match (method, parts.as_slice()) {
        ("GET" | "HEAD", ["_ping"]) => true,
        ("GET", ["version" | "info" | "metrics" | "events" | "plugins" | "networks" | "volumes" | "secrets"]) => true,
        ("GET", ["system", "df"] | ["networks" | "volumes" | "secrets", _] | ["containers", "json"] | ["exec" | "plugins", _, "json"]) => true,
        ("GET", ["containers", _, "json" | "logs" | "stats" | "top" | "changes"]) | ("POST", ["containers", _, "wait"]) => true,
        ("GET", ["images", "json" | "search"] | ["images", _, .., "json" | "history"]) => true,
        _ => false,
    };
    if looks {
        return Ok(());
    }
    if c.who.role == Role::Leitor {
        return Err(no("o seu papel é leitor: dá para ver, mas não para mudar. Fale com um administrador"));
    }
    let e = &api.engine_for(&c.who)?;
    match (method, parts.as_slice()) {
        ("POST", ["auth"] | ["commit"] | ["build"] | ["build", "prune"] | ["session"] | ["grpc"]) => {
            if parts[0] == "commit" {
                let id = touch(e, &c.who, r.q("container"))?;
                r.set("container", id);
            }
        }
        ("POST", ["containers", "create" | "prune"]) => {}
        ("POST", ["containers", id, "start" | "stop" | "restart"]) => {
            let id = e.get_container(name(id))?.config.id;
            r.path = format!("/containers/{id}/{}", parts[2]);
        }
        ("DELETE", ["containers", id]) => r.path = format!("/containers/{}", touch(e, &c.who, id)?),
        ("POST", ["containers", id, "kill" | "pause" | "unpause" | "rename" | "update" | "resize" | "exec" | "attach"]) | ("GET", ["containers", id, "export"]) | ("GET" | "HEAD" | "PUT", ["containers", id, "archive"]) => {
            r.path = format!("/containers/{}/{}", touch(e, &c.who, id)?, parts[2]);
        }
        ("POST", ["exec", id, "start" | "resize"]) => {
            let (container, privileged) = exec::about(api, id)?;
            touch(e, &c.who, &container)?;
            if privileged {
                return Err(only_admin("--privileged"));
            }
        }
        ("POST", ["images", "create" | "load" | "prune"] | ["images", _, .., "tag" | "push"]) | ("DELETE", ["images", _, ..]) | ("GET", ["images", "get"] | ["images", _, .., "get"]) => {}
        ("POST", ["networks" | "volumes", "create" | "prune"]) => {}
        ("POST", ["networks", id, "connect" | "disconnect"]) => r.path = format!("/networks/{}/{}", network(e, id)?, parts[2]),
        ("DELETE", ["networks", id]) => r.path = format!("/networks/{}", network(e, id)?),
        ("POST", ["secrets", "create"]) | ("DELETE", ["secrets", _]) => {}
        ("DELETE", ["volumes", id]) => volume(e, id)?,
        _ => return Err(no(format!("o papel operador não pode pedir {method} /{}", parts.join("/")))),
    }
    Ok(())
}

/// Troca os valores das variáveis, que costumam ser senhas.
fn hide(list: &mut Value) {
    for item in list.as_array_mut().into_iter().flatten() {
        let name = item.as_str().unwrap_or_default().split('=').next().unwrap_or_default().to_string();
        *item = json!(format!("{name}=***"));
    }
}

pub fn hide_container(who: &Who, c: &ContainerConfig, view: &mut Value) {
    if who.role == Role::Leitor || !is_free(who) && is_strong(c) {
        hide(&mut view["Config"]["Env"]);
    }
}

/// Uma imagem feita de um contêiner leva as variáveis dele.
pub fn hide_image(who: &Who, view: &mut Value) {
    if who.role == Role::Leitor {
        hide(&mut view["Config"]["Env"]);
        hide(&mut view["Env"]);
        for step in view["History"].as_array_mut().into_iter().flatten() {
            let shown = step["created_by"].as_str().map(|t| hide_step(who, t));
            step["created_by"] = json!(shown);
        }
    }
}

pub fn hide_step(who: &Who, text: &str) -> String {
    match ["ENV ", "ARG "].iter().find_map(|w| text.find(w)) {
        Some(at) if who.role == Role::Leitor => format!("{}***", &text[..at + 4]),
        _ => text.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reason(mounts: &[(&str, &str)], networks: &[&str], change: impl FnOnce(&mut Extra), label: &str) -> Option<&'static str> {
        let mounts: Vec<MountSpec> = mounts.iter().map(|(kind, source)| MountSpec { kind: kind.to_string(), source: source.to_string(), target: "/x".into(), read_only: false }).collect();
        let mut extra = Extra::default();
        change(&mut extra);
        reaches(&mounts, networks, &extra, &BTreeMap::from([(label.to_string(), String::new())]))
    }

    #[test]
    fn knows_what_reaches_the_computer() {
        assert_eq!(reason(&[("volume", "v"), ("tmpfs", "")], &["bridge", "loja"], |e| e.no_new_privileges = true, "cor"), None);
        assert!(reason(&[("bind", "/")], &[], |_| {}, "").is_some());
        for net in ["host", "container:x"] {
            assert!(reason(&[], &["loja", net], |_| {}, "").is_some());
        }
        assert!(reason(&[], &[], |e| e.pid_mode = Some("host".into()), "").is_some());
        assert!(reason(&[], &[], |e| e.cap_add = vec!["SYS_ADMIN".into()], "").is_some());
        assert!(reason(&[], &[], |e| e.seccomp = Some("unconfined".into()), "").is_some());
        assert!(reason(&[], &[], |_| {}, "openworld.rustdock.kube").is_some());
    }

    #[test]
    fn hides_values() {
        let who = Who { name: "ana".into(), role: Role::Leitor, team: String::new(), from: String::new() };
        let mut v = json!({"Config": {"Env": ["SENHA=a=b", "X"]}, "Env": null, "History": [{"created_by": "/bin/sh #(nop) ENV SENHA=a"}]});
        hide_image(&who, &mut v);
        assert!(!v.to_string().contains("=a"), "{v}");
        assert_eq!(v["Config"]["Env"][0], "SENHA=***");
    }
}
