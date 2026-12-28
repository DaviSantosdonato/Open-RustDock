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
        // Sem variante vale a de sempre: arm64 é v8, arm é v7 e amd64 é v1.
        let usual = match arch {
            "arm64" => "v8",
            "arm" => "v7",
            "amd64" => "v1",
            _ => "",
        };
        self.variant.as_deref().unwrap_or(usual) == variant.unwrap_or(usual)
    }

    pub fn same(&self, other: &Platform) -> bool {
        self.matches(&other.os, &other.architecture, other.variant.as_deref())
    }

    /// As plataformas que rodam aqui: a do computador e as que têm um emulador
    /// registrado no Linux (`qemu-aarch64` e parecidos).
    pub fn runnable() -> Vec<Platform> {
        let mut all = vec![Platform::host()];
        if all[0].architecture == "amd64" {
            all.push(Platform::new("linux", "386", None));
        }
        let names = std::fs::read_dir("/proc/sys/fs/binfmt_misc").into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned());
        let on = |name: &String| std::fs::read_to_string(format!("/proc/sys/fs/binfmt_misc/{name}")).is_ok_and(|t| t.starts_with("enabled"));
        for name in names.filter(|n| n.starts_with("qemu-")).filter(on) {
            let list: &[(&str, Option<&str>)] = match &name[5..] {
                "aarch64" => &[("arm64", None)],
                "arm" => &[("arm", Some("v7")), ("arm", Some("v6"))],
                "x86_64" => &[("amd64", None)],
                "i386" => &[("386", None)],
                "riscv64" => &[("riscv64", None)],
                "ppc64le" => &[("ppc64le", None)],
                "s390x" => &[("s390x", None)],
                "loongarch64" => &[("loong64", None)],
                "mips64el" => &[("mips64le", None)],
                _ => &[],
            };
            all.extend(list.iter().map(|(arch, variant)| Platform::new("linux", arch, *variant)));
        }
        let mut seen = std::collections::HashSet::new();
        all.retain(|p| seen.insert(p.clone()));
        all[1..].sort_by_key(Platform::to_string);
        all
    }

    /// `linux/amd64,linux/arm64`, sem repetir.
    pub fn parse_list(text: &str) -> Result<Vec<Platform>> {
        let mut all: Vec<Platform> = Vec::new();
        for one in text.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            let one = Platform::parse(one)?;
            if !all.iter().any(|p| p.same(&one)) {
                all.push(one);
            }
        }
        Ok(all)
    }

    pub fn parse(s: &str) -> Result<Self> {
        let mut parts = s.split('/');
        let os = parts.next().unwrap_or("");
        let arch = parts.next().ok_or_else(|| Error::InvalidPlatform(s.to_string()))?;
        let variant = parts.next();
        if os.is_empty() || arch.is_empty() || parts.next().is_some() {
            return Err(Error::InvalidPlatform(s.to_string()));
        }
        let arch = match arch {
            "x86_64" | "x86-64" => "amd64",
            "aarch64" => "arm64",
            "i386" | "i686" => "386",
            other => other,
        };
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
        assert!(Platform::new("linux", "arm", None).same(&v7));
        assert!(!Platform::host().same(&v7));
    }

    #[test]
    fn reads_lists() {
        let list = |t| Platform::parse_list(t).map(|l| l.iter().map(Platform::to_string).collect::<Vec<_>>());
        assert_eq!(list("linux/amd64, linux/aarch64,linux/arm64/v8").unwrap(), ["linux/amd64", "linux/arm64"]);
        assert!(list("linux/amd64,arm").is_err() && list("").unwrap().is_empty());
        assert_eq!(Platform::runnable()[0], Platform::host());
    }
}
