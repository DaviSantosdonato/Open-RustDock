//! Imagens que estão no computador.

use std::collections::BTreeSet;

use anyhow::Result;
use rd_engine::util::{friendly_time, human_size, relative_time};
use rd_engine::{state_view, Engine};

use crate::args::{HistoryArgs, ImagesArgs, InspectArgs, RmiArgs, TagArgs};
use crate::output::{each, short_id, short_line, Table};

pub fn list(engine: &Engine, a: &ImagesArgs) -> Result<i32> {
    let images = engine.list_images()?;
    if a.quiet {
        // Uma imagem com dois nomes aparece uma vez só.
        let mut seen = BTreeSet::new();
        images.iter().filter(|i| seen.insert(&i.id)).for_each(|i| println!("{}", i.id));
        return Ok(0);
    }
    if images.is_empty() {
        println!("nenhuma imagem ainda; baixe com `rustdock pull <imagem>` ou construa com `rustdock build -t nome .`");
        return Ok(0);
    }
    let mut table = Table::new(["REPOSITÓRIO", "TAG", "ID", "CRIADO", "TAMANHO"], &[]);
    for i in &images {
        let created = i.created.as_deref().map_or("-".into(), relative_time);
        table.row([i.name.clone(), i.tag.clone(), short_id(&i.id), created, human_size(i.size)]);
    }
    table.print();
    Ok(0)
}

pub fn remove(engine: &Engine, a: &RmiArgs) -> Result<i32> {
    each(&a.images, |key| Ok(engine.remove_image(key, a.force)?.join("\n")))
}

pub fn tag(engine: &Engine, a: &TagArgs) -> Result<i32> {
    engine.tag_image(&a.source, &a.target)?;
    Ok(0)
}

pub fn history(engine: &Engine, a: &HistoryArgs) -> Result<i32> {
    let mut table = Table::new(["CRIADO", "CRIADO POR", "TAMANHO", "COMENTÁRIO"], &[]);
    for row in engine.image_history(&a.image)? {
        table.row([
            row.created.as_deref().map_or("-".into(), friendly_time),
            short_line(&row.created_by, 64),
            human_size(row.size.unwrap_or(0)),
            short_line(&row.comment, 40),
        ]);
    }
    table.print();
    Ok(0)
}

/// Um contêiner ou uma imagem. Com o mesmo nome, vale o contêiner.
pub fn inspect(engine: &Engine, a: &InspectArgs) -> Result<i32> {
    let found = match engine.get_container(&a.target) {
        Ok(container) => state_view(&container),
        Err(_) => engine.inspect_image(&a.target).map_err(|e| match e {
            rd_core::Error::ImageNotFound(key) => anyhow::anyhow!("não há contêiner nem imagem chamado {key}"),
            other => other.into(),
        })?,
    };
    println!("{}", serde_json::to_string_pretty(&found)?);
    Ok(0)
}
