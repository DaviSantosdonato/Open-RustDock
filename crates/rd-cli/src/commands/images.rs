//! Imagens que estão no computador.

use std::collections::BTreeSet;

use anyhow::Result;
use rd_engine::filter::Filters;
use rd_engine::util::{docker_time, friendly_time, human_size, relative_time, uptime_words};
use rd_engine::Engine;
use serde_json::{json, Value};

use crate::args::{HistoryArgs, ImagesArgs, RmiArgs, TagArgs};
use crate::output::{confirm, each, short_id, short_line, Table};
use crate::template::Template;

pub fn list(engine: &Engine, a: &ImagesArgs) -> Result<i32> {
    let images = engine.filter_images(&Filters::from_words(&a.list.filter)?, a.name.as_deref())?;
    let id = |id: &str| if a.no_trunc { format!("sha256:{id}") } else { short_id(id) };
    if a.quiet {
        // Uma imagem com dois nomes aparece uma vez só.
        let mut seen = BTreeSet::new();
        images.iter().filter(|i| seen.insert(&i.id)).for_each(|i| println!("{}", i.id));
        return Ok(0);
    }
    if let Some(format) = &a.list.format {
        let row = |i: &rd_core::store::ImageSummary| {
            let since = i.created.as_deref().map_or("N/A".into(), |t| format!("{} ago", uptime_words(t)));
            json!({
                "Repository": i.name, "Tag": i.tag, "ID": id(&i.id), "Digest": i.manifest_digest, "Size": human_size(i.size),
                "CreatedSince": since, "CreatedAt": i.created.as_deref().map_or("N/A".into(), docker_time),
            })
        };
        let rows: Vec<Value> = images.iter().map(row).collect();
        let titles = json!({"Repository": "REPOSITORY", "Tag": "TAG", "ID": "IMAGE ID", "Digest": "DIGEST", "Size": "SIZE", "CreatedSince": "CREATED", "CreatedAt": "CREATED AT"});
        return Template::new(format)?.print(&rows, &titles).map(|()| 0);
    }
    if images.is_empty() && (a.name.is_some() || !a.list.filter.is_empty()) {
        println!("nenhuma imagem combina com o que foi pedido");
        return Ok(0);
    }
    if images.is_empty() {
        println!("nenhuma imagem ainda; baixe com `rustdock pull <imagem>` ou construa com `rustdock build -t nome .`");
        return Ok(0);
    }
    if a.digests {
        let mut table = Table::new(["REPOSITÓRIO", "TAG", "DIGEST", "ID", "CRIADO", "TAMANHO"], &[]);
        for i in &images {
            table.row([i.name.clone(), i.tag.clone(), i.manifest_digest.clone(), id(&i.id), i.created.as_deref().map_or("-".into(), relative_time), human_size(i.size)]);
        }
        table.print();
        return Ok(0);
    }
    let mut table = Table::new(["REPOSITÓRIO", "TAG", "ID", "CRIADO", "TAMANHO"], &[]);
    for i in &images {
        let created = i.created.as_deref().map_or("-".into(), relative_time);
        table.row([i.name.clone(), i.tag.clone(), id(&i.id), created, human_size(i.size)]);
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

pub fn prune(engine: &Engine, all: bool, force: bool) -> Result<i32> {
    let what = if all { "todas as imagens que nenhum contêiner usa" } else { "as imagens sem nome que nenhum contêiner usa" };
    if !force && !confirm(&format!("Isto apaga {what}. Continuar?"))? {
        return Ok(0);
    }
    let (removed, freed) = engine.prune_images(all)?;
    removed.iter().for_each(|r| println!("{r}"));
    println!("espaço liberado: {}", human_size(freed));
    Ok(0)
}
