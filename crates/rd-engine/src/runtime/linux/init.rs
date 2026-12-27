//! Processo `__init`: já está nos namespaces (o `pre_exec` fez `unshare`),
//! monta o rootfs, configura a rede interna, vira PID 1 do contêiner e
//! supervisiona o processo principal (fork + encaminhamento de sinais).

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;

use rd_core::error::{Error, Result};

use crate::netlink::{self, Netlink};
use crate::runtime::linux::helpers::*;
use crate::runtime::InitSpec;

/// Lê um fd numérico de variável de ambiente.
pub fn env_fd(name: &str) -> Option<i32> {
    std::env::var(name).ok().and_then(|s| s.trim().parse::<i32>().ok()).filter(|fd| *fd >= 0)
}

/// Handshake com o supervisor depois do `unshare` de rede: avisa que o
/// namespace já existe e espera o pai terminar de montar veth/bridge.
pub fn net_sync_wait() -> Result<()> {
    let Some(w) = env_fd("RD_SYNC_WRITE_END") else { return Ok(()) };
    let Some(r) = env_fd("RD_SYNC_READ_END") else { return Ok(()) };
    let go = (|| -> io::Result<u8> {
        let b = [b'R'];
        if unsafe { libc::write(w, b.as_ptr() as *const libc::c_void, 1) } != 1 {
            return Err(io::Error::last_os_error());
        }
        let mut g = [0u8; 1];
        loop {
            let n = unsafe { libc::read(r, g.as_mut_ptr() as *mut libc::c_void, 1) };
            if n == 1 {
                return Ok(g[0]);
            }
            if n == 0 {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "supervisor fechou a sincronização"));
            }
            let e = io::Error::last_os_error();
            if e.raw_os_error() != Some(libc::EINTR) {
                return Err(e);
            }
        }
    })();
    unsafe {
        libc::close(w);
        libc::close(r);
    }
    let b = go.map_err(|e| Error::other(format!("sincronização de rede falhou: {e}")))?;
    if b != b'G' {
        return Err(Error::other("sincronização de rede inesperada"));
    }
    Ok(())
}

/// Configura a rede dentro do namespace de rede do contêiner: sobe `lo` e,
/// quando há bridge, atribui IP ao par veth e cria a rota padrão.
pub fn setup_container_net(bridge: Option<&crate::runtime::BridgeNet>) -> Result<()> {
    let mut nl = Netlink::open().map_err(|e| Error::other(format!("netlink: {e}")))?;
    let lo = netlink::if_index("lo").map_err(|e| Error::other(format!("interface lo ausente: {e}")))?;
    nl.set_up(lo).map_err(|e| Error::other(format!("subir lo: {e}")))?;
    if let Some(b) = bridge {
        let idx = netlink::if_index(&b.peer_iface)
            .map_err(|e| Error::other(format!("interface {} do contêiner não apareceu: {e}", b.peer_iface)))?;
        let ip: std::net::Ipv4Addr = b.ip.parse().map_err(|_| Error::other(format!("IP inválido: {}", b.ip)))?;
        let gw: std::net::Ipv4Addr = b.gateway.parse().map_err(|_| Error::other(format!("gateway inválido: {}", b.gateway)))?;
        nl.add_ipv4(idx, ip.octets(), b.prefix).map_err(|e| Error::other(format!("atribuir IP {ip}: {e}")))?;
        nl.set_up(idx).map_err(|e| Error::other(format!("subir {}: {e}", b.peer_iface)))?;
        nl.add_default_route(idx, gw.octets()).map_err(|e| Error::other(format!("rota padrão via {gw}: {e}")))?;
    }
    Ok(())
}

/// Monta o sistema de arquivos do contêiner: binds, /dev, /sys, pivot_root e
/// sistemas pseudo. `rootfs` é o caminho no host do rootfs (antes do pivot).
pub fn setup_mounts(rootfs: &Path, binds: &[crate::runtime::BindMount], sys_files: &BTreeMap<String, String>, mount_sys: bool) -> Result<()> {
    make_mounts_private().map_err(|e| Error::other(format!("preparar namespace de montagem: {e}")))?;
    for (rel, content) in sys_files {
        write_sys_file(rootfs, rel, content).map_err(|e| Error::other(format!("escrever {rel}: {e}")))?;
    }
    for b in binds {
        if !b.source.exists() {
            return Err(Error::other(format!("origem de montagem não existe: {}", b.source.display())));
        }
        let target = if b.source.is_dir() {
            ensure_dir_in_root(rootfs, &b.target)
        } else {
            ensure_file_target(rootfs, &b.target)
        }
        .map_err(|e| Error::other(format!("preparar destino {}: {e}", b.target)))?;
        bind_mount(&b.source, &target, b.read_only)
            .map_err(|e| Error::other(format!("montar {} em {}: {e}", b.source.display(), b.target)))?;
    }
    bind_minimal_dev(rootfs).map_err(|e| Error::other(format!("montar /dev: {e}")))?;
    if mount_sys {
        bind_sys_readonly(rootfs);
    }
    pivot_into(rootfs).map_err(|e| Error::other(format!("pivot_root: {e}")))?;
    mount_pseudo_fs(true).map_err(|e| Error::other(format!("montar /proc: {e}")))?;
    Ok(())
}

/// Ambiente final do processo: o do contêiner mais HOME/USER/LOGNAME coerentes.
pub fn env_with_user(mut env: BTreeMap<String, String>, user: &ResolvedUser) -> BTreeMap<String, String> {
    if let Some(home) = &user.home {
        env.entry("HOME".to_string()).or_insert_with(|| home.clone());
    }
    if let Some(name) = &user.name {
        env.entry("USER".to_string()).or_insert_with(|| name.clone());
        env.entry("LOGNAME".to_string()).or_insert_with(|| name.clone());
    }
    env
}

fn prepare_workdir(workdir: &str) -> io::Result<()> {
    if workdir.is_empty() || workdir == "/" {
        return std::env::set_current_dir("/");
    }
    if std::env::set_current_dir(workdir).is_ok() {
        return Ok(());
    }
    fs::create_dir_all(workdir)?;
    std::env::set_current_dir(workdir)
}

/// Processo __init propriamente dito.
pub fn init_process(spec_path: &Path) -> Result<i32> {
    let spec: InitSpec = serde_json::from_slice(&fs::read(spec_path).map_err(|e| Error::io(spec_path, e))?)
        .map_err(|e| Error::Corrupt(format!("spec do __init inválido: {e}")))?;

    net_sync_wait()?;

    if spec.tty {
        unsafe {
            libc::setsid();
            libc::ioctl(0, libc::TIOCSCTTY as _, 0);
        }
    }

    set_hostname(&spec.hostname).map_err(|e| Error::other(format!("definir hostname: {e}")))?;
    setup_mounts(&spec.rootfs, &spec.mounts, &spec.sys_files, spec.mount_sys)?;

    // Rede dentro do namespace novo.
    setup_container_net(spec.bridge.as_ref())?;

    // Usuário resolvido depois do pivot (lê o /etc/passwd da imagem).
    let resolved = resolve_user(spec.user.as_deref().unwrap_or("")).map_err(|e| Error::other(format!("usuário: {e}")))?;
    let env = env_with_user(spec.env.clone(), &resolved);

    if let Err(e) = prepare_workdir(&spec.workdir) {
        return Err(Error::other(format!("workdir {}: {e}", spec.workdir)));
    }

    // Avisa o supervisor que tudo está montado (ele marca "rodando" e libera o start).
    if let Some(fd) = env_fd("RD_READY_FD") {
        let ok = unsafe { libc::write(fd, b"S".as_ptr() as *const libc::c_void, 1) } == 1;
        unsafe {
            libc::close(fd);
        }
        if !ok {
            return Err(Error::other("não deu para avisar o supervisor que o contêiner está pronto"));
        }
    }

    install_forward_handlers();

    let prefix = "rustdock: ";
    let child_pid = {
        let pid = unsafe { libc::fork() };
        if pid < 0 {
            return Err(Error::other(format!("fork: {}", io::Error::last_os_error())));
        }
        if pid == 0 {
            // Filho: handlers padrão até o exec; troca de usuário e executa.
            reset_signal_handlers_for_child();
            if let Err(e) = remount_proc() {
                eprintln!("{prefix}{e}");
                unsafe { libc::_exit(126) };
            }
            apply_user(&resolved).unwrap_or_else(|e| {
                eprintln!("{prefix}não deu para trocar para o usuário: {e}");
                unsafe { libc::_exit(126) };
            });
            exec_or_die(&spec.argv, &env, prefix);
        }
        pid
    };
    Ok(wait_with_signals(child_pid, true))
}

/// Filhos do fork precisam dos sinais padrão até o exec (exec zera handlers
/// capturados, mas entre fork e exec o handler do pai não deve rodar).
pub fn reset_signal_handlers_for_child() {
    unsafe {
        for sig in [libc::SIGHUP, libc::SIGINT, libc::SIGQUIT, libc::SIGTERM, libc::SIGUSR1, libc::SIGUSR2, libc::SIGWINCH] {
            libc::signal(sig, libc::SIG_DFL);
        }
    }
}
