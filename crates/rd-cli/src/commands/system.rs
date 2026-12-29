//! Espaço em disco, limpeza e informações do motor.

use anyhow::{bail, Context, Result};
use rd_core::platform::Platform;
use rd_engine::util::human_size;
use rd_engine::{runtime, Engine};

use crate::args::SystemCmd;
use crate::output::{confirm, short_id, Table};

pub fn run(engine: &Engine, command: SystemCmd) -> Result<i32> {
    match command {
        SystemCmd::Df => df(engine),
        SystemCmd::Info => info(engine),
        SystemCmd::Events(a) => super::watch::events(engine, &a),
        SystemCmd::Prune { all, volumes, force } => prune(engine, all, volumes, force),
    }
}

fn df(engine: &Engine) -> Result<i32> {
    let df = engine.df()?;
    let mut images = Table::new(["REPOSITÓRIO", "TAG", "ID", "TAMANHO", "COMPARTILHADO", "EXCLUSIVO", "CONTÊINERES"], &[3, 4, 5, 6]);
    for i in df.images {
        images.row([i.repository, i.tag, short_id(&i.id), human_size(i.size), human_size(i.shared), human_size(i.unique), i.containers.to_string()]);
    }
    let mut containers = Table::new(["NOME", "ID", "TAMANHO"], &[2]);
    for c in df.containers {
        containers.row([c.name, c.id, human_size(c.size)]);
    }
    let mut volumes = Table::new(["NOME", "TAMANHO", "EM USO"], &[1, 2]);
    for v in df.volumes {
        volumes.row([v.name, human_size(v.size), v.in_use.to_string()]);
    }
    let cache: u64 = engine.build_cache().iter().map(|c| c.size).sum();
    for (title, table) in [("IMAGENS", images), ("CONTÊINERES", containers), ("VOLUMES", volumes)] {
        println!("{title}");
        table.print();
        println!();
    }
    println!("cache de build: {} (veja com `rustdock builder du`)", human_size(cache));
    println!("total em disco: {}", human_size(df.total_bytes));
    Ok(0)
}

fn prune(engine: &Engine, all: bool, volumes: bool, force: bool) -> Result<i32> {
    let mut what = vec!["os contêineres parados", "as sobras de imagens removidas"];
    if all {
        what.push("as imagens que nenhum contêiner usa");
    }
    if volumes {
        what.push("os volumes sem uso, com tudo o que há dentro");
    }
    if !force && !confirm(&format!("Isto apaga {}. Continuar?", what.join(", ")))? {
        return Ok(0);
    }
    let r = engine.prune(all, volumes)?;
    println!("contêineres removidos: {}", r.containers_removed);
    println!("imagens removidas: {}", r.images_removed);
    println!("volumes removidos: {}", r.volumes_removed);
    println!("arquivos sem dono removidos: {}", r.blobs_removed);
    println!("espaço liberado: {}", human_size(r.bytes_reclaimed));
    Ok(0)
}

pub fn info(engine: &Engine) -> Result<i32> {
    let i = engine.info()?;
    let root = if i.rootless { "não (as redes próprias e -p precisam de root)" } else { "sim" };
    for (name, value) in [
        ("Versão", format!("{} (commit {})", i.version, i.commit)),
        ("Plataforma", format!("{}/{} (kernel {})", i.os, i.arch, i.kernel)),
        ("Armazenamento", i.store),
        ("Motor", i.runtime),
        ("Root", root.into()),
        ("Cgroups", i.cgroup),
        ("Contêineres", format!("{} ({} em execução)", i.containers_total, i.containers_running)),
        ("Imagens", i.images.to_string()),
        ("Volumes", i.volumes.to_string()),
        ("Redes", i.networks.to_string()),
    ] {
        println!("{:<15}{value}", format!("{name}:"));
    }
    Ok(0)
}

pub fn version() -> Result<i32> {
    println!("rustdock {} (commit {})", env!("CARGO_PKG_VERSION"), option_env!("RD_COMMIT").unwrap_or("dev"));
    println!("plataforma: {}", Platform::host());
    #[cfg(windows)]
    let here = if crate::wsl::ready() { "sim, no motor do WSL 2" } else { "ainda não; abra o aplicativo Open RustDock uma vez" };
    #[cfg(not(windows))]
    let here = if runtime::is_supported() { "sim" } else { "não (precisa de Linux)" };
    println!("roda contêineres aqui: {here}");
    Ok(0)
}

pub fn self_test() -> Result<i32> {
    const TEXT: &[u8] = b"rustdock-self-test";
    println!("autoteste do Open RustDock {}", env!("CARGO_PKG_VERSION"));
    let engine = Engine::open()?;
    println!("  ✓ armazenamento aberto em {}", engine.store.root().display());

    let file = engine.store.temp_path("self-test");
    let back = std::fs::write(&file, TEXT).and_then(|_| std::fs::read(&file));
    let _ = std::fs::remove_file(&file);
    if back.with_context(|| format!("não deu para gravar em {}", file.display()))? != TEXT {
        bail!("o arquivo de teste voltou diferente do que foi gravado");
    }
    println!("  ✓ gravação e leitura funcionam");

    let i = engine.info()?;
    println!("  ✓ estado lido: {} contêineres, {} imagens, {} volumes, {} redes", i.containers_total, i.images, i.volumes, i.networks);
    match runtime::is_supported() {
        true => println!("  ✓ este sistema roda contêineres"),
        false => println!("  • este sistema não roda contêineres, só cuida de imagens (normal fora do Linux)"),
    }
    println!("autoteste OK");
    Ok(0)
}
