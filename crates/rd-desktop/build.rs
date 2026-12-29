//! No Windows, o aplicativo leva dentro dele o motor Linux e o comando do
//! terminal já prontos. Quem monta a versão final aponta para esses arquivos
//! com `RUSTDOCK_LINUX_ENGINE` e `RUSTDOCK_WINDOWS_COMMAND`.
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
        pack_command();
        println!("cargo:rerun-if-changed=../../brand/logo.ico");
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../brand/logo.ico").set("ProductName", "Open RustDock").set("FileDescription", "Open RustDock");
        if let Err(e) = res.compile() {
            println!("cargo:warning=sem ícone no executável: {e}");
        }
    }
}

#[cfg(windows)]
fn pack_command() {
    println!("cargo:rerun-if-env-changed=RUSTDOCK_WINDOWS_COMMAND");
    let mut packed = Vec::new();
    if let Some(command) = std::env::var_os("RUSTDOCK_WINDOWS_COMMAND") {
        println!("cargo:rerun-if-changed={}", PathBuf::from(&command).display());
        let bytes = std::fs::read(&command).expect("RUSTDOCK_WINDOWS_COMMAND não pôde ser lido");
        let mut gz = flate2::write::GzEncoder::new(&mut packed, flate2::Compression::best());
        std::io::Write::write_all(&mut gz, &bytes).and_then(|()| gz.finish().map(drop)).expect("compactar o comando");
    }
    std::fs::write(PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR")).join("comando"), packed).expect("OUT_DIR");
}
