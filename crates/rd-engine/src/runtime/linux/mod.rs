//! O contêiner no Linux, em ordem de vida:
//!
//! 1. `supervisor` cria os namespaces e cuida do contêiner até o fim;
//! 2. `init` monta tudo por dentro e vira o programa pedido;
//! 3. `exec` entra em um contêiner que já está rodando.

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

pub use exec::{enter, exec_main};
pub use cgroup::{freeze, set_limits};
pub use host_net::{plug_live, remove_bridge, unplug_live};
pub use hub::{attach, wait_attach};
pub use init::{init_main, run_step};
pub use rootfs::overlay_works;
pub use supervisor::{refresh_hosts, start_detached, supervise};
pub use sys::{is_root, signal};
pub use terminal::attach_here;
pub use view::{with_files, View};
