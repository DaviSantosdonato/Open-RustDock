// Ferramenta de desenvolvimento: baixa uma imagem e mostra o resultado.
// uso: cargo run -p rd-core --example pull -- alpine:3.20
use rd_core::registry::RegistryClient;
use rd_core::store::Store;
use rd_core::{Platform, Reference};

fn main() {
    let arg = std::env::args().nth(1).unwrap_or_else(|| "alpine:3.20".into());
    let r = Reference::parse(&arg).unwrap();
    let store = Store::open_default().unwrap();
    let client = RegistryClient::new(store.clone()).unwrap();
    let platform = Platform::host();
    let mut last = String::new();
    let pulled = client
        .pull(&r, &platform, &mut |ev| {
            let line = match ev {
                rd_core::registry::ProgressEvent::Resolving { reference } => format!("resolvendo {reference}"),
                rd_core::registry::ProgressEvent::LayerStart { index, total, digest, size, cached } => {
                    format!("camada {}/{total} {digest} {size} bytes{}", index + 1, if cached { " (cache)" } else { "" })
                }
                rd_core::registry::ProgressEvent::LayerProgress { index, total, downloaded, size } => {
                    format!("camada {}/{total} {downloaded}/{size}", index + 1)
                }
                rd_core::registry::ProgressEvent::LayerDone { .. } => return,
                rd_core::registry::ProgressEvent::Extracting { done, total } => format!("extraindo {done}/{total}"),
                rd_core::registry::ProgressEvent::Uploading { .. } => return,
                rd_core::registry::ProgressEvent::Done => "pronto".into(),
            };
            if line != last {
                println!("{line}");
                last = line.clone();
            }
        })
        .unwrap();
    println!("manifesto: {}", pulled.manifest_digest);
    println!("config: {}", pulled.config_digest);
    println!("camadas baixadas: {}", pulled.layers_downloaded);
    println!("rootfs: {}", store.rootfs_cache_dir(&pulled.config_digest).display());
    for s in store.list_images().unwrap() {
        println!("imagem: {}:{} id={} size={} platform={:?}", s.name, s.tag, &s.id[..12], s.size, s.platform);
    }
}
