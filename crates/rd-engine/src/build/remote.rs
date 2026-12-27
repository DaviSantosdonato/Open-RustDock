//! Arquivos que vêm de um endereço, no lugar de uma pasta do computador.

use std::fs;
use std::path::Path;

use rd_core::error::{Error, Result};
use rd_core::git::Repo;
use rd_core::layer::{copy_tree, extract_layer};

use super::files::Source;
use super::Client;
use crate::Engine;

/// Um repositório privado usa o segredo `GIT_AUTH_TOKEN`, como no Docker.
pub fn clone_repo(engine: &Engine, repo: &Repo, client: Option<&dyn Client>, to: &Path) -> Result<()> {
    let host = repo.url.split('/').nth(2).unwrap_or_default();
    let mut token = None;
    // Por uma conexão aberta a chave iria à vista de todos.
    if let Some(client) = client.filter(|_| repo.url.starts_with("https://")) {
        for id in [format!("GIT_AUTH_TOKEN.{host}"), "GIT_AUTH_TOKEN".into()] {
            token = token.or(client.secret(&id)?);
        }
    }
    let token = token.map(|t| String::from_utf8_lossy(&t).trim().to_string());
    engine.registry.clone_repo(repo, token.as_deref(), to).map(drop)
}

/// Traz para `to`, que não existe, um repositório, um `.tar` ou só um
/// Dockerfile.
pub fn download(engine: &Engine, address: &str, client: Option<&dyn Client>, to: &Path) -> Result<()> {
    if let Some(repo) = Repo::read(address) {
        return clone_repo(engine, &repo?, client, to);
    }
    if !address.starts_with("http://") && !address.starts_with("https://") {
        return Err(Error::other(format!("'{address}': use uma pasta, https:// ou docker-image://imagem")));
    }
    let file = to.with_extension("arquivo");
    let result = engine.registry.fetch(address, &file).and_then(|_| open(&file, to));
    let _ = fs::remove_file(&file);
    result
}

/// Um `.tar` vira a pasta; outra coisa é tratada como o próprio Dockerfile.
pub fn open(file: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to).map_err(|e| Error::io(to, e))?;
    if Source::file("contexto", file.into()).archive()?.is_none() {
        return copy_tree(file, &to.join("Dockerfile"));
    }
    extract_layer(fs::File::open(file).map_err(|e| Error::io(file, e))?, to, None).map(drop)
}
