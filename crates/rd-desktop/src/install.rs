//! O programa baixado vira um aplicativo do sistema na primeira vez que abre:
//! copia-se para a pasta de programas da pessoa, sem pedir administrador, entra
//! no menu e abre a cópia instalada. No Windows, `--desinstalar` desfaz.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

#[cfg(windows)]
use crate::backend::hidden;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Sem janela: só o motor e o endereço para programas do Docker.
#[cfg(windows)]
pub const BACKGROUND: &str = "--segundo-plano";
#[cfg(windows)]
const KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\OpenRustDock";
#[cfg(windows)]
const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

/// Os arquivos do aplicativo. No Windows o motor vem dentro do próprio.
#[cfg(windows)]
pub const PROGRAMS: &[&str] = &["Open RustDock.exe"];
#[cfg(not(windows))]
pub const PROGRAMS: &[&str] = &["rustdock-desktop", "rustdock"];

fn from_env(name: &str) -> PathBuf {
    std::env::var_os(name).map(PathBuf::from).unwrap_or_else(|| ".".into())
}

fn folder() -> PathBuf {
    match std::env::var_os("OPEN_RUSTDOCK_INSTALL_DIR") {
        Some(dir) => dir.into(),
        None if cfg!(windows) => from_env("LOCALAPPDATA").join("Programs").join("Open RustDock"),
        None => from_env("HOME").join(".local/share/open-rustdock"),
    }
}

pub fn installed() -> PathBuf {
    folder().join(PROGRAMS[0])
}

/// Onde este programa estava ao abrir. Depois de uma atualização, o sistema
/// passa a responder com o nome novo do arquivo velho.
pub fn me() -> Option<PathBuf> {
    static ME: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    ME.get_or_init(|| std::env::current_exe().ok()).clone()
}

fn same(a: &Path, b: &Path) -> bool {
    matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

pub fn is_installed() -> bool {
    me().is_some_and(|me| same(&me, &installed()))
}

/// Compilado em casa, na pasta `target`: não se instala nem se troca.
pub fn is_homemade() -> bool {
    let Some(me) = me() else { return true };
    let parts: Vec<_> = me.iter().map(|p| p.to_string_lossy().into_owned()).collect();
    cfg!(feature = "roteiro") || parts.windows(2).any(|w| w[0] == "target" && matches!(w[1].as_str(), "release" | "debug" | "antigo"))
}

fn numbers(version: &str) -> Vec<u64> {
    version.trim().split('.').map(|n| n.parse().unwrap_or(0)).collect()
}

fn should_copy(mine: &str, there: Option<&str>) -> bool {
    there.is_none_or(|v| numbers(mine) > numbers(v))
}

fn version_file() -> PathBuf {
    folder().join("versao")
}

/// A versão que a cópia instalada tem, para os Aplicativos instalados e para
/// uma cópia baixada não voltar atrás.
pub fn note_version(version: &str) {
    if is_installed() {
        let _ = std::fs::write(version_file(), version);
        #[cfg(windows)]
        reg(&["add", KEY, "/v", "DisplayVersion", "/t", "REG_SZ", "/d", version, "/f"]);
    }
}

/// Verdade se a cópia instalada abriu no lugar desta. `--portatil` ou qualquer
/// outra opção deixa esta onde está; se algo falhar, também.
pub fn first_run() -> bool {
    if is_homemade() || is_installed() || std::env::args().len() > 1 {
        return false;
    }
    let (Some(me), to) = (me(), installed()) else { return false };
    let there = std::fs::read_to_string(version_file()).ok().filter(|_| to.is_file());
    let copied = should_copy(VERSION, there.as_deref()) && copy_all(&me).is_ok();
    if copied {
        let _ = std::fs::write(version_file(), VERSION);
    }
    let opened = to.is_file() && Command::new(&to).spawn().is_ok();
    // O atalho demora um pouco: a janela já vai abrindo.
    if copied {
        if let Err(e) = add_to_menu(&to) {
            eprintln!("{e}");
        }
    }
    opened
}

fn copy_all(me: &Path) -> Result<(), String> {
    for (i, name) in PROGRAMS.iter().enumerate() {
        let from = if i == 0 { me.to_path_buf() } else { me.with_file_name(name) };
        copy(&from, &folder().join(name), Duration::from_millis(500))?;
    }
    Ok(())
}

/// Uma cópia antiga que esteja aberta não dá para trocar: tenta até `wait`.
fn copy(from: &Path, to: &Path, wait: Duration) -> Result<(), String> {
    let failed = |e: std::io::Error| format!("Não deu para instalar em {}: {e}", to.display());
    std::fs::create_dir_all(to.parent().ok_or("Pasta de instalação inválida")?).map_err(failed)?;
    let new = to.with_extension("novo");
    // Só o conteúdo, sem o que o navegador anotou sobre o download.
    std::fs::File::open(from).and_then(|mut f| std::io::copy(&mut f, &mut std::fs::File::create(&new)?)).map_err(failed)?;
    #[cfg(unix)]
    std::fs::set_permissions(&new, std::os::unix::fs::PermissionsExt::from_mode(0o755)).map_err(failed)?;
    let start = Instant::now();
    while let Err(e) = std::fs::rename(&new, to) {
        if start.elapsed() >= wait {
            let _ = std::fs::remove_file(&new);
            return Err(failed(e));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

#[cfg(windows)]
fn reg(args: &[&str]) -> bool {
    hidden(Command::new("reg").args(args)).output().is_ok_and(|o| o.status.success())
}

/// Põe o comando `rustdock` no terminal, sem atrasar a janela.
#[cfg(windows)]
pub fn command() {
    if is_installed() {
        std::thread::spawn(|| {
            if let Err(e) = crate::command::install(&folder()) {
                eprintln!("{e}");
            }
        });
    }
}

#[cfg(windows)]
fn shortcut() -> PathBuf {
    from_env("APPDATA").join(r"Microsoft\Windows\Start Menu\Programs\Open RustDock.lnk")
}

#[cfg(windows)]
fn add_to_menu(program: &Path) -> Result<(), String> {
    // Os caminhos vão pelo ambiente: nenhuma aspa quebra o comando.
    let script = "$s=(New-Object -ComObject WScript.Shell).CreateShortcut($env:RD_LNK);$s.TargetPath=$env:RD_EXE;$s.Description='Open RustDock';$s.Save()";
    let done = hidden(Command::new("powershell").args(["-NoProfile", "-NonInteractive", "-Command", script])).env("RD_LNK", shortcut()).env("RD_EXE", program).status();
    if !done.is_ok_and(|s| s.success()) {
        return Err("Não deu para criar o atalho no menu Iniciar".into());
    }
    let path = program.to_string_lossy();
    let size = std::fs::metadata(program).map_or(0, |m| m.len() / 1024).to_string();
    for (name, kind, data) in [
        ("DisplayName", "REG_SZ", "Open RustDock"),
        ("DisplayVersion", "REG_SZ", VERSION),
        ("Publisher", "REG_SZ", "Open World"),
        ("DisplayIcon", "REG_SZ", &path),
        ("InstallLocation", "REG_SZ", &folder().to_string_lossy()),
        ("UninstallString", "REG_SZ", &format!("\"{path}\" --desinstalar")),
        ("NoModify", "REG_DWORD", "1"),
        ("NoRepair", "REG_DWORD", "1"),
        ("EstimatedSize", "REG_DWORD", &size),
    ] {
        if !reg(&["add", KEY, "/v", name, "/t", kind, "/d", data, "/f"]) {
            return Err("Não deu para entrar na lista de Aplicativos instalados".into());
        }
    }
    Ok(())
}

#[cfg(not(windows))]
fn add_to_menu(program: &Path) -> Result<(), String> {
    let icon = program.with_file_name("logo.png");
    let entry = from_env("HOME").join(".local/share/applications/open-rustdock.desktop");
    let text = format!(
        "[Desktop Entry]\nType=Application\nName=Open RustDock\nComment=Contêineres com motor próprio\nExec=\"{}\"\nIcon={}\nTerminal=false\nCategories=Development;\n",
        program.display(),
        icon.display()
    );
    std::fs::write(&icon, include_bytes!("../../../brand/logo.png"))
        .and_then(|()| std::fs::create_dir_all(entry.parent().unwrap_or(Path::new("."))))
        .and_then(|()| std::fs::write(&entry, text))
        .map_err(|e| format!("Não deu para entrar no menu de aplicativos: {e}"))
}

/// Abrir junto com o Windows, sem janela.
#[cfg(windows)]
pub fn starts_with_windows() -> bool {
    reg(&["query", RUN_KEY, "/v", "Open RustDock"])
}

#[cfg(windows)]
pub fn start_with_windows(on: bool) -> Result<(), String> {
    let program = me().ok_or("Não deu para achar o programa")?;
    let line = format!("\"{}\" {BACKGROUND}", program.display());
    let done = if on { reg(&["add", RUN_KEY, "/v", "Open RustDock", "/t", "REG_SZ", "/d", &line, "/f"]) } else { reg(&["delete", RUN_KEY, "/v", "Open RustDock", "/f"]) };
    if done { Ok(()) } else { Err("O Windows não deixou mudar isso".into()) }
}

/// Tira o aplicativo. Contêineres, imagens e volumes só saem se a pessoa pedir;
/// com `quiet` ninguém pergunta e eles ficam.
#[cfg(windows)]
pub fn uninstall(quiet: bool) -> i32 {
    use std::os::windows::process::CommandExt;
    let ask = |title: &str, text: &str| {
        let answer = rfd::MessageDialog::new().set_title(title).set_description(text).set_level(rfd::MessageLevel::Warning).set_buttons(rfd::MessageButtons::YesNo).show();
        answer == rfd::MessageDialogResult::Yes
    };
    if !quiet && !ask("Open RustDock", "Desinstalar o Open RustDock?") {
        return 1;
    }
    let everything = !quiet && ask("Apagar também os seus dados?", "Apagar contêineres, imagens e volumes, com tudo o que há dentro? Não dá para desfazer.\n\nEscolha Não para guardar: eles voltam se você instalar de novo.");
    // A janela ou o motor em segundo plano segurariam o arquivo.
    let others = format!("PID ne {}", std::process::id());
    let _ = hidden(Command::new("taskkill").args(["/F", "/IM", PROGRAMS[0], "/FI", &others])).output();
    if everything {
        let _ = hidden(Command::new("wsl.exe").args(["--unregister", crate::engine::DISTRO])).status();
    }
    let _ = start_with_windows(false);
    crate::command::remove(&folder());
    let _ = std::fs::remove_file(shortcut());
    let _ = std::fs::remove_file(version_file());
    reg(&["delete", KEY, "/f"]);
    // Um programa aberto não se apaga: outro faz isso daqui a pouco. O `rmdir`
    // sem /s só tira a pasta se não sobrou nada nela.
    let (program, folder) = (installed(), folder());
    rd_update::clean(&program);
    let line = format!("/c ping -n 3 127.0.0.1 >nul & del /f /q \"{}\" & rmdir \"{}\"", program.display(), folder.display());
    i32::from(hidden(Command::new("cmd").raw_arg(line)).spawn().is_err())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_download_never_goes_back() {
        assert!(should_copy("0.2.0", None) && should_copy("0.10.0", Some("0.9.0\n")));
        assert!(!should_copy("0.2.0", Some("0.2.0")) && !should_copy("0.2.0", Some("0.10.0")));
    }

    #[test]
    fn copies_and_replaces() {
        let dir = std::env::temp_dir().join(format!("rustdock-install-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (from, to) = (dir.join("baixado"), dir.join("Programas").join("app.exe"));
        for text in ["1", "2"] {
            std::fs::write(&from, text).unwrap();
            copy(&from, &to, Duration::ZERO).unwrap();
            assert_eq!(std::fs::read_to_string(&to).unwrap(), text);
        }
        assert_eq!(std::fs::read_dir(to.parent().unwrap()).unwrap().count(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn tests_never_install() {
        assert!(is_homemade() && !first_run());
    }
}
