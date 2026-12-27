//! Fora do Linux: as mesmas funções, com o motivo de não rodar.

use rd_core::error::Result;

use super::{ensure_supported, ExecSpec, StepSpec};
use crate::Engine;

fn refuse<T>() -> Result<T> {
    Err(ensure_supported().expect_err("só compila fora do Linux"))
}

pub fn is_root() -> bool {
    false
}
pub fn overlay_works(_: &std::path::Path) -> bool {
    false
}
pub fn remove_bridge(_: &str) {}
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
pub fn run_step(_: &StepSpec) -> Result<i32> {
    refuse()
}
