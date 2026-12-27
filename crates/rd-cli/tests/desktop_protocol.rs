use serde_json::{json, Value};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

struct Store(PathBuf);
impl Store {
    fn new() -> Self {
        let path =
            std::env::temp_dir().join(format!("rustdock-desktop-test-{}", rd_core::store::random_hex(8)));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn request(&self, payload: Value) -> Value {
        let mut child = Command::new(env!("CARGO_BIN_EXE_rustdock"))
            .arg("__desktop-api")
            .env("RUSTDOCK_HOME", &self.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        serde_json::from_slice(&output.stdout).unwrap_or_else(|e| {
            panic!(
                "{e}: stdout={} stderr={}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )
        })
    }
}
impl Drop for Store {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn desktop_volume_lifecycle_and_snapshot() {
    let store = Store::new();
    let created = store.request(json!({"action":"create_volume","name":"test-volume"}));
    assert_eq!(created["ok"], true, "{created}");
    let snapshot = store.request(json!({"action":"snapshot"}));
    assert_eq!(snapshot["version"], 1);
    assert_eq!(snapshot["ok"], true, "{snapshot}");
    assert!(snapshot["data"]["volumes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v["name"] == "test-volume"));
    assert_eq!(
        store.request(json!({"action":"remove_volume","name":"test-volume"}))["ok"],
        true
    );
}

#[test]
fn desktop_rejects_invalid_requests() {
    let store = Store::new();
    let response = store.request(json!({"action":"unknown"}));
    assert_eq!(response["version"], 1);
    assert_eq!(response["ok"], false);
    assert!(response["error"].is_string());
}
