//! No Windows, o aplicativo leva dentro dele o motor Linux já pronto. Quem
//! monta a versão final aponta `RUSTDOCK_LINUX_ENGINE` para esse arquivo.
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-env-changed=RUSTDOCK_LINUX_ENGINE");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR")).join("motor");
    match std::env::var_os("RUSTDOCK_LINUX_ENGINE") {
        Some(engine) => {
            println!("cargo:rerun-if-changed={}", PathBuf::from(&engine).display());
            std::fs::copy(&engine, &out).expect("RUSTDOCK_LINUX_ENGINE não pôde ser lido");
        }
        None => std::fs::write(&out, []).expect("OUT_DIR"),
    }
    #[cfg(windows)]
    {
        println!("cargo:rerun-if-changed=../../brand/logo.ico");
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../brand/logo.ico").set("ProductName", "Open RustDock").set("FileDescription", "Open RustDock");
        if let Err(e) = res.compile() {
            println!("cargo:warning=sem ícone no executável: {e}");
        }
    }
}
