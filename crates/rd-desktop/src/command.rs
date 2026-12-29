//! O comando `rustdock` para o terminal do Windows. Ele vem dentro do
//! aplicativo, fica na pasta `bin` ao lado dele e entra no PATH da pessoa.

use std::io::Read;
use std::path::{Path, PathBuf};

use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::{RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_EXPAND_SZ, REG_SZ, RRF_NOEXPAND, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ};
use windows_sys::Win32::UI::WindowsAndMessaging::{SendMessageTimeoutW, HWND_BROADCAST, SMTO_ABORTIFHUNG, WM_SETTINGCHANGE};

/// Compactado; vazio em compilações de teste.
static PACKED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/comando"));
/// Onde o Windows guarda as variáveis da pessoa.
const KEY: &str = "Environment";

pub fn program(folder: &Path) -> PathBuf {
    folder.join("bin").join("rustdock.exe")
}

/// Deixa o comando na versão deste aplicativo e ao alcance do terminal.
pub fn install(folder: &Path) -> Result<(), String> {
    if PACKED.is_empty() {
        return Ok(());
    }
    let mut bytes = Vec::new();
    flate2::read::GzDecoder::new(PACKED).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
    let to = program(folder);
    rd_update::clean(&to);
    if std::fs::read(&to).ok().as_ref() != Some(&bytes) {
        rd_update::put(&to, &bytes).map_err(|e| format!("{e:#}"))?;
    }
    // Uma instalação de teste não mexe no PATH da pessoa.
    if std::env::var_os("OPEN_RUSTDOCK_INSTALL_DIR").is_some() {
        return Ok(());
    }
    change_path(KEY, |now| with(now, &to))
}

pub fn remove(folder: &Path) {
    let to = program(folder);
    let _ = change_path(KEY, |now| without(now, &to));
    let _ = std::fs::remove_file(&to);
    rd_update::clean(&to);
    let _ = std::fs::remove_dir(to.parent().unwrap_or(&to));
}

fn is_same(entry: &str, program: &Path) -> bool {
    let bin = program.parent().unwrap_or(program).to_string_lossy();
    entry.trim().trim_matches('"').trim_end_matches('\\').eq_ignore_ascii_case(bin.trim_end_matches('\\'))
}

/// O PATH com a nossa pasta no fim, ou nada se ela já está lá.
fn with(now: &str, program: &Path) -> Option<String> {
    if now.split(';').any(|e| is_same(e, program)) {
        return None;
    }
    let before = now.trim_end_matches(';');
    let bin = program.parent()?.to_string_lossy();
    Some(if before.is_empty() { bin.into_owned() } else { format!("{before};{bin}") })
}

fn without(now: &str, program: &Path) -> Option<String> {
    let rest: Vec<_> = now.split(';').filter(|e| !is_same(e, program)).collect();
    (rest.len() < now.split(';').count()).then(|| rest.join(";"))
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// O PATH da pessoa, como está escrito (`%USERPROFILE%` continua assim), e o
/// tipo dele. Só é vazio se não existir mesmo: na dúvida, ninguém mexe.
fn read_path(key: &str) -> Result<(String, u32), String> {
    let (key, name) = (wide(key), wide("Path"));
    let mut kind = 0;
    let mut data = vec![0_u16; 64 * 1024];
    let mut size = (data.len() * 2) as u32;
    let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND;
    match unsafe { RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), flags, &mut kind, data.as_mut_ptr().cast(), &mut size) } {
        ERROR_SUCCESS => {
            data.truncate(size as usize / 2);
            let text = String::from_utf16(&data).map_err(|e| e.to_string())?;
            Ok((text.trim_end_matches('\0').to_string(), kind))
        }
        ERROR_FILE_NOT_FOUND => Ok((String::new(), REG_EXPAND_SZ)),
        code => Err(format!("Não deu para ler o PATH do Windows (erro {code})")),
    }
}

fn change_path(key: &str, change: impl FnOnce(&str) -> Option<String>) -> Result<(), String> {
    let (now, kind) = read_path(key)?;
    let Some(new) = change(&now) else { return Ok(()) };
    let kind = if kind == REG_SZ { REG_SZ } else { REG_EXPAND_SZ };
    let (sub, name, data) = (wide(key), wide("Path"), wide(&new));
    let code = unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, sub.as_ptr(), name.as_ptr(), kind, data.as_ptr().cast(), (data.len() * 2) as u32) };
    if code != ERROR_SUCCESS {
        return Err(format!("O Windows não deixou pôr o rustdock no terminal (erro {code})"));
    }
    // Sem este aviso, só valeria depois de entrar de novo no Windows.
    let what = wide(KEY);
    unsafe { SendMessageTimeoutW(HWND_BROADCAST, WM_SETTINGCHANGE, 0, what.as_ptr() as isize, SMTO_ABORTIFHUNG, 1000, std::ptr::null_mut()) };
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::hidden;
    use std::process::Command;

    #[test]
    fn the_path_gains_and_loses_only_our_folder() {
        let program = program(Path::new(r"C:\Open RustDock"));
        let ours = r"C:\Open RustDock\bin";
        assert_eq!(with("", &program).unwrap(), ours);
        assert_eq!(with(r"%A%\x;C:\y;", &program).unwrap(), format!(r"%A%\x;C:\y;{ours}"));
        assert_eq!(with(r"C:\y;c:\open rustdock\BIN\;C:\z", &program), None);
        assert_eq!(without(&format!(r"C:\y;{ours};%A%\x"), &program).unwrap(), r"C:\y;%A%\x");
        assert_eq!(without(r"C:\y;;C:\z", &program), None);
    }

    #[test]
    fn writes_it_the_way_it_was() {
        let key = format!(r"Software\OpenRustDockTeste-{}", std::process::id());
        let full = format!(r"HKCU\{key}");
        let reg = |args: &[&str]| hidden(Command::new("reg").args(args)).output().unwrap();
        assert!(reg(&["add", &full, "/v", "Path", "/t", "REG_EXPAND_SZ", "/d", r"%USERPROFILE%\a", "/f"]).status.success());
        let program = program(Path::new(r"C:\x"));
        change_path(&key, |now| with(now, &program)).unwrap();
        let after = read_path(&key);
        change_path(&key, |now| without(now, &program)).unwrap();
        let back = read_path(&key);
        reg(&["delete", &full, "/f"]);
        assert_eq!(after.unwrap(), (r"%USERPROFILE%\a;C:\x\bin".into(), REG_EXPAND_SZ));
        assert_eq!(back.unwrap(), (r"%USERPROFILE%\a".into(), REG_EXPAND_SZ));
    }
}
