//! O contêiner no Linux, em ordem de vida:
//!
//! 1. `supervisor` cria os namespaces e cuida do contêiner até o fim;
//! 2. `init` monta tudo por dentro e vira o programa pedido;
//! 3. `exec` entra em um contêiner que já está rodando.

mod cgroup;
mod exec;
mod host_net;
mod identity;
mod init;
mod launch;
mod rootfs;
mod supervisor;
mod sys;
mod terminal;

pub use exec::{enter, exec_main};
pub use host_net::remove_bridge;
pub use init::{init_main, run_step};
pub use rootfs::overlay_works;
pub use supervisor::{start_detached, supervise};
pub use sys::{is_root, signal};
