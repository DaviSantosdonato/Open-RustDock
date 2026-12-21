use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::digest::Digest;
use crate::error::{Error, Result};

pub const DOCKER_HUB: &str = "docker.io";
pub const DOCKER_HUB_API: &str = "registry-1.docker.io";

/// Uma referência de imagem: `[registro/]repositório[:tag][@digest]`.
///
/// Regras de normalização iguais às do Docker:
/// - `alpine` vira `docker.io/library/alpine:latest`
/// - `minha/app` vira `docker.io/minha/app:latest`
/// - `localhost:5000/app` mantém o registro local
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Reference {
    /// Host do registro, sem esquema: `docker.io`, `ghcr.io`, `localhost:5000`.
    pub registry: String,
    /// Caminho do repositório: `library/alpine`, `minha/app`.
    pub repository: String,
    pub tag: Option<String>,
    pub digest: Option<Digest>,
}

impl Reference {
    pub fn parse(input: &str) -> Result<Self> {
        let raw = input.trim();
        if raw.is_empty() {
            return Err(Error::InvalidReference(input.to_string()));
        }
        if raw.contains("://") || raw.contains(char::is_whitespace) {
            return Err(Error::InvalidReference(input.to_string()));
        }

        // Separa o digest primeiro (o `@` pode vir depois da tag).
        let (name_and_tag, digest) = match raw.split_once('@') {
            Some((left, right)) => {
                let d: Digest = right
                    .parse()
                    .map_err(|_| Error::InvalidReference(input.to_string()))?;
                (left, Some(d))
            }
            None => (raw, None),
        };

        // A tag é o `:` depois da última `/`.
        let last_slash = name_and_tag.rfind('/');
        let tag = match name_and_tag.rfind(':') {
            Some(pos) if last_slash.map(|s| pos > s).unwrap_or(true) => {
                let t = &name_and_tag[pos + 1..];
                if t.is_empty() || t.len() > 128 {
                    return Err(Error::InvalidReference(input.to_string()));
                }
                Some(t.to_string())
            }
            _ => None,
        };
        let name = match tag {
            Some(ref t) => &name_and_tag[..name_and_tag.len() - t.len() - 1],
            None => name_and_tag,
        };
        if name.is_empty() {
            return Err(Error::InvalidReference(input.to_string()));
        }

        // O primeiro componente é um registro se tiver `.` ou `:` ou for `localhost`.
        let (registry, repository) = match name.split_once('/') {
            Some((first, rest)) if first.contains('.') || first.contains(':') || first == "localhost" => {
                (first.to_ascii_lowercase(), rest.to_string())
            }
            _ => (DOCKER_HUB.to_string(), name.to_string()),
        };

        let repository = if registry == DOCKER_HUB && !repository.contains('/') {
            format!("library/{repository}")
        } else {
            repository.to_ascii_lowercase()
        };
        if repository.is_empty() || repository.split('/').any(|c| c.is_empty() || c == "." || c == "..") {
            return Err(Error::InvalidReference(input.to_string()));
        }

        let mut reference = Reference { registry, repository, tag, digest };
        if reference.tag.is_none() && reference.digest.is_none() {
            reference.tag = Some("latest".to_string());
        }
        Ok(reference)
    }

    /// Endereço do registro para falar HTTP (o Hub usa `registry-1.docker.io`).
    pub fn api_host(&self) -> &str {
        if self.registry == DOCKER_HUB {
            DOCKER_HUB_API
        } else {
            &self.registry
        }
    }

    /// Nome canônico sem tag: `docker.io/library/alpine`.
    pub fn name(&self) -> String {
        format!("{}/{}", self.registry, self.repository)
    }

    /// Nome amigável para mostrar na tela: `alpine`, `minha/app`, `ghcr.io/x/y`.
    pub fn short_name(&self) -> String {
        let repo = if self.registry == DOCKER_HUB {
            self.repository.strip_prefix("library/").unwrap_or(&self.repository)
        } else {
            return format!("{}/{}", self.registry, self.repository);
        };
        repo.to_string()
    }

    /// `nome:tag` amigável (ou `nome@sha256:...` quando só há digest).
    pub fn display(&self) -> String {
        let base = self.short_name();
        match (&self.tag, &self.digest) {
            (Some(t), Some(d)) => format!("{base}:{t}@{d}"),
            (Some(t), None) => format!("{base}:{t}"),
            (None, Some(d)) => format!("{base}@{d}"),
            (None, None) => base,
        }
    }

    /// O que vai depois de `/manifests/` ou `/blobs/`.
    pub fn reference_or_tag(&self) -> String {
        if let Some(d) = &self.digest {
            d.encoded()
        } else {
            self.tag.clone().unwrap_or_else(|| "latest".to_string())
        }
    }

    /// A mesma referência com outra tag, sem digest.
    pub fn with_tag(&self, tag: &str) -> Reference {
        Reference {
            registry: self.registry.clone(),
            repository: self.repository.clone(),
            tag: Some(tag.to_string()),
            digest: None,
        }
    }

    pub fn with_digest(&self, digest: Digest) -> Reference {
        Reference { digest: Some(digest), ..self.clone() }
    }

    /// É uma referência local ao registro (para permitir HTTP sem TLS em testes).
    pub fn is_local_registry(&self) -> bool {
        let host = self.registry.split(':').next().unwrap_or(&self.registry);
        host == "localhost" || host == "127.0.0.1" || host == "::1" || host == "[::1]"
    }
}

impl fmt::Display for Reference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.name())?;
        if let Some(t) = &self.tag {
            write!(f, ":{t}")?;
        }
        if let Some(d) = &self.digest {
            write!(f, "@{d}")?;
        }
        Ok(())
    }
}

impl FromStr for Reference {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self> {
        Reference::parse(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(s: &str) -> Reference {
        Reference::parse(s).unwrap()
    }

    #[test]
    fn normalizes_docker_hub() {
        let a = r("alpine");
        assert_eq!(a.registry, "docker.io");
        assert_eq!(a.repository, "library/alpine");
        assert_eq!(a.tag.as_deref(), Some("latest"));
        assert_eq!(a.short_name(), "alpine");
        assert_eq!(a.display(), "alpine:latest");

        let b = r("minha/app:1.2");
        assert_eq!(b.repository, "minha/app");
        assert_eq!(b.api_host(), "registry-1.docker.io");
        assert_eq!(b.display(), "minha/app:1.2");
    }

    #[test]
    fn keeps_other_registries_and_ports() {
        let c = r("localhost:5000/teste:v1");
        assert_eq!(c.registry, "localhost:5000");
        assert_eq!(c.repository, "teste");
        assert_eq!(c.tag.as_deref(), Some("v1"));
        assert!(c.is_local_registry());

        let d = r("ghcr.io/openworld-lab/app@sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(d.registry, "ghcr.io");
        assert_eq!(d.repository, "openworld-lab/app");
        assert!(d.tag.is_none());
        assert!(d.digest.is_some());
        assert_eq!(d.reference_or_tag().split(':').next(), Some("sha256"));
    }

    #[test]
    fn tag_with_port_and_digest() {
        let e = r("localhost:5000/x:tag");
        assert_eq!(e.registry, "localhost:5000");
        assert_eq!(e.tag.as_deref(), Some("tag"));
        assert_eq!(e.name(), "localhost:5000/x");
    }

    #[test]
    fn rejects_garbage() {
        assert!(Reference::parse("").is_err());
        assert!(Reference::parse("http://x/y").is_err());
        assert!(Reference::parse("alpine:bad tag").is_err());
        assert!(Reference::parse("a@sha256:xyz").is_err());
        assert!(Reference::parse("host/").is_err());
    }

    #[test]
    fn display_roundtrip() {
        for s in ["alpine:3.20", "ghcr.io/a/b:v2", "localhost:5000/teste:v1"] {
            let a = r(s);
            let b = r(&a.display());
            assert_eq!(a.name(), b.name());
            assert_eq!(a.tag, b.tag);
        }
    }
}
