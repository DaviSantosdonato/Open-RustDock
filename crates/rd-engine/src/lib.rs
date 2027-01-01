//! Motor do Open RustDock: runtime de contêineres Linux (namespaces, cgroups,
//! rede bridge própria via netlink, pty), builder de Dockerfile, imagens,
//! registro, volumes e redes.
//!
//! O `rd-core` cuida do formato OCI, do store de blobs e do cliente de
//! registro; este crate traz o comportamento de "motor" por cima.

#![recursion_limit = "256"]
// Fora do Linux não há contêineres, e parte do motor fica sem uso.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

pub mod archive;
pub mod build;
pub mod container;
pub mod docker;
pub mod engine;
pub mod events;
pub mod filter;
pub mod image;
pub mod network;
pub mod runtime;
pub mod secret;
pub mod util;
pub mod volume;

#[cfg(target_os = "linux")]
pub mod netlink;
#[cfg(target_os = "linux")]
mod nft;

/// Etiquetas do Compose, as mesmas do Docker.
/// De que equipe é. O motor é quem escreve, para quem entra pelo time.
pub const TEAM: &str = "openworld.rustdock.team";
/// Marca o que faz parte do Kubernetes: contêineres, redes e volumes.
pub const KUBE: &str = "openworld.rustdock.kube";
/// De qual PersistentVolumeClaim é o volume.
pub const KUBE_CLAIM: &str = "openworld.rustdock.kube.claim";
pub const PROJECT: &str = "com.docker.compose.project";
pub const SERVICE: &str = "com.docker.compose.service";

pub use container::{
    exit_code_of, ContainerConfig, ContainerRecord, ContainerState, CreateOptions, MountSpec,
    PortSpec, Status,
};
pub use engine::{create_options_from_image, state_view, Engine};
pub use image::{PullPolicy, ResolvedImage};
