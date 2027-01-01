//! Quem pode o quê. Quem tem a chave do cluster pode tudo; um programa de
//! dentro de um pod só o que os papéis (RBAC) da conta dele deixam.

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::api::{fail, same, Failure};
use super::store::{list, name, space, text, uid, Store};
use super::{base64, Cluster};

pub enum Who {
    Owner,
    Account { ns: String, name: String },
}

pub struct Wish<'a> {
    pub verb: &'a str,
    pub group: &'a str,
    /// `pods` ou `pods/log`.
    pub resource: &'a str,
    pub ns: &'a str,
    pub name: &'a str,
}

fn signature(c: &Cluster, account: &Value) -> String {
    let key = &c.config.token;
    hex::encode(Sha256::digest(format!("{key}\0{}\0{}\0{}\0{key}", space(account), name(account), uid(account))))
}

/// A chave de uma conta. Apagar a conta acaba com ela.
pub fn token(c: &Cluster, ns: &str, account: &str) -> Option<String> {
    // Só o gerente sabe assinar.
    if let Some(link) = &c.link {
        return link.token(ns, account);
    }
    let found = c.store.get("ServiceAccount", ns, account)?;
    Some(format!("rd.{}.{}", base64::encode(format!("{ns}/{account}").as_bytes()).trim_end_matches('='), signature(c, &found)))
}

pub fn who(c: &Cluster, given: &str) -> Option<Who> {
    let key = c.config.join.as_ref().map_or(&c.config.token, |j| &j.key);
    if same(given, key) {
        return Some(Who::Owner);
    }
    let (who, _) = given.strip_prefix("rd.")?.split_once('.')?;
    let who = String::from_utf8(base64::decode(who)?).ok()?;
    let (ns, account) = who.split_once('/')?;
    same(given, &token(c, ns, account)?).then(|| Who::Account { ns: ns.into(), name: account.into() })
}

impl Who {
    pub fn title(&self) -> String {
        match self {
            Who::Owner => "open-rustdock".into(),
            Who::Account { ns, name } => format!("system:serviceaccount:{ns}:{name}"),
        }
    }

    fn is(&self, subject: &Value) -> bool {
        let Who::Account { ns, name: account } = self else { return false };
        let wanted = text(subject, "/name");
        match text(subject, "/kind") {
            "ServiceAccount" => wanted == account && text(subject, "/namespace") == ns,
            "User" => wanted == self.title(),
            "Group" => wanted == "system:authenticated" || wanted == "system:serviceaccounts" || wanted.strip_prefix("system:serviceaccounts:") == Some(ns),
            _ => false,
        }
    }

    pub fn may(&self, store: &Store, wish: &Wish) -> bool {
        if matches!(self, Who::Owner) {
            return true;
        }
        let inside = if wish.ns.is_empty() { Vec::new() } else { store.list("RoleBinding", wish.ns) };
        let bindings = store.list("ClusterRoleBinding", "").into_iter().chain(inside);
        bindings.filter(|b| list(b, "/subjects").iter().any(|s| self.is(s))).any(|b| {
            let kind = text(&b, "/roleRef/kind");
            let role = store.get(if kind == "Role" { "Role" } else { "ClusterRole" }, if kind == "Role" { wish.ns } else { "" }, text(&b, "/roleRef/name"));
            role.is_some_and(|r| list(&r, "/rules").iter().any(|rule| fits(rule, wish)))
        })
    }

    /// O pedido, ou o motivo de recusar.
    pub fn check(&self, store: &Store, wish: &Wish) -> Result<(), Failure> {
        let everything = Wish { verb: "*", group: "*", resource: "*", ns: wish.ns, name: "" };
        // Mexer em papéis daria a si mesmo o que não tem: só quem já pode tudo.
        let raises = wish.group == "rbac.authorization.k8s.io" && !matches!(wish.verb, "get" | "list" | "watch") && !self.may(store, &everything);
        if self.may(store, wish) && !raises {
            return Ok(());
        }
        let place = if wish.ns.is_empty() { "at the cluster scope".to_string() } else { format!("in the namespace \"{}\"", wish.ns) };
        let full = if wish.group.is_empty() { wish.resource.to_string() } else { format!("{}.{}", wish.resource, wish.group) };
        Err(fail(403, "Forbidden", format!("{full} \"{}\" is forbidden: User \"{}\" cannot {} resource \"{}\" in API group \"{}\" {place}", wish.name, self.title(), wish.verb, wish.resource, wish.group)))
    }
}

fn fits(rule: &Value, wish: &Wish) -> bool {
    let has = |field: &str, wanted: &str| list(rule, field).iter().any(|v| v == wanted || v == "*");
    let sub = wish.resource.split_once('/').is_some_and(|(_, s)| list(rule, "/resources").iter().any(|v| *v == format!("*/{s}")));
    let names = list(rule, "/resourceNames");
    has("/verbs", wish.verb) && has("/apiGroups", wish.group) && (has("/resources", wish.resource) || sub) && (names.is_empty() || !wish.name.is_empty() && names.iter().any(|n| n == wish.name))
}

/// Os papéis que todo cluster tem.
pub fn usual_roles() -> Vec<Value> {
    let role = |name: &str, rules: Value| json!({"metadata": {"name": name, "labels": {"kubernetes.io/bootstrapping": "rbac-defaults"}}, "rules": rules});
    let core = ["pods", "pods/log", "pods/status", "services", "configmaps", "endpoints", "persistentvolumeclaims", "serviceaccounts", "events"];
    let groups = ["apps", "batch", "networking.k8s.io", "discovery.k8s.io", "coordination.k8s.io", "autoscaling"];
    let every = [&[""][..], &groups[..]].concat();
    let read = ["get", "list", "watch"];
    vec![
        role("cluster-admin", json!([{"apiGroups": ["*"], "resources": ["*"], "verbs": ["*"]}])),
        role("admin", json!([{"apiGroups": every, "resources": ["*"], "verbs": ["*"]}, {"apiGroups": ["rbac.authorization.k8s.io"], "resources": ["roles", "rolebindings"], "verbs": read}])),
        role("edit", json!([{"apiGroups": every, "resources": ["*"], "verbs": ["*"]}])),
        // Sem os segredos: quem só olha não leva as senhas.
        role("view", json!([{"apiGroups": [""], "resources": core, "verbs": read}, {"apiGroups": groups, "resources": ["*"], "verbs": read}])),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules() {
        let rule = json!({"apiGroups": [""], "resources": ["pods", "*/scale"], "verbs": ["get", "list"], "resourceNames": ["a"]});
        let wish = |verb, resource, name| Wish { verb, group: "", resource, ns: "x", name };
        assert!(fits(&rule, &wish("get", "pods", "a")) && fits(&rule, &wish("get", "deployments/scale", "a")));
        assert!(!fits(&rule, &wish("get", "pods", "b")) && !fits(&rule, &wish("list", "pods", "")) && !fits(&rule, &wish("get", "pods/log", "a")));
        let view = &usual_roles()[3];
        assert!(!list(view, "/rules").iter().any(|r| fits(r, &wish("get", "secrets", "s"))));
    }

    #[test]
    fn subjects() {
        let me = Who::Account { ns: "loja".into(), name: "robo".into() };
        assert!(me.is(&json!({"kind": "ServiceAccount", "name": "robo", "namespace": "loja"})) && me.is(&json!({"kind": "Group", "name": "system:serviceaccounts:loja"})));
        assert!(!me.is(&json!({"kind": "ServiceAccount", "name": "robo", "namespace": "outra"})) && !me.is(&json!({"kind": "User", "name": "robo"})));
    }
}
