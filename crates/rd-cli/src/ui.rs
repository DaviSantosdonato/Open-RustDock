//! Painel local (`rustdock ui`): um servidor HTTP mínimo em `127.0.0.1` que
//! serve uma página estática (embutida no binário) e uma API JSON para ver e
//! controlar contêineres, imagens, volumes e redes.
//!
//! Regras de segurança: só escuta em endereço local (o painel não tem login e
//! não pode ficar exposto na rede) e só aceita os métodos e ações conhecidos.

use std::io::Read;
use std::net::{SocketAddr, TcpListener, ToSocketAddrs};

use anyhow::{anyhow, bail, Result};
use rd_engine::container::ContainerRecord;
use rd_engine::engine::{state_view, Engine};
use rd_engine::util::{friendly_time, human_size, relative_time};
use serde_json::{json, Value};
use tiny_http::{Header, Method, Request, Response, Server};

use crate::args::UiArgs;
use crate::commands::open_engine;
use crate::table::one_line;

const INDEX_HTML: &str = include_str!("ui/index.html");
const APP_CSS: &str = include_str!("ui/app.css");
const APP_JS: &str = include_str!("ui/app.js");
const LOGO_SVG: &str = include_str!("ui/logo.svg");

const MAX_BODY: usize = 64 * 1024;

/// Só endereços de loopback: o painel não tem autenticação.
fn is_loopback_host(host: &str) -> bool {
    let h = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    matches!(h.as_str(), "127.0.0.1" | "localhost" | "::1")
}

fn bind_local(host: &str, port: u16) -> Result<(TcpListener, SocketAddr)> {
    if !is_loopback_host(host) {
        bail!(
            "o painel não tem autenticação e só escuta em endereços locais (127.0.0.1, localhost ou ::1); \
             para usar --host {host}, exponha por um túnel SSH ou proxy com autenticação"
        );
    }
    let addrs: Vec<SocketAddr> = (host.trim().trim_start_matches('[').trim_end_matches(']'), port)
        .to_socket_addrs()
        .map_err(|e| anyhow!("endereço inválido para escutar '{host}': {e}"))?
        .collect();
    let mut last_err = None;
    for addr in addrs {
        match TcpListener::bind(addr) {
            Ok(l) => {
                let local = l
                    .local_addr()
                    .map_err(|e| anyhow!("não deu para descobrir a porta do painel: {e}"))?;
                return Ok((l, local));
            }
            Err(e) => last_err = Some(e),
        }
    }
    Err(anyhow!(
        "não deu para escutar em {host}:{port}: {}",
        last_err.map(|e| e.to_string()).unwrap_or_else(|| "endereço sem resultado".into())
    ))
}

fn url_for(addr: SocketAddr) -> String {
    match addr {
        SocketAddr::V4(a) => format!("http://{}:{}", a.ip(), a.port()),
        SocketAddr::V6(a) => format!("http://[{}]:{}", a.ip(), a.port()),
    }
}

fn open_browser(url: &str) {
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("cmd")
            .args(["/C", "start", "", url])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(url).spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let has_display = std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some();
        if has_display {
            let _ = std::process::Command::new("xdg-open")
                .arg(url)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn();
        }
    }
    #[cfg(not(any(target_os = "windows", unix)))]
    {
        let _ = url;
    }
}

pub fn run(a: &UiArgs) -> Result<i32> {
    let (listener, addr) = bind_local(&a.host, a.port)?;
    let url = url_for(addr);
    let server = Server::from_listener(listener, None)
        .map_err(|e| anyhow!("não deu para iniciar o servidor do painel: {e}"))?;
    // Abre o armazenamento uma vez só: se estiver quebrado, é melhor falhar agora.
    let engine = open_engine()?;

    println!("Painel do Open RustDock em {url}");
    println!("  (só este computador; pressione Ctrl+C para fechar)");
    if a.no_open {
        println!("  abra o endereço acima no navegador");
    } else {
        open_browser(&url);
    }

    for request in server.incoming_requests() {
        if let Err(e) = handle(&engine, request) {
            eprintln!("aviso: erro ao atender uma requisição do painel: {e}");
        }
    }
    Ok(0)
}

fn header(name: &str, value: &str) -> Header {
    Header::from_bytes(name.as_bytes(), value.as_bytes()).expect("cabeçalho HTTP válido")
}

fn respond_text(request: Request, status: u16, content_type: &str, body: impl Into<String>) -> Result<()> {
    let mut resp = Response::from_string(body.into()).with_status_code(status);
    resp = resp.with_header(header("Content-Type", content_type));
    resp = resp.with_header(header("Cache-Control", "no-store"));
    resp = resp.with_header(header("X-Content-Type-Options", "nosniff"));
    // O painel é autocontido: nada de scripts ou fontes de fora.
    resp = resp.with_header(header(
        "Content-Security-Policy",
        "default-src 'self'; img-src 'self' data:; style-src 'self'; script-src 'self'; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
    ));
    request.respond(resp).map_err(|e| anyhow!("falha ao responder: {e}"))
}

fn respond_json(request: Request, status: u16, v: &Value) -> Result<()> {
    respond_text(request, status, "application/json; charset=utf-8", v.to_string())
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hi = (bytes[i + 1] as char).to_digit(16);
                let lo = (bytes[i + 2] as char).to_digit(16);
                match (hi, lo) {
                    (Some(h), Some(l)) => {
                        out.push((h * 16 + l) as u8);
                        i += 3;
                    }
                    _ => {
                        out.push(bytes[i]);
                        i += 1;
                    }
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Pega `chave=valor` da query string (valores já decodificados).
fn query_param(query: &str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key {
                return Some(percent_decode(v));
            }
        }
    }
    None
}

fn split_url(url: &str) -> (&str, &str) {
    match url.split_once('?') {
        Some((p, q)) => (p, q),
        None => (url, ""),
    }
}

fn handle(engine: &Engine, mut request: Request) -> Result<()> {
    let method = request.method().clone();
    let full = request.url().to_string();
    let (path, query) = split_url(&full);

    match (&method, path) {
        (Method::Get, "/") | (Method::Get, "/index.html") => {
            respond_text(request, 200, "text/html; charset=utf-8", INDEX_HTML)
        }
        (Method::Get, "/app.css") => respond_text(request, 200, "text/css; charset=utf-8", APP_CSS),
        (Method::Get, "/app.js") => {
            respond_text(request, 200, "text/javascript; charset=utf-8", APP_JS)
        }
        (Method::Get, "/logo.svg") => respond_text(request, 200, "image/svg+xml", LOGO_SVG),
        (Method::Get, "/favicon.ico") => {
            // Sem .ico próprio: manda o SVG como ícone.
            respond_text(request, 200, "image/svg+xml", LOGO_SVG)
        }
        (Method::Get, "/api/health") => respond_json(request, 200, &json!({"ok": true})),
        (Method::Get, "/api/state") => match snapshot(engine) {
            Ok(v) => respond_json(request, 200, &v),
            Err(e) => respond_json(request, 500, &json!({"ok": false, "error": e})),
        },
        (Method::Get, "/api/logs") => {
            let key = query_param(query, "key").unwrap_or_default();
            let tail = query_param(query, "tail")
                .and_then(|t| t.parse::<usize>().ok())
                .unwrap_or(400)
                .min(5000);
            if key.trim().is_empty() {
                return respond_json(request, 400, &json!({"ok": false, "error": "informe ?key=<contêiner>"}));
            }
            let mut out = String::new();
            match engine.container_logs(&key, Some(tail), false, &mut |line| {
                out.push_str(line);
                out.push('\n');
            }) {
                Ok(()) => respond_text(request, 200, "text/plain; charset=utf-8", out),
                Err(e) => respond_json(request, 404, &json!({"ok": false, "error": e.to_string()})),
            }
        }
        (Method::Post, "/api/action") => {
            let mut body = Vec::new();
            request
                .as_reader()
                .take(MAX_BODY as u64 + 1)
                .read_to_end(&mut body)
                .map_err(|e| anyhow!("não deu para ler o corpo da requisição: {e}"))?;
            if body.len() > MAX_BODY {
                return respond_json(request, 413, &json!({"ok": false, "error": "corpo grande demais"}));
            }
            let parsed: Value = match serde_json::from_slice(&body) {
                Ok(v) => v,
                Err(_) => return respond_json(request, 400, &json!({"ok": false, "error": "JSON inválido"})),
            };
            let action = parsed.get("action").and_then(|v| v.as_str()).unwrap_or("");
            let id = parsed.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let result = do_action(engine, action, id);
            match result {
                Ok(msg) => respond_json(request, 200, &json!({"ok": true, "message": msg})),
                Err(e) => respond_json(request, 400, &json!({"ok": false, "error": e})),
            }
        }
        (_, "/api/state") | (_, "/api/action") | (_, "/api/logs") => {
            respond_json(request, 405, &json!({"ok": false, "error": "método não permitido"}))
        }
        _ => respond_json(request, 404, &json!({"ok": false, "error": "rota não encontrada"})),
    }
}

fn do_action(engine: &Engine, action: &str, id: &str) -> std::result::Result<String, String> {
    let id = id.trim();
    let need_id = || -> std::result::Result<&str, String> {
        if id.is_empty() {
            Err("informe o id ou nome do contêiner".into())
        } else {
            Ok(id)
        }
    };
    match action {
        "start" => {
            let key = need_id()?;
            engine.start_container(key).map_err(|e| e.to_string())?;
            Ok(format!("contêiner {key} iniciado"))
        }
        "stop" => {
            let key = need_id()?;
            engine.stop_container(key, None).map_err(|e| e.to_string())?;
            Ok(format!("contêiner {key} parado"))
        }
        "restart" => {
            let key = need_id()?;
            engine.restart_container(key, None).map_err(|e| e.to_string())?;
            Ok(format!("contêiner {key} reiniciado"))
        }
        "remove" => {
            let key = need_id()?;
            // Pelo painel, remover à força (o usuário clicou no botão de remover).
            engine
                .remove_container(key, true, false)
                .map(|name| format!("contêiner {name} removido"))
                .map_err(|e| e.to_string())
        }
        "prune" => {
            // Limpeza conservadora: contêineres parados e blobs órfãos.
            let r = engine.prune(false, false).map_err(|e| e.to_string())?;
            Ok(format!(
                "limpeza: {} contêiner(es), {} imagem(ns), {} volume(s), {} blob(s) órfão(s); {} liberados",
                r.containers_removed,
                r.images_removed,
                r.volumes_removed,
                r.blobs_removed,
                human_size(r.bytes_reclaimed)
            ))
        }
        "" => Err("informe a ação (start, stop, restart, remove ou prune)".into()),
        other => Err(format!("ação desconhecida no painel: '{other}'")),
    }
}

fn container_json(c: &ContainerRecord) -> Value {
    let mut v = state_view(c);
    if let Some(obj) = v.as_object_mut() {
        obj.insert("created_rel".into(), json!(relative_time(&c.config.created)));
        obj.insert("created_nice".into(), json!(friendly_time(&c.config.created)));
        obj.insert(
            "mounts".into(),
            json!(c
                .config
                .mounts
                .iter()
                .map(|m| format!("{}:{}:{}", m.kind, m.source, m.target))
                .collect::<Vec<_>>()),
        );
        obj.insert(
            "command_short".into(),
            json!(crate::table::truncate(&one_line(&c.config.argv.join(" ")), 80)),
        );
    }
    v
}

/// Monta o retrato completo que o painel mostra (sem dados sensíveis: só o
/// nome do armazenamento, nunca credenciais).
pub fn snapshot(engine: &Engine) -> std::result::Result<Value, String> {
    let info = engine.info().map_err(|e| e.to_string())?;
    let containers: Vec<Value> = engine
        .list_containers(true)
        .map_err(|e| e.to_string())?
        .iter()
        .map(container_json)
        .collect();
    let images: Vec<Value> = engine
        .list_images()
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|i| {
            json!({
                "repository": i.repository,
                "name": i.name,
                "tag": i.tag,
                "id": i.id,
                "short_id": &i.id[..i.id.len().min(12)],
                "size": i.size,
                "size_human": human_size(i.size),
                "created": i.created,
                "created_rel": i.created.as_deref().map(relative_time),
                "platform": i.platform,
                "layers": i.layers,
            })
        })
        .collect();
    let volumes: Vec<Value> = engine
        .list_volumes()
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|v| {
            json!({
                "name": v.name,
                "size": v.size,
                "size_human": human_size(v.size),
                "in_use": v.in_use,
                "anonymous": v.anonymous,
                "created": v.created,
                "created_rel": relative_time(&v.created),
            })
        })
        .collect();
    let usage = engine.network_usage().unwrap_or_default();
    let networks: Vec<Value> = engine
        .list_networks()
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|n| {
            json!({
                "name": n.name,
                "kind": n.kind,
                "subnet": n.subnet,
                "gateway": n.gateway,
                "builtin": n.builtin,
                "containers": usage.get(&n.name).copied().unwrap_or(0),
            })
        })
        .collect();
    let df = engine.df().ok().map(|d| {
        json!({
            "total_bytes": d.total_bytes,
            "total_human": human_size(d.total_bytes),
            "images": d.images.len(),
            "containers": d.containers.len(),
            "volumes": d.volumes.len(),
        })
    });
    let runtime_ok = rd_engine::runtime::is_supported();
    Ok(json!({
        "ok": true,
        "info": {
            "version": info.version,
            "commit": info.commit,
            "os": info.os,
            "arch": info.arch,
            "kernel": info.kernel,
            "store": info.store,
            "runtime": info.runtime,
            "runtime_available": runtime_ok,
            "rootless": info.rootless,
            "cgroup": info.cgroup,
            "containers_running": info.containers_running,
            "containers_total": info.containers_total,
            "images": info.images,
            "volumes": info.volumes,
            "networks": info.networks,
        },
        "df": df,
        "containers": containers,
        "images": images,
        "volumes": volumes,
        "networks": networks,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_loopback_hosts() {
        assert!(is_loopback_host("127.0.0.1"));
        assert!(is_loopback_host("localhost"));
        assert!(is_loopback_host("::1"));
        assert!(is_loopback_host("[::1]"));
        assert!(!is_loopback_host("0.0.0.0"));
        assert!(!is_loopback_host("192.168.0.10"));
        assert!(!is_loopback_host("example.com"));
    }

    #[test]
    fn decodes_query_values() {
        assert_eq!(percent_decode("a%20b+c"), "a b c");
        assert_eq!(percent_decode("ol%C3%A1"), "olá");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%zz"), "%zz");
        assert_eq!(percent_decode("%2"), "%2");
        let q = "key=meu%20ct&tail=50";
        assert_eq!(query_param(q, "key").as_deref(), Some("meu ct"));
        assert_eq!(query_param(q, "tail").as_deref(), Some("50"));
        assert_eq!(query_param(q, "x"), None);
    }

    #[test]
    fn splits_url() {
        assert_eq!(split_url("/api/logs?key=a"), ("/api/logs", "key=a"));
        assert_eq!(split_url("/app.js"), ("/app.js", ""));
    }

    #[test]
    fn unknown_actions_fail_clearly() {
        // `do_action` com ação inválida não toca no motor.
        let engine = Engine::open_at(std::env::temp_dir().join(format!("rustdock-ui-test-{}", std::process::id())));
        let engine = match engine {
            Ok(e) => e,
            Err(_) => return,
        };
        let err = do_action(&engine, "explodir", "x").unwrap_err();
        assert!(err.contains("desconhecida"));
        assert!(do_action(&engine, "", "").unwrap_err().contains("ação"));
    }
}
