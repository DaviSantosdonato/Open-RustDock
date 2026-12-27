//! O motor precisa de um Linux. No Windows, o aplicativo cria um só dele no
//! WSL 2, com nada além do próprio motor, sem tocar nos Linux da pessoa.

/// Por que o motor não ligou.
#[derive(Clone, Debug, PartialEq)]
pub enum Problem {
    /// O Windows ainda não tem o WSL 2.
    #[cfg_attr(not(windows), allow(dead_code))]
    NoWsl,
    Other(String),
}

#[cfg(not(windows))]
pub fn prepare() -> Result<(), Problem> {
    Ok(())
}

#[cfg(windows)]
pub use windows::*;

#[cfg(windows)]
mod windows {
    use super::Problem;
    use crate::backend::hidden;
    use std::io::Write;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};

    pub const DISTRO: &str = "open-rustdock";
    pub const PROGRAM: &str = "/usr/bin/rustdock";
    /// O motor Linux que vem dentro do aplicativo (vazio em compilações de teste).
    static ENGINE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/motor"));

    fn other(e: impl std::fmt::Display) -> Problem {
        Problem::Other(e.to_string())
    }

    fn folder() -> Result<PathBuf, Problem> {
        let home = std::env::var_os("USERPROFILE").ok_or_else(|| other("Pasta pessoal não encontrada"))?;
        Ok(PathBuf::from(home).join(".rustdock").join("motor"))
    }

    fn wsl(args: &[&std::ffi::OsStr]) -> std::io::Result<std::process::Output> {
        hidden(&mut Command::new("wsl.exe")).env("WSL_UTF8", "1").args(args).stdin(Stdio::null()).output()
    }

    fn installed() -> Result<bool, Problem> {
        let out = wsl(&["--list".as_ref(), "--quiet".as_ref()]).map_err(|_| Problem::NoWsl)?;
        if out.status.success() {
            return Ok(String::from_utf8_lossy(&out.stdout).lines().any(|l| l.trim() == DISTRO));
        }
        // Sem nenhum Linux instalado a lista também falha; quem decide é o status.
        match wsl(&["--status".as_ref()]) {
            Ok(status) if status.status.success() => Ok(false),
            _ => Err(Problem::NoWsl),
        }
    }

    /// Deixa o motor instalado e na versão deste aplicativo.
    pub fn prepare() -> Result<(), Problem> {
        let mark = folder()?.join("versao");
        let version = fingerprint(ENGINE);
        if !installed()? {
            if ENGINE.is_empty() {
                return Err(other("Esta cópia do aplicativo foi compilada sem o motor. Baixe a versão pronta."));
            }
            install()?;
        } else if !ENGINE.is_empty() && std::fs::read_to_string(&mark).ok().as_deref() != Some(&version) {
            replace()?;
        } else {
            return Ok(());
        }
        std::fs::write(mark, version).map_err(other)
    }

    fn install() -> Result<(), Problem> {
        let folder = folder()?;
        std::fs::create_dir_all(&folder).map_err(other)?;
        let tar = folder.join("raiz.tar");
        std::fs::write(&tar, root_files().map_err(other)?).map_err(other)?;
        let disk = folder.join("disco");
        let out = wsl(&["--import".as_ref(), DISTRO.as_ref(), disk.as_ref(), tar.as_ref(), "--version".as_ref(), "2".as_ref()]);
        let _ = std::fs::remove_file(&tar);
        let out = out.map_err(|_| Problem::NoWsl)?;
        if !out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            return Err(other(format!("O Windows não conseguiu criar o Linux do motor. {}", text.trim())));
        }
        Ok(())
    }

    fn replace() -> Result<(), Problem> {
        let mut child = hidden(&mut Command::new("wsl.exe"))
            .args(["-d", DISTRO, "--cd", "/", "--exec", PROGRAM, "__engine-replace"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(other)?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(ENGINE).map_err(other)?;
        }
        let out = child.wait_with_output().map_err(other)?;
        if !out.status.success() {
            return Err(other(format!("Não deu para atualizar o motor. {}", String::from_utf8_lossy(&out.stderr).trim())));
        }
        Ok(())
    }

    /// Abre o instalador do WSL, que é da Microsoft e pede permissão de administrador.
    pub fn install_wsl() -> Result<(), String> {
        let script = "Start-Process wsl.exe -ArgumentList '--install','--no-distribution' -Verb RunAs";
        let status = hidden(&mut Command::new("powershell"))
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .status()
            .map_err(|e| e.to_string())?;
        if status.success() { Ok(()) } else { Err("A instalação do WSL não foi autorizada".into()) }
    }

    /// Só serve para saber se o motor mudou; não é proteção.
    fn fingerprint(bytes: &[u8]) -> String {
        let hash = bytes.iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x100_0000_01b3));
        format!("{hash:016x}")
    }

    /// O sistema inteiro: pastas vazias, o motor e três arquivos de ajuste.
    fn root_files() -> std::io::Result<Vec<u8>> {
        let mut tar = tar::Builder::new(Vec::new());
        let header = |kind, mode, size| {
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(kind);
            h.set_mode(mode);
            h.set_size(size);
            h
        };
        for (dir, mode) in [
            ("etc/", 0o755), ("usr/", 0o755), ("usr/bin/", 0o755), ("dev/", 0o755), ("proc/", 0o755), ("sys/", 0o755),
            ("run/", 0o755), ("mnt/", 0o755), ("var/", 0o755), ("root/", 0o700), ("tmp/", 0o1777),
        ] {
            tar.append_data(&mut header(tar::EntryType::Directory, mode, 0), dir, std::io::empty())?;
        }
        for (link, target) in [("bin", "usr/bin"), ("sbin", "usr/bin"), ("usr/bin/mount", "rustdock")] {
            tar.append_link(&mut header(tar::EntryType::Symlink, 0o777, 0), link, target)?;
        }
        let passwd = format!("root:x:0:0:root:/root:{PROGRAM}\n");
        for (path, text) in [
            ("etc/passwd", passwd.as_str()),
            ("etc/group", "root:x:0:\n"),
            ("etc/fstab", ""),
            ("etc/wsl.conf", "[automount]\nmountFsTab=false\n[interop]\nenabled=false\nappendWindowsPath=false\n"),
        ] {
            tar.append_data(&mut header(tar::EntryType::Regular, 0o644, text.len() as u64), path, text.as_bytes())?;
        }
        tar.append_data(&mut header(tar::EntryType::Regular, 0o755, ENGINE.len() as u64), "usr/bin/rustdock", ENGINE)?;
        tar.into_inner()
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn the_linux_has_the_engine_and_nothing_else_to_run() {
            let bytes = super::root_files().unwrap();
            let mut archive = tar::Archive::new(bytes.as_slice());
            let programs: Vec<_> = archive
                .entries()
                .unwrap()
                .map(|e| e.unwrap().path().unwrap().to_string_lossy().into_owned())
                .filter(|p| p.starts_with("usr/bin/") && p != "usr/bin/")
                .collect();
            assert_eq!(programs, ["usr/bin/mount", "usr/bin/rustdock"]);
        }
    }
}
