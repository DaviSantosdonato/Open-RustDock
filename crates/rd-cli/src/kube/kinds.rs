//! Os tipos de objeto que o cluster conhece, e como ele se apresenta ao
//! `kubectl`.

use serde_json::{json, Value};

use super::crd::{self, Custom};

#[derive(Debug)]
pub struct Kind {
    /// Único entre todos: o nome, ou `plural.grupo` nos tipos ensinados.
    pub id: &'static str,
    /// Vazio é o grupo principal.
    pub group: &'static str,
    pub version: &'static str,
    pub kind: &'static str,
    pub plural: &'static str,
    pub short: &'static [&'static str],
    pub namespaced: bool,
    /// Aparece no `kubectl get all`.
    pub in_all: bool,
    /// Um tipo ensinado por um CRD.
    pub custom: Option<&'static Custom>,
}

impl PartialEq for Kind {
    /// Duas versões do mesmo tipo mostram os mesmos objetos.
    fn eq(&self, other: &Kind) -> bool {
        self.id == other.id
    }
}

const fn kind(group: &'static str, kind: &'static str, plural: &'static str, short: &'static [&'static str], namespaced: bool, in_all: bool) -> Kind {
    Kind { id: kind, group, version: "v1", kind, plural, short, namespaced, in_all, custom: None }
}

pub const APPS: &str = "apps";
pub const BATCH: &str = "batch";
const NET: &str = "networking.k8s.io";
const RBAC: &str = "rbac.authorization.k8s.io";

pub static KINDS: [Kind; 31] = [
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
    Kind { version: "v2", ..kind("autoscaling", "HorizontalPodAutoscaler", "horizontalpodautoscalers", &["hpa"], true, true) },
    kind("apiextensions.k8s.io", crd::CRD, "customresourcedefinitions", &["crd", "crds"], false, false),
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

    pub fn scalable(&self) -> bool {
        self.custom.map_or(matches!(self.id, "Deployment" | "ReplicaSet" | "StatefulSet"), |c| c.scale.is_some())
    }

    /// O nome de uma lista destes.
    pub fn list_kind(&self) -> String {
        self.custom.map_or_else(|| format!("{}List", self.kind), |c| c.list.clone())
    }

    /// Um objeto na versão que pediram.
    pub fn seen(&self, mut o: Value) -> Value {
        if self.custom.is_some() && o["kind"] == self.kind {
            o["apiVersion"] = json!(self.api_version());
        }
        o
    }
}

/// Um tipo nosso, pelo nome, como `Pod`.
pub fn of(name: &str) -> &'static Kind {
    KINDS.iter().find(|k| k.kind == name).unwrap_or(&KINDS[0])
}

/// Pelo `id`. O de um tipo ensinado deixa de existir com a definição dele.
pub fn find(id: &str) -> Option<&'static Kind> {
    KINDS.iter().find(|k| k.id == id).or_else(|| crd::all().into_iter().find(|k| k.id == id))
}

/// O tipo de um objeto guardado. Dois grupos podem usar o mesmo nome.
pub fn of_object(o: &Value) -> Option<&'static Kind> {
    let (version, kind) = (o["apiVersion"].as_str()?, o["kind"].as_str()?);
    let group = version.split_once('/').map_or("", |(g, _)| g);
    every().into_iter().find(|k| k.group == group && k.kind == kind)
}

pub fn every() -> Vec<&'static Kind> {
    KINDS.iter().chain(crd::all()).collect()
}

pub fn served(group: &str, version: &str, plural: &str) -> Option<&'static Kind> {
    every().into_iter().find(|k| k.group == group && k.version == version && k.plural == plural)
}

/// O que a pessoa escreveu: `po`, `pod`, `pods`, `Deployment` ou `deploy.apps`.
pub fn spoken(word: &str) -> Option<&'static Kind> {
    let word = word.to_ascii_lowercase();
    if let Some(k) = crd::all().into_iter().find(|k| k.id == word) {
        return Some(k);
    }
    let word = word.split('.').next().unwrap_or_default();
    every().into_iter().find(|k| k.plural == word || k.kind.eq_ignore_ascii_case(word) || k.short.contains(&word))
}

/// Cada grupo, com as versões dele, a melhor primeiro.
fn groups() -> Vec<(&'static str, Vec<&'static str>)> {
    let mut out: Vec<(&str, Vec<&str>)> = Vec::new();
    for k in every() {
        match out.iter_mut().find(|(g, _)| *g == k.group) {
            Some((_, versions)) if versions.contains(&k.version) => {}
            Some((_, versions)) => versions.push(k.version),
            None => out.push((k.group, vec![k.version])),
        }
    }
    out
}

const METRICS: &str = "metrics.k8s.io";

fn group_view(name: &str, versions: &[&str]) -> Value {
    let versions: Vec<Value> = versions.iter().map(|v| json!({"groupVersion": format!("{name}/{v}"), "version": v})).collect();
    json!({"kind": "APIGroup", "apiVersion": "v1", "name": name, "preferredVersion": versions[0], "versions": versions})
}

fn resources(kinds: &mut dyn Iterator<Item = &'static Kind>, group_version: &str) -> Value {
    let mut list = Vec::new();
    for k in kinds {
        let singular = k.custom.map_or_else(|| k.kind.to_ascii_lowercase(), |c| c.singular.clone());
        let categories = match k.custom {
            Some(c) => json!(c.categories),
            None if k.in_all => json!(["all"]),
            None => json!([]),
        };
        list.push(json!({
            "name": k.plural, "singularName": singular, "namespaced": k.namespaced, "kind": k.kind, "shortNames": k.short, "categories": categories,
            "verbs": ["create", "delete", "deletecollection", "get", "list", "patch", "update", "watch"],
        }));
        let mut sub = |name: &str, group: &str, version: &str, kind: &str, verbs: &[&str]| {
            list.push(json!({"name": format!("{}/{name}", k.plural), "singularName": "", "namespaced": k.namespaced, "kind": kind, "group": group, "version": version, "verbs": verbs}));
        };
        if k.custom.is_none_or(|c| c.status) {
            sub("status", k.group, k.version, k.kind, &["get", "patch", "update"]);
        }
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
            let mut all: Vec<Value> = groups().into_iter().filter(|(g, _)| !g.is_empty()).map(|(g, v)| group_view(g, &v)).collect();
            all.push(group_view(METRICS, &["v1beta1"]));
            json!({"kind": "APIGroupList", "apiVersion": "v1", "groups": all})
        }
        ["api", "v1"] => resources(&mut KINDS.iter().filter(|k| k.group.is_empty()), "v1"),
        ["apis", METRICS] => group_view(METRICS, &["v1beta1"]),
        ["apis", METRICS, "v1beta1"] => json!({"kind": "APIResourceList", "apiVersion": "v1", "groupVersion": "metrics.k8s.io/v1beta1", "resources": [
            {"name": "nodes", "singularName": "", "namespaced": false, "kind": "NodeMetrics", "verbs": ["get", "list"]},
            {"name": "pods", "singularName": "", "namespaced": true, "kind": "PodMetrics", "verbs": ["get", "list"]},
        ]}),
        ["apis", group] if !group.is_empty() => groups().iter().find(|(g, _)| g == group).map(|(g, v)| group_view(g, v))?,
        ["apis", group, version] => {
            let mut inside = every().into_iter().filter(|k| !group.is_empty() && k.group == *group && k.version == *version).peekable();
            inside.peek()?;
            resources(&mut inside, &format!("{group}/{version}"))
        }
        _ => return None,
    })
}

/// O `kubectl` só confia a conferência dos campos ao servidor se ele disser,
/// aqui, que confere.
pub fn openapi(path: &[&str]) -> Option<Value> {
    let place = |(g, v): &(&str, &str)| if g.is_empty() { format!("api/{v}") } else { format!("apis/{g}/{v}") };
    let all: Vec<(&str, &str)> = groups().into_iter().flat_map(|(g, v)| v.into_iter().map(move |v| (g, v))).collect();
    if path.is_empty() {
        let paths: serde_json::Map<String, Value> = all.iter().map(|g| (place(g), json!({"serverRelativeURL": format!("/openapi/v3/{}", place(g))}))).collect();
        return Some(json!({"paths": paths}));
    }
    let here = all.into_iter().find(|g| place(g) == path.join("/"))?;
    let inside = || every().into_iter().filter(|k| (k.group, k.version) == here);
    let mut paths = serde_json::Map::new();
    for k in inside() {
        let scope = if k.namespaced { "namespaces/{namespace}/" } else { "" };
        let gvk = json!({"group": k.group, "version": k.version, "kind": k.kind});
        let asks = json!([{"name": "fieldValidation", "in": "query", "schema": {"type": "string", "uniqueItems": true}}, {"name": "dryRun", "in": "query", "schema": {"type": "string", "uniqueItems": true}}]);
        let act = |action: &str| json!({"operationId": format!("{action}{}", k.kind), "parameters": asks, "responses": {"200": {"description": "OK"}}, "x-kubernetes-action": action, "x-kubernetes-group-version-kind": gvk});
        paths.insert(format!("/{}/{scope}{}", place(&here), k.plural), json!({"post": act("post")}));
        paths.insert(format!("/{}/{scope}{}/{{name}}", place(&here), k.plural), json!({"patch": act("patch"), "put": act("put")}));
    }
    Some(json!({"openapi": "3.0.0", "info": {"title": "Kubernetes", "version": super::VERSION}, "paths": paths, "components": {"schemas": super::schema::describe(inside())}}))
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
