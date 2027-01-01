//! Núcleo do Open RustDock: tudo que não depende do kernel para funcionar.
//!
//! Aqui vivem o formato de imagem OCI, o cliente de registro (pull/push), o
//! armazenamento por conteúdo (blobs, camadas e rootfs materializado), a
//! extração segura de camadas com whiteouts e as credenciais.

pub mod auth;
pub mod digest;
pub mod error;
pub mod flaws;
pub mod git;
pub mod layer;
pub mod oci;
pub mod platform;
pub mod reference;
pub mod registry;
pub mod sign;
pub mod store;
pub mod vault;

pub use digest::Digest;
pub use error::{Error, Result};
pub use platform::Platform;
pub use reference::Reference;
