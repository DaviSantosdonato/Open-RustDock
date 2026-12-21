use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Connection {
    pub wsl: bool,
    pub distro: String,
    pub executable: String,
}

impl Default for Connection {
    fn default() -> Self {
        let executable = std::env::current_exe()
            .ok()
            .and_then(|p| {
                let sibling = p.with_file_name(if cfg!(windows) {
                    "rustdock.exe"
                } else {
                    "rustdock"
                });
                sibling
                    .is_file()
                    .then(|| sibling.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| "rustdock".into());
        Self {
            wsl: false,
            distro: String::new(),
            executable,
        }
    }
}

pub fn settings_path() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(PathBuf::from)
        .map(|p| p.join(".rustdock").join("desktop.json"))
}

pub fn load() -> Connection {
    settings_path()
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn save(c: &Connection) -> Result<(), String> {
    if c.executable.trim().is_empty() {
        return Err("Informe o executável do RustDock".into());
    }
    let path = settings_path().ok_or("Pasta pessoal não encontrada")?;
    std::fs::create_dir_all(path.parent().ok_or("Caminho inválido")?).map_err(|e| e.to_string())?;
    std::fs::write(
        path,
        serde_json::to_vec_pretty(c).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())
}

fn command(c: &Connection) -> Result<Command, String> {
    if c.executable.trim().is_empty() {
        return Err("Executável não configurado".into());
    }
    let mut cmd = if c.wsl {
        if !cfg!(windows) {
            return Err("A conexão WSL está disponível apenas no Windows".into());
        }
        let mut cmd = Command::new("wsl.exe");
        if !c.distro.trim().is_empty() {
            cmd.args(["--distribution", c.distro.trim()]);
        }
        cmd.args(["--exec", c.executable.trim()]);
        cmd
    } else {
        Command::new(c.executable.trim())
    };
    cmd.arg("__desktop-api")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        #[allow(unused_imports)]
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    Ok(cmd)
}

fn diagnostic(bytes: &[u8]) -> String {
    if bytes.len() >= 2
        && bytes
            .chunks_exact(2)
            .take(12)
            .filter(|pair| pair[1] == 0)
            .count()
            >= 3
    {
        let words: Vec<_> = bytes
            .chunks_exact(2)
            .map(|p| u16::from_le_bytes([p[0], p[1]]))
            .collect();
        String::from_utf16_lossy(&words)
            .trim()
            .trim_start_matches('\u{feff}')
            .to_string()
    } else {
        String::from_utf8_lossy(bytes).trim().to_string()
    }
}

fn decode(bytes: &[u8], stderr: &[u8]) -> Result<Value, String> {
    let response: Value = serde_json::from_slice(bytes).map_err(|_| {
        let detail = diagnostic(stderr);
        if detail.is_empty() {
            "O motor não respondeu. Confira o caminho do executável em Conexão.".into()
        } else {
            format!("Não foi possível conectar ao motor: {detail}")
        }
    })?;
    if response["version"].as_u64() != Some(1) {
        return Err("Versão incompatível. Atualize o RustDock do motor e do aplicativo.".into());
    }
    if response["ok"].as_bool() != Some(true) {
        return Err(response["error"]
            .as_str()
            .unwrap_or("Erro desconhecido do motor")
            .to_string());
    }
    Ok(response["data"].clone())
}

pub fn request(c: &Connection, payload: &Value) -> Result<Value, String> {
    let mut child = command(c)?.spawn().map_err(|e| {
        format!("Não foi possível abrir o motor: {e}. Confira Conexão e a instalação do RustDock.")
    })?;
    let bytes = serde_json::to_vec(payload).map_err(|e| e.to_string())?;
    if let Some(mut stdin) = child.stdin.take() {
        if let Err(e) = stdin.write_all(&bytes) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("Falha ao enviar a solicitação: {e}"));
        }
    }
    let output = child.wait_with_output().map_err(|e| e.to_string())?;
    decode(&output.stdout, &output.stderr)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validates_protocol_and_errors() {
        assert_eq!(
            decode(br#"{"version":1,"ok":true,"data":{"n":2}}"#, b"").unwrap()["n"],
            2
        );
        assert!(decode(br#"{"version":2,"ok":true}"#, b"")
            .unwrap_err()
            .contains("incompatível"));
        assert!(decode(br#"{"version":1,"ok":false,"error":"falhou"}"#, b"")
            .unwrap_err()
            .contains("falhou"));
        assert!(decode(b"", b"not found").unwrap_err().contains("not found"));
    }
}
