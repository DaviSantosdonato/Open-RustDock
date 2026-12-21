use std::fmt;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// `linux/amd64`, `linux/arm64/v8`, `linux/arm/v7`…
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Platform {
    pub os: String,
    pub architecture: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
}

impl Platform {
    pub fn new(os: &str, architecture: &str, variant: Option<&str>) -> Self {
        Platform {
            os: os.to_string(),
            architecture: architecture.to_string(),
            variant: variant.map(|v| v.to_string()),
        }
    }

    /// A plataforma deste computador. Para contêineres o padrão é Linux:
    /// mesmo no Windows, o motor roda contêineres Linux (via WSL 2).
    pub fn host() -> Self {
        let arch = host_arch();
        Platform { os: "linux".into(), architecture: arch, variant: host_variant() }
    }

    /// Casa com um descritor de plataforma do índice OCI.
    pub fn matches(&self, os: &str, arch: &str, variant: Option<&str>) -> bool {
        if self.os != os || self.architecture != arch {
            return false;
        }
        match (&self.variant, variant) {
            (Some(a), Some(b)) => a == b,
            // arm64 sem variante e arm64/v8 são a mesma coisa na prática
            (None, _) | (_, None) => {
                let norm = |v: Option<&str>| match v {
                    None => "v8".to_string(),
                    Some(x) => x.to_string(),
                };
                self.architecture == "arm64" || norm(self.variant.as_deref()) == norm(variant)
            }
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        let mut parts = s.split('/');
        let os = parts.next().unwrap_or("");
        let arch = parts.next().ok_or_else(|| Error::InvalidPlatform(s.to_string()))?;
        let variant = parts.next();
        if os.is_empty() || arch.is_empty() || parts.next().is_some() {
            return Err(Error::InvalidPlatform(s.to_string()));
        }
        Ok(Platform::new(os, arch, variant))
    }
}

impl fmt::Display for Platform {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.variant {
            Some(v) => write!(f, "{}/{}/{}", self.os, self.architecture, v),
            None => write!(f, "{}/{}", self.os, self.architecture),
        }
    }
}

fn host_arch() -> String {
    // No Windows o motor de contêineres é o Linux (WSL 2); a arquitetura da
    // máquina é a mesma do Windows (AMD64/ARM64), então mapeamos pelo alvo
    // de compilação, que é o que o usuário tem em mãos.
    match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        "arm" => "arm",
        "x86" => "386",
        "riscv64" => "riscv64",
        "powerpc64" => "ppc64le",
        "s390x" => "s390x",
        other => other,
    }
    .to_string()
}

fn host_variant() -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_platforms() {
        assert_eq!(Platform::parse("linux/amd64").unwrap().to_string(), "linux/amd64");
        assert_eq!(Platform::parse("linux/arm64/v8").unwrap().to_string(), "linux/arm64/v8");
        assert!(Platform::parse("linux").is_err());
        assert!(Platform::parse("linux/amd64/v1/x").is_err());
    }

    #[test]
    fn matches_variants() {
        let p = Platform::new("linux", "arm64", None);
        assert!(p.matches("linux", "arm64", Some("v8")));
        assert!(!p.matches("linux", "amd64", None));
        let v7 = Platform::new("linux", "arm", Some("v7"));
        assert!(v7.matches("linux", "arm", Some("v7")));
        assert!(!v7.matches("linux", "arm", Some("v6")));
    }
}
