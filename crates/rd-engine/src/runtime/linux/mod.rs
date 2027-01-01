//! O contêiner no Linux, em ordem de vida:
//!
//! 1. `supervisor` cria os namespaces e cuida do contêiner até o fim;
//! 2. `init` monta tudo por dentro e vira o programa pedido;
//! 3. `exec` entra em um contêiner que já está rodando.

mod attendant;
mod cgroup;
mod exec;
mod devices;
mod host_net;
mod hub;
mod identity;
mod init;
mod launch;
mod rootfs;
mod seccomp;
mod supervisor;
mod sys;
mod terminal;
mod view;

pub use attendant::{call as call_attendant, default_socket};
pub use exec::{enter, exec_main};
pub use cgroup::{clear, freeze, set_limits};
pub use host_net::{answer_for, guard, in_net, open_tunnel, plug_live, raise_bridge, remove_bridge, route_through, unplug_live, Relay};
pub use hub::{attach, wait_attach};
pub use init::{init_main, run_step};
pub use rootfs::overlay_works;
pub use supervisor::{own_resolvers as resolvers, refresh_hosts, start_detached, supervise};
pub use sys::{is_root, signal};
pub use terminal::attach_here;
pub use view::{with_files, View};

/// A primeira vez que perguntam desde que este Linux ligou. A marca fica em
/// uma pasta que se esvazia sozinha a cada partida.
pub fn first_time_since_boot(root: &std::path::Path) -> bool {
    let dir = match std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !is_root() && !d.is_empty()) {
        Some(dir) => std::path::PathBuf::from(dir),
        None => "/run".into(),
    };
    let name = rd_core::Digest::sha256_bytes(root.as_os_str().as_encoded_bytes());
    let mark = dir.join(format!("rustdock-{}.boot", &name.hex()[..12]));
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap_or_default();
    if std::fs::read_to_string(&mark).is_ok_and(|b| b == boot) {
        return false;
    }
    // Sem a marca, religar a cada partida do serviço contrariaria quem parou.
    std::fs::write(&mark, boot).is_ok()
}
