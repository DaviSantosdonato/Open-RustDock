//! `rustdock kube`: liga e desliga o cluster e faz o básico sem o `kubectl`.

use std::io::{Read, Write};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, ensure, Context, Result};
use rd_core::store::random_hex;
use reqwest::blocking::{Client, Response};
use rd_engine::Engine;
use serde_json::{json, Value};

use super::crd::{self, CRD};
use super::kinds::{self, Kind};
use super::net::Block;
use super::store::{list, name, space, text};
use super::join::{self, Join};
use super::{folder, nodes, Config, Share, State};
use crate::args::KubeCmd;

fn authority(engine: &Engine) -> Result<String> {
    std::fs::read_to_string(folder(engine).join("ca.crt")).context("o cluster ainda não começou nenhuma vez")
}

fn wait_for(engine: &Engine, wanted: &str, limit: u64) -> Result<()> {
    let until = Instant::now() + Duration::from_secs(limit);
    loop {
        let now = State::read(engine);
        if now.state == wanted {
            return Ok(());
        }
        if now.state == "error" && wanted == "on" {
            bail!("{}", now.error);
        }
        ensure!(Instant::now() < until, "o cluster não respondeu a tempo; veja `rustdock kube status`");
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Uma conversa com a API do cluster.
struct Api {
    http: Client,
    base: String,
    token: String,
}

impl Api {
    fn open(engine: &Engine) -> Result<Api> {
        let config = Config::read(engine).filter(|c| c.on).ok_or_else(|| anyhow!("o Kubernetes está desligado; ligue com `rustdock kube on`"))?;
        if let Some(j) = &config.join {
            bail!("este servidor faz parte do cluster de {}; use os comandos de lá", j.server);
        }
        ensure!(State::read(engine).alive(), "o Kubernetes está ligado, mas o motor não está atendendo; abra o aplicativo ou use `rustdock serve`");
        let http = Client::builder().no_proxy().timeout(None).add_root_certificate(reqwest::Certificate::from_pem(authority(engine)?.as_bytes())?).build()?;
        Ok(Api { http, base: format!("https://127.0.0.1:{}", config.port), token: config.token })
    }

    fn ask(&self, method: &str, path: &str, kind: &str, accept: &str, body: Option<&Value>) -> Result<Response> {
        let mut request = self.http.request(method.parse()?, format!("{}{path}", self.base)).bearer_auth(&self.token).header("Accept", accept);
        if let Some(body) = body {
            request = request.header("Content-Type", kind).body(body.to_string());
        }
        let answer = request.send().context("falar com o cluster")?;
        if !answer.status().is_success() {
            let why: Value = serde_json::from_str(&answer.text()?).unwrap_or_default();
            bail!("{}", Some(text(&why, "/message")).filter(|m| !m.is_empty()).unwrap_or("o cluster recusou o pedido"));
        }
        Ok(answer)
    }
}

/// Texto que vai no meio de um endereço, sem poder mudar o caminho.
fn safe(part: &str) -> String {
    part.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

fn path(kind: &Kind, ns: &str, name: &str) -> String {
    let base = if kind.group.is_empty() { "/api/v1".to_string() } else { format!("/apis/{}/{}", kind.group, kind.version) };
    let ns = if kind.namespaced && !ns.is_empty() { format!("/namespaces/{}", safe(ns)) } else { String::new() };
    let name = if name.is_empty() { String::new() } else { format!("/{}", safe(name)) };
    format!("{base}{ns}/{}{name}", kind.plural)
}

fn kind_named(word: &str) -> Result<&'static Kind> {
    kinds::spoken(word).ok_or_else(|| anyhow!("não conheço o tipo '{word}'"))
}

/// Fica sabendo dos tipos que ensinaram ao cluster.
fn learn(api: &Api) -> Result<()> {
    let all: Value = api.ask("GET", &path(kinds::of(CRD), "", ""), "", "application/json", None)?.json()?;
    crd::learn_more(list(&all, "/items"));
    Ok(())
}

/// Os objetos de um arquivo YAML, ou da entrada com `-`.
fn objects(file: &str, ns: &str) -> Result<Vec<(&'static Kind, Value)>> {
    let mut source = String::new();
    if file == "-" {
        std::io::stdin().read_to_string(&mut source)?;
    } else {
        source = std::fs::read_to_string(file).with_context(|| format!("ler {file}"))?;
    }
    let (mut out, mut all) = (Vec::new(), Vec::new());
    for document in crate::compose::yaml::read(&source).map_err(|e| anyhow!("{file}: {e}"))? {
        let several = if text(&document, "/kind") == "List" { list(&document, "/items").to_vec() } else { vec![document] };
        all.extend(several.into_iter().filter(|o| !o.is_null()));
    }
    // O mesmo arquivo pode ensinar um tipo e já usar.
    let taught: Vec<Value> = all.iter().filter(|o| text(o, "/kind") == CRD).cloned().collect();
    crd::learn_more(&taught);
    for mut o in all {
        let (word, version) = (text(&o, "/kind"), text(&o, "/apiVersion"));
        ensure!(!word.is_empty(), "{file}: falta dizer o tipo (kind) de um objeto");
        let exact = kinds::every().into_iter().find(|k| k.kind == word && k.api_version() == version);
        let kind = exact.map_or_else(|| kind_named(word), Ok)?;
        ensure!(exact.is_some(), "{file}: {word} existe em {}, não em {version}", kind.api_version());
        ensure!(!name(&o).is_empty(), "{file}: falta o nome de um {word}");
        if kind.namespaced && space(&o).is_empty() {
            o["metadata"]["namespace"] = json!(ns);
        }
        out.push((kind, o));
    }
    ensure!(!out.is_empty(), "{file}: não há nenhum objeto");
    Ok(out)
}

/// A tabela que o cluster monta, com as colunas alinhadas.
fn print_table(table: &Value, with_space: bool) {
    let shown: Vec<usize> = list(table, "/columnDefinitions").iter().enumerate().filter(|(_, c)| c["priority"] == 0).map(|(i, _)| i).collect();
    let mut rows = vec![shown.iter().map(|i| text(&table["columnDefinitions"][*i], "/name").to_uppercase()).collect::<Vec<_>>()];
    for r in list(table, "/rows") {
        rows.push(shown.iter().map(|i| r["cells"][*i].as_str().map_or_else(|| r["cells"][*i].to_string(), String::from)).collect());
    }
    if with_space {
        for (i, row) in rows.iter_mut().enumerate() {
            row.insert(0, if i == 0 { "NAMESPACE".into() } else { space(&table["rows"][i - 1]["object"]).into() });
        }
    }
    let wide: Vec<usize> = (0..rows[0].len()).map(|i| rows.iter().map(|r| r[i].chars().count()).max().unwrap_or(0)).collect();
    for r in rows {
        let line: String = r.iter().zip(&wide).map(|(c, w)| format!("{c}{}", " ".repeat(w + 3 - c.chars().count()))).collect();
        println!("{}", line.trim_end());
    }
}

/// O que mudar ao ligar; o que não é dito fica como estava.
#[derive(Default)]
pub struct Wish {
    pub port: Option<u16>,
    pub pods: Option<String>,
    pub services: Option<String>,
    pub http: Option<u16>,
    pub https: Option<u16>,
    /// Aceitar outros servidores.
    pub share: Option<Share>,
}

/// Liga e espera. Sem motor atendendo, fica anotado para quando houver.
pub fn turn_on(engine: &Engine, wish: Wish) -> Result<String> {
    let mut config = Config::read(engine).unwrap_or_default();
    let before = config.clone();
    if let Some(j) = &config.join {
        ensure!(wish.pods.is_none() && wish.services.is_none() && wish.share.is_none(), "este servidor faz parte do cluster de {}; quem escolhe isso é ele", j.server);
    }
    config.on = true;
    config.port = wish.port.unwrap_or(config.port);
    config.pods = wish.pods.unwrap_or(config.pods);
    config.services = wish.services.unwrap_or(config.services);
    config.http = wish.http.unwrap_or(config.http);
    config.https = wish.https.unwrap_or(config.https);
    config.share = wish.share.or(config.share);
    config.check()?;
    // Duas redes na mesma faixa: os pods não chegariam nos Services, e sem aviso.
    let services = Block::parse(&config.services)?;
    if let Some((card, range)) = rd_engine::network::range_in_use(services.nth(0), services.prefix).filter(|(_, r)| config.services != before.services && *r != before.services) {
        bail!("a faixa dos Services ({}) já é usada por outra rede deste computador ({range}, em {card}); escolha outra com --servicos", config.services);
    }
    let state = State::read(engine);
    if config != before || state.state != "on" {
        config.asked = random_hex(8);
        // O que estava escrito não vale para agora.
        State { state: "starting".into(), error: String::new(), engine: state.engine }.save(engine);
        config.write(engine)?;
    }
    if !state.alive() {
        return Ok("Kubernetes ligado; ele começa quando o motor estiver atendendo (`rustdock serve` ou `rustdock service install`)".into());
    }
    wait_for(engine, "on", 90)?;
    Ok(match &config.join {
        Some(j) => format!("Kubernetes ligado, como {} no cluster de {}", j.name, j.server),
        None => format!("Kubernetes ligado em https://127.0.0.1:{}", config.port),
    })
}

/// Um código para outro servidor entrar. Na primeira vez, o cluster recomeça
/// com a rede dividida.
fn invite(engine: &Engine, address: Option<String>) -> Result<String> {
    Api::open(engine)?;
    let mut config = Config::read(engine).unwrap_or_default();
    if config.share.is_none() {
        println!("Preparando o cluster para vários servidores; os pods recomeçam...");
        turn_on(engine, Wish { share: Some(Share { port: 6444, tunnel: 6445 }), ..Wish::default() })?;
        config = Config::read(engine).unwrap_or_default();
    }
    let port = config.share.map_or(6444, |s| s.port);
    let address = address.or_else(|| join::own_address().map(|ip| ip.to_string())).ok_or_else(|| anyhow!("não descobri o endereço deste servidor na rede; diga com --endereco"))?;
    let made: Value = Api::open(engine)?.ask("POST", "/rustdock/invite", "application/json", "application/json", Some(&json!({})))?.json()?;
    Ok(format!("rustdock kube join {address}:{port} {}", text(&made, "/code")))
}

/// Entra no cluster de outro servidor.
fn enter(engine: &Engine, server: &str, code: &str, name: Option<String>, address: Option<String>, tunnel: u16) -> Result<Join> {
    let before = Config::read(engine).unwrap_or_default();
    if let Some(j) = &before.join {
        bail!("este servidor já faz parte do cluster de {}; saia antes com `rustdock kube leave`", j.server);
    }
    ensure!(!before.on, "este servidor já tem o próprio cluster ligado; desligue antes com `rustdock kube off` (o que há nele fica guardado)");
    let server = if server.contains(':') { server.to_string() } else { format!("{server}:6444") };
    if let Some(ip) = &address {
        ip.parse::<std::net::IpAddr>().map_err(|_| anyhow!("--endereco precisa ser um endereço IP"))?;
    }
    let name = name.unwrap_or_else(|| std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default().trim().to_ascii_lowercase().replace('_', "-"));
    let (mut join, view) = join::enter(&server, code, &name, &address.unwrap_or_default(), tunnel)?;
    join.before = (before.pods.clone(), before.services.clone());
    // Uma cópia antiga não é deste cluster.
    let _ = std::fs::remove_file(folder(engine).join("mirror.json"));
    Config { on: false, pods: text(&view, "/pods").into(), services: text(&view, "/services").into(), share: None, join: Some(join.clone()), ..before }.write(engine)?;
    Ok(join)
}

fn leave(engine: &Engine) -> Result<()> {
    let join = Config::read(engine).and_then(|c| c.join).ok_or_else(|| anyhow!("este servidor não faz parte do cluster de outro"))?;
    let told = join::farewell(&join);
    turn_off(engine)?;
    join::leave(engine)?;
    let _ = std::fs::remove_file(folder(engine).join("mirror.json"));
    if let Err(e) = told {
        eprintln!("aviso: o gerente não ficou sabendo ({e:#}); lá, use `rustdock kube delete node {}`", join.name);
    }
    Ok(())
}

pub fn turn_off(engine: &Engine) -> Result<()> {
    if let Some(config) = Config::read(engine) {
        Config { on: false, ..config }.write(engine)?;
    }
    if State::read(engine).alive() {
        return wait_for(engine, "off", 120).map(drop);
    }
    super::sweep_saved(engine)
}

/// Apaga tudo o que o cluster guarda, com os volumes.
pub fn reset(engine: &Engine) -> Result<()> {
    let before = Config::read(engine).ok_or_else(|| anyhow!("o Kubernetes nunca foi ligado aqui"))?;
    ensure!(before.join.is_none(), "este servidor faz parte do cluster de outro; para sair, use `rustdock kube leave`");
    turn_off(engine)?;
    let store = super::Store::open(folder(engine).join("objects.json"), engine.store.root().into())?;
    nodes::drop_all(&folder(engine).join("nodes.json"), &store.list("PersistentVolumeClaim", ""))?;
    for v in engine.list_volumes()? {
        if v.labels.contains_key(rd_engine::KUBE_CLAIM) {
            engine.remove_volume(&v.name, true)?;
        }
    }
    for old in ["objects.json", "pods"] {
        let old = folder(engine).join(old);
        let _ = if old.is_dir() { std::fs::remove_dir_all(old) } else { std::fs::remove_file(old) };
    }
    let _ = std::fs::remove_dir_all(super::memory(engine));
    if before.on {
        turn_on(engine, Wish::default())?;
    }
    Ok(())
}

/// Cria ou muda o que está no arquivo, na ordem dele. Diz o que houve com cada um.
pub fn apply(engine: &Engine, file: &str, ns: &str, mut say: impl FnMut(String)) -> Result<()> {
    let api = Api::open(engine)?;
    learn(&api)?;
    for (kind, o) in objects(file, ns)? {
        let at = path(kind, space(&o), name(&o));
        let before = api.ask("GET", &at, "", "application/json", None).ok().and_then(|r| r.json::<Value>().ok());
        let after: Value = api.ask("PATCH", &format!("{at}?fieldManager=rustdock&force=true&fieldValidation=Strict"), "application/apply-patch+yaml", "application/json", Some(&o))?.json()?;
        let what = match before {
            None => "criado",
            Some(b) if b["metadata"]["resourceVersion"] == after["metadata"]["resourceVersion"] => "sem mudança",
            Some(_) => "mudado",
        };
        say(format!("{}/{} {what}", kind.full_name(), name(&o)));
    }
    Ok(())
}

pub fn delete(engine: &Engine, kind: &str, ns: &str, name: &str) -> Result<()> {
    let api = Api::open(engine)?;
    learn(&api)?;
    api.ask("DELETE", &path(kind_named(kind)?, ns, name), "", "application/json", None).map(drop)
}

/// Uma mudança pequena, que só diz os campos que mudam.
pub fn change(engine: &Engine, kind: &str, ns: &str, name: &str, fields: &Value) -> Result<()> {
    Api::open(engine)?.ask("PATCH", &path(kind_named(kind)?, ns, name), "application/merge-patch+json", "application/json", Some(fields)).map(drop)
}

pub fn run(engine: &Engine, command: KubeCmd) -> Result<i32> {
    match command {
        KubeCmd::On { porta, rede, servicos, porta_http, porta_https } => {
            println!("{}", turn_on(engine, Wish { port: porta, pods: rede, services: servicos, http: porta_http, https: porta_https, share: None })?);
            if State::read(engine).alive() && Config::read(engine).is_some_and(|c| c.join.is_none()) {
                println!("Para o kubectl: export KUBECONFIG={}", folder(engine).join("config").display());
            }
        }
        KubeCmd::Off => {
            turn_off(engine)?;
            println!("Kubernetes desligado. O que você criou continua guardado.");
        }
        KubeCmd::Invite { endereco } => {
            let line = invite(engine, endereco)?;
            println!("No outro servidor, use este comando. Ele serve para um servidor só e vale por 24 horas:\n\n  {line}\n");
            println!("Os servidores precisam se alcançar pelas portas 6444/tcp e 6445/udp.");
        }
        KubeCmd::Join { server, code, nome, endereco, porta_rede } => {
            let join = enter(engine, &server, &code, nome, endereco, porta_rede)?;
            println!("{}", turn_on(engine, Wish::default())?);
            println!("Para conferir, no gerente: rustdock kube get nodes (aqui é {})", join.name);
        }
        KubeCmd::Leave => {
            leave(engine)?;
            println!("Este servidor saiu do cluster. Os volumes dele continuam aqui: rustdock volume ls");
        }
        KubeCmd::Status => {
            let (state, config) = (State::read(engine), Config::read(engine));
            let shown = match state.state.as_str() {
                _ if !state.alive() => "o motor não está atendendo",
                "on" => "ligado",
                "starting" => "ligando",
                "stopping" => "desligando",
                "error" => "com problema",
                _ => "desligado",
            };
            println!("Kubernetes: {shown}");
            if !state.error.is_empty() {
                println!("  {}", state.error);
            }
            if let Some(j) = config.as_ref().and_then(|c| c.join.as_ref()) {
                println!("  Gerente:   {}\n  Este aqui: {}", j.server, j.name);
                return Ok(i32::from(state.state != "on"));
            }
            if let Some(c) = config.filter(|_| state.state == "on") {
                println!("  Endereço:  https://127.0.0.1:{}\n  Pods:      {}\n  Services:  {}\n  Sites:     portas {} e {}, quando há um Ingress\n  Kubectl:   {}", c.port, c.pods, c.services, c.http, c.https, folder(engine).join("config").display());
            }
            return Ok(i32::from(state.state != "on"));
        }
        KubeCmd::Reset { sim } => {
            ensure!(sim, "isto apaga tudo do cluster, até os volumes; confirme com `rustdock kube reset --sim`");
            reset(engine)?;
            println!("O cluster voltou a ser novo.");
        }
        KubeCmd::Config => print!("{}", Config::read(engine).ok_or_else(|| anyhow!("ligue primeiro com `rustdock kube on`"))?.kubeconfig(&authority(engine)?)),
        KubeCmd::Apply { file, namespace } => apply(engine, &file, &namespace, |line| println!("{line}"))?,
        KubeCmd::Delete { file, what, namespace } => {
            let api = Api::open(engine)?;
            learn(&api)?;
            let targets: Vec<(&Kind, String, String)> = match (&file, what.as_slice()) {
                (Some(file), []) => objects(file, &namespace)?.into_iter().rev().map(|(k, o)| (k, space(&o).to_string(), name(&o).to_string())).collect(),
                (None, [kind, names @ ..]) if !names.is_empty() => {
                    let kind = kind_named(kind)?;
                    names.iter().map(|n| (kind, namespace.clone(), n.clone())).collect()
                }
                _ => bail!("diga o tipo e o nome (`rustdock kube delete pod web`) ou um arquivo com -f"),
            };
            let mut code = 0;
            for (kind, ns, name) in targets {
                match api.ask("DELETE", &path(kind, &ns, &name), "", "application/json", None) {
                    Ok(_) => println!("{}/{name} apagado", kind.full_name()),
                    Err(e) => {
                        eprintln!("erro: {e:#}");
                        code = 1;
                    }
                }
            }
            return Ok(code);
        }
        KubeCmd::Get { kind, name, namespace, all } => {
            let api = Api::open(engine)?;
            learn(&api)?;
            let kinds: Vec<&Kind> = if kind == "all" { kinds::every().into_iter().filter(|k| k.in_all).collect() } else { kind.split(',').map(kind_named).collect::<Result<_>>()? };
            let mut some = false;
            for k in &kinds {
                let at = path(k, if all { "" } else { &namespace }, name.as_deref().unwrap_or(""));
                let table: Value = api.ask("GET", &at, "", "application/json;as=Table;v=v1;g=meta.k8s.io", None)?.json()?;
                if list(&table, "/rows").is_empty() {
                    continue;
                }
                if some {
                    println!();
                }
                if kinds.len() > 1 {
                    println!("{}:", k.kind);
                }
                print_table(&table, all && k.namespaced);
                some = true;
            }
            if !some {
                println!("Nada por aqui.");
            }
        }
        KubeCmd::Logs { pod, container, follow, tail, namespace } => {
            let api = Api::open(engine)?;
            let mut query = format!("follow={follow}");
            container.iter().for_each(|c| query.push_str(&format!("&container={}", safe(c))));
            tail.iter().for_each(|t| query.push_str(&format!("&tailLines={t}")));
            let mut from = api.ask("GET", &format!("{}/log?{query}", path(kinds::of("Pod"), &namespace, &pod)), "", "*/*", None)?;
            let (mut buffer, mut out) = ([0; 8192], std::io::stdout());
            loop {
                let n = from.read(&mut buffer)?;
                if n == 0 {
                    break;
                }
                out.write_all(&buffer[..n]).and_then(|()| out.flush())?;
            }
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        assert_eq!(path(kinds::of("Deployment"), "loja", "web"), "/apis/apps/v1/namespaces/loja/deployments/web");
        assert_eq!(path(kinds::of("Node"), "loja", ""), "/api/v1/nodes");
        assert_eq!(safe("a/../b?c"), "a%2F..%2Fb%3Fc");
    }
}
