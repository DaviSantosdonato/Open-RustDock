//! `update`: troca o programa pela versão publicada.

use anyhow::{bail, Context, Result};
use rd_engine::util::human_size;
use rd_update::{COMMIT, VERSION};

/// O arquivo publicado para este sistema.
fn file_name() -> Result<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => Ok("rustdock.exe"),
        ("linux", "x86_64") => Ok("rustdock-linux-x86_64"),
        ("linux", "aarch64") => Ok("rustdock-linux-aarch64"),
        (os, arch) => bail!("não há programa publicado para {os}/{arch}; compile com `cargo build --release`"),
    }
}

pub fn run(only_check: bool) -> Result<i32> {
    let new = rd_update::check()?;
    let short = |commit: &str| commit.chars().take(10).collect::<String>();
    println!("versão atual:     {VERSION} (commit {})", short(COMMIT));
    println!("versão publicada: {} (commit {})", new.version, short(&new.commit));
    if !new.newer {
        println!("você já está na versão mais recente");
        return Ok(0);
    }
    let me = std::env::current_exe().context("não deu para achar o programa atual")?;
    // No Windows ele vem com o aplicativo, que troca os dois juntos.
    if cfg!(windows) && me.ancestors().nth(2).is_some_and(|app| app.join("Open RustDock.exe").is_file()) {
        println!("há uma versão nova: abra o aplicativo Open RustDock, que atualiza também este comando");
        return Ok(0);
    }
    if only_check {
        println!("há uma versão nova: rode `rustdock update` para instalar");
        return Ok(0);
    }
    let name = file_name()?;
    println!("baixando {name}{}", new.size(name).map(|s| format!(" ({})", human_size(s))).unwrap_or_default());
    new.install(name, &me)?;
    println!("atualizado para {}; abra o rustdock de novo para usar", new.version);
    Ok(0)
}
