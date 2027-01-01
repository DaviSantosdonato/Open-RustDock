//! `rustdock team login`: o lado de quem entra, em qualquer computador.

use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use reqwest::blocking::{Client, ClientBuilder};
use serde_json::{json, Value};

use super::{keep_secret, print, PORT};

pub struct Ask {
    pub server: String,
    pub print: Option<String>,
    pub user: Option<String>,
    pub password_stdin: bool,
    pub folder: PathBuf,
}

fn client() -> ClientBuilder {
    Client::builder().timeout(Duration::from_secs(60)).redirect(reqwest::redirect::Policy::none())
}

fn read(response: reqwest::blocking::Response) -> Result<(u16, Value)> {
    let status = response.status().as_u16();
    let view: Value = response.json().context("a resposta não é de um Open RustDock com login da empresa")?;
    ensure!(status < 300, "{}", view["message"].as_str().unwrap_or("o servidor recusou"));
    Ok((status, view))
}

fn line(question: &str) -> Result<String> {
    print!("{question}");
    std::io::stdout().flush()?;
    let mut text = String::new();
    std::io::stdin().read_line(&mut text)?;
    Ok(text.trim_end_matches(['\r', '\n']).into())
}

/// O servidor faz o próprio certificado. Na primeira vez, a pessoa confere o
/// código dele; depois, vale o que ficou guardado.
fn trust(at: &str, ask: &Ask) -> Result<String> {
    if let (Ok(known), None) = (std::fs::read_to_string(ask.folder.join("ca.pem")), &ask.print) {
        return Ok(known);
    }
    // Ainda não se sabe com quem se fala: daqui só sai o certificado.
    let (_, view) = read(client().danger_accept_invalid_certs(true).build()?.get(format!("{at}/login")).send().with_context(|| format!("falar com {at}"))?)?;
    let ca = view["ca"].as_str().context("o servidor não mandou o certificado")?.to_string();
    confirm(&ca, ask.print.as_deref(), ask.password_stdin, "rustdock team sso status")?;
    Ok(ca)
}

/// É mesmo o servidor que a pessoa quer? `place` é onde quem cuida dele vê o
/// código.
fn confirm(ca: &str, wanted: Option<&str>, quiet: bool, place: &str) -> Result<()> {
    let found = print(ca.trim().as_bytes());
    match wanted {
        Some(wanted) => ensure!(wanted.trim().eq_ignore_ascii_case(&found), "este não é o servidor certo, ou ele foi refeito. O código dele é {found}"),
        None if std::io::stdin().is_terminal() && !quiet => {
            println!("Código deste servidor: {found}");
            println!("Quem cuida dele vê o mesmo código em: {place}");
            ensure!(matches!(line("É igual? (sim/não) ")?.to_lowercase().as_str(), "s" | "sim"), "nada foi enviado");
        }
        None => bail!("confira o código do servidor com quem cuida dele e diga --confere {found}"),
    }
    Ok(())
}

/// O Hub de um time faz o próprio certificado. Antes de mandar uma senha para
/// ele, a pessoa confere o código; os outros registros passam direto.
pub fn trust_hub(store: &Path, server: &str, wanted: Option<&str>, quiet: bool) -> Result<()> {
    let at = format!("https://{server}");
    if wanted.is_none() && (!rd_core::registry::trust::known(store, server)?.is_empty() || client().build()?.get(format!("{at}/v2/")).send().is_ok()) {
        return Ok(());
    }
    // Ainda não se sabe com quem se fala: daqui só sai o pedido do certificado.
    let answer = client().danger_accept_invalid_certs(true).build()?.get(format!("{at}/ca.crt")).send();
    let ca = answer.ok().filter(|r| r.status() == 200).and_then(|r| {
        let mut text = String::new();
        r.take(64 * 1024).read_to_string(&mut text).ok().map(|_| text)
    });
    match ca.filter(|ca| ca.contains("BEGIN CERTIFICATE")) {
        Some(ca) => {
            confirm(&ca, wanted, quiet, "rustdock hub status")?;
            Ok(rd_core::registry::trust::keep(store, server, ca.as_bytes())?)
        }
        None if wanted.is_some() => bail!("{server} não respondeu como o Hub de um time; confira o endereço e se ele está aberto com `rustdock hub on --rede`"),
        // Não é um Hub nosso: o motivo certo aparece ao entrar.
        None => Ok(()),
    }
}

pub fn run(ask: &Ask) -> Result<i32> {
    let place = ask.server.trim_start_matches("https://").trim_start_matches("tcp://").trim_end_matches('/');
    let place = if place.rsplit_once(':').is_some_and(|(_, p)| p.parse::<u16>().is_ok()) { place.to_string() } else { format!("{place}:{PORT}") };
    let at = format!("https://{place}");
    let ca = trust(&at, ask)?;
    let http = client().tls_built_in_root_certs(false).add_root_certificate(reqwest::Certificate::from_pem(ca.as_bytes())?).build()?;
    let post = |what: &str, body: Value| -> Result<(u16, Value)> {
        read(http.post(format!("{at}/login/{what}")).json(&body).send().with_context(|| format!("falar com {at}"))?)
    };
    let (_, first) = post("start", json!({}))?;
    let done = if first["kind"] == "ldap" {
        let user = ask.user.clone().map_or_else(|| line("Usuário: "), Ok)?;
        let password = if ask.password_stdin { line("")? } else { rpassword::prompt_password("Senha: ").context("não deu para ler a senha")? };
        post("password", json!({"user": user, "password": password}))?.1
    } else {
        let text = |name: &str| first[name].as_str().unwrap_or_default();
        println!("Abra {} e digite o código {}", text("url"), text("code"));
        if !text("whole").is_empty() {
            println!("Ou abra direto: {}", text("whole"));
        }
        let mut wait = first["every"].as_u64().unwrap_or(5);
        loop {
            std::thread::sleep(Duration::from_secs(wait.clamp(1, 60)));
            match post("wait", json!({"id": first["id"]}))? {
                (202, v) => wait = v["wait"].as_u64().unwrap_or(5),
                (_, v) => break v,
            }
        }
    };
    save(&ask.folder, &done, &place)
}

fn save(folder: &Path, done: &Value, place: &str) -> Result<i32> {
    for (file, name) in [("ca.pem", "ca"), ("cert.pem", "cert"), ("key.pem", "key")] {
        keep_secret(&folder.join(file), done[name].as_str().context("a chave veio incompleta")?.as_bytes())?;
    }
    let text = |name: &str| done[name].as_str().unwrap_or_default();
    let group = if text("team").is_empty() { String::new() } else { format!(", na equipe {}", text("team")) };
    println!("{} entrou como {}{group}. A chave vale por {} horas.", text("name"), text("role"), done["hours"]);
    println!("Para usar o programa docker:\n");
    let folder = folder.display();
    if cfg!(windows) {
        println!("  $env:DOCKER_HOST=\"tcp://{place}\"; $env:DOCKER_TLS_VERIFY=\"1\"; $env:DOCKER_CERT_PATH=\"{folder}\"");
    } else {
        println!("  export DOCKER_HOST=tcp://{place} DOCKER_TLS_VERIFY=1 DOCKER_CERT_PATH=\"{folder}\"");
    }
    Ok(0)
}

/// A pasta de sempre para este servidor: entrar de novo troca a chave nela.
pub fn folder(server: &str) -> PathBuf {
    let name: String = server.trim_start_matches("https://").trim_start_matches("tcp://").chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' { c } else { '_' }).collect();
    rd_core::auth::home_dir().join(".rustdock-entradas").join(name.trim_matches(['.', '_']))
}
