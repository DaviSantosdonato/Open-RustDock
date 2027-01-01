//! A API do Kubernetes: ler, criar, mudar, apagar e acompanhar objetos.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::kinds::{self, Kind};
use super::store::{leaving, name, number, space, text, uid, Store};
use super::rbac::{self, Who, Wish};
use super::{admit, crd, patch, schema, selector, streams, tables, Cluster};
use crate::serve::http::{gone, Conn, Request};

/// Um erro no formato que o `kubectl` mostra.
pub struct Failure {
    code: u16,
    reason: &'static str,
    message: String,
}

impl Failure {
    pub fn code(&self) -> u16 {
        self.code
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

pub type Answer<T> = std::result::Result<T, Failure>;

pub fn fail(code: u16, reason: &'static str, message: impl Into<String>) -> Failure {
    Failure { code, reason, message: message.into() }
}

fn missing(kind: &Kind, name: &str) -> Failure {
    fail(404, "NotFound", format!("{} \"{name}\" not found", kind.full_name()))
}

fn invalid(kind: &Kind, name: &str, why: &str) -> Failure {
    fail(422, "Invalid", format!("{} \"{name}\" is invalid: {why}", kind.kind))
}

impl From<anyhow::Error> for Failure {
    fn from(e: anyhow::Error) -> Failure {
        fail(500, "InternalError", crate::output::explain(&e))
    }
}

impl From<std::io::Error> for Failure {
    fn from(e: std::io::Error) -> Failure {
        fail(500, "InternalError", e.to_string())
    }
}

fn status(f: &Failure) -> Value {
    json!({"kind": "Status", "apiVersion": "v1", "metadata": {}, "status": "Failure", "message": f.message, "reason": f.reason, "code": f.code})
}

/// Compara sem dizer, pelo tempo, quantas letras acertaram.
pub fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |d, (a, b)| d | (a ^ b)) == 0
}

pub fn answer(cluster: &Cluster, r: &Request, c: &mut Conn) -> std::io::Result<()> {
    let result = match rbac::who(cluster, r.header("authorization").strip_prefix("Bearer ").unwrap_or("")) {
        Some(who) => route(cluster, &who, r, c),
        None => Err(fail(401, "Unauthorized", "Unauthorized")),
    };
    match result {
        Err(e) if c.started => Err(std::io::Error::other(e.message)),
        Err(e) => c.json(e.code, &status(&e)),
        Ok(()) => Ok(()),
    }
}

/// O alvo de um pedido: `/api/v1/namespaces/x/pods/y/log`.
struct Place<'a> {
    kind: &'static Kind,
    ns: &'a str,
    name: &'a str,
    sub: &'a str,
}

fn place<'a>(group: &str, version: &str, rest: &[&'a str]) -> Option<Place<'a>> {
    let (ns, rest) = match rest {
        ["namespaces", ns, plural, more @ ..] if !matches!(*plural, "status" | "finalize") => (*ns, [&[*plural], more].concat()),
        _ => ("", rest.to_vec()),
    };
    let kind = kinds::served(group, version, rest.first()?)?;
    if rest.len() > 3 || !ns.is_empty() && !kind.namespaced {
        return None;
    }
    Some(Place { kind, ns, name: rest.get(1).copied().unwrap_or(""), sub: rest.get(2).copied().unwrap_or("") })
}

fn route(cluster: &Cluster, who: &Who, r: &Request, c: &mut Conn) -> Answer<()> {
    let parts: Vec<&str> = r.path.split('/').filter(|p| !p.is_empty()).collect();
    match parts.as_slice() {
        // Aqui só se vê o que roda aqui; o resto é com o gerente.
        ["api", "v1", "namespaces", _, "pods", _, "log" | "exec" | "attach" | "portforward"] => {}
        _ if cluster.link.is_some() => return Err(fail(403, "Forbidden", "este servidor entrou no cluster de outro; fale com o gerente")),
        ["healthz" | "livez" | "readyz", ..] => return Ok(c.text("ok", &[])?),
        ["version"] => return Ok(c.json(200, &super::version())?),
        ["openapi", "v3", rest @ ..] => {
            let doc = kinds::openapi(rest).ok_or_else(|| fail(404, "NotFound", "the server could not find the requested resource"))?;
            return Ok(c.json(200, &doc)?);
        }
        ["apis", "authorization.k8s.io", "v1", "selfsubjectaccessreviews"] => return may_i(cluster, who, r, c),
        ["apis", "metrics.k8s.io", "v1beta1", rest @ ..] if !rest.is_empty() => {
            let (ns, resource) = if let ["namespaces", ns, what, ..] = rest { (*ns, *what) } else { ("", rest[0]) };
            who.check(&cluster.store, &Wish { verb: "get", group: "metrics.k8s.io", resource, ns, name: "" })?;
            return Ok(c.json(200, &super::metrics::answer(cluster, rest, r)?)?);
        }
        _ => {}
    }
    if let (["rustdock", "invite"], "POST") = (parts.as_slice(), r.method.as_str()) {
        let nodes = cluster.nodes.as_ref().filter(|_| matches!(who, Who::Owner)).ok_or_else(|| fail(403, "Forbidden", "só quem cuida do cluster convida servidores"))?;
        let asked = body(r, c)?;
        let (hours, manager) = (asked["hours"].as_i64().unwrap_or(24), asked["manager"] == true);
        if manager && cluster.throne.is_none() {
            return Err(fail(409, "Conflict", "este cluster ainda não está pronto para mais de um gerente"));
        }
        return Ok(c.json(201, &json!({"code": format!("{}.{}", nodes.invite(hours, manager)?, crate::team::print(cluster.authority.trim().as_bytes()))}))?);
    }
    if let (["rustdock", "managers"], "GET", Who::Owner) = (parts.as_slice(), r.method.as_str(), who) {
        return Ok(c.json(200, &cluster.throne.as_ref().map_or(json!([]), |t| t.view()))?);
    }
    if let Some(found) = kinds::discover(&parts) {
        return Ok(c.json(200, &found)?);
    }
    let place = match parts.as_slice() {
        ["api", version, rest @ ..] => place("", version, rest),
        ["apis", group, version, rest @ ..] => place(group, version, rest),
        _ => None,
    };
    let p = place.ok_or_else(|| fail(404, "NotFound", "the server could not find the requested resource"))?;
    let lacks = match p.sub {
        "scale" => !p.kind.scalable(),
        "status" => p.kind.custom.is_some_and(|c| !c.status),
        "" => false,
        _ => p.kind.custom.is_some(),
    };
    if lacks {
        return Err(fail(404, "NotFound", "the server could not find the requested resource"));
    }
    let live = matches!(p.sub, "exec" | "attach" | "portforward");
    let verb = match (r.method.as_str(), p.name.is_empty()) {
        _ if live => "create",
        ("GET", _) if r.yes("watch") => "watch",
        ("GET", true) => "list",
        ("GET", false) => "get",
        ("POST", _) => "create",
        ("PUT", _) => "update",
        ("DELETE", true) => "deletecollection",
        ("DELETE", false) => "delete",
        _ => "patch",
    };
    let resource = if p.sub.is_empty() { p.kind.plural.to_string() } else { format!("{}/{}", p.kind.plural, p.sub) };
    who.check(&cluster.store, &Wish { verb, group: p.kind.group, resource: &resource, ns: p.ns, name: p.name })?;
    if p.kind.id == "ServiceAccount" && p.sub == "token" {
        let token = rbac::token(cluster, p.ns, p.name).ok_or_else(|| missing(p.kind, p.name))?;
        let far = (chrono::Utc::now() + chrono::Duration::days(3650)).format("%Y-%m-%dT%H:%M:%SZ").to_string();
        return Ok(c.json(201, &json!({"kind": "TokenRequest", "apiVersion": "authentication.k8s.io/v1", "metadata": {"name": p.name, "namespace": p.ns}, "spec": {"audiences": [], "expirationSeconds": 315_360_000}, "status": {"token": token, "expirationTimestamp": far}}))?);
    }
    if p.kind.id == "Pod" && matches!(p.sub, "log" | "exec" | "attach" | "portforward") {
        let pod = cluster.store.get("Pod", p.ns, p.name).ok_or_else(|| missing(p.kind, p.name))?;
        return match text(&pod, "/spec/nodeName") {
            node if node == cluster.name || node.is_empty() => streams::serve(cluster, &pod, p.sub, r, c),
            node => match &cluster.nodes {
                Some(nodes) => nodes.pass(cluster, node, r, c),
                None => Err(fail(503, "ServiceUnavailable", format!("o servidor {node} não faz mais parte deste cluster"))),
            },
        };
    }
    match (r.method.as_str(), p.name.is_empty()) {
        ("GET", true) => list(cluster, &p, r, c),
        ("GET", false) if r.yes("watch") => watch(cluster, &p, r, c),
        ("GET", false) => {
            let object = cluster.store.get(p.kind.id, p.ns, p.name).ok_or_else(|| missing(p.kind, p.name))?;
            let object = if p.sub == "scale" { scale_view(p.kind, &object) } else { object };
            show(cluster, p.kind, r, c, 200, object)
        }
        ("POST", _) => create(cluster, &p, r, c),
        ("PUT" | "PATCH", false) => change(cluster, &p, r, c),
        ("DELETE", _) => delete(cluster, &p, r, c),
        _ => Err(fail(405, "MethodNotAllowed", "the server does not allow this method on the requested resource")),
    }
}

/// `kubectl auth can-i`.
fn may_i(cluster: &Cluster, who: &Who, r: &Request, c: &mut Conn) -> Answer<()> {
    let mut review = body(r, c)?;
    let ask = &review["spec"]["resourceAttributes"];
    let sub = text(ask, "/subresource");
    let resource = if sub.is_empty() { text(ask, "/resource").to_string() } else { format!("{}/{sub}", text(ask, "/resource")) };
    let wish = Wish { verb: text(ask, "/verb"), group: text(ask, "/group"), resource: &resource, ns: text(ask, "/namespace"), name: text(ask, "/name") };
    let allowed = who.check(&cluster.store, &wish).is_ok();
    review["status"] = json!({"allowed": allowed});
    Ok(c.json(201, &review)?)
}

/// O cliente quer uma tabela pronta para a tela?
fn wants_table(r: &Request) -> bool {
    r.header("accept").contains("as=Table")
}

fn show(cluster: &Cluster, kind: &Kind, r: &Request, c: &mut Conn, code: u16, object: Value) -> Answer<()> {
    let object = kind.seen(object);
    let view = if wants_table(r) && r.method == "GET" { tables::table(kind, &[object], r.q("includeObject"), &cluster.store.version().to_string()) } else { object };
    Ok(c.json(code, &view)?)
}

fn wanted(p: &Place, r: &Request, o: &Value) -> bool {
    (p.name.is_empty() || name(o) == p.name) && selector::labels_match(r.q("labelSelector"), &o["metadata"]["labels"]) && selector::fields_match(r.q("fieldSelector"), o)
}

fn list(cluster: &Cluster, p: &Place, r: &Request, c: &mut Conn) -> Answer<()> {
    if r.yes("watch") {
        return watch(cluster, p, r, c);
    }
    let (mut found, version) = cluster.store.snapshot(p.kind.id, p.ns);
    found.retain(|o| wanted(p, r, o));
    let version = version.to_string();
    let view = if wants_table(r) {
        tables::table(p.kind, &found, r.q("includeObject"), &version)
    } else {
        let found: Vec<Value> = found.into_iter().map(|o| p.kind.seen(o)).collect();
        json!({"kind": p.kind.list_kind(), "apiVersion": p.kind.api_version(), "metadata": {"resourceVersion": version}, "items": found})
    };
    Ok(c.json(200, &view)?)
}

fn watch(cluster: &Cluster, p: &Place, r: &Request, c: &mut Conn) -> Answer<()> {
    let store = &cluster.store;
    let (now, latest) = store.snapshot(p.kind.id, p.ns);
    let mut known: BTreeSet<String> = now.iter().filter(|o| wanted(p, r, o)).map(|o| uid(o).to_string()).collect();
    let mut out = c.stream(&[("Content-Type", "application/json")])?;
    let mut send = |what: &str, o: &Value| {
        let object = if wants_table(r) && what != "BOOKMARK" { tables::table(p.kind, std::slice::from_ref(o), r.q("includeObject"), text(o, "/metadata/resourceVersion")) } else { p.kind.seen(o.clone()) };
        out.json(&json!({"type": what, "object": object}))
    };
    let mark = |version: u64, end: bool| {
        let notes = if end { json!({"k8s.io/initial-events-end": "true"}) } else { json!({}) };
        json!({"kind": p.kind.kind, "apiVersion": p.kind.api_version(), "metadata": {"resourceVersion": version.to_string(), "annotations": notes, "creationTimestamp": null}})
    };
    let initial = r.yes("sendInitialEvents");
    let mut from = match r.q("resourceVersion").parse::<u64>() {
        Ok(n) if n > 0 && !initial => n,
        _ => {
            for o in now.iter().filter(|o| wanted(p, r, o)) {
                send("ADDED", o)?;
            }
            if initial {
                send("BOOKMARK", &mark(latest, true))?;
            }
            latest
        }
    };
    let limit = r.q("timeoutSeconds").parse().map_or(Duration::from_secs(1800), Duration::from_secs);
    let until = Instant::now() + limit;
    let peer = c.peer()?;
    while Instant::now() < until && !gone(&peer) && !cluster.stopping() {
        let Some(changes) = store.since(from, Duration::from_secs(1).min(limit)) else {
            let old = fail(410, "Expired", "too old resource version");
            send("ERROR", &status(&old))?;
            break;
        };
        if !changes.is_empty() && !cluster.agreed() {
            break;
        }
        for change in changes {
            from = change.version;
            let o = &change.object;
            if change.kind != p.kind || !p.ns.is_empty() && space(o) != p.ns {
                continue;
            }
            // Para quem olha só uma parte, sair dela é como ser apagado.
            let (inside, was) = (wanted(p, r, o), known.contains(uid(o)));
            let what = match (change.what, inside) {
                ("DELETED", true) => "DELETED",
                (_, false) if was => "DELETED",
                (_, false) => continue,
                (_, true) if was => "MODIFIED",
                _ => "ADDED",
            };
            if what == "DELETED" { known.remove(uid(o)) } else { known.insert(uid(o).into()) };
            send(what, o)?;
        }
    }
    Ok(out.finish()?)
}

/// O corpo, em JSON ou YAML.
fn body(r: &Request, c: &mut Conn) -> Answer<Value> {
    let bad = |e: String| fail(400, "BadRequest", e);
    if r.header("content-type").contains("protobuf") {
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut std::io::Read::take(&mut *c, 16 << 20), &mut bytes)?;
        return if bytes.is_empty() { Ok(Value::Null) } else { schema::decode(&bytes).ok_or_else(|| bad("não deu para ler o objeto em protobuf".into())) };
    }
    if !r.header("content-type").contains("yaml") {
        return c.body().map_err(|e| bad(format!("{e:#}")));
    }
    let mut text = String::new();
    std::io::Read::read_to_string(&mut std::io::Read::take(&mut *c, 16 << 20), &mut text)?;
    let documents = crate::compose::yaml::read(&text).map_err(|e| bad(e.to_string()))?;
    documents.into_iter().next().ok_or_else(|| bad("o pedido veio vazio".into()))
}

/// Campos com nome errado: recusa, avisa ou ignora, como pediram.
fn typos(kind: &Kind, r: &Request, object: &Value) -> Answer<()> {
    let schema::Wrong { unknown: found, misfit } = match kind.custom {
        Some(custom) => {
            let mut wrong = schema::check("ObjectMeta", &object["metadata"]);
            wrong.unknown.extend(crd::settle(&custom.schema, &mut object.clone()));
            wrong
        }
        None => schema::check(kind.kind, object),
    };
    if let Some(why) = misfit {
        return Err(fail(400, "BadRequest", format!("{} in version \"{}\" cannot be handled as a {}: {why}", kind.kind, kind.version, kind.kind)));
    }
    if !found.is_empty() && r.q("fieldValidation") == "Strict" {
        return Err(fail(400, "BadRequest", format!("{} in version \"{}\" cannot be handled as a {}: strict decoding error: {}", kind.kind, kind.version, kind.kind, found.join(", "))));
    }
    Ok(())
}

fn create(cluster: &Cluster, p: &Place, r: &Request, c: &mut Conn) -> Answer<()> {
    let mut object = body(r, c)?;
    if p.sub == "eviction" {
        return remove(cluster, p.kind, p.ns, p.name, &object["deleteOptions"]).map(|_| ()).and_then(|()| Ok(c.json(201, &success(p.kind, p.name, ""))?));
    }
    if !p.name.is_empty() {
        return Err(fail(405, "MethodNotAllowed", "the server does not allow this method on the requested resource"));
    }
    let said = text(&object, "/kind");
    if !said.is_empty() && said != p.kind.kind {
        return Err(fail(400, "BadRequest", format!("{said} in version \"{}\" cannot be handled as a {}", text(&object, "/apiVersion"), p.kind.kind)));
    }
    typos(p.kind, r, &object)?;
    if p.kind.namespaced {
        object["metadata"]["namespace"] = json!(p.ns);
    }
    let prefix = text(&object, "/metadata/generateName").to_string();
    if name(&object).is_empty() && !prefix.is_empty() {
        object["metadata"]["name"] = json!(format!("{prefix}{}", super::suffix()));
    }
    let made = insert(cluster, p.kind, object, r.some("dryRun").is_some())?;
    show(cluster, p.kind, r, c, 201, made)
}

/// Confere, completa e guarda um objeto novo.
pub fn insert(cluster: &Cluster, kind: &'static Kind, mut object: Value, only_try: bool) -> Answer<Value> {
    let name = name(&object).to_string();
    let ns = space(&object).to_string();
    if kind.namespaced && !cluster.store.get("Namespace", "", &ns).is_some_and(|n| !leaving(&n)) {
        return Err(fail(404, "NotFound", format!("namespaces \"{ns}\" not found")));
    }
    if kind.custom.is_some() && cluster.store.get(crd::CRD, "", kind.id).is_none_or(|d| leaving(&d)) {
        return Err(fail(405, "MethodNotAllowed", "create not allowed while custom resource definition is terminating"));
    }
    // O que está acontecendo quem diz é o cluster.
    if kind.id != "Node" && kind.custom.is_none_or(|c| c.status) {
        object.as_object_mut().map(|o| o.remove("status"));
    }
    for field in ["resourceVersion", "uid", "creationTimestamp", "deletionTimestamp", "managedFields", "generation", "selfLink"] {
        object["metadata"].as_object_mut().map(|m| m.remove(field));
    }
    admit::admit(kind, &mut object, None).map_err(|e| invalid(kind, &name, &e.0))?;
    if kind.id == "Service" {
        cluster.net.assign(&cluster.store, &mut object).map_err(|e| invalid(kind, &name, &e))?;
    }
    if matches!(kind.id, "Pod") && object["status"].is_null() {
        object["status"] = json!({"phase": "Pending", "qosClass": super::pods::quality(&object)});
    }
    if kind.id == crd::CRD {
        object["status"] = crd::status(&object);
    }
    if only_try {
        return Ok(object);
    }
    let made = cluster.store.create(kind, object);
    if let Some(d) = made.as_ref().filter(|_| kind.id == crd::CRD) {
        cluster.store.learn();
        if crd::rules_ignored(&d["spec"]) {
            cluster.event(d, "Warning", "RulesIgnored", "as regras x-kubernetes-validations (CEL) desta definição não são conferidas aqui; o resto dela é", "crd-controller", String::new());
        }
    }
    made.ok_or_else(|| fail(409, "AlreadyExists", format!("{} \"{name}\" already exists", kind.full_name())))
}

/// Escreve em um caminho, criando o que falta. Diz se deu.
pub fn put(o: &mut Value, path: &str, value: Value) -> bool {
    let mut at = o;
    for step in path.split('/').skip(1) {
        if at.is_null() {
            *at = json!({});
        }
        let Some(inside) = at.as_object_mut() else { return false };
        at = inside.entry(step).or_insert(Value::Null);
    }
    *at = value;
    true
}

pub fn scale_view(kind: &Kind, o: &Value) -> Value {
    let usual = ["/spec/replicas", "/status/replicas", ""].map(String::from);
    let [asked, ready, chosen] = kind.custom.and_then(|c| c.scale.as_ref()).unwrap_or(&usual);
    let labels = o["spec"]["selector"]["matchLabels"].as_object().into_iter().flatten().map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or("")));
    let keep = ["name", "namespace", "uid", "resourceVersion", "creationTimestamp"];
    let meta: serde_json::Map<String, Value> = o["metadata"].as_object().into_iter().flatten().filter(|(k, _)| keep.contains(&k.as_str())).map(|(k, v)| (k.clone(), v.clone())).collect();
    json!({
        "kind": "Scale", "apiVersion": "autoscaling/v1", "metadata": meta, "spec": {"replicas": number(o, asked).unwrap_or(0)},
        "status": {"replicas": number(o, ready).unwrap_or(0), "selector": if chosen.is_empty() { labels.collect::<Vec<_>>().join(",") } else { text(o, chosen).into() }},
    })
}

fn change(cluster: &Cluster, p: &Place, r: &Request, c: &mut Conn) -> Answer<()> {
    let given = body(r, c)?;
    let how = if r.method == "PUT" { "put" } else { r.header("content-type").split(';').next().unwrap_or("").trim() };
    let applied = how.contains("apply-patch");
    if how.contains("strategic-merge-patch") && p.kind.custom.is_some() {
        return Err(fail(415, "UnsupportedMediaType", "the body of the request was in an unknown format - accepted media types include: application/json-patch+json, application/merge-patch+json, application/apply-patch+yaml"));
    }
    if (applied || r.method == "PUT") && p.sub != "scale" {
        typos(p.kind, r, &given)?;
    }
    if applied && p.sub.is_empty() && cluster.store.get(p.kind.id, p.ns, p.name).is_none() {
        let mut object = given;
        object["metadata"]["name"] = json!(p.name);
        if p.kind.namespaced {
            object["metadata"]["namespace"] = json!(p.ns);
        }
        let made = insert(cluster, p.kind, object, r.some("dryRun").is_some())?;
        return show(cluster, p.kind, r, c, 201, made);
    }
    let mut dry = None;
    let done = cluster.store.edit(p.kind.id, p.ns, p.name, |object| {
        let old = object.clone();
        let mut new = if p.sub == "scale" { scale_view(p.kind, &old) } else { old.clone() };
        match how {
            "put" => new = given,
            "application/json-patch+json" => patch::steps(&mut new, &given).map_err(|e| invalid(p.kind, p.name, &e))?,
            "application/merge-patch+json" => patch::merge(&mut new, &given, false),
            // Nos tipos ensinados, uma lista é sempre trocada inteira.
            _ => patch::merge(&mut new, &given, p.kind.custom.is_none()),
        }
        if Store::stale(&new, &old) {
            return Err(fail(409, "Conflict", format!("Operation cannot be fulfilled on {} \"{}\": the object has been modified; please apply your changes to the latest version and try again", p.kind.full_name(), p.name)));
        }
        match p.sub {
            "status" => object["status"] = new["status"].take(),
            "scale" => {
                let wanted = new["spec"]["replicas"].take();
                if wanted.as_u64().is_none() {
                    return Err(invalid(p.kind, p.name, "spec.replicas: Invalid value: must be greater than or equal to 0"));
                }
                put(object, p.kind.custom.and_then(|c| c.scale.as_ref()).map_or("/spec/replicas", |s| &s[0]), wanted);
            }
            _ => {
                typos(p.kind, r, &new)?;
                new["kind"] = old["kind"].clone();
                new["apiVersion"] = old["apiVersion"].clone();
                match old.get("status") {
                    _ if p.kind.custom.is_some_and(|c| !c.status) => {}
                    Some(status) => new["status"] = status.clone(),
                    None => drop(new.as_object_mut().and_then(|n| n.remove("status"))),
                }
                for field in ["deletionTimestamp", "deletionGracePeriodSeconds"] {
                    if let Some(value) = old["metadata"].get(field) {
                        new["metadata"][field] = value.clone();
                    }
                }
                new["metadata"].as_object_mut().map(|m| m.remove("managedFields"));
                *object = new;
            }
        }
        // Tirar a trava de quem está saindo sempre pode.
        if !leaving(&old) {
            admit::admit(p.kind, object, Some(&old)).map_err(|e| invalid(p.kind, p.name, &e.0))?;
        }
        if p.kind.id == "Service" {
            for field in ["clusterIP", "clusterIPs"] {
                if object["spec"][field].is_null() && object["spec"]["type"] != "ExternalName" {
                    object["spec"][field] = old["spec"][field].clone();
                }
            }
            cluster.net.assign_again(object, &old).map_err(|e| invalid(p.kind, p.name, &e))?;
        }
        if r.some("dryRun").is_some() {
            dry = Some(std::mem::replace(object, old));
        }
        Ok(())
    })?;
    if p.kind.id == crd::CRD {
        cluster.store.learn();
    }
    let done = dry.or(done).ok_or_else(|| missing(p.kind, p.name))?;
    let done = if p.sub == "scale" { scale_view(p.kind, &done) } else { done };
    show(cluster, p.kind, r, c, 200, done)
}

fn success(kind: &Kind, name: &str, uid: &str) -> Value {
    json!({"kind": "Status", "apiVersion": "v1", "metadata": {}, "status": "Success", "details": {"name": name, "group": kind.group, "kind": kind.plural, "uid": uid}})
}

fn delete(cluster: &Cluster, p: &Place, r: &Request, c: &mut Conn) -> Answer<()> {
    let mut options = body(r, c)?;
    if !options.is_object() {
        options = json!({});
    }
    for field in ["gracePeriodSeconds", "propagationPolicy"] {
        if let (true, Some(value)) = (options[field].is_null(), r.some(field)) {
            options[field] = value.parse::<i64>().map_or_else(|_| json!(value), |n| json!(n));
        }
    }
    let dry = r.some("dryRun").is_some() || options["dryRun"].as_array().is_some_and(|d| !d.is_empty());
    if !p.name.is_empty() {
        let old = cluster.store.get(p.kind.id, p.ns, p.name).ok_or_else(|| missing(p.kind, p.name))?;
        let left = if dry { None } else { remove(cluster, p.kind, p.ns, p.name, &options)? };
        return Ok(c.json(200, &left.unwrap_or_else(|| success(p.kind, p.name, uid(&old))))?);
    }
    let found = cluster.store.list(p.kind.id, p.ns);
    for o in found.iter().filter(|o| wanted(p, r, o) && !dry) {
        remove(cluster, p.kind, space(o), name(o), &options)?;
    }
    Ok(c.json(200, &success(p.kind, "", ""))?)
}

/// Apaga. Devolve o objeto se ele ainda precisa de um tempo para sair.
pub fn remove(cluster: &Cluster, kind: &'static Kind, ns: &str, name: &str, options: &Value) -> Answer<Option<Value>> {
    let store = &cluster.store;
    let Some(old) = store.get(kind.id, ns, name) else { return Err(missing(kind, name)) };
    let wanted_uid = text(options, "/preconditions/uid");
    if !wanted_uid.is_empty() && wanted_uid != uid(&old) {
        return Err(fail(409, "Conflict", format!("{} \"{name}\": the UID in the precondition does not match", kind.full_name())));
    }
    if kind.id == "Node" && name == cluster.name {
        return Err(fail(403, "Forbidden", format!("nodes \"{name}\" is forbidden: este é o gerente do cluster e não pode sair dele")));
    }
    if kind.id == "Node" && cluster.nodes.as_ref().is_some_and(|n| n.is_last_manager(name)) {
        return Err(fail(403, "Forbidden", format!("nodes \"{name}\" is forbidden: este é o único gerente do cluster e não pode sair dele")));
    }
    if kind.id == "Namespace" && matches!(name, "default" | "kube-system") {
        return Err(fail(403, "Forbidden", format!("namespaces \"{name}\" is forbidden: this namespace may not be deleted")));
    }
    if options["propagationPolicy"] == "Orphan" || options["orphanDependents"] == true {
        for o in store.all().iter().filter(|o| super::store::list(o, "/metadata/ownerReferences").iter().any(|w| text(w, "/uid") == uid(&old))) {
            let Some(kind) = kinds::of_object(o) else { continue };
            store.change(kind.id, space(o), self::name(o), |o| {
                o["metadata"]["ownerReferences"].as_array_mut().into_iter().for_each(|l| l.retain(|w| text(w, "/uid") != uid(&old)));
            });
        }
    }
    let waits = matches!(kind.id, "Pod" | "Namespace") || !super::store::list(&old, "/metadata/finalizers").is_empty();
    if !waits {
        store.remove(kind.id, ns, name);
        return Ok(None);
    }
    let own = number(&old, "/spec/terminationGracePeriodSeconds").unwrap_or(30);
    let grace = number(options, "/gracePeriodSeconds").unwrap_or(own).max(0);
    let left = store.change(kind.id, ns, name, |o| {
        let meta = &mut o["metadata"];
        if meta["deletionTimestamp"].is_null() {
            meta["deletionTimestamp"] = json!(super::store::now());
        }
        // Dá para encurtar a espera, não para aumentar.
        if kind.id == "Pod" {
            meta["deletionGracePeriodSeconds"] = json!(grace.min(meta["deletionGracePeriodSeconds"].as_i64().unwrap_or(grace)));
        }
        if kind.id == "Namespace" {
            o["status"]["phase"] = json!("Terminating");
        }
    });
    Ok(left)
}
