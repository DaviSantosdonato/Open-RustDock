//! Arquivos do `COPY` e do `ADD`: achar as origens, respeitar o
//! `.dockerignore` e pôr tudo no lugar.

use std::ffi::OsString;
use std::fs::{self, File};
use std::io;
use std::path::{Component, Path, PathBuf};

use rd_core::error::{Error, Result};
use rd_core::layer::{decoded, remove_any, resolve_in_root, symlink, Attrs};
use regex::Regex;
use sha2::{Digest as _, Sha256};

use crate::util::clean_container_path;

/// `*` e `?` não passam de uma pasta para outra. Com `deep`, `**` passa.
fn pattern(glob: &str, deep: bool) -> Result<Regex> {
    let mut re = String::new();
    let mut chars = glob.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '*' if deep && chars.next_if_eq(&'*').is_some() => {
                re.push_str(if chars.next_if_eq(&'/').is_some() { "(?:.*/)?" } else { ".*" });
            }
            '*' => re.push_str("[^/]*"),
            '?' => re.push_str("[^/]"),
            '[' => {
                re.push('[');
                if chars.next_if(|c| matches!(c, '^' | '!')).is_some() {
                    re.push('^');
                }
                for c in chars.by_ref().take_while(|c| *c != ']') {
                    if matches!(c, '[' | '\\' | '&' | '~' | '^') {
                        re.push('\\');
                    }
                    re.push(c);
                }
                re.push(']');
            }
            '\\' => re.push_str(&regex::escape(&chars.next().unwrap_or('\\').to_string())),
            c => re.push_str(&regex::escape(c.encode_utf8(&mut [0; 4]))),
        }
    }
    Regex::new(&format!("^(?s:{re})$")).map_err(|_| Error::other(format!("padrão inválido: {glob}")))
}

/// O `.dockerignore`: vale a última regra que combina com o caminho ou com uma
/// das pastas dele. Diferente do git, `nome` só combina na raiz.
#[derive(Clone, Default)]
pub struct Filter(Vec<(Regex, bool)>);

impl Filter {
    /// `<Dockerfile>.dockerignore`, se existir, vale no lugar do comum.
    pub fn load(context: &Path, dockerfile: Option<&Path>) -> Result<Filter> {
        let own = dockerfile.map(|p| {
            let mut name = p.as_os_str().to_owned();
            name.push(".dockerignore");
            PathBuf::from(name)
        });
        let path = own.filter(|p| p.is_file()).unwrap_or_else(|| context.join(".dockerignore"));
        match fs::read_to_string(&path) {
            Ok(text) => Filter::parse(&text),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Filter::default()),
            Err(e) => Err(Error::io(path, e)),
        }
    }

    /// Os padrões de um `--exclude`.
    pub fn except(patterns: &[String]) -> Result<Filter> {
        Filter::parse(&patterns.join("\n"))
    }

    fn parse(text: &str) -> Result<Filter> {
        let mut rules = Vec::new();
        for line in text.trim_start_matches('\u{feff}').lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (glob, ignore) = line.strip_prefix('!').map_or((line, true), |rest| (rest.trim(), false));
            let clean = clean_container_path(&format!("/{glob}")).unwrap_or_default();
            if clean.len() > 1 {
                rules.push((pattern(&clean[1..], true)?, ignore));
            }
        }
        Ok(Filter(rules))
    }

    /// Dá para nem levar isto? Uma pasta de fora pode ter algo de dentro, por
    /// causa das regras com `!`.
    pub fn drops(&self, path: &str, is_dir: bool) -> bool {
        self.ignores(path) && !(is_dir && self.0.iter().any(|(_, ignore)| !ignore))
    }

    pub fn ignores(&self, path: &str) -> bool {
        let parents = path.match_indices('/').map(|(i, _)| &path[..i]);
        let all: Vec<&str> = parents.chain([path]).collect();
        self.0.iter().rev().find(|(re, _)| all.iter().any(|p| re.is_match(p))).is_some_and(|(_, ignore)| *ignore)
    }

    pub fn has_exceptions(&self) -> bool {
        self.0.iter().any(|(_, ignore)| !ignore)
    }
}

/// Uma origem encontrada, com tudo o que vai ser copiado dela.
pub struct Source {
    pub name: OsString,
    pub is_dir: bool,
    /// Onde foi achada, a partir da raiz.
    path: PathBuf,
    /// Caminho relativo à origem e onde está. Um arquivo só tem relativo vazio.
    items: Vec<(PathBuf, PathBuf)>,
}

impl Source {
    pub fn file(name: impl Into<OsString>, path: PathBuf) -> Source {
        Source { name: name.into(), is_dir: false, path: PathBuf::new(), items: vec![(PathBuf::new(), path)] }
    }

    pub fn folder(path: &Path) -> Result<Source> {
        let mut items = Vec::new();
        walk(path, Path::new(""), "", &Filter::default(), &mut items)?;
        Ok(Source { name: OsString::new(), is_dir: true, path: PathBuf::new(), items })
    }

    /// Tira o que combina com `filter`. Devolve se sobrou algo.
    pub fn without(&mut self, filter: &Filter) -> bool {
        if !self.is_dir {
            return !filter.ignores(&self.name.to_string_lossy());
        }
        self.items.retain(|(rel, _)| !filter.ignores(&slashes(rel)));
        true
    }

    /// Com `--parents` as pastas do caminho vão junto. Um `/./` no que foi
    /// pedido diz de onde elas começam.
    pub fn with_parents(self, root: &Path, wanted: &str) -> Result<Source> {
        let skip = wanted.split_once("/./").map_or(0, |(before, _)| Path::new(before).components().filter(|c| matches!(c, Component::Normal(_))).count());
        let all: Vec<_> = self.path.components().collect();
        let mut items = Vec::new();
        for end in skip + 1..=all.len() {
            let real = resolve_in_root(root, &all[..end].iter().collect::<PathBuf>(), true)?;
            // O último, se for um arquivo, já está na lista.
            if end < all.len() || self.is_dir {
                items.push((all[skip..end].iter().collect(), real));
            }
        }
        let base: PathBuf = all.iter().skip(skip).collect();
        items.extend(self.items.into_iter().map(|(rel, from)| (if rel.as_os_str().is_empty() { base.clone() } else { base.join(rel) }, from)));
        Ok(Source { name: OsString::new(), is_dir: true, path: self.path, items })
    }

    /// O arquivo, se a origem for um `.tar` (compactado ou não).
    pub fn archive(&self) -> Result<Option<&Path>> {
        let Some((_, path)) = self.items.first().filter(|_| !self.is_dir) else { return Ok(None) };
        let open = || File::open(path).map_err(|e| Error::io(path, e));
        let Ok(input) = decoded(open()?) else { return Ok(None) };
        let is_tar = tar::Archive::new(input).entries().is_ok_and(|mut all| matches!(all.next(), Some(Ok(_))));
        Ok(is_tar.then_some(path))
    }

    /// Resume nomes, permissões e conteúdo: se mudar, o cache não serve.
    pub fn hash(&self, owners: bool, into: &mut Sha256) -> Result<()> {
        let line = |text: String, into: &mut Sha256| into.update(format!("{}:{text}", text.len()));
        line(format!("{} {:?}", self.is_dir, self.name), into);
        for (rel, path) in &self.items {
            let meta = fs::symlink_metadata(path).map_err(|e| Error::io(path, e))?;
            let attrs = Attrs::of(path, &meta);
            let owner = if owners { (attrs.uid, attrs.gid) } else { (0, 0) };
            line(format!("{:?} {:o} {owner:?} {:?} {}", slashes(rel), attrs.mode, attrs.capability, meta.is_dir()), into);
            if meta.is_symlink() {
                line(format!("{:?}", fs::read_link(path).map_err(|e| Error::io(path, e))?), into);
            } else if meta.is_file() {
                line(meta.len().to_string(), into);
                File::open(path).and_then(|mut f| io::copy(&mut f, into)).map_err(|e| Error::io(path, e))?;
            }
        }
        Ok(())
    }
}

fn slashes(path: &Path) -> String {
    path.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/")
}

/// Acha `wanted` dentro de `root`, que faz o papel de `/`: nada fora dela
/// alcança. Pode ter `*`, e então podem vir várias origens ou nenhuma.
pub fn find(root: &Path, wanted: &str, filter: &Filter) -> Result<Vec<Source>> {
    let clean = clean_container_path(&format!("/{wanted}")).unwrap_or_default();
    let mut paths = vec![PathBuf::new()];
    let mut any = false;
    for part in clean.split('/').filter(|p| !p.is_empty()) {
        if part == "**" {
            any = true;
            let mut next = Vec::new();
            for dir in paths {
                folders_under(root, dir, &mut next)?;
            }
            paths = next;
            continue;
        }
        if !part.contains(['*', '?', '[']) {
            paths.iter_mut().for_each(|p| p.push(part));
            continue;
        }
        any = true;
        let re = pattern(part, false)?;
        let mut next = Vec::new();
        for dir in paths {
            let Ok(entries) = fs::read_dir(resolve_in_root(root, &dir, true)?) else { continue };
            let names = entries.filter_map(|e| e.ok().map(|e| e.file_name()));
            next.extend(names.filter(|n| re.is_match(&n.to_string_lossy())).map(|n| dir.join(n)));
        }
        next.sort();
        paths = next;
    }

    let mut found = Vec::new();
    for path in paths {
        // A origem em si pode ser um link: vale o que está do outro lado.
        let real = resolve_in_root(root, &path, true)?;
        let is_dir = match fs::symlink_metadata(&real) {
            Ok(meta) => meta.is_dir(),
            Err(_) if any => continue,
            Err(_) => return Err(Error::other(format!("'{wanted}' não existe"))),
        };
        let inside = slashes(real.strip_prefix(root).unwrap_or(&path));
        if filter.ignores(&inside) && !(is_dir && filter.has_exceptions()) {
            if any {
                continue;
            }
            return Err(Error::other(format!("'{wanted}' está no .dockerignore")));
        }
        let name = path.file_name().map(OsString::from).unwrap_or_default();
        let mut source = if is_dir { Source { name, is_dir, path: path.clone(), items: Vec::new() } } else { Source { path: path.clone(), ..Source::file(name, real.clone()) } };
        if is_dir {
            walk(&real, Path::new(""), &inside, filter, &mut source.items)?;
        }
        found.push(source);
    }
    Ok(found)
}

/// A pasta e todas as que há dentro dela, sem seguir links.
fn folders_under(root: &Path, dir: PathBuf, out: &mut Vec<PathBuf>) -> Result<()> {
    let full = resolve_in_root(root, &dir, true)?;
    let mut names = Vec::new();
    for entry in fs::read_dir(&full).into_iter().flatten().flatten() {
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            names.push(entry.file_name());
        }
    }
    names.sort();
    out.push(dir.clone());
    names.into_iter().try_for_each(|name| folders_under(root, dir.join(name), out))
}

fn walk(dir: &Path, rel: &Path, inside: &str, filter: &Filter, out: &mut Vec<(PathBuf, PathBuf)>) -> Result<()> {
    let mut names = Vec::new();
    for entry in fs::read_dir(dir).map_err(|e| Error::io(dir, e))? {
        names.push(entry.map_err(|e| Error::io(dir, e))?.file_name());
    }
    names.sort();
    for name in names {
        let path = dir.join(&name);
        let kind = fs::symlink_metadata(&path).map_err(|e| Error::io(&path, e))?.file_type();
        if !(kind.is_dir() || kind.is_file() || kind.is_symlink()) {
            continue;
        }
        let rel = rel.join(&name);
        let inside = if inside.is_empty() { name.to_string_lossy().into_owned() } else { format!("{inside}/{}", name.to_string_lossy()) };
        let ignored = filter.ignores(&inside);
        if !ignored {
            out.push((rel.clone(), path.clone()));
        }
        if kind.is_dir() && (!ignored || filter.has_exceptions()) {
            walk(&path, &rel, &inside, filter, out)?;
        }
    }
    Ok(())
}

/// Como os arquivos chegam ao destino.
#[derive(Clone, Copy, Default)]
pub struct Put {
    /// `--chown`.
    pub owner: Option<(u32, u32)>,
    /// `--chmod`.
    pub mode: Option<u32>,
    /// Entre imagens o dono continua o mesmo; do computador, vira root.
    pub keep_owner: bool,
}

impl Put {
    fn attrs(&self, path: &Path, meta: &fs::Metadata) -> Attrs {
        let mut attrs = Attrs::of(path, meta);
        if let Some(owner) = self.owner.or((!self.keep_owner).then_some((0, 0))) {
            (attrs.uid, attrs.gid) = owner;
        }
        attrs.mode = self.mode.unwrap_or(attrs.mode);
        attrs
    }

    /// Copia para `dest`, caminho absoluto dentro de `root`. Uma pasta entrega
    /// o conteúdo dela; um arquivo vai para dentro de `dest` se for uma pasta.
    pub fn place(&self, source: &Source, root: &Path, dest: &str) -> Result<()> {
        let into = dest.ends_with('/');
        let mut dest = PathBuf::from(dest);
        if !source.is_dir && (into || is_folder(root, &dest)?) {
            dest.push(&source.name);
        }
        if source.is_dir {
            make_folders(root, &dest, self.owner)?;
        }
        let mut folders = Vec::new();
        for (rel, from) in &source.items {
            let at = if rel.as_os_str().is_empty() { dest.clone() } else { dest.join(rel) };
            let meta = fs::symlink_metadata(from).map_err(|e| Error::io(from, e))?;
            let attrs = self.attrs(from, &meta);
            if meta.is_dir() {
                if !is_folder(root, &at)? {
                    folders.push((make_folders(root, &at, self.owner)?, attrs));
                }
                continue;
            }
            let (Some(parent), Some(name)) = (at.parent(), at.file_name()) else {
                return Err(Error::other(format!("destino inválido: {}", at.display())));
            };
            let to = make_folders(root, parent, self.owner)?.join(name);
            if fs::symlink_metadata(&to).is_ok_and(|m| m.is_dir()) {
                return Err(Error::other(format!("{} já é uma pasta na imagem", at.display())));
            }
            remove_any(&to)?;
            if meta.is_symlink() {
                fs::read_link(from).and_then(|target| symlink(&target, &to))
            } else {
                fs::copy(from, &to).map(drop)
            }
            .and_then(|()| attrs.apply(&to))
            .map_err(|e| Error::io(&to, e))?;
        }
        // As datas das pastas por último: cada arquivo novo mexe nelas.
        for (path, attrs) in folders.iter().rev() {
            attrs.apply(path).map_err(|e| Error::io(path, e))?;
        }
        Ok(())
    }
}

pub fn is_folder(root: &Path, path: &Path) -> Result<bool> {
    Ok(fs::symlink_metadata(resolve_in_root(root, path, true)?).is_ok_and(|m| m.is_dir()))
}

/// Garante a pasta e as que faltarem no caminho. As que já existem não mudam.
pub fn make_folders(root: &Path, path: &Path, owner: Option<(u32, u32)>) -> Result<PathBuf> {
    let full = resolve_in_root(root, path, true)?;
    let mut missing: Vec<&Path> = full.ancestors().take_while(|p| fs::symlink_metadata(p).is_err()).collect();
    if let Some(first) = missing.last().and_then(|p| p.parent()).or(Some(&full)) {
        if !first.is_dir() {
            return Err(Error::other(format!("{} passa por um arquivo, não por uma pasta", path.display())));
        }
    }
    while let Some(dir) = missing.pop() {
        fs::create_dir(dir).map_err(|e| Error::io(dir, e))?;
        adjust(dir, owner.unwrap_or((0, 0)), 0o755)?;
    }
    Ok(full)
}

/// Troca dono e permissão de um arquivo ou pasta, sem mexer no que há dentro.
pub fn adjust(path: &Path, (uid, gid): (u32, u32), mode: u32) -> Result<()> {
    let meta = fs::symlink_metadata(path).map_err(|e| Error::io(path, e))?;
    Attrs { mode, uid, gid, ..Attrs::of(path, &meta) }.apply(path).map_err(|e| Error::io(path, e))
}

/// `usuário[:grupo]`, por nome ou número, como a imagem conhece.
pub fn owner(root: &Path, spec: &str) -> Result<(u32, u32)> {
    let look = |file: &str, name: &str| -> Result<Vec<u32>> {
        if let Ok(id) = name.parse() {
            return Ok(vec![id]);
        }
        let text = fs::read_to_string(resolve_in_root(root, Path::new(file), true)?).unwrap_or_default();
        let row = text.lines().map(|l| l.split(':').collect::<Vec<_>>()).find(|r| r[0] == name);
        let ids: Vec<u32> = row.iter().flat_map(|r| r.iter().skip(2).take(2)).map_while(|id| id.parse().ok()).collect();
        if ids.is_empty() {
            return Err(Error::other(format!("'{name}' não existe no {file} da imagem")));
        }
        Ok(ids)
    };
    let (user, group) = spec.split_once(':').unwrap_or((spec, ""));
    let ids = look("/etc/passwd", user)?;
    let group = if group.is_empty() { ids.get(1).copied().unwrap_or(ids[0]) } else { look("/etc/group", group)?[0] };
    Ok((ids[0], group))
}

pub fn mode(spec: &str) -> Result<u32> {
    match u32::from_str_radix(spec, 8) {
        Ok(mode) if mode <= 0o7777 => Ok(mode),
        _ => Err(Error::other(format!("permissão inválida: '{spec}' (use números, como 755)"))),
    }
}

/// O destino completo, guardando a `/` do final, que quer dizer "é uma pasta".
pub fn destination(dest: &str, workdir: &str) -> Result<String> {
    let full = if dest.starts_with('/') { dest.to_string() } else { format!("{workdir}/{dest}") };
    let clean = clean_container_path(&full).filter(|_| !dest.is_empty()).ok_or_else(|| Error::other("falta o destino"))?;
    let folder = dest.ends_with('/') || Path::new(dest).components().next_back().is_some_and(|c| matches!(c, Component::CurDir | Component::ParentDir)) || dest.ends_with("/.");
    Ok(if folder && clean != "/" { clean + "/" } else { clean })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(files: &[(&str, &str)]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rd-files-{}", rd_core::store::random_hex(6)));
        fs::create_dir_all(&dir).unwrap();
        for (path, text) in files {
            fs::create_dir_all(dir.join(path).parent().unwrap()).unwrap();
            fs::write(dir.join(path), text).unwrap();
        }
        dir
    }

    fn hash(source: &Source) -> String {
        let mut h = Sha256::new();
        source.hash(false, &mut h).unwrap();
        hex::encode(h.finalize())
    }

    #[test]
    fn ignore_rules_are_dockers_not_gits() {
        let f = Filter::parse("# nota\n/alvo\n*.log\n**/*.tmp\npasta/*\n!pasta/fica\n!fim.log\n").unwrap();
        for yes in ["alvo", "alvo/a/b", "a.log", "x/y/z.tmp", "z.tmp", "pasta/outro", "pasta/outro/x"] {
            assert!(f.ignores(yes), "{yes}");
        }
        for no in ["x/alvo", "x/a.log", "pasta", "pasta/fica", "pasta/fica/x", "fim.log"] {
            assert!(!f.ignores(no), "{no}");
        }
        let all = Filter::parse("*\n!src\n").unwrap();
        assert!(all.ignores("a") && !all.ignores("src/b"));
    }

    #[test]
    fn globs() {
        for (glob, text, want) in [("a?[bc]*", "axb-", true), ("[^a]", "a", false), ("[!a]", "b", true), ("*.x", "a/b.x", false), ("a.b", "axb", false), ("[a-c]", "b", true)] {
            assert_eq!(pattern(glob, false).unwrap().is_match(text), want, "{glob} {text}");
        }
    }

    #[test]
    fn finds_and_places() {
        let ctx = temp(&[("src/a.txt", "a"), ("src/sub/c.txt", "c"), ("src/b.log", "b"), ("p.json", "1"), ("p2.json", "2")]);
        let root = temp(&[("app/velho", "v"), ("arquivo", "x")]);
        let filter = Filter::parse("src/*.log").unwrap();
        let one = |wanted: &str| find(&ctx, wanted, &filter).unwrap().remove(0);
        let put = Put::default();

        let src = one("src");
        put.place(&src, &root, "/app").unwrap();
        assert_eq!(fs::read_to_string(root.join("app/sub/c.txt")).unwrap(), "c");
        assert!(root.join("app/velho").exists() && !root.join("app/b.log").exists());
        let before = hash(&src);
        fs::write(ctx.join("src/sub/c.txt"), "d").unwrap();
        assert_ne!(before, hash(&one("src")));

        put.place(&one("p.json"), &root, "/app").unwrap();
        put.place(&one("p.json"), &root, "/novo/nome").unwrap();
        assert_eq!(fs::read_to_string(root.join("app/p.json")).unwrap(), "1");
        assert_eq!(fs::read_to_string(root.join("novo/nome")).unwrap(), "1");
        assert!(put.place(&src, &root, "/arquivo").is_err());
        assert!(put.place(&one("p.json"), &root, "/arquivo/x").is_err());

        assert_eq!(find(&ctx, "p*.json", &filter).unwrap().len(), 2);
        // `**` olha em todas as pastas, e `--parents` leva o caminho junto.
        let deep = find(&ctx, "**/*.txt", &filter).unwrap();
        assert_eq!(deep.len(), 2);
        for source in deep {
            put.place(&source.with_parents(&ctx, "**/*.txt").unwrap(), &root, "/pais").unwrap();
        }
        assert!(root.join("pais/src/a.txt").exists() && root.join("pais/src/sub/c.txt").exists());
        put.place(&one("src/sub").with_parents(&ctx, "src/./sub").unwrap(), &root, "/meio").unwrap();
        assert!(root.join("meio/sub/c.txt").exists());
        let mut some = one("src");
        assert!(some.without(&Filter::except(&["sub".into()]).unwrap()) && some.items.len() == 1);
        assert!(!one("p.json").without(&Filter::except(&["*.json".into()]).unwrap()));

        assert!(find(&ctx, "nada*", &filter).unwrap().is_empty());
        assert!(find(&ctx, "nada", &filter).is_err() && find(&ctx, "src/b.log", &filter).is_err());
        assert_eq!(find(&ctx, "../../p.json", &filter).unwrap().len(), 1, "não sai da raiz");
        for dir in [ctx, root] {
            fs::remove_dir_all(dir).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn links_and_modes() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let ctx = temp(&[("real/x", "x"), ("sh", "s")]);
        symlink("real", ctx.join("atalho")).unwrap();
        symlink("/etc", ctx.join("fora")).unwrap();
        let root = temp(&[("usr/lib/base", "b"), ("etc/passwd", "ana:x:10:20:::\n"), ("etc/group", "time:x:30:\n")]);
        symlink("usr/lib", root.join("lib")).unwrap();
        let none = Filter::default();
        let put = Put { mode: Some(0o750), ..Put::default() };

        put.place(&find(&ctx, "atalho", &none).unwrap()[0], &root, "/lib").unwrap();
        assert!(root.join("usr/lib/x").exists() && root.join("lib").is_symlink());
        put.place(&find(&ctx, "sh", &none).unwrap()[0], &root, "/bin/sh").unwrap();
        assert_eq!(fs::metadata(root.join("bin/sh")).unwrap().permissions().mode() & 0o7777, 0o750);
        assert!(find(&ctx, "fora/passwd", &none).is_err(), "o /etc do computador não pode vazar");

        assert_eq!(owner(&root, "ana").unwrap(), (10, 20));
        assert_eq!(owner(&root, "ana:time").unwrap(), (10, 30));
        assert_eq!(owner(&root, "7").unwrap(), (7, 7));
        assert!(owner(&root, "bia").is_err());
        assert!(mode("755").is_ok() && mode("u+x").is_err() && mode("77777").is_err());
        for dir in [ctx, root] {
            fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn destinations() {
        for (dest, want) in [("/a/b/", "/a/b/"), (".", "/w/"), ("./", "/w/"), ("x", "/w/x"), ("/", "/"), ("../y", "/y"), ("..", "/")] {
            assert_eq!(destination(dest, "/w").unwrap(), want, "{dest}");
        }
    }
}
