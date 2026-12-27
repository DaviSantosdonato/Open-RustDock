//! Quem pede o build: de onde vêm os arquivos, os segredos e os logins, e para
//! onde vai o resultado quando ele não é uma imagem.

use std::collections::BTreeMap;
use std::fmt::Debug;
use std::fs;
use std::path::{Path, PathBuf};

use rd_core::error::{Error, Result};
use rd_core::layer::copy_tree;

pub trait Client: Debug + Send + Sync {
    /// Traz os arquivos do contexto `name` e diz onde ficaram. `paths` são os
    /// que o Dockerfile cita; sem eles, vem tudo.
    fn files(&self, name: &str, _paths: Option<&[String]>) -> Result<PathBuf> {
        Err(Error::other(format!("o contexto '{name}' não existe")))
    }

    fn secret(&self, _id: &str) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }

    /// O socket de um agente SSH.
    fn agent(&self, _id: &str) -> Result<Option<PathBuf>> {
        Ok(None)
    }

    fn login(&self, _registry: &str) -> Result<Option<(String, String)>> {
        Ok(None)
    }

    /// Quer os arquivos prontos, além da imagem ou no lugar dela.
    fn wants_files(&self) -> bool {
        false
    }

    fn export(&self, _root: &Path) -> Result<()> {
        Ok(())
    }

    /// Quem pediu desistiu.
    fn stopped(&self) -> bool {
        false
    }
}

/// Um `--build-context`: vale no lugar da imagem ou etapa com o mesmo nome.
#[derive(Clone, Debug)]
pub enum Context {
    /// Um repositório git ou um .tar da internet.
    Address(String),
    Image(String),
    Folder(PathBuf),
    /// Quem pediu o build entrega quando precisar.
    Client,
}

impl Context {
    pub fn read(value: &str) -> Result<Context> {
        if let Some(image) = value.strip_prefix("docker-image://") {
            return Ok(Context::Image(image.into()));
        }
        if is_address(value) {
            return Ok(Context::Address(value.into()));
        }
        let folder = fs::canonicalize(value).map_err(|e| Error::io(value, e))?;
        if !folder.is_dir() {
            return Err(Error::other(format!("{value} não é uma pasta")));
        }
        Ok(Context::Folder(folder))
    }
}

pub fn is_address(text: &str) -> bool {
    text.contains("://") || text.starts_with("git@")
}

#[derive(Clone, Debug)]
pub enum Secret {
    File(PathBuf),
    Env(String),
    /// O valor já veio junto.
    Text(String),
}

/// Quem pede está neste computador.
#[derive(Clone, Debug, Default)]
pub struct Local {
    pub secrets: BTreeMap<String, Secret>,
    pub agents: BTreeMap<String, PathBuf>,
    pub output: Option<PathBuf>,
    /// `output` é um arquivo .tar, e não uma pasta.
    pub tar: bool,
}

impl Local {
    /// `id=nome,src=arquivo` ou `id=nome,env=VARIÁVEL`. Só com o nome, vale a
    /// variável ou o arquivo que se chama assim.
    pub fn add_secret(&mut self, text: &str) -> Result<()> {
        let parts: BTreeMap<&str, &str> = text.split(',').map(|p| p.split_once('=').unwrap_or(("id", p))).collect();
        let get = |names: &[&str]| names.iter().find_map(|n| parts.get(n)).copied().filter(|v| !v.is_empty());
        if let Some(other) = parts.keys().find(|k| !matches!(**k, "id" | "src" | "source" | "env" | "type")) {
            return Err(Error::other(format!("segredo: não existe a opção '{other}'")));
        }
        let (file, env) = (get(&["src", "source"]), get(&["env"]));
        let id = get(&["id"]).or(env).or_else(|| file.and_then(|f| Path::new(f).file_name()?.to_str()));
        let id = id.ok_or_else(|| Error::other("segredo: use id=nome,src=arquivo ou id=nome,env=VARIÁVEL"))?;
        let secret = match (file, env.or((get(&["type"]) == Some("env")).then_some(id))) {
            (Some(_), Some(_)) => return Err(Error::other(format!("segredo {id}: use src= ou env=, não os dois"))),
            (Some(file), None) => Secret::File(file.into()),
            (None, Some(env)) => Secret::Env(env.into()),
            (None, None) if std::env::var_os(id).is_some() => Secret::Env(id.into()),
            (None, None) => Secret::File(id.into()),
        };
        if let Secret::File(path) = &secret {
            fs::metadata(path).map_err(|e| Error::io(path, e))?;
        }
        self.secrets.insert(id.into(), secret);
        Ok(())
    }

    /// `pasta`, `type=local,dest=pasta` ou `type=tar,dest=arquivo`.
    pub fn set_output(&mut self, text: &str) -> Result<()> {
        let parts: BTreeMap<&str, &str> = text.split(',').filter_map(|p| p.split_once('=')).collect();
        let dest = if parts.is_empty() { Some(text) } else { parts.get("dest").or(parts.get("output")).copied() };
        let dest = dest.filter(|d| !d.is_empty() && *d != "-").ok_or_else(|| Error::other("saída: diga onde gravar com dest="))?;
        self.tar = match parts.get("type").copied().unwrap_or("local") {
            "local" => false,
            "tar" => true,
            other => return Err(Error::other(format!("saída: type={other} ainda não funciona; use local, tar ou `rustdock save`"))),
        };
        self.output = Some(dest.into());
        Ok(())
    }

    /// `default` ou `nome=socket`.
    pub fn add_agent(&mut self, text: &str) -> Result<()> {
        let (id, path) = text.split_once('=').unwrap_or((text, ""));
        let path = match path {
            "" => std::env::var_os("SSH_AUTH_SOCK").map(PathBuf::from).ok_or_else(|| Error::other("ssh: falta um agente; confira o SSH_AUTH_SOCK"))?,
            path => path.into(),
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::FileTypeExt;
            if !fs::metadata(&path).map_err(|e| Error::io(&path, e))?.file_type().is_socket() {
                return Err(Error::other(format!("ssh: {} não é um agente; carregue a chave com ssh-add e use --ssh default", path.display())));
            }
        }
        self.agents.insert(if id.is_empty() { "default" } else { id }.into(), path);
        Ok(())
    }
}

impl Client for Local {
    fn secret(&self, id: &str) -> Result<Option<Vec<u8>>> {
        match self.secrets.get(id) {
            Some(Secret::File(path)) => fs::read(path).map(Some).map_err(|e| Error::io(path, e)),
            Some(Secret::Env(name)) => Ok(std::env::var(name).ok().map(String::into_bytes)),
            Some(Secret::Text(text)) => Ok(Some(text.clone().into_bytes())),
            None => Ok(None),
        }
    }

    fn wants_files(&self) -> bool {
        self.output.is_some()
    }

    fn agent(&self, id: &str) -> Result<Option<PathBuf>> {
        Ok(self.agents.get(id).cloned())
    }

    fn export(&self, root: &Path) -> Result<()> {
        let Some(to) = &self.output else { return Ok(()) };
        if self.tar {
            return write_tar(root, to);
        }
        fs::create_dir_all(to).map_err(|e| Error::io(to, e))?;
        copy_tree(root, to)
    }
}

/// A pasta inteira em um .tar, com os links como estão.
pub fn write_tar(root: &Path, to: &Path) -> Result<()> {
    let write = || {
        let mut tar = tar::Builder::new(std::io::BufWriter::new(fs::File::create(to)?));
        tar.follow_symlinks(false);
        tar.append_dir_all(".", root)?;
        tar.into_inner()?.into_inner().map(drop).map_err(std::io::IntoInnerError::into_error)
    };
    write().map_err(|e| Error::io(to, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_secrets() {
        let mut local = Local::default();
        let file = std::env::temp_dir().join(format!("rd-segredo-{}", rd_core::store::random_hex(6)));
        fs::write(&file, "abc").unwrap();
        local.add_secret(&format!("id=a,src={}", file.display())).unwrap();
        local.add_secret("id=b,env=PATH").unwrap();
        local.add_secret("PATH").unwrap();
        assert_eq!(local.secret("a").unwrap().unwrap(), b"abc");
        assert_eq!(local.secret("b").unwrap(), local.secret("PATH").unwrap());
        assert!(local.secret("c").unwrap().is_none());
        for bad in ["id=x", "id=x,src=/nao/existe", "id=x,env=A,src=b", "id=x,cor=azul"] {
            assert!(local.add_secret(bad).is_err(), "{bad}");
        }
        fs::remove_file(file).unwrap();
        local.set_output("saida").unwrap();
        assert!(local.wants_files() && !local.tar);
        local.set_output("type=tar,dest=a.tar").unwrap();
        assert!(local.tar && local.set_output("type=oci,dest=a").is_err() && local.set_output("type=local").is_err());
    }
}
