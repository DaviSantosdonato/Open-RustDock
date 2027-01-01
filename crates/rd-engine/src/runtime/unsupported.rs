//! Fora do Linux: as mesmas funções, com o motivo de não rodar.

use rd_core::error::Result;

use super::{ensure_supported, ExecSpec, Listen, StepSpec};
use crate::Engine;

fn refuse<T>() -> Result<T> {
    Err(ensure_supported().expect_err("só compila fora do Linux"))
}

pub fn first_time_since_boot(_: &std::path::Path) -> bool {
    false
}
pub fn is_root() -> bool {
    false
}
pub fn overlay_works(_: &std::path::Path) -> bool {
    false
}
pub fn clear(_: &str) {}
pub fn remove_bridge(_: &str) {}
pub fn raise_bridge(_: &crate::network::Network) -> std::io::Result<()> {
    Ok(())
}
pub fn resolvers(_: &crate::network::Network) -> String {
    String::new()
}
pub fn signal(_: i32, _: i32) -> Result<()> {
    refuse()
}
pub fn start_detached(_: &Engine, _: &str) -> Result<()> {
    refuse()
}
pub fn supervise(_: &Engine, _: &str, _: bool) -> Result<i32> {
    refuse()
}
pub fn init_main() -> i32 {
    1
}
pub fn exec_main() -> Result<i32> {
    refuse()
}
pub fn enter(_: &Engine, _: &ExecSpec) -> Result<i32> {
    refuse()
}
pub fn run_step(_: &StepSpec, _: Option<Listen>) -> Result<i32> {
    refuse()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum View {
    Inside,
    Plain,
}
pub fn with_files<T: Send>(_: &Engine, _: &crate::ContainerRecord, _: View, _: impl FnOnce(&std::path::Path) -> Result<T> + Send) -> Result<T> {
    refuse()
}
pub fn refresh_hosts(_: &Engine, _: &[crate::network::Network]) {}
pub fn set_limits(_: &std::path::Path, _: &crate::ContainerConfig) -> Vec<String> {
    Vec::new()
}
pub fn freeze(_: &std::path::Path, _: bool) -> std::io::Result<()> {
    Ok(())
}
pub fn plug_live(_: &crate::network::Network, _: &str, _: i32, _: &super::BridgeNet) -> std::io::Result<Vec<String>> {
    Ok(Vec::new())
}
pub fn unplug_live(_: &crate::network::Network, _: &str, _: i32, _: &[super::BridgeNet]) -> std::io::Result<()> {
    Ok(())
}
