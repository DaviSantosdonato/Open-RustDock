//! O que entra e sai em arquivos: `cp`, `diff`, `commit`, `export`, `save`,
//! `load` e `import`.

use std::fs::File;
use std::io::{self, BufReader, BufWriter, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use rd_engine::container::{pack, unpack, CommitOptions, FileStat};
use rd_engine::Engine;

use crate::args::{CommitArgs, CpArgs, ExportArgs, ImportArgs, LoadArgs, OneContainer, SaveArgs};

pub enum Place<'a> {
    Here(&'a str),
    Inside(&'a str, &'a str),
    /// `-`: um tar pela entrada ou pela saída.
    Stream,
}

pub fn place(text: &str) -> Place<'_> {
    if text == "-" {
        return Place::Stream;
    }
    match text.split_once(':') {
        // `C:\pasta` é deste computador.
        Some((drive, rest)) if cfg!(windows) && drive.len() == 1 && rest.starts_with(['\\', '/']) => Place::Here(text),
        Some((container, path)) if !container.is_empty() && !container.starts_with('.') && !container.contains('/') => Place::Inside(container, path),
        _ => Place::Here(text),
    }
}

pub fn copy(engine: &Engine, a: &CpArgs) -> Result<i32> {
    match (place(&a.source), place(&a.target)) {
        (Place::Inside(c, from), Place::Stream) => engine.copy_out(c, from, a.follow_link, None, BufWriter::new(output(None)?))?,
        (Place::Inside(c, from), Place::Here(to)) => copy_out(engine, c, from, Path::new(to), to.ends_with(['/', '\\']), a)?,
        (Place::Stream, Place::Inside(c, to)) => engine.copy_in(c, to, input(None)?)?,
        (Place::Here(from), Place::Inside(c, to)) => copy_in(engine, from, c, to, a)?,
        (Place::Inside(..), Place::Inside(..)) => bail!("não dá para copiar direto de um contêiner para outro; copie primeiro para o computador"),
        _ => bail!("um dos lados precisa ser um contêiner, como em: rustdock cp site:/etc/hosts ."),
    }
    Ok(0)
}

/// Liga quem escreve um tar em quem lê, os dois ao mesmo tempo.
fn through(write: impl FnOnce(io::PipeWriter) -> Result<()> + Send, read: impl FnOnce(io::PipeReader) -> Result<()>) -> Result<()> {
    let (from, to) = io::pipe()?;
    std::thread::scope(|scope| {
        let writer = scope.spawn(move || write(to));
        let read = read(from);
        let written = writer.join().map_err(|_| anyhow!("a cópia parou no meio"))?;
        match (written, read) {
            // Quem lê desistiu primeiro: o motivo está lá.
            (Err(e), Err(why)) if e.chain().any(|c| c.to_string().contains("os error 32") || c.to_string().contains("os error 232")) => Err(why),
            (Err(e), _) | (Ok(()), Err(e)) => Err(e),
            _ => Ok(()),
        }
    })
}

fn me() -> Option<(u64, u64)> {
    #[cfg(unix)]
    return Some(unsafe { (libc::geteuid().into(), libc::getegid().into()) });
    #[cfg(not(unix))]
    None
}

fn copy_out(engine: &Engine, container: &str, from: &str, to: &Path, wants_folder: bool, a: &CpArgs) -> Result<()> {
    let only_inside = from.ends_with("/.");
    let is_dir = only_inside || found(engine, container, from, a.follow_link)?.is_some_and(|s| s.is_dir());
    let (folder, name) = if to.is_dir() {
        (to.to_path_buf(), None)
    } else if to.exists() {
        if is_dir {
            bail!("{} é um arquivo; uma pasta não cabe nele", to.display());
        }
        split(to)?
    } else {
        if wants_folder && !is_dir {
            bail!("a pasta não existe: {}", to.display());
        }
        split(to)?
    };
    if !folder.is_dir() {
        bail!("a pasta não existe: {}", folder.display());
    }
    // Só o conteúdo, para uma pasta nova: ela precisa existir antes.
    let (folder, name) = match name {
        Some(name) if only_inside => {
            let made = folder.join(name);
            std::fs::create_dir_all(&made).with_context(|| format!("criar {}", made.display()))?;
            (made, None)
        }
        other => (folder, other),
    };
    let owner = if a.archive { None } else { me() };
    through(|out| Ok(engine.copy_out(container, from, a.follow_link, owner, BufWriter::new(out))?), |tar| Ok(unpack(tar, &folder, name.as_deref(), false)?))
}

fn split(path: &Path) -> Result<(PathBuf, Option<String>)> {
    let name = path.file_name().ok_or_else(|| anyhow!("destino inválido: {}", path.display()))?;
    let folder = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    Ok((folder.to_path_buf(), Some(name.to_string_lossy().into_owned())))
}

/// O que há neste caminho do contêiner, ou nada. Com `follow`, passa pelos
/// links até o destino deles.
fn found(engine: &Engine, container: &str, path: &str, follow: bool) -> Result<Option<FileStat>> {
    engine.get_container(container)?;
    let mut path = path.to_string();
    for _ in 0..40 {
        let Ok(stat) = engine.stat_file(container, &path) else { return Ok(None) };
        if stat.link.is_empty() || !follow {
            return Ok(Some(stat));
        }
        path = if stat.link.starts_with('/') { stat.link } else { format!("{}/{}", parent(&path).0, stat.link) };
    }
    bail!("links demais em {path}")
}

/// A pasta e o nome de um caminho do contêiner.
fn parent(path: &str) -> (&str, &str) {
    let path = path.trim_end_matches('/');
    let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
    (if folder.is_empty() { "/" } else { folder }, name)
}

fn copy_in(engine: &Engine, from: &str, container: &str, to: &str, a: &CpArgs) -> Result<()> {
    let mut source = PathBuf::from(from);
    let meta = std::fs::symlink_metadata(&source).with_context(|| format!("não existe no computador: {from}"))?;
    if meta.is_symlink() && (a.follow_link || from.ends_with('/')) {
        source = std::fs::canonicalize(&source).with_context(|| format!("seguir o link {from}"))?;
    }
    let is_dir = source.symlink_metadata()?.is_dir();
    let only_inside = is_dir && (from == "." || from.ends_with("/.") || from.ends_with("\\."));
    let own_name = || -> Result<String> {
        let full = std::fs::canonicalize(&source)?;
        let name = source.file_name().or(full.file_name()).ok_or_else(|| anyhow!("não dá para copiar {from}"))?;
        Ok(name.to_string_lossy().into_owned())
    };
    let target = found(engine, container, to, true)?;
    let (folder, name) = match &target {
        Some(t) if t.is_dir() => (to, if only_inside { String::new() } else { own_name()? }),
        Some(_) if is_dir => bail!("{to} é um arquivo no contêiner; uma pasta não cabe nele"),
        None if !is_dir && to.ends_with('/') => bail!("a pasta não existe no contêiner: {to}"),
        _ => {
            let (folder, name) = parent(to);
            (folder, name.to_string())
        }
    };
    if folder != to && !found(engine, container, folder, true)?.is_some_and(|f| f.is_dir()) {
        bail!("a pasta não existe no contêiner: {folder}");
    }
    let owner = if a.archive { None } else { Some((0, 0)) };
    through(
        |out| {
            let mut tar = rd_engine::container::tar_to(BufWriter::new(out));
            pack(&mut tar, &source, Path::new(&name), owner, &|_| false).and_then(|()| tar.into_inner()?.flush()).with_context(|| format!("copiar {from}"))
        },
        |tar| Ok(engine.copy_in(container, folder, tar)?),
    )
}

pub fn diff(engine: &Engine, a: &OneContainer) -> Result<i32> {
    for (kind, path) in engine.container_diff(&a.container)? {
        println!("{kind} {path}");
    }
    Ok(0)
}

pub fn commit(engine: &Engine, a: &CommitArgs) -> Result<i32> {
    let options = CommitOptions { name: a.name.clone(), author: a.author.clone(), message: a.message.clone(), changes: a.change.clone(), pause: a.pause };
    println!("sha256:{}", engine.commit_container(&a.container, &options)?);
    Ok(0)
}

/// Um arquivo ou a saída do programa, que não pode ser uma tela.
fn output(path: Option<&Path>) -> Result<Box<dyn Write + Send>> {
    match path {
        Some(path) => Ok(Box::new(File::create(path).with_context(|| format!("criar {}", path.display()))?)),
        None if io::stdout().is_terminal() => bail!("isto encheria a tela de letras sem sentido; escolha um arquivo com -o ou use > arquivo.tar"),
        None => Ok(Box::new(io::stdout())),
    }
}

fn input(path: Option<&Path>) -> Result<Box<dyn Read + Send>> {
    match path {
        Some(path) => Ok(Box::new(BufReader::new(File::open(path).with_context(|| format!("abrir {}", path.display()))?))),
        None if io::stdin().is_terminal() => bail!("falta dizer de onde ler: escolha um arquivo ou use < arquivo.tar"),
        None => Ok(Box::new(io::stdin())),
    }
}

/// Escreve e, se não der certo, não deixa um arquivo pela metade.
fn write_to(path: Option<&PathBuf>, act: impl FnOnce(&mut BufWriter<Box<dyn Write + Send>>) -> Result<()>) -> Result<i32> {
    let mut out = BufWriter::new(output(path.map(PathBuf::as_path))?);
    let done = act(&mut out).and_then(|()| Ok(out.flush()?));
    if let (Err(_), Some(path)) = (&done, path.filter(|p| p.is_file())) {
        let _ = std::fs::remove_file(path);
    }
    done.map(|()| 0)
}

pub fn export(engine: &Engine, a: &ExportArgs) -> Result<i32> {
    engine.get_container(&a.container)?;
    write_to(a.output.as_ref(), |out| Ok(engine.export_container(&a.container, out)?))
}

pub fn save(engine: &Engine, a: &SaveArgs) -> Result<i32> {
    for image in &a.images {
        engine.inspect_image(image)?;
    }
    write_to(a.output.as_ref(), |out| Ok(engine.save_images(&a.images, out)?))
}

pub fn load(engine: &Engine, a: &LoadArgs) -> Result<i32> {
    for name in engine.load_images(input(a.input.as_deref())?)? {
        if !a.quiet {
            println!("imagem carregada: {name}");
        }
    }
    Ok(0)
}

pub fn import(engine: &Engine, a: &ImportArgs) -> Result<i32> {
    let from: Box<dyn Read> = if a.source.starts_with("http://") || a.source.starts_with("https://") {
        Box::new(reqwest::blocking::Client::builder().timeout(None).build()?.get(&a.source).send()?.error_for_status().with_context(|| format!("baixar {}", a.source))?)
    } else {
        input(Some(Path::new(&a.source)).filter(|_| a.source != "-"))?
    };
    println!("sha256:{}", engine.import_image(from, a.name.as_deref(), a.message.clone(), &a.change)?);
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_sides_of_cp() {
        let inside = |t: &str| match place(t) {
            Place::Inside(c, p) => format!("{c}|{p}"),
            Place::Here(p) => format!("aqui {p}"),
            Place::Stream => "-".into(),
        };
        assert_eq!(inside("site:/etc/hosts"), "site|/etc/hosts");
        assert_eq!(inside("./a:b"), "aqui ./a:b");
        assert_eq!(inside("/tmp/a:b"), "aqui /tmp/a:b");
        assert_eq!((inside("-"), inside("arquivo")), ("-".into(), "aqui arquivo".into()));
        assert_eq!((parent("/a/b/"), parent("/a"), parent("a")), (("/a", "b"), ("/", "a"), ("/", "a")));
    }
}
