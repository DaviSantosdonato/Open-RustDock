//! Os tipos de objeto que o cluster conhece, e como ele se apresenta ao
//! `kubectl`.

use serde_json::{json, Value};

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Kind {
    /// Vazio é o grupo principal.
    pub group: &'static str,
    pub version: &'static str,
    pub kind: &'static str,
    pub plural: &'static str,
    pub short: &'static [&'static str],
    pub namespaced: bool,
    /// Aparece no `kubectl get all`.
    pub in_all: bool,
}

const fn kind(group: &'static str, kind: &'static str, plural: &'static str, short: &'static [&'static str], namespaced: bool, in_all: bool) -> Kind {
    Kind { group, version: "v1", kind, plural, short, namespaced, in_all }
}

pub const APPS: &str = "apps";
pub const BATCH: &str = "batch";
const NET: &str = "networking.k8s.io";
const RBAC: &str = "rbac.authorization.k8s.io";

pub static KINDS: [Kind; 29] = [
    kind("", "Pod", "pods", &["po"], true, true),
    kind("", "Service", "services", &["svc"], true, true),
    kind("", "ConfigMap", "configmaps", &["cm"], true, false),
    kind("", "Secret", "secrets", &[], true, false),
    kind("", "Namespace", "namespaces", &["ns"], false, false),
    kind("", "Node", "nodes", &["no"], false, false),
    kind("", "Event", "events", &["ev"], true, false),
    kind("", "Endpoints", "endpoints", &["ep"], true, false),
    kind("", "PersistentVolumeClaim", "persistentvolumeclaims", &["pvc"], true, false),
    kind("", "PersistentVolume", "persistentvolumes", &["pv"], false, false),
    kind("", "ServiceAccount", "serviceaccounts", &["sa"], true, false),
    kind("", "LimitRange", "limitranges", &["limits"], true, false),
    kind("", "ResourceQuota", "resourcequotas", &["quota"], true, false),
    kind(APPS, "Deployment", "deployments", &["deploy"], true, true),
    kind(APPS, "ReplicaSet", "replicasets", &["rs"], true, true),
    kind(APPS, "StatefulSet", "statefulsets", &["sts"], true, true),
    kind(APPS, "DaemonSet", "daemonsets", &["ds"], true, true),
    kind(BATCH, "Job", "jobs", &[], true, true),
    kind(BATCH, "CronJob", "cronjobs", &["cj"], true, true),
    kind(NET, "Ingress", "ingresses", &["ing"], true, false),
    kind(NET, "IngressClass", "ingressclasses", &[], false, false),
    kind(NET, "NetworkPolicy", "networkpolicies", &["netpol"], true, false),
    kind("storage.k8s.io", "StorageClass", "storageclasses", &["sc"], false, false),
    kind("coordination.k8s.io", "Lease", "leases", &[], true, false),
    kind("discovery.k8s.io", "EndpointSlice", "endpointslices", &[], true, false),
    kind(RBAC, "Role", "roles", &[], true, false),
    kind(RBAC, "RoleBinding", "rolebindings", &[], true, false),
    kind(RBAC, "ClusterRole", "clusterroles", &[], false, false),
    kind(RBAC, "ClusterRoleBinding", "clusterrolebindings", &[], false, false),
];

impl Kind {
    pub fn api_version(&self) -> String {
        if self.group.is_empty() { self.version.into() } else { format!("{}/{}", self.group, self.version) }
    }

    /// `pods` ou `deployments.apps`, como o `kubectl` escreve.
    pub fn full_name(&self) -> String {
        if self.group.is_empty() { self.plural.into() } else { format!("{}.{}", self.plural, self.group) }
    }

    fn scalable(&self) -> bool {
        matches!(self.kind, "Deployment" | "ReplicaSet" | "StatefulSet")
    }
}

/// Pelo nome do tipo, como `Pod`.
pub fn of(name: &str) -> &'static Kind {
    KINDS.iter().find(|k| k.kind == name).unwrap_or(&KINDS[0])
}

pub fn served(group: &str, version: &str, plural: &str) -> Option<&'static Kind> {
    KINDS.iter().find(|k| k.group == group && k.version == version && k.plural == plural)
}

/// O que a pessoa escreveu: `po`, `pod`, `pods`, `Deployment` ou `deploy.apps`.
pub fn spoken(word: &str) -> Option<&'static Kind> {
    let word = word.to_ascii_lowercase();
    let word = word.split('.').next().unwrap_or_default();
    KINDS.iter().find(|k| k.plural == word || k.kind.eq_ignore_ascii_case(word) || k.short.contains(&word))
}

fn groups() -> Vec<&'static str> {
    let mut out: Vec<&str> = KINDS.iter().map(|k| k.group).filter(|g| !g.is_empty()).collect();
    out.dedup();
    out
}

const METRICS: &str = "metrics.k8s.io";

fn group_view(name: &str, version: &str) -> Value {
    let version = json!({"groupVersion": format!("{name}/{version}"), "version": version});
    json!({"kind": "APIGroup", "apiVersion": "v1", "name": name, "versions": [version], "preferredVersion": version})
}

fn resources(kinds: &mut dyn Iterator<Item = &'static Kind>, group_version: &str) -> Value {
    let mut list = Vec::new();
    for k in kinds {
        let singular = k.kind.to_ascii_lowercase();
        let categories = if k.in_all { json!(["all"]) } else { json!([]) };
        list.push(json!({
            "name": k.plural, "singularName": singular, "namespaced": k.namespaced, "kind": k.kind, "shortNames": k.short, "categories": categories,
            "verbs": ["create", "delete", "deletecollection", "get", "list", "patch", "update", "watch"],
        }));
        let mut sub = |name: &str, group: &str, version: &str, kind: &str, verbs: &[&str]| {
            list.push(json!({"name": format!("{}/{name}", k.plural), "singularName": "", "namespaced": k.namespaced, "kind": kind, "group": group, "version": version, "verbs": verbs}));
        };
        sub("status", k.group, k.version, k.kind, &["get", "patch", "update"]);
        if k.scalable() {
            sub("scale", "autoscaling", "v1", "Scale", &["get", "patch", "update"]);
        }
        if k.kind == "Pod" {
            sub("log", "", "v1", "Pod", &["get"]);
            sub("exec", "", "v1", "PodExecOptions", &["create", "get"]);
            sub("attach", "", "v1", "PodAttachOptions", &["create", "get"]);
            sub("portforward", "", "v1", "PodPortForwardOptions", &["create", "get"]);
            sub("eviction", "policy", "v1", "Eviction", &["create"]);
        }
    }
    json!({"kind": "APIResourceList", "apiVersion": "v1", "groupVersion": group_version, "resources": list})
}

/// O que o cluster sabe fazer, para quem pergunta antes de pedir.
pub fn discover(path: &[&str]) -> Option<Value> {
    Some(match path {
        ["api"] => json!({"kind": "APIVersions", "versions": ["v1"], "serverAddressByClientCIDRs": []}),
        ["apis"] => {
            let mut all: Vec<Value> = groups().into_iter().map(|g| group_view(g, "v1")).collect();
            all.push(group_view(METRICS, "v1beta1"));
            json!({"kind": "APIGroupList", "apiVersion": "v1", "groups": all})
        }
        ["api", "v1"] => resources(&mut KINDS.iter().filter(|k| k.group.is_empty()), "v1"),
        ["apis", METRICS] => group_view(METRICS, "v1beta1"),
        ["apis", METRICS, "v1beta1"] => json!({"kind": "APIResourceList", "apiVersion": "v1", "groupVersion": "metrics.k8s.io/v1beta1", "resources": [
            {"name": "nodes", "singularName": "", "namespaced": false, "kind": "NodeMetrics", "verbs": ["get", "list"]},
            {"name": "pods", "singularName": "", "namespaced": true, "kind": "PodMetrics", "verbs": ["get", "list"]},
        ]}),
        ["apis", group] if groups().contains(group) => group_view(group, "v1"),
        ["apis", group, "v1"] if groups().contains(group) => {
            let group = *group;
            resources(&mut KINDS.iter().filter(move |k| k.group == group), &format!("{group}/v1"))
        }
        _ => return None,
    })
}

/// O `kubectl` só confia a conferência dos campos ao servidor se ele disser,
/// aqui, que confere.
pub fn openapi(path: &[&str]) -> Option<Value> {
    let place = |g: &str| if g.is_empty() { "api/v1".to_string() } else { format!("apis/{g}/v1") };
    let all: Vec<&str> = std::iter::once("").chain(groups()).collect();
    if path.is_empty() {
        let paths: serde_json::Map<String, Value> = all.iter().map(|g| (place(g), json!({"serverRelativeURL": format!("/openapi/v3/{}", place(g))}))).collect();
        return Some(json!({"paths": paths}));
    }
    let group = all.into_iter().find(|g| place(g) == path.join("/"))?;
    let mut paths = serde_json::Map::new();
    for k in KINDS.iter().filter(|k| k.group == group) {
        let scope = if k.namespaced { "namespaces/{namespace}/" } else { "" };
        let gvk = json!({"group": k.group, "version": k.version, "kind": k.kind});
        let asks = json!([{"name": "fieldValidation", "in": "query", "schema": {"type": "string", "uniqueItems": true}}, {"name": "dryRun", "in": "query", "schema": {"type": "string", "uniqueItems": true}}]);
        let act = |action: &str| json!({"operationId": format!("{action}{}", k.kind), "parameters": asks, "responses": {"200": {"description": "OK"}}, "x-kubernetes-action": action, "x-kubernetes-group-version-kind": gvk});
        paths.insert(format!("/{}/{scope}{}", place(group), k.plural), json!({"post": act("post")}));
        paths.insert(format!("/{}/{scope}{}/{{name}}", place(group), k.plural), json!({"patch": act("patch"), "put": act("put")}));
    }
    Some(json!({"openapi": "3.0.0", "info": {"title": "Kubernetes", "version": super::VERSION}, "paths": paths, "components": {"schemas": super::schema::describe(KINDS.iter().filter(|k| k.group == group))}}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_way_to_say_it() {
        assert!(["po", "pod", "pods", "Pod"].iter().all(|w| spoken(w) == Some(of("Pod"))));
        assert_eq!((spoken("deploy.apps"), spoken("nada")), (Some(of("Deployment")), None));
        assert_eq!(served("apps", "v1", "deployments"), Some(of("Deployment")));
        assert!(discover(&["apis", "apps", "v1"]).unwrap()["resources"].as_array().unwrap().iter().any(|r| r["name"] == "deployments/scale"));
        assert!(openapi(&["api", "v1"]).unwrap()["paths"]["/api/v1/namespaces/{namespace}/pods/{name}"]["patch"].is_object());
    }
}
