//! Os objetos do cluster: guardados em um arquivo, com número de versão e com
//! a lista do que mudou há pouco, para quem acompanha.

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use rd_core::store::random_hex;
use rd_core::vault::Vault;
use serde_json::{json, Value};

use super::council::{self, Outbox, World};
use super::crd::{self, CRD};
use super::kinds::{self, Kind};

/// Quantas mudanças ficam na lembrança.
const MEMORY: usize = 4000;

/// Um Secret no disco. A etiqueta inteira vai junto: o kubectl deixa nela uma
/// cópia dos valores.
const SEALED: &str = "SecretNoCofre";
const WHAT: &str = "Secret do Kubernetes";

type Key = (&'static str, String, String);

#[derive(Clone)]
pub struct Change {
    pub version: u64,
    pub kind: &'static Kind,
    /// `ADDED`, `MODIFIED` ou `DELETED`.
    pub what: &'static str,
    pub object: Value,
}

struct State {
    objects: BTreeMap<Key, Value>,
    version: u64,
    changes: VecDeque<Change>,
    unsaved: bool,
    /// Só em quem entrou no cluster de outro: o que falta contar ao gerente.
    pending: Option<Pending>,
}

/// Como um pod daqui está, ou nada se ele já saiu, com o número dele.
pub type Pending = BTreeMap<(String, String), (String, Option<Value>)>;

pub struct Store {
    file: PathBuf,
    /// A pasta de dados, onde está o cofre.
    root: PathBuf,
    state: Mutex<State>,
    changed: Condvar,
    /// Com vários gerentes, quem guarda são eles: as mudanças vão para lá.
    outbox: Option<Arc<Outbox>>,
}

/// Um texto lá dentro, ou vazio.
pub fn text<'a>(v: &'a Value, path: &str) -> &'a str {
    v.pointer(path).and_then(Value::as_str).unwrap_or("")
}

pub fn number(v: &Value, path: &str) -> Option<i64> {
    v.pointer(path).and_then(Value::as_i64)
}

pub fn list<'a>(v: &'a Value, path: &str) -> &'a [Value] {
    v.pointer(path).and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

pub fn name(v: &Value) -> &str {
    text(v, "/metadata/name")
}

pub fn space(v: &Value) -> &str {
    text(v, "/metadata/namespace")
}

pub fn uid(v: &Value) -> &str {
    text(v, "/metadata/uid")
}

pub fn leaving(v: &Value) -> bool {
    v.pointer("/metadata/deletionTimestamp").is_some_and(|t| !t.is_null())
}

/// Segundos, no formato do Kubernetes.
pub fn now() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

pub fn new_uid() -> String {
    let h = random_hex(16);
    format!("{}-{}-4{}-a{}-{}", &h[..8], &h[8..12], &h[13..16], &h[17..20], &h[20..32])
}

fn version_of(v: &Value) -> &str {
    text(v, "/metadata/resourceVersion")
}

impl Store {
    /// A cópia do que o gerente guarda: o que mudar aqui vai para ele.
    pub fn open_mirror(file: PathBuf, root: PathBuf) -> Result<Store> {
        let store = Store::open(file, root)?;
        store.lock().pending = Some(Pending::new());
        Ok(store)
    }

    pub fn open(file: PathBuf, root: PathBuf) -> Result<Store> {
        let mut saved: Value = match std::fs::read(&file) {
            Ok(bytes) => serde_json::from_slice(&bytes).with_context(|| format!("ler {}", file.display()))?,
            Err(_) => json!({}),
        };
        let mut vault = None;
        // Os de antes do cofre passam para ele.
        let unsaved = list(&saved, "/objects").iter().any(|o| text(o, "/kind") == "Secret");
        for o in saved["objects"].as_array_mut().into_iter().flatten().filter(|o| o["kind"] == SEALED) {
            let vault = match &mut vault {
                Some(v) => v,
                none => none.insert(Vault::open(&root)?),
            };
            *o = serde_json::from_slice(&vault.unseal(WHAT, text(o, "/sealed"))?)?;
        }
        let mut objects = BTreeMap::new();
        // Os tipos ensinados vêm antes dos objetos deles.
        let crds: Vec<Value> = list(&saved, "/objects").iter().filter(|o| text(o, "/kind") == CRD).cloned().collect();
        crd::learn(0, &crds, true);
        for o in saved["objects"].as_array().into_iter().flatten() {
            if let Some(kind) = kinds::of_object(o) {
                objects.insert((kind.id, space(o).to_string(), name(o).to_string()), o.clone());
            }
        }
        // Quem acompanhava antes de desligar não pode achar que não perdeu nada.
        let version = saved["version"].as_u64().unwrap_or(0) + 1000;
        Ok(Store { file, root, state: Mutex::new(State { objects, version, changes: VecDeque::new(), unsaved, pending: None }), changed: Condvar::new(), outbox: None })
    }

    /// O que os gerentes guardam, na mão de quem manda agora.
    pub fn open_shared(world: &World, outbox: Arc<Outbox>) -> Store {
        let crds: Vec<Value> = world.objects.values().filter(|o| text(o, "/kind") == CRD).cloned().collect();
        crd::learn(0, &crds, true);
        let objects = world.objects.values().filter_map(|o| Some(((kinds::of_object(o)?.id, space(o).to_string(), name(o).to_string()), o.clone()))).collect();
        let state = State { objects, version: world.version + 1000, changes: VecDeque::new(), unsaved: false, pending: None };
        Store { file: PathBuf::new(), root: PathBuf::new(), state: Mutex::new(state), changed: Condvar::new(), outbox: Some(outbox) }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Escreve no disco o que mudou desde a última vez.
    pub fn save(&self) -> Result<()> {
        let mut state = self.lock();
        if !std::mem::take(&mut state.unsaved) || self.outbox.is_some() {
            return Ok(());
        }
        let (version, mut objects): (u64, Vec<Value>) = (state.version, state.objects.values().cloned().collect());
        drop(state);
        let written = (|| {
            let mut secrets = objects.iter_mut().filter(|o| o["kind"] == "Secret").peekable();
            if secrets.peek().is_some() {
                let vault = Vault::open(&self.root)?;
                for o in secrets {
                    *o = json!({"kind": SEALED, "sealed": vault.seal(WHAT, &serde_json::to_vec(o)?)?});
                }
            }
            Ok(rd_core::vault::write_private(&self.file, &serde_json::to_vec(&json!({"version": version, "objects": objects}))?)?)
        })();
        if written.is_err() {
            self.lock().unsaved = true;
        }
        written
    }

    pub fn version(&self) -> u64 {
        self.lock().version
    }

    pub fn get(&self, kind: &str, ns: &str, name: &str) -> Option<Value> {
        let id = kinds::find(kind)?.id;
        self.lock().objects.get(&(id, ns.to_string(), name.to_string())).cloned()
    }

    /// Todos de um tipo; `ns` vazio é em qualquer lugar.
    pub fn list(&self, kind: &str, ns: &str) -> Vec<Value> {
        self.lock().objects.iter().filter(|((k, s, _), _)| *k == kind && (ns.is_empty() || s == ns)).map(|(_, v)| v.clone()).collect()
    }

    /// A lista e o número dela, para acompanhar dali em diante.
    pub fn snapshot(&self, kind: &str, ns: &str) -> (Vec<Value>, u64) {
        let state = self.lock();
        let found = state.objects.iter().filter(|((k, s, _), _)| *k == kind && (ns.is_empty() || s == ns)).map(|(_, v)| v.clone()).collect();
        (found, state.version)
    }

    pub fn all(&self) -> Vec<Value> {
        self.lock().objects.values().cloned().collect()
    }

    fn note(&self, state: &mut State, kind: &'static Kind, what: &'static str, mut object: Value) -> Value {
        if let Some(pending) = state.pending.as_mut().filter(|_| kind.id == "Pod") {
            pending.insert((space(&object).into(), name(&object).into()), (uid(&object).into(), (what != "DELETED").then(|| object["status"].clone())));
        }
        object["metadata"]["resourceVersion"] = json!((state.version + 1).to_string());
        self.announce(state, kind, what, object)
    }

    fn announce(&self, state: &mut State, kind: &'static Kind, what: &'static str, object: Value) -> Value {
        state.version += 1;
        state.changes.push_back(Change { version: state.version, kind, what, object: object.clone() });
        if state.changes.len() > MEMORY {
            state.changes.pop_front();
        }
        state.unsaved = true;
        if let Some(outbox) = &self.outbox {
            outbox.object(council::key(kind.id, &object), (what != "DELETED").then_some(&object), state.version);
        }
        self.changed.notify_all();
        object
    }

    /// Fica igual ao que o gerente mandou. De um pod daqui, `node`, o estado
    /// que vale é o nosso.
    pub fn mirror(&self, node: &str, set: &[Value], gone: &[(String, String, String)], whole: bool) {
        let mut state = self.lock();
        let mut seen = std::collections::HashSet::new();
        for o in set {
            let Some(kind) = kinds::of_object(o) else { continue };
            let key = (kind.id, space(o).to_string(), name(o).to_string());
            let (mut new, old) = (o.clone(), state.objects.get(&key));
            if let Some(old) = old.filter(|old| kind.id == "Pod" && uid(old) == uid(o) && text(o, "/spec/nodeName") == node && !old["status"].is_null()) {
                new["status"] = old["status"].clone();
            }
            seen.insert(key.clone());
            if old != Some(&new) {
                let what = if old.is_some() { "MODIFIED" } else { "ADDED" };
                let new = self.announce(&mut state, kind, what, new);
                state.objects.insert(key, new);
            }
        }
        let named = gone.iter().filter_map(|(kind, ns, name)| Some((kinds::find(kind)?.id, ns.clone(), name.clone())));
        let left: Vec<Key> = if whole { state.objects.keys().filter(|k| !seen.contains(*k)).cloned().collect() } else { named.collect() };
        for key in left {
            if let (Some(old), Some(kind)) = (state.objects.remove(&key), kinds::find(key.0)) {
                self.announce(&mut state, kind, "DELETED", old);
            }
        }
    }

    pub fn pending(&self) -> bool {
        self.lock().pending.as_ref().is_some_and(|p| !p.is_empty())
    }

    pub fn take_pending(&self) -> Pending {
        self.lock().pending.as_mut().map(std::mem::take).unwrap_or_default()
    }

    /// Não deu para contar: volta para a fila, se não houver nada mais novo.
    pub fn give_back(&self, old: Pending) {
        if let Some(pending) = &mut self.lock().pending {
            for (k, v) in old {
                pending.entry(k).or_insert(v);
            }
        }
    }

    /// Conta de novo como está cada pod daqui.
    pub fn tell_all(&self, node: &str) {
        let mut state = self.lock();
        let all: Pending = state.objects.iter().filter(|((k, ..), o)| *k == "Pod" && text(o, "/spec/nodeName") == node && !o["status"].is_null()).map(|((_, ns, name), o)| ((ns.clone(), name.clone()), (uid(o).to_string(), Some(o["status"].clone())))).collect();
        if let Some(pending) = &mut state.pending {
            for (k, v) in all {
                pending.entry(k).or_insert(v);
            }
        }
        drop(state);
        self.changed.notify_all();
    }

    /// Guarda um objeto novo. `None` se o nome já existe.
    pub fn create(&self, kind: &'static Kind, mut object: Value) -> Option<Value> {
        let mut state = self.lock();
        let key = (kind.id, space(&object).to_string(), name(&object).to_string());
        if state.objects.contains_key(&key) {
            return None;
        }
        object["kind"] = json!(kind.kind);
        object["apiVersion"] = json!(kind.api_version());
        let meta = &mut object["metadata"];
        meta["uid"] = json!(new_uid());
        meta["creationTimestamp"] = json!(now());
        meta["generation"] = json!(1);
        let object = self.note(&mut state, kind, "ADDED", object);
        state.objects.insert(key, object.clone());
        Some(object)
    }

    /// Muda um objeto de uma vez. Se nada mudou, a versão fica a mesma. O erro
    /// de `change` desiste da mudança.
    pub fn edit<E>(&self, kind: &str, ns: &str, name: &str, change: impl FnOnce(&mut Value) -> std::result::Result<(), E>) -> std::result::Result<Option<Value>, E> {
        let Some(kind) = kinds::find(kind) else { return Ok(None) };
        let mut state = self.lock();
        let key = (kind.id, ns.to_string(), name.to_string());
        let Some(old) = state.objects.get(&key).cloned() else { return Ok(None) };
        let mut new = old.clone();
        change(&mut new)?;
        // Estes não são de quem pede.
        for field in ["uid", "creationTimestamp", "resourceVersion", "generation", "name", "namespace"] {
            match old["metadata"].get(field) {
                Some(value) => new["metadata"][field] = value.clone(),
                None => drop(new["metadata"].as_object_mut().and_then(|m| m.remove(field))),
            }
        }
        if new == old {
            return Ok(Some(old));
        }
        let rest = |o: &Value| o.as_object().into_iter().flatten().filter(|(k, _)| !matches!(k.as_str(), "metadata" | "status" | "apiVersion")).map(|(k, v)| (k.clone(), v.clone())).collect::<Vec<_>>();
        if new["spec"] != old["spec"] || kind.custom.is_some() && rest(&new) != rest(&old) {
            new["metadata"]["generation"] = json!(number(&old, "/metadata/generation").unwrap_or(0) + 1);
        }
        if leaving(&new) && list(&new, "/metadata/finalizers").is_empty() && kind.id != "Pod" && kind.id != "Namespace" {
            state.objects.remove(&key);
            return Ok(Some(self.note(&mut state, kind, "DELETED", new)));
        }
        let new = self.note(&mut state, kind, "MODIFIED", new);
        state.objects.insert(key, new.clone());
        Ok(Some(new))
    }

    /// Muda sem poder falhar.
    pub fn change(&self, kind: &str, ns: &str, name: &str, change: impl FnOnce(&mut Value)) -> Option<Value> {
        self.edit::<()>(kind, ns, name, |o| {
            change(o);
            Ok(())
        })
        .unwrap_or_default()
    }

    /// Cria ou deixa igual a `object`, sem mexer no que ele não diz.
    pub fn keep(&self, kind: &'static Kind, object: Value) {
        let (ns, name) = (space(&object).to_string(), name(&object).to_string());
        let changed = self.change(kind.id, &ns, &name, |old| {
            for (field, value) in object.as_object().into_iter().flatten().filter(|(k, _)| *k != "metadata") {
                old[field] = value.clone();
            }
        });
        if changed.is_none() {
            self.create(kind, object);
        }
    }

    /// Tira de vez.
    pub fn remove(&self, kind: &str, ns: &str, name: &str) -> Option<Value> {
        let kind = kinds::find(kind)?;
        let mut state = self.lock();
        let old = state.objects.remove(&(kind.id, ns.to_string(), name.to_string()))?;
        Some(self.note(&mut state, kind, "DELETED", old))
    }

    /// O que mudou depois de `version`. Espera até `limit` por alguma coisa.
    /// `None`: já esquecemos parte disso.
    pub fn since(&self, version: u64, limit: Duration) -> Option<Vec<Change>> {
        let until = Instant::now() + limit;
        let mut state = self.lock();
        loop {
            let oldest = state.changes.front().map_or(state.version + 1, |c| c.version);
            if version + 1 < oldest && version < state.version {
                return None;
            }
            if state.version > version {
                return Some(state.changes.iter().filter(|c| c.version > version).cloned().collect());
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Some(Vec::new());
            }
            state = self.changed.wait_timeout(state, left).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    /// Atualiza os tipos ensinados com as definições de agora.
    pub fn learn(&self) {
        let (crds, version) = self.snapshot(CRD, "");
        crd::learn(version, &crds, false);
    }

    /// A pessoa partiu de uma versão que já mudou?
    pub fn stale(new: &Value, old: &Value) -> bool {
        !version_of(new).is_empty() && version_of(new) != version_of(old)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> Store {
        Store::open(std::env::temp_dir().join(format!("kube-{}/x.json", random_hex(4))), std::env::temp_dir()).unwrap()
    }

    #[test]
    fn versions_and_changes() {
        let s = store();
        let start = s.version();
        let pod = json!({"metadata": {"name": "a", "namespace": "n"}, "spec": {"x": 1}});
        let made = s.create(kinds::of("Pod"), pod.clone()).unwrap();
        assert!(s.create(kinds::of("Pod"), pod).is_none());
        assert_eq!((text(&made, "/apiVersion"), number(&made, "/metadata/generation")), ("v1", Some(1)));
        // Igual não conta como mudança, e o nome não é de quem pede.
        assert_eq!(s.change("Pod", "n", "a", |o| o["metadata"]["name"] = json!("b")).unwrap(), made);
        let changed = s.change("Pod", "n", "a", |o| o["spec"]["x"] = json!(2)).unwrap();
        assert_eq!(number(&changed, "/metadata/generation"), Some(2));
        assert!(Store::stale(&made, &changed) && !Store::stale(&changed, &changed));
        s.remove("Pod", "n", "a");
        let seen: Vec<_> = s.since(start, Duration::ZERO).unwrap().iter().map(|c| c.what).collect();
        assert_eq!(seen, ["ADDED", "MODIFIED", "DELETED"]);
        assert!(s.since(start - 1, Duration::ZERO).is_none() && s.since(s.version(), Duration::ZERO).unwrap().is_empty());
    }

    #[test]
    fn a_copy_tells_only_what_is_ours() {
        let s = Store::open_mirror(std::env::temp_dir().join(format!("kube-{}/x.json", random_hex(4))), std::env::temp_dir()).unwrap();
        let pod = |name: &str, node: &str, phase: &str| json!({"kind": "Pod", "apiVersion": "v1", "metadata": {"name": name, "namespace": "n", "uid": name, "resourceVersion": "7"}, "spec": {"nodeName": node}, "status": {"phase": phase}});
        s.mirror("eu", &[pod("a", "eu", "Pending"), pod("b", "outro", "Pending")], &[], true);
        assert!(!s.pending());
        s.change("Pod", "n", "a", |p| p["status"]["phase"] = json!("Running"));
        // O gerente repete o que sabia: o nosso pod continua como está, o outro muda.
        s.mirror("eu", &[pod("a", "eu", "Pending"), pod("b", "outro", "Running")], &[], false);
        assert_eq!(["a", "b"].map(|n| text(&s.get("Pod", "n", n).unwrap(), "/status/phase").to_string()), ["Running", "Running"]);
        let news = s.take_pending();
        assert_eq!(news.iter().map(|((_, n), (_, st))| (n.as_str(), st.as_ref().map(|s| text(s, "/phase")))).collect::<Vec<_>>(), [("a", Some("Running"))]);
        s.give_back(news);
        s.remove("Pod", "n", "a");
        assert_eq!(s.take_pending().into_values().next(), Some(("a".into(), None)));
        s.mirror("eu", &[pod("c", "eu", "Pending")], &[], true);
        assert!(s.get("Pod", "n", "b").is_none() && s.get("Pod", "n", "c").is_some());
        s.tell_all("eu");
        assert!(s.pending());
    }

    #[test]
    fn finalizers_hold_the_object() {
        let s = store();
        s.create(kinds::of("ConfigMap"), json!({"metadata": {"name": "c", "namespace": "n", "finalizers": ["x"]}}));
        s.change("ConfigMap", "n", "c", |o| o["metadata"]["deletionTimestamp"] = json!(now()));
        assert!(s.get("ConfigMap", "n", "c").is_some());
        s.change("ConfigMap", "n", "c", |o| o["metadata"]["finalizers"] = json!([]));
        assert!(s.get("ConfigMap", "n", "c").is_none());
    }
}
