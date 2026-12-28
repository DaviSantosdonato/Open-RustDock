use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Connection {
    pub light: bool,
    /// Windows: usar um motor instalado pela pessoa em outro Linux do WSL.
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
            light: false,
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

/// O arquivo que o `kubectl` lê para chegar no nosso cluster.
pub fn kubeconfig() -> Option<PathBuf> {
    settings_path().map(|p| p.with_file_name("kubeconfig"))
}

/// A chave do cluster está dentro: só o dono lê.
fn private(file: &std::path::Path, text: &str) -> std::io::Result<()> {
    std::fs::write(file, text)?;
    #[cfg(unix)]
    std::fs::set_permissions(file, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    Ok(())
}

/// Guarda o nosso e, se a pessoa não tem nenhum, põe também no lugar em que o
/// `kubectl` procura sozinho. O que já existe lá não é nosso para mexer.
pub fn save_kubeconfig(text: &str) -> std::io::Result<()> {
    let Some(ours) = kubeconfig() else { return Ok(()) };
    // O roteiro de teste não mexe na pasta da pessoa.
    let home = ours.parent().and_then(|p| p.parent()).filter(|_| !cfg!(feature = "roteiro"));
    place_kubeconfig(&ours, home.map(|h| h.join(".kube").join("config")).as_deref(), text)
}

fn place_kubeconfig(ours: &std::path::Path, usual: Option<&std::path::Path>, text: &str) -> std::io::Result<()> {
    let before = std::fs::read(ours).ok();
    std::fs::create_dir_all(ours.parent().unwrap_or(ours))?;
    private(ours, text)?;
    let Some(usual) = usual else { return Ok(()) };
    let now = std::fs::read(usual);
    let missing = now.as_ref().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
    if missing || now.is_ok_and(|now| Some(now) == before) {
        std::fs::create_dir_all(usual.parent().unwrap_or(usual))?;
        private(usual, text)?;
    }
    Ok(())
}

/// Não deixa piscar uma janela preta a cada pedido.
pub fn hidden(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    cmd
}

/// O motor, pronto para receber argumentos.
fn engine(c: &Connection) -> Command {
    #[cfg(windows)]
    {
        let mut cmd = Command::new("wsl.exe");
        if !c.wsl {
            cmd.args(["-d", crate::engine::DISTRO, "--cd", "/", "--exec", crate::engine::PROGRAM]);
        } else {
            if !c.distro.trim().is_empty() {
                cmd.args(["-d", c.distro.trim()]);
            }
            cmd.args(["--exec", c.executable.trim()]);
        }
        cmd
    }
    #[cfg(not(windows))]
    Command::new(c.executable.trim())
}

/// Abre um terminal do Windows já dentro do contêiner.
#[cfg(windows)]
pub fn terminal(c: &Connection, id: &str) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    engine(c)
        .args(["exec", "-it", id, "/bin/sh"])
        .creation_flags(0x10) // CREATE_NEW_CONSOLE
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Não deu para abrir o terminal: {e}"))
}

/// O caminho de uma pasta do Windows visto pelo Linux: `C:\x` vira `/mnt/c/x`.
pub fn linux_path(path: &str) -> String {
    let path = path.trim();
    let mut chars = path.chars();
    match (chars.next(), chars.next()) {
        (Some(drive), Some(':')) if drive.is_ascii_alphabetic() => {
            format!("/mnt/{}{}", drive.to_ascii_lowercase(), path[2..].replace('\\', "/"))
        }
        _ => path.to_string(),
    }
}

/// O contrário: `/mnt/c/x` vira `C:\x`.
pub fn windows_path(path: &str) -> String {
    let inside = path.strip_prefix("/mnt/").and_then(|rest| {
        let (drive, rest) = rest.split_once('/').unwrap_or((rest, ""));
        let letter = drive.chars().next().filter(|c| drive.len() == 1 && c.is_ascii_alphabetic())?;
        Some(format!("{}:\\{}", letter.to_ascii_uppercase(), rest.replace('/', "\\")))
    });
    inside.unwrap_or_else(|| path.into())
}

fn spawn(c: &Connection, payload: &Value) -> Result<(Child, ChildStdin), String> {
    let mut child = hidden(engine(c).arg("__desktop-api"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Não foi possível abrir o motor: {e}"))?;
    let mut stdin = child.stdin.take().ok_or("Motor sem entrada")?;
    // Se o motor morreu antes de ler, o motivo sai na resposta.
    let _ = stdin.write_all(format!("{payload}\n").as_bytes()).and_then(|()| stdin.flush());
    Ok((child, stdin))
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
            "O motor não respondeu".into()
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

/// Faz um pedido e espera. `progress` recebe os avisos de andamento.
pub fn request(c: &Connection, payload: &Value, mut progress: impl FnMut(&Value)) -> Result<Value, String> {
    let (mut child, stdin) = spawn(c, payload)?;
    drop(stdin);
    let mut answer = String::new();
    for line in BufReader::new(child.stdout.take().ok_or("Motor sem saída")?).lines() {
        let line = line.map_err(|e| e.to_string())?;
        match serde_json::from_str::<Value>(&line) {
            Ok(v) if v["progress"].is_object() => progress(&v["progress"]),
            _ => answer = line,
        }
    }
    let output = child.wait_with_output().map_err(|e| e.to_string())?;
    decode(answer.as_bytes(), &output.stderr)
}

/// Um pedido que continua: os registros ao vivo e o terminal.
pub struct Stream {
    child: Child,
    stdin: ChildStdin,
}

impl Drop for Stream {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Stream {
    /// `got` recebe cada pedaço que chega e, no fim, nada.
    pub fn open(c: &Connection, payload: &Value, mut got: impl FnMut(Option<&[u8]>) + Send + 'static) -> Result<Stream, String> {
        let (mut child, stdin) = spawn(c, payload)?;
        let mut stdout = child.stdout.take().ok_or("Motor sem saída")?;
        // Ninguém lê os erros daqui, e um cano cheio pararia o outro lado.
        let mut stderr = child.stderr.take().ok_or("Motor sem saída")?;
        std::thread::spawn(move || std::io::copy(&mut stderr, &mut std::io::sink()));
        std::thread::spawn(move || {
            let mut buffer = [0; 16 * 1024];
            while let Ok(n @ 1..) = stdout.read(&mut buffer) {
                got(Some(&buffer[..n]));
            }
            got(None);
        });
        Ok(Stream { child, stdin })
    }

    pub fn send(&mut self, order: &Value) {
        // Se o outro lado acabou, o fim chega pela saída.
        let _ = self.stdin.write_all(format!("{order}\n").as_bytes()).and_then(|()| self.stdin.flush());
    }
}

pub enum News {
    State(Result<Value, String>),
    /// Quanto cada contêiner gasta.
    Usage(Value),
}

/// O aviso contínuo de mudanças. Enquanto existir, também segura o Linux do
/// motor ligado; ao sumir, o processo do outro lado termina sozinho.
pub struct Watch {
    child: Child,
    _stdin: ChildStdin,
}

impl Drop for Watch {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Chama `changed` a cada estado novo e, no fim, com o motivo de ter parado.
pub fn watch(c: &Connection, mut changed: impl FnMut(News) + Send + 'static) -> Result<Watch, String> {
    let (mut child, stdin) = spawn(c, &serde_json::json!({"action": "watch"}))?;
    let stdout = child.stdout.take().ok_or("Motor sem saída")?;
    let mut stderr = child.stderr.take().ok_or("Motor sem saída")?;
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            match serde_json::from_str::<Value>(&line) {
                Ok(mut v) if v["usage"].is_object() => changed(News::Usage(v["usage"].take())),
                _ => changed(News::State(decode(line.as_bytes(), b""))),
            }
        }
        let mut detail = Vec::new();
        let _ = stderr.read_to_end(&mut detail);
        let detail = diagnostic(&detail);
        changed(News::State(Err(if detail.is_empty() { "O motor parou".into() } else { detail })));
    });
    Ok(Watch { child, _stdin: stdin })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn windows_folders_become_linux_paths() {
        assert_eq!(linux_path(r"C:\Users\Ana\site"), "/mnt/c/Users/Ana/site");
        assert_eq!(linux_path("dados"), "dados");
        assert_eq!((windows_path("/mnt/c/Users/Ana"), windows_path("/mnt/dados/x"), windows_path("/srv")), (r"C:\Users\Ana".into(), "/mnt/dados/x".into(), "/srv".into()));
        assert_eq!(linux_path("/srv/site"), "/srv/site");
    }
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

    #[test]
    fn never_touches_the_kubectl_file_of_the_person() {
        let home = std::env::temp_dir().join(format!("rustdock-kube-{}", std::process::id()));
        let (ours, usual) = (home.join("a").join("kubeconfig"), home.join("b").join("config"));
        let read = || std::fs::read_to_string(&usual).unwrap();
        place_kubeconfig(&ours, Some(&usual), "um").unwrap();
        assert_eq!(read(), "um");
        // Este ainda é o nosso: acompanha a chave nova.
        place_kubeconfig(&ours, Some(&usual), "dois").unwrap();
        assert_eq!(read(), "dois");
        std::fs::write(&usual, "da pessoa").unwrap();
        place_kubeconfig(&ours, Some(&usual), "tres").unwrap();
        assert_eq!((read().as_str(), std::fs::read_to_string(&ours).unwrap().as_str()), ("da pessoa", "tres"));
        std::fs::remove_dir_all(home).unwrap();
    }
}
