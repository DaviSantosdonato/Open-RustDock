//! O endereço que programas do Docker usam no Windows. Cada conexão no pipe
//! vira um `rustdock __dial` dentro do Linux do motor, sem abrir portas.

use std::io::{self, Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use windows_sys::Win32::Foundation::{LocalFree, ERROR_IO_PENDING, ERROR_MORE_DATA, ERROR_PIPE_CONNECTED, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::{ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX};
use windows_sys::Win32::System::Pipes::{ConnectNamedPipe, CreateNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_MESSAGE, PIPE_UNLIMITED_INSTANCES};
use windows_sys::Win32::System::Threading::CreateEventW;
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

use crate::backend::hidden;
use crate::engine::{DISTRO, PROGRAM};

/// Para a variável `DOCKER_HOST`.
pub const ADDRESS: &str = "npipe:////./pipe/rustdock";
const PIPE: &str = r"\\.\pipe\rustdock";

struct Pipe(OwnedHandle);

/// O que veio: bytes, ou o aviso de que o outro lado não manda mais nada.
enum Got {
    Bytes(usize),
    End,
}

impl Pipe {
    /// `first` só dá certo se ninguém mais atende neste endereço.
    fn new(name: &str, first: bool) -> io::Result<Pipe> {
        let wide = |t: &str| t.encode_utf16().chain([0]).collect::<Vec<u16>>();
        // Só quem abriu o aplicativo e o próprio Windows.
        let rule = wide("D:P(A;;GA;;;OW)(A;;GA;;;SY)");
        let mut descriptor = std::ptr::null_mut();
        if unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(rule.as_ptr(), 1, &mut descriptor, std::ptr::null_mut()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let security = SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: descriptor, bInheritHandle: 0 };
        let open = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | if first { FILE_FLAG_FIRST_PIPE_INSTANCE } else { 0 };
        // Por mensagens, como o Docker: a vazia diz "acabou a entrada".
        let handle = unsafe { CreateNamedPipeW(wide(name).as_ptr(), open, PIPE_TYPE_MESSAGE | PIPE_REJECT_REMOTE_CLIENTS, PIPE_UNLIMITED_INSTANCES, 65536, 65536, 0, &security) };
        let error = io::Error::last_os_error();
        unsafe { LocalFree(descriptor) };
        if handle == INVALID_HANDLE_VALUE {
            return Err(error);
        }
        Ok(Pipe(unsafe { OwnedHandle::from_raw_handle(handle) }))
    }

    /// Começa e espera uma operação. Ler e escrever podem acontecer juntos.
    fn run(&self, start: impl FnOnce(HANDLE, *mut OVERLAPPED) -> i32) -> io::Result<usize> {
        let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        if event.is_null() {
            return Err(io::Error::last_os_error());
        }
        let _event = unsafe { OwnedHandle::from_raw_handle(event) };
        let mut state = OVERLAPPED { hEvent: event, ..unsafe { std::mem::zeroed() } };
        let handle = self.0.as_raw_handle();
        if start(handle, &mut state) == 0 {
            let e = io::Error::last_os_error();
            if e.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
                return Err(e);
            }
        }
        let mut n = 0;
        match unsafe { GetOverlappedResult(handle, &state, &mut n, 1) } {
            0 => Err(io::Error::last_os_error()),
            _ => Ok(n as usize),
        }
    }

    fn accept(&self) -> io::Result<()> {
        match self.run(|h, o| unsafe { ConnectNamedPipe(h, o) }) {
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_CONNECTED as i32) => Ok(()),
            other => other.map(drop),
        }
    }

    fn read(&self, buffer: &mut [u8]) -> io::Result<Got> {
        match self.run(|h, o| unsafe { ReadFile(h, buffer.as_mut_ptr(), buffer.len() as u32, std::ptr::null_mut(), o) }) {
            Ok(0) => Ok(Got::End),
            Ok(n) => Ok(Got::Bytes(n)),
            // A mensagem é maior que o espaço: o resto vem na próxima.
            Err(e) if e.raw_os_error() == Some(ERROR_MORE_DATA as i32) => Ok(Got::Bytes(buffer.len())),
            Err(e) => Err(e),
        }
    }

    fn write_all(&self, mut bytes: &[u8]) -> io::Result<()> {
        while !bytes.is_empty() {
            let n = self.run(|h, o| unsafe { WriteFile(h, bytes.as_ptr(), bytes.len() as u32, std::ptr::null_mut(), o) })?;
            bytes = &bytes[n..];
        }
        Ok(())
    }

    fn cancel(&self) {
        unsafe { CancelIoEx(self.0.as_raw_handle(), std::ptr::null()) };
    }
}

pub fn engine(args: &[&str]) -> Command {
    let mut cmd = Command::new("wsl.exe");
    cmd.args(["-d", DISTRO, "--cd", "/", "--exec", PROGRAM]).args(args);
    hidden(&mut cmd);
    cmd
}

/// Passa os bytes de um lado para o outro até um dos dois ir embora.
fn relay(pipe: Pipe, mut child: Child) {
    let (Some(mut stdin), Some(mut stdout)) = (child.stdin.take(), child.stdout.take()) else { return };
    let pipe = Arc::new(pipe);
    let from = pipe.clone();
    let keys = std::thread::spawn(move || {
        let mut buffer = vec![0; 64 * 1024];
        loop {
            match from.read(&mut buffer) {
                Ok(Got::Bytes(n)) if stdin.write_all(&buffer[..n]).and_then(|()| stdin.flush()).is_ok() => {}
                // Só a entrada acabou: a resposta ainda pode vir.
                Ok(Got::End) => return,
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return;
                }
            }
        }
    });
    let mut buffer = vec![0; 64 * 1024];
    while let Ok(n @ 1..) = stdout.read(&mut buffer) {
        if pipe.write_all(&buffer[..n]).is_err() {
            break;
        }
    }
    // A leitura pode estar parada esperando: insiste até ela notar.
    while !keys.is_finished() {
        pipe.cancel();
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn attend(name: &str, first: Pipe, dial: impl Fn() -> io::Result<Child> + Send + Sync + 'static) -> io::Result<()> {
    let dial = Arc::new(dial);
    let mut next = first;
    loop {
        next.accept()?;
        let pipe = std::mem::replace(&mut next, Pipe::new(name, false)?);
        let dial = dial.clone();
        std::thread::spawn(move || {
            if let Ok(child) = dial() {
                relay(pipe, child);
            }
        });
    }
}

/// Mantém o motor atendendo, enquanto este programa existir. Se outra janela
/// já faz isso, fica de reserva.
pub fn start() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| drop(std::thread::spawn(keep)));
}

fn keep() {
    loop {
        if let Ok(first) = Pipe::new(PIPE, true) {
            std::thread::spawn(|| loop {
                // Sai quando a entrada fecha, que é quando nós saímos.
                let child = engine(&["serve", "--while-stdin"]).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
                if let Ok(mut child) = child {
                    let _stdin = child.stdin.take();
                    let _ = child.wait();
                }
                std::thread::sleep(Duration::from_secs(1));
            });
            static BRIDGE: std::sync::Once = std::sync::Once::new();
            BRIDGE.call_once(|| drop(std::thread::spawn(crate::bridge::keep)));
            let _ = attend(PIPE, first, || engine(&["__dial"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn());
        }
        std::thread::sleep(Duration::from_secs(5));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn carries_bytes_both_ways() {
        let name = format!(r"\\.\pipe\rustdock-teste-{}", std::process::id());
        let first = Pipe::new(&name, true).unwrap();
        assert!(Pipe::new(&name, true).is_err(), "só um atende");
        let served = name.clone();
        // O `sort` só responde quando a entrada acaba.
        std::thread::spawn(move || attend(&served, first, || Command::new(r"C:\Windows\System32\sort.exe").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()));
        let script = format!(
            "$p=New-Object IO.Pipes.NamedPipeClientStream('.','{}','InOut');$p.Connect(5000);$b=[Text.Encoding]::ASCII.GetBytes(\"b`r`na`r`n\");$p.Write($b,0,$b.Length);$p.Write($b,0,0);$r=New-Object IO.StreamReader($p);$r.ReadToEnd()",
            name.trim_start_matches(r"\\.\pipe\")
        );
        let out = hidden(Command::new("powershell").args(["-NoProfile", "-Command", &script])).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).split_whitespace().collect::<Vec<_>>(), ["a", "b"], "{}", String::from_utf8_lossy(&out.stderr));
    }
}
