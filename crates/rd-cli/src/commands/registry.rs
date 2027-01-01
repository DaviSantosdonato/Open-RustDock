//! Conversa com os registros: baixar, enviar, buscar e entrar.

use std::io::IsTerminal;

use anyhow::{bail, Context, Result};
use rd_core::reference::Reference;
use rd_engine::Engine;

use crate::args::{LoginArgs, LogoutArgs, PullArgs, PushArgs, SearchArgs};
use crate::output::{ask, read_line, short_id, short_line, Progress, Table};

pub fn pull(engine: &Engine, a: &PullArgs) -> Result<i32> {
    let mut progress = Progress::default();
    let image = engine.pull(&a.image, a.platform.as_deref(), &mut |e| progress.event(e))?;
    drop(progress);
    let layers = image.manifest.layers.len();
    println!("imagem baixada: {}", image.reference.display());
    println!("id: {}", short_id(image.config_digest.hex()));
    println!("manifesto: {}", image.manifest_digest.encoded());
    println!("camadas: {layers} ({} baixadas agora, {} já estavam aqui)", image.layers_downloaded, layers.saturating_sub(image.layers_downloaded));
    Ok(0)
}

pub fn push(engine: &Engine, a: &PushArgs) -> Result<i32> {
    let name = Reference::parse(&a.image)?;
    if name.tag.is_none() && name.digest.is_none() {
        bail!("diga também a tag, como {}:1.0", a.image);
    }
    let mut progress = Progress::default();
    let digest = engine.push(&a.image, &mut |e| progress.event(e))?;
    drop(progress);
    println!("imagem enviada: {}", name.display());
    println!("digest: {}", digest.encoded());
    Ok(0)
}

pub fn search(engine: &Engine, a: &SearchArgs) -> Result<i32> {
    if a.list_tags {
        return tags(engine, a);
    }
    let found = engine.registry.search(&a.query, a.limit.into(), 1)?.list;
    if found.is_empty() {
        println!("nenhuma imagem encontrada para '{}'", a.query);
        return Ok(0);
    }
    let mut table = Table::new(["NOME", "DESCRIÇÃO", "ESTRELAS", "DOWNLOADS", "OFICIAL"], &[2, 3]);
    for r in &found {
        let official = if r.official { "sim" } else { "-" };
        table.row([r.name.clone(), short_line(&r.description, 60), r.stars.to_string(), rounded(r.pulls), official.into()]);
    }
    table.print();
    Ok(0)
}

/// O Docker Hub conta o tamanho e a data; os outros registros, só os nomes.
fn tags(engine: &Engine, a: &SearchArgs) -> Result<i32> {
    let r = Reference::parse(&a.query)?;
    if r.registry != rd_core::reference::DOCKER_HUB {
        engine.registry.tag_names(&r)?.iter().take(a.limit.into()).for_each(|t| println!("{t}"));
        return Ok(0);
    }
    let found = engine.registry.tags(&r.short_name(), "", a.limit.into(), 1)?;
    let mut table = Table::new(["VERSÃO", "TAMANHO", "ENVIADA", "PLATAFORMAS"], &[1]);
    for t in &found.list {
        let size = if t.size > 0 { rd_engine::util::human_size(t.size) } else { "-".into() };
        table.row([t.name.clone(), size, t.updated.get(..10).unwrap_or("-").into(), short_line(&t.platforms.join(", "), 60)]);
    }
    table.print();
    if found.total > found.list.len() as u64 {
        println!("e mais {} versões", found.total - found.list.len() as u64);
    }
    Ok(0)
}

fn rounded(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..1_000_000 => format!("{:.1} mil", n as f64 / 1e3),
        1_000_000..1_000_000_000 => format!("{:.1} mi", n as f64 / 1e6),
        _ => format!("{:.1} bi", n as f64 / 1e9),
    }
}

/// O endereço do registro, sem `https://` nem caminho.
fn server(text: &str) -> Result<&str> {
    let text = text.trim();
    let host = text.strip_prefix("https://").or_else(|| text.strip_prefix("http://")).unwrap_or(text);
    match host.split('/').next().unwrap_or_default() {
        "" => bail!("diga o endereço do registro, como docker.io ou ghcr.io"),
        "index.docker.io" | "registry-1.docker.io" | "registry.hub.docker.com" | "hub.docker.com" => Ok("docker.io"),
        host => Ok(host),
    }
}

pub fn login(engine: &Engine, a: LoginArgs) -> Result<i32> {
    let server = server(&a.server)?;
    if server != rd_core::reference::DOCKER_HUB && !server.starts_with("localhost") && !server.starts_with("127.") {
        crate::team::login::trust_hub(engine.store.root(), server, a.confere.as_deref(), a.password_stdin)?;
    }
    let terminal = std::io::stdin().is_terminal();
    let user = match a.username {
        Some(user) => user,
        None if terminal => ask("Usuário: ")?,
        None => bail!("informe o usuário com -u"),
    };
    let password = match a.password {
        Some(password) => password,
        None if a.password_stdin => read_line()?,
        None if terminal => rpassword::prompt_password("Senha: ").context("não deu para ler a senha")?,
        None => bail!("informe a senha com --password-stdin"),
    };
    let user = user.trim();
    if user.is_empty() || password.is_empty() {
        bail!("o usuário e a senha não podem ficar vazios");
    }
    engine.login(server, user, &password)?;
    println!("Login feito em {server} (usuário {user})");
    Ok(0)
}

pub fn logout(engine: &Engine, a: &LogoutArgs) -> Result<i32> {
    let server = server(&a.server)?;
    match engine.logout(server)? {
        true => println!("Login removido de {server}"),
        false => println!("Não havia login em {server}"),
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_names() {
        assert_eq!(server("https://ghcr.io/dono/").unwrap(), "ghcr.io");
        assert_eq!(server(" index.docker.io/v1/ ").unwrap(), "docker.io");
        assert_eq!(server("localhost:5055").unwrap(), "localhost:5055");
        assert!(server("https://").is_err());
    }

    #[test]
    fn rounds_big_numbers() {
        assert_eq!([999, 1_500, 2_000_000, 12_300_000_000].map(rounded), ["999", "1.5 mil", "2.0 mi", "12.3 bi"]);
    }
}
