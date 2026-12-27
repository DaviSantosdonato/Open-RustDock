//! Passo de build (`__step` / RUN): roda um comando dentro do rootfs da
//! imagem em um namespace de montagem próprio, sem precisar de um contêiner
//! completo. Usado pelo builder para cada RUN.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use rd_core::error::{Error, Result};

use crate::runtime::linux::helpers::*;
use crate::runtime::linux::init::{
    env_with_user, env_fd, reset_signal_handlers_for_child, setup_mounts,
};
use crate::runtime::StepSpec;

static STEP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Roda um passo de build (chamado pelo builder, no processo pai).
/// Cria o arquivo de spec, dispara `rustdock __step <spec>` com os namespaces
/// e devolve o código de saída (stdout/stderr vão direto para o terminal).
pub fn run_step(spec: &StepSpec) -> Result<i32> {
    let exe = std::env::current_exe().map_err(|e| Error::other(format!("executável do RustDock: {e}")))?;
    let dir = std::env::temp_dir();
    let spec_path = dir.join(format!(
        "rustdock-step-{}-{}-{}.json",
        std::process::id(),
        STEP_COUNTER.fetch_add(1, Ordering::SeqCst),
        rd_core::store::random_hex(4)
    ));
    fs::write(&spec_path, serde_json::to_vec(spec)?).map_err(|e| Error::io(&spec_path, e))?;

    let rootless = !crate::runtime::is_root();
    let mut cmd = Command::new(&exe);
    cmd.arg("__step").arg(&spec_path);
    cmd.stdin(Stdio::null()).stdout(Stdio::inherit()).stderr(Stdio::inherit());
    let flags = if spec.isolate {
        NsFlags { mount: true, uts: true, ipc: true, pid: true, net: false, user: rootless }
    } else {
        NsFlags { mount: false, uts: false, ipc: false, pid: false, net: false, user: false }
    };
    let hs = if rootless && spec.isolate {
        Some(handshake_pipe().map_err(|e| Error::other(format!("pipe de userns: {e}")))?)
    } else {
        None
    };
    let hs_fds = hs.as_ref().map(|h| (h.child_r.as_raw_fd(), h.child_w.as_raw_fd()));
    unsafe {
        install_pre_exec(&mut cmd, flags.bits(), hs_fds, vec![]);
    }
    let res = cmd.spawn().map_err(|e| Error::other(format!("não deu para iniciar o passo de build: {e}")));
    let mut child = match res {
        Ok(c) => c,
        Err(e) => {
            let _ = fs::remove_file(&spec_path);
            return Err(e);
        }
    };
    let userns_parent = hs.map(|h| {
        drop(h.child_r);
        drop(h.child_w);
        (h.parent_r, h.parent_w)
    });
    if let Some((pr, pw)) = &userns_parent {
        if let Err(e) = (|| -> io::Result<()> {
            let _ = read_byte(pr.as_raw_fd())?;
            write_id_maps(child.id())?;
            write_byte(pw.as_raw_fd(), b'G')
        })() {
            let _ = child.kill();
            let _ = child.wait();
            let _ = fs::remove_file(&spec_path);
            return Err(Error::other(format!("user namespace do build falhou: {e}")));
        }
    }
    drop(userns_parent);
    let status = child.wait().map_err(|e| Error::other(format!("esperar o passo de build: {e}")))?;
    let _ = fs::remove_file(&spec_path);
    Ok(status_to_code(status))
}

/// Processo `__step`: já está nos namespaces pedidos. Monta o rootfs, roda o
/// comando (com encaminhamento de sinais) e sai com o código dele.
pub fn step_process(spec_path: &Path) -> Result<i32> {
    let spec: StepSpec = serde_json::from_slice(&fs::read(spec_path).map_err(|e| Error::io(spec_path, e))?)
        .map_err(|e| Error::Corrupt(format!("spec do __step inválido: {e}")))?;
    let _ = env_fd("RD_UNUSED");

    if spec.isolate {
        set_hostname(&spec.hostname).map_err(|e| Error::other(format!("hostname do build: {e}")))?;
        setup_mounts(&spec.rootfs, &spec.mounts, &BTreeMap::new(), false)?;
    }

    let resolved = resolve_user(spec.user.as_deref().unwrap_or("")).map_err(|e| Error::other(format!("usuário do build: {e}")))?;
    let env = env_with_user(spec.env.clone(), &resolved);

    if spec.workdir.is_empty() || spec.workdir == "/" {
        let _ = std::env::set_current_dir("/");
    } else if std::env::set_current_dir(&spec.workdir).is_err() {
        fs::create_dir_all(&spec.workdir).map_err(|e| Error::other(format!("criar workdir {}: {e}", spec.workdir)))?;
        std::env::set_current_dir(&spec.workdir).map_err(|e| Error::other(format!("entrar no workdir {}: {e}", spec.workdir)))?;
    }

    install_forward_handlers();
    let prefix = "rustdock: ";
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        return Err(Error::other(format!("fork: {}", io::Error::last_os_error())));
    }
    if pid == 0 {
        reset_signal_handlers_for_child();
        if spec.isolate {
            if let Err(e) = remount_proc() {
                eprintln!("{prefix}{e}");
                unsafe { libc::_exit(126) };
            }
        }
        apply_user(&resolved).unwrap_or_else(|e| {
            eprintln!("{prefix}não deu para trocar para o usuário: {e}");
            unsafe { libc::_exit(126) };
        });
        exec_or_die(&spec.argv, &env, prefix);
    }
    Ok(wait_with_signals(pid, false))
}

#[allow(dead_code)]
pub fn _sleep_briefly() {
    std::thread::sleep(Duration::from_millis(1));
}
