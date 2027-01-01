//! Imagens pela API: baixar, enviar, construir, guardar e abrir.

use std::io::{BufRead, BufReader, Read};
use std::process::{Command, Stdio};

use anyhow::{Context, Result};
use rd_core::registry::ProgressEvent;
use rd_core::Reference;
use rd_engine::filter::Filters;
use rd_engine::Engine;
use serde_json::{json, Value};

use super::http::{Chunks, Conn, Request};
use super::{filters, permit, wrong, Api};

const JSON: [(&str, &str); 1] = [("Content-Type", "application/json")];

/// `nome` e `tag` separados, como a API manda; a tag pode ser um digest.
fn full_name(name: &str, tag: &str) -> String {
    match tag {
        "" => name.to_string(),
        _ if tag.starts_with("sha256:") => format!("{name}@{tag}"),
        _ => format!("{name}:{tag}"),
    }
}

/// Com o login que veio no pedido, se veio.
fn engine_for(engine: &Engine, r: &Request, image: &str) -> Result<Option<Engine>> {
    let Some((user, pass)) = rd_core::auth::from_header(r.header("x-registry-auth")) else { return Ok(None) };
    Ok(Some(engine.with_login(&Reference::parse(image)?.registry, &user, &pass)?))
}

pub fn route(api: &Api, r: &Request, c: &mut Conn, method: &str, parts: &[&str]) -> Result<()> {
    let e = &api.engine_for(&c.who)?;
    match (method, parts) {
        ("GET", ["json"]) => list(api, r, c),
        ("POST", ["create"]) if !r.q("fromSrc").is_empty() => import(api, r, c),
        ("POST", ["create"]) => pull(api, r, c),
        ("POST", ["load"]) => load(api, r, c),
        ("POST", ["prune"]) => {
            // `dangling=false` é o `-a` do terminal.
            let all = r.q("filters").contains("\"dangling\"") && !r.q("filters").contains("true") && !r.q("filters").contains("\"1\"");
            let (removed, freed) = e.prune_images(all)?;
            let removed: Vec<Value> = removed.iter().map(|x| json!({"Deleted": x})).collect();
            Ok(c.json(200, &json!({"ImagesDeleted": removed, "SpaceReclaimed": freed}))?)
        }
        ("GET", ["search"]) => {
            let limit = r.q("limit").parse().unwrap_or(25);
            let rows = api.engine_for(&c.who)?.registry.search(r.q("term"), limit, 1)?.list.into_iter().map(|s| json!({"name": s.name, "description": s.description, "star_count": s.stars, "is_official": s.official, "is_automated": false}));
            Ok(c.json(200, &rows.collect())?)
        }
        ("GET", ["get"]) => save(api, &r.all("names").iter().flat_map(|n| n.split(',')).map(String::from).collect::<Vec<_>>(), c),
        // O nome da imagem pode ter barras.
        ("GET", [name @ .., "json"]) => {
            let mut view = e.inspect_image(&name.join("/"))?;
            permit::hide_image(&c.who, &mut view);
            Ok(c.json(200, &view)?)
        }
        ("GET", [name @ .., "get"]) => save(api, &[name.join("/")], c),
        ("GET", [name @ .., "history"]) => {
            let name = name.join("/");
            let id = e.inspect_image(&name)?["Id"].clone();
            let rows = e.image_history(&name)?.into_iter().enumerate().map(|(i, h)| {
                json!({"Id": if i == 0 { id.clone() } else { json!("<missing>") }, "Created": h.created.as_deref().map_or(0, rd_engine::docker::unix_time), "CreatedBy": permit::hide_step(&c.who, &h.created_by), "Comment": h.comment, "Size": h.size.unwrap_or(0), "Tags": null})
            });
            Ok(c.json(200, &rows.collect())?)
        }
        ("POST", [name @ .., "tag"]) => {
            e.tag_image(&name.join("/"), &full_name(r.q("repo"), r.q("tag")))?;
            Ok(c.empty(201)?)
        }
        ("POST", [name @ .., "push"]) => push(api, &full_name(&name.join("/"), r.q("tag")), r, c),
        ("DELETE", name) => {
            let name = name.join("/");
            let id = e.inspect_image(&name)?["Id"].clone();
            let rows = e.remove_image(&name, r.yes("force"))?.into_iter().map(|line| match line.strip_prefix("etiqueta removida: ") {
                Some(tag) => json!({"Untagged": tag}),
                None => json!({"Deleted": id}),
            });
            Ok(c.json(200, &rows.collect())?)
        }
        _ => Err(wrong(404, format!("não atendemos {method} images/{}", parts.join("/")))),
    }
}

fn list(api: &Api, r: &Request, c: &mut Conn) -> Result<()> {
    let f: Filters = filters(r)?;
    let fits: std::collections::BTreeSet<String> = api.engine_for(&c.who)?.filter_images(&f, None)?.into_iter().map(|i| format!("sha256:{}", i.id)).collect();
    let rows = api.engine_for(&c.who)?.image_rows()?.into_iter().filter(|row| row["Id"].as_str().is_some_and(|id| fits.contains(id)));
    Ok(c.json(200, &rows.collect())?)
}

/// Uma resposta que só começa quando há o que dizer: um erro antes disso
/// ainda pode ter o número certo.
struct Later<'a> {
    conn: &'a mut Conn,
    out: Option<Chunks>,
}

impl Later<'_> {
    fn say(&mut self, value: &Value) {
        if self.out.is_none() {
            self.out = self.conn.stream(&JSON).ok();
        }
        if let Some(out) = &mut self.out {
            let _ = out.json(value);
        }
    }

    fn end(mut self, result: Result<()>) -> Result<()> {
        match (result, self.out.is_some()) {
            (Err(e), false) => return Err(e),
            (Err(e), true) => {
                let text = crate::output::explain(&e);
                self.conn.trouble = Some(text.clone());
                self.say(&json!({"errorDetail": {"message": text}, "error": text}));
            }
            (Ok(()), _) => {}
        }
        match self.out {
            Some(out) => Ok(out.finish()?),
            None => Ok(self.conn.empty(200)?),
        }
    }

    fn progress(&mut self, id: &str, event: ProgressEvent) {
        let bar = |status: &str, done: u64, total: u64| json!({"status": status, "id": id, "progressDetail": {"current": done, "total": total}});
        match event {
            ProgressEvent::Resolving { .. } | ProgressEvent::Done => {}
            ProgressEvent::Downloading { done, total } => self.say(&bar("Downloading", done, total)),
            ProgressEvent::Uploading { done, total } => self.say(&bar("Pushing", done, total)),
            ProgressEvent::Extracting { done, total } => self.say(&json!({"status": format!("Extracting {done}/{total}"), "id": id})),
        }
    }
}

fn pull(api: &Api, r: &Request, c: &mut Conn) -> Result<()> {
    let image = full_name(r.q("fromImage"), r.q("tag"));
    c.note = image.clone();
    let engine = &api.engine_for(&c.who)?;
    let other = engine_for(engine, r, &image)?;
    let tag = Reference::parse(&image)?.reference_or_tag();
    let mut out = Later { conn: c, out: None };
    let done = other.as_ref().unwrap_or(engine).pull(&image, r.some("platform").as_deref(), &mut |event| out.progress(&tag, event));
    let done = done.map(|pulled| {
        out.say(&json!({"status": "Pull complete", "id": tag}));
        out.say(&json!({"status": format!("Digest: {}", pulled.manifest_digest)}));
        let what = if pulled.layers_downloaded == 0 { "Image is up to date" } else { "Downloaded newer image" };
        out.say(&json!({"status": format!("Status: {what} for {image}")}));
    });
    out.end(done.map_err(Into::into))
}

fn push(api: &Api, image: &str, r: &Request, c: &mut Conn) -> Result<()> {
    c.note = image.into();
    let engine = &api.engine_for(&c.who)?;
    let other = engine_for(engine, r, image)?;
    api.engine_for(&c.who)?.inspect_image(image)?;
    let tag = Reference::parse(image)?.reference_or_tag();
    let mut out = Later { conn: c, out: None };
    out.say(&json!({"status": format!("The push refers to repository [{}]", Reference::parse(image)?.name())}));
    let done = other.as_ref().unwrap_or(engine).push(image, &mut |event| out.progress(&tag, event));
    let done = done.map(|digest| {
        out.say(&json!({"status": format!("{tag}: digest: {digest} size: 0")}));
        out.say(&json!({"progressDetail": {}, "aux": {"Tag": tag, "Digest": digest.to_string(), "Size": 0}}));
    });
    out.end(done.map_err(Into::into))
}

fn import(api: &Api, r: &Request, c: &mut Conn) -> Result<()> {
    let name = r.some("repo").map(|repo| full_name(&repo, r.q("tag")));
    if r.q("fromSrc") != "-" {
        return Err(wrong(400, "mande o arquivo no pedido, com fromSrc=-"));
    }
    let id = api.engine_for(&c.who)?.import_image(&mut *c, name.as_deref(), r.some("message"), &r.all("changes"))?;
    let mut out = c.stream(&JSON)?;
    out.json(&json!({"status": format!("sha256:{id}")}))?;
    Ok(out.finish()?)
}

fn load(api: &Api, _: &Request, c: &mut Conn) -> Result<()> {
    let names = api.engine_for(&c.who)?.load_images(&mut *c)?;
    let mut out = c.stream(&JSON)?;
    for name in names {
        let what = if name.starts_with("sha256:") { "Loaded image ID" } else { "Loaded image" };
        out.json(&json!({"stream": format!("{what}: {name}\n")}))?;
    }
    Ok(out.finish()?)
}

fn save(api: &Api, names: &[String], c: &mut Conn) -> Result<()> {
    let engine = api.engine_for(&c.who)?;
    names.iter().try_for_each(|n| engine.inspect_image(n).map(drop))?;
    let mut out = c.stream(&[("Content-Type", "application/x-tar")])?;
    api.engine_for(&c.who)?.save_images(names, &mut out)?;
    Ok(out.finish()?)
}

/// Apaga a pasta do build quando acaba, dê certo ou não.
struct Folder(std::path::PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// O construtor antigo do Docker: os arquivos vêm em um tar. Quem constrói é o
/// `rustdock build`, porque o que os passos escrevem sai na tela dele.
pub fn prune_build(api: &Api, r: &Request, c: &mut Conn) -> Result<()> {
    let filters = filters(r)?;
    filters.only(&["until"])?;
    let unused_for = filters.times("until")?.into_iter().min().map(|t| std::time::SystemTime::now().duration_since(t.into()).unwrap_or_default());
    let gone = api.engine_for(&c.who)?.clear_build_cache(unused_for)?;
    let ids: Vec<&str> = gone.iter().map(|g| g.id.as_str()).collect();
    Ok(c.json(200, &json!({"CachesDeleted": ids, "SpaceReclaimed": gone.iter().map(|g| g.size).sum::<u64>()}))?)
}

pub fn build(api: &Api, r: &Request, c: &mut Conn) -> Result<()> {
    if !matches!(r.q("version"), "" | "1") {
        return Err(wrong(400, "o build novo do Docker vem por /grpc; este endereço é o do antigo"));
    }
    let address = r.some("remote");
    if address.as_deref().is_some_and(|a| !rd_engine::build::is_address(a)) {
        return Err(wrong(400, "remote inválido: use o endereço de um repositório ou de um .tar"));
    }
    let folder = Folder(api.engine.store.temp_path("context"));
    let files = folder.0.join("arquivos");
    std::fs::create_dir_all(&files)?;
    if address.is_none() {
        rd_engine::container::unpack(rd_core::layer::decoded(&mut *c)?, &files, None, false)?;
    }

    let id_file = folder.0.join("id");
    let mut cmd = Command::new("/proc/self/exe");
    cmd.arg("build").arg("--iidfile").arg(&id_file).env("RUSTDOCK_HOME", api.engine.store.root());
    let dockerfile = r.some("dockerfile").unwrap_or_else(|| "Dockerfile".into());
    let dockerfile = dockerfile.trim_start_matches('/');
    // O Dockerfile pode ser um link, ou ter `..`: nunca sai da pasta do build.
    let inside = |name: &str| rd_core::layer::resolve_in_root(&files, std::path::Path::new(name), true);
    cmd.arg("--file").arg(if address.is_some() { dockerfile.into() } else { inside(dockerfile)? });
    cmd.env(crate::team::record::TOLD, "1").env(crate::team::GUEST, if permit::is_free(&c.who) { String::new() } else { crate::team::as_guest(&c.who.team) });
    let tags: Vec<String> = r.all("t").into_iter().filter(|t| !t.is_empty()).collect();
    c.note = tags.join(", ");
    for tag in &tags {
        cmd.arg(format!("--tag={tag}"));
    }
    for (flag, name) in [("--build-arg", "buildargs"), ("--label", "labels")] {
        let map: Value = serde_json::from_str(r.some(name).as_deref().unwrap_or("{}")).with_context(|| format!("{name} inválido"))?;
        for (k, v) in map.as_object().into_iter().flatten() {
            // Sem valor, o cliente não tinha a variável: aqui também não há.
            if let Some(v) = v.as_str() {
                cmd.arg(format!("{flag}={k}={v}"));
            }
        }
    }
    for (flag, name) in [("--target", "target"), ("--platform", "platform")] {
        cmd.args(r.some(name).map(|v| format!("{flag}={v}")));
    }
    cmd.args(r.yes("nocache").then_some("--no-cache")).args(r.yes("pull").then_some("--pull"));
    match &address {
        Some(address) => cmd.arg("--").arg(address),
        None => cmd.arg(&files),
    };

    let (from, to) = std::io::pipe()?;
    let mut child = cmd.stdin(Stdio::null()).stdout(to.try_clone()?).stderr(to).spawn()?;
    // Ele guarda o outro lado do cano, que precisa fechar.
    drop(cmd);
    let quiet = r.yes("q");
    let mut out = c.stream(&JSON)?;
    let (mut from, mut line, mut last) = (BufReader::new(from), Vec::new(), String::new());
    while from.by_ref().take(64 * 1024).read_until(b'\n', &mut line)? > 0 {
        let text = String::from_utf8_lossy(&line).into_owned();
        if !text.trim().is_empty() {
            last = text.trim().to_string();
        }
        if !quiet && out.json(&json!({"stream": text})).is_err() {
            // Quem pediu desistiu.
            let _ = child.kill();
            break;
        }
        line.clear();
    }
    let ok = child.wait()?.success();
    match std::fs::read_to_string(&id_file).ok().filter(|_| ok) {
        Some(id) => {
            out.json(&json!({"aux": {"ID": id}}))?;
            if quiet {
                out.json(&json!({"stream": format!("{id}\n")}))?;
            } else {
                out.json(&json!({"stream": format!("Successfully built {}\n", id.trim_start_matches("sha256:").get(..12).unwrap_or(&id))}))?;
                for tag in tags {
                    out.json(&json!({"stream": format!("Successfully tagged {tag}\n")}))?;
                }
            }
        }
        None => {
            let why = last.trim_start_matches("erro: ");
            c.trouble = Some(why.into());
            out.json(&json!({"errorDetail": {"message": why}, "error": why}))?;
        }
    }
    Ok(out.finish()?)
}
