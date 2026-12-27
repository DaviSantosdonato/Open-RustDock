//! `inspect`: tudo sobre contêineres, imagens, redes e volumes, com os nomes
//! de campo do Docker.

use anyhow::{anyhow, Result};
use rd_core::Error;
use rd_engine::Engine;
use serde_json::Value;

use crate::args::InspectArgs;
use crate::output::explain;
use crate::template::Template;

fn find(engine: &Engine, key: &str, kind: Option<&str>) -> Result<Value> {
    let container = || Ok(engine.container_view(&engine.get_container(key)?));
    let image = || engine.inspect_image(key);
    let network = || engine.network_view(&engine.get_network(key)?);
    let volume = || Ok(engine.volume_view(&engine.get_volume(key)?));
    match kind {
        Some("container") => Ok(container()?),
        Some("image") => Ok(image()?),
        Some("network") => Ok(network()?),
        Some(_) => Ok(volume()?),
        // Com o mesmo nome, vale o contêiner.
        None => match container().or_else(|_: Error| image()) {
            Err(Error::ImageNotFound(_)) => network().or_else(|_: Error| volume()).map_err(|_: Error| anyhow!("não há contêiner nem imagem chamado {key}")),
            other => Ok(other?),
        },
    }
}

pub fn inspect(engine: &Engine, a: &InspectArgs) -> Result<i32> {
    let template = a.format.as_deref().map(Template::new).transpose()?;
    let (mut found, mut code) = (Vec::new(), 0);
    for key in &a.targets {
        match find(engine, key, a.kind.as_deref()) {
            Ok(view) => found.push(view),
            Err(e) => {
                eprintln!("erro: {}", explain(&e));
                code = 1;
            }
        }
    }
    match template {
        Some(t) => found.iter().try_for_each(|v| t.text(v).map(|text| println!("{text}")))?,
        None if found.is_empty() => {}
        None => println!("{}", serde_json::to_string_pretty(&found)?),
    }
    Ok(code)
}
