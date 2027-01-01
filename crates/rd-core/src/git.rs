//! O mínimo do git para trazer um repositório: a versão pedida, sem histórico,
//! por HTTP. Sem precisar do programa `git`.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use flate2::bufread::ZlibDecoder;
use reqwest::blocking::{Client, RequestBuilder};
use sha1::{Digest as _, Sha1};

use crate::error::{Error, Result};
use crate::layer::symlink;

/// Um repositório de um Dockerfile: `https://site/projeto.git#versão:pasta`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Repo {
    pub url: String,
    /// Ramo, tag ou commit; sem nada, o principal.
    pub version: Option<String>,
    pub folder: String,
    /// O commit que precisa ser.
    pub commit: Option<String>,
}

type Id = [u8; 20];

const COMMIT: u8 = 1;
const TREE: u8 = 2;
const BLOB: u8 = 3;
const TAG: u8 = 4;

fn wrong(text: impl Into<String>) -> Error {
    Error::other(format!("git: {}", text.into()))
}

fn id(text: &str) -> Option<Id> {
    hex::decode(text).ok()?.try_into().ok()
}

fn is_commit(text: &str) -> bool {
    text.len() == 40 && id(text).is_some()
}

impl Repo {
    /// Nada se o endereço não for de um repositório.
    pub fn read(text: &str) -> Option<Result<Repo>> {
        let (rest, mark) = text.split_once('#').map_or((text, None), |(a, b)| (a, Some(b)));
        let (url, query) = rest.split_once('?').map_or((rest, None), |(a, b)| (a, Some(b)));
        let http = url.starts_with("http://") || url.starts_with("https://");
        if ["git@", "ssh://", "git://"].iter().any(|p| url.starts_with(p)) {
            return Some(Err(wrong(format!("{url}: use o endereço https:// do repositório"))));
        }
        if !http || !url.trim_end_matches('/').ends_with(".git") {
            return None;
        }
        let some = |t: &str| (!t.is_empty()).then(|| t.to_string());
        let mut repo = Repo { url: url.trim_end_matches('/').into(), ..Default::default() };
        if let Some(mark) = mark {
            let (version, folder) = mark.split_once(':').unwrap_or((mark, ""));
            (repo.version, repo.folder) = (some(version), folder.into());
        }
        for (name, value) in query.into_iter().flat_map(|q| q.split('&')).map(|p| p.split_once('=').unwrap_or((p, ""))) {
            match name {
                "ref" | "branch" | "tag" => {
                    let kind = match name {
                        "branch" => "refs/heads/",
                        "tag" => "refs/tags/",
                        _ => "",
                    };
                    repo.version = some(value).map(|v| format!("{kind}{v}"));
                }
                "subdir" => repo.folder = value.into(),
                "checksum" | "commit" => repo.commit = some(value),
                _ => return Some(Err(wrong(format!("{url}: não existe a opção {name}")))),
            }
        }
        Some(Ok(repo))
    }

    /// Põe os arquivos em `to`, que não existe, e devolve o commit.
    pub fn download(&self, http: &Client, check: Check, token: Option<&str>, to: &Path) -> Result<String> {
        check(&self.url)?;
        let server = Server { http, check, url: self.url.clone(), token: token.map(String::from) };
        let version = self.version.as_deref().or(self.commit.as_deref());
        let commit = server.resolve(version)?;
        let full = hex::encode(commit);
        if self.commit.as_ref().is_some_and(|want| !full.starts_with(&want.to_lowercase())) {
            return Err(wrong(format!("{} está no commit {full}, e não no pedido", self.url)));
        }
        let all = to.with_extension("tudo");
        let result = server.checkout(commit, &all, 0).and_then(|()| {
            let folder = crate::layer::resolve_in_root(&all, Path::new(&self.folder), true)?;
            if !folder.is_dir() {
                return Err(wrong(format!("não há a pasta '{}' em {}", self.folder, self.url)));
            }
            fs::rename(&folder, to).map_err(|e| Error::io(to, e))
        });
        let _ = fs::remove_dir_all(&all);
        result.map(|()| full)
    }
}

/// Diz se dá para usar um endereço.
type Check<'a> = &'a dyn Fn(&str) -> Result<()>;

struct Server<'a> {
    http: &'a Client,
    check: Check<'a>,
    url: String,
    token: Option<String>,
}

/// Uma linha do protocolo: 4 letras com o tamanho e o texto.
enum Line {
    Data(Vec<u8>),
    /// Fim de tudo ou de uma parte.
    Flush,
    Divider,
}

fn read_line(from: &mut impl Read) -> Result<Line> {
    let mut size = [0; 4];
    from.read_exact(&mut size).map_err(|e| wrong(format!("a resposta parou no meio: {e}")))?;
    let size = std::str::from_utf8(&size).ok().and_then(|s| usize::from_str_radix(s, 16).ok()).ok_or_else(|| wrong("o endereço não respondeu como um repositório"))?;
    match size {
        0 | 2 => Ok(Line::Flush),
        1 => Ok(Line::Divider),
        3 => Err(wrong("resposta estragada")),
        _ => {
            let mut data = vec![0; size - 4];
            from.read_exact(&mut data).map_err(|e| wrong(format!("a resposta parou no meio: {e}")))?;
            Ok(Line::Data(data))
        }
    }
}

fn request(lines: &[&str]) -> String {
    let (command, rest) = lines.split_first().unwrap_or((&"", &[]));
    let line = |text: &&str| format!("{:04x}{text}\n", text.len() + 5);
    format!("{}0001{}0000", line(command), rest.iter().map(line).collect::<String>())
}

impl Server<'_> {
    fn send(&self, request: RequestBuilder) -> Result<impl Read> {
        let mut request = request.header("Git-Protocol", "version=2").timeout(Duration::from_secs(1800));
        if let Some(token) = &self.token {
            request = request.basic_auth("x-access-token", Some(token));
        }
        let response = request.send().map_err(|e| wrong(format!("{}: {e}", self.url)))?;
        match response.status().as_u16() {
            200 => Ok(BufReader::new(response)),
            401 | 403 | 404 => Err(wrong(format!("{} não existe ou é privado; se for seu, use --secret id=GIT_AUTH_TOKEN", self.url))),
            code => Err(wrong(format!("{} respondeu {code}", self.url))),
        }
    }

    fn command(&self, lines: &[&str]) -> Result<impl Read> {
        let post = self.http.post(format!("{}/git-upload-pack", self.url)).header("Content-Type", "application/x-git-upload-pack-request");
        self.send(post.body(request(lines)))
    }

    /// O commit de um ramo, uma tag ou do principal.
    fn resolve(&self, version: Option<&str>) -> Result<Id> {
        if let Some(id) = version.filter(|v| is_commit(v)).and_then(id) {
            return Ok(id);
        }
        let mut hello = self.send(self.http.get(format!("{}/info/refs?service=git-upload-pack", self.url)))?;
        let mut new = false;
        // Dois blocos: o nome do serviço e o que ele sabe fazer.
        for _ in 0..2 {
            while let Line::Data(line) = read_line(&mut hello)? {
                new |= line.starts_with(b"version 2");
                if line.starts_with(b"object-format=") && !line.starts_with(b"object-format=sha1") {
                    return Err(wrong("repositórios em SHA-256 ainda não funcionam"));
                }
            }
            if new {
                break;
            }
        }
        if !new {
            return Err(wrong("o servidor é antigo demais (só fala a versão 1 do protocolo)"));
        }
        let names: Vec<String> = match version {
            None => vec!["HEAD".into()],
            Some(v) if v.starts_with("refs/") => vec![v.into()],
            Some(v) => vec![format!("refs/heads/{v}"), format!("refs/tags/{v}")],
        };
        let wanted: Vec<String> = names.iter().map(|n| format!("ref-prefix {n}")).collect();
        let mut answer = self.command(&["command=ls-refs", "peel"].into_iter().chain(wanted.iter().map(String::as_str)).collect::<Vec<_>>())?;
        let mut found: BTreeMap<String, Id> = BTreeMap::new();
        while let Line::Data(line) = read_line(&mut answer)? {
            let text = String::from_utf8_lossy(&line).into_owned();
            let mut words = text.split_whitespace();
            let (Some(first), Some(name)) = (words.next().and_then(id), words.next()) else { continue };
            // Uma tag com mensagem aponta para o commit de verdade.
            let real = words.find_map(|w| id(w.strip_prefix("peeled:")?)).unwrap_or(first);
            found.insert(name.into(), real);
        }
        let hit = names.iter().find_map(|n| found.get(n)).copied();
        hit.ok_or_else(|| wrong(format!("não achei a versão '{}' em {}", version.unwrap_or("principal"), self.url)))
    }

    fn checkout(&self, commit: Id, to: &Path, depth: usize) -> Result<()> {
        let want = format!("want {}", hex::encode(commit));
        let mut answer = self.command(&["command=fetch", "no-progress", "ofs-delta", "deepen 1", &want, "done"])?;
        let (mut pack, mut inside) = (Vec::new(), false);
        loop {
            match read_line(&mut answer)? {
                Line::Data(line) if line.starts_with(b"ERR ") => return Err(wrong(String::from_utf8_lossy(&line[4..]).trim())),
                Line::Data(line) if inside => match line.split_first() {
                    Some((1, data)) => pack.extend_from_slice(data),
                    Some((3, text)) => return Err(wrong(String::from_utf8_lossy(text).trim())),
                    _ => {}
                },
                Line::Data(line) => inside = line.starts_with(b"packfile"),
                Line::Divider => {}
                Line::Flush => break,
            }
        }
        let mut objects = Objects::read(pack)?;
        let (_, text) = objects.get(&commit, COMMIT)?;
        let tree = std::str::from_utf8(&text).ok().and_then(|t| id(t.strip_prefix("tree ")?.get(..40)?)).ok_or_else(|| wrong("commit estragado"))?;
        fs::create_dir_all(to).map_err(|e| Error::io(to, e))?;
        let mut modules = Vec::new();
        objects.write(&tree, to, Path::new(""), &mut modules)?;
        if modules.is_empty() {
            return Ok(());
        }
        let text = fs::read_to_string(crate::layer::resolve_in_root(to, Path::new(".gitmodules"), true)?).unwrap_or_default();
        for (path, commit) in modules {
            // O que não está no .gitmodules o git também deixa vazio.
            let Some(url) = module_url(&text, &path) else { continue };
            if depth > 8 {
                return Err(wrong("submódulos demais, um dentro do outro"));
            }
            let url = join_url(&self.url, &url);
            let same = url.split('/').take(3).eq(self.url.split('/').take(3));
            (self.check)(&url)?;
            let server = Server { http: self.http, check: self.check, url, token: self.token.clone().filter(|_| same) };
            server.checkout(commit, &to.join(&path), depth + 1)?;
        }
        Ok(())
    }
}

/// O endereço de um submódulo, pelo lugar dele.
fn module_url(text: &str, path: &Path) -> Option<String> {
    let mut sections: Vec<BTreeMap<&str, &str>> = Vec::new();
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            sections.push(BTreeMap::new());
        } else if let (Some(section), Some((name, value))) = (sections.last_mut(), line.split_once('=')) {
            section.insert(name.trim(), value.trim());
        }
    }
    let section = sections.iter().find(|s| s.get("path").is_some_and(|p| Path::new(p) == path))?;
    section.get("url").map(ToString::to_string)
}

/// `../outro.git` vale a partir do endereço do repositório de fora.
fn join_url(base: &str, url: &str) -> String {
    if !url.starts_with("./") && !url.starts_with("../") {
        return url.trim_end_matches('/').into();
    }
    let mut parts: Vec<&str> = base.split('/').collect();
    for part in url.split('/') {
        match part {
            "." | "" => {}
            ".." => drop(parts.pop()),
            other => parts.push(other),
        }
    }
    parts.join("/")
}

/// Um pacote do git, com o lugar de cada objeto.
struct Objects {
    pack: Vec<u8>,
    places: HashMap<Id, usize>,
    /// Objetos abertos há pouco: muitos são diferenças em cima deles.
    recent: HashMap<usize, (u8, Rc<Vec<u8>>)>,
    recent_size: usize,
}

const RECENT: usize = 96 * 1024 * 1024;
/// Um objeto não passa disso: protege de um pacote feito para encher a memória.
const LARGEST: u64 = 2 * 1024 * 1024 * 1024;

enum Base {
    None,
    At(usize),
    Named(Id),
}

impl Objects {
    fn read(pack: Vec<u8>) -> Result<Objects> {
        let number = |at: usize| pack.get(at..at + 4).and_then(|b| b.try_into().ok()).map(u32::from_be_bytes);
        if !pack.starts_with(b"PACK") || number(4) != Some(2) {
            return Err(wrong("o servidor mandou um pacote que não conhecemos"));
        }
        let count = number(8).unwrap_or(0);
        let mut all = Objects { pack, places: HashMap::new(), recent: HashMap::new(), recent_size: 0 };
        let (mut at, mut waiting) = (12, Vec::new());
        for _ in 0..count {
            let (_, base, start) = all.head(at)?;
            let mut input = ZlibDecoder::new(&all.pack[start..]);
            std::io::copy(&mut input, &mut std::io::sink()).map_err(|_| wrong("pacote estragado"))?;
            let next = start + input.total_in() as usize;
            match base {
                Base::Named(_) => waiting.push(at),
                _ => all.name(at)?,
            }
            at = next;
        }
        // Os que dependem de outro pelo nome esperam ele aparecer.
        while !waiting.is_empty() {
            let before = waiting.len();
            let mut left = Vec::new();
            for at in waiting {
                match all.name(at) {
                    Ok(()) => {}
                    Err(_) => left.push(at),
                }
            }
            if left.len() == before {
                return Err(wrong("faltam pedaços no pacote"));
            }
            waiting = left;
        }
        Ok(all)
    }

    fn name(&mut self, at: usize) -> Result<()> {
        let (kind, data) = self.open(at)?;
        let word = match kind {
            COMMIT => "commit",
            TREE => "tree",
            BLOB => "blob",
            TAG => "tag",
            _ => return Err(wrong("objeto desconhecido")),
        };
        let mut hash = Sha1::new();
        hash.update(format!("{word} {}\0", data.len()));
        hash.update(data.as_slice());
        self.places.insert(hash.finalize().into(), at);
        Ok(())
    }

    /// O tipo, de quem é diferença e onde começa o conteúdo.
    fn head(&self, mut at: usize) -> Result<(u8, Base, usize)> {
        let start = at;
        let mut byte = || {
            at += 1;
            self.pack.get(at - 1).copied().ok_or_else(|| wrong("pacote cortado"))
        };
        let first = byte()?;
        let mut more = first & 0x80 != 0;
        while more {
            more = byte()? & 0x80 != 0;
        }
        let kind = first >> 4 & 7;
        let base = match kind {
            6 => {
                let mut b = byte()?;
                let mut back = usize::from(b & 0x7f);
                while b & 0x80 != 0 {
                    b = byte()?;
                    back = back.checked_add(1).and_then(|n| n.checked_mul(128)).ok_or_else(|| wrong("pacote estragado"))? | usize::from(b & 0x7f);
                }
                Base::At(start.checked_sub(back).filter(|n| *n >= 12 && back > 0).ok_or_else(|| wrong("pacote estragado"))?)
            }
            7 => {
                let mut id = Id::default();
                for b in &mut id {
                    *b = byte()?;
                }
                Base::Named(id)
            }
            _ => Base::None,
        };
        Ok((kind, base, at))
    }

    /// O objeto inteiro, montado em cima dos outros se for uma diferença.
    fn open(&mut self, at: usize) -> Result<(u8, Rc<Vec<u8>>)> {
        let mut changes = Vec::new();
        let mut now = at;
        let (kind, mut data) = loop {
            if let Some(known) = self.recent.get(&now) {
                break known.clone();
            }
            let (kind, base, start) = self.head(now)?;
            let mut data = Vec::new();
            ZlibDecoder::new(&self.pack[start..]).take(LARGEST).read_to_end(&mut data).map_err(|_| wrong("pacote estragado"))?;
            let next = match base {
                Base::None => break (kind, Rc::new(data)),
                Base::At(place) => place,
                Base::Named(id) => *self.places.get(&id).ok_or_else(|| wrong("falta um objeto no pacote"))?,
            };
            changes.push(data);
            if changes.len() > 5000 {
                return Err(wrong("pacote estragado"));
            }
            now = next;
        };
        for change in changes.iter().rev() {
            data = Rc::new(apply(&data, change).ok_or_else(|| wrong("pacote estragado"))?);
        }
        if self.recent_size + data.len() > RECENT {
            self.recent.clear();
            self.recent_size = 0;
        }
        self.recent_size += data.len();
        self.recent.insert(at, (kind, data.clone()));
        Ok((kind, data))
    }

    fn get(&mut self, id: &Id, want: u8) -> Result<(u8, Rc<Vec<u8>>)> {
        let at = *self.places.get(id).ok_or_else(|| wrong(format!("falta o objeto {}", hex::encode(id))))?;
        let found = self.open(at)?;
        // Um commit pedido pode ser, na verdade, uma tag com mensagem.
        if found.0 == TAG && want == COMMIT {
            let target = std::str::from_utf8(&found.1).ok().and_then(|t| self::id(t.strip_prefix("object ")?.get(..40)?));
            return self.get(&target.ok_or_else(|| wrong("tag estragada"))?, want);
        }
        if found.0 != want {
            return Err(wrong("objeto de outro tipo"));
        }
        Ok(found)
    }

    fn write(&mut self, tree: &Id, root: &Path, inside: &Path, modules: &mut Vec<(PathBuf, Id)>) -> Result<()> {
        let (_, data) = self.get(tree, TREE)?;
        let mut rest = data.as_slice();
        while !rest.is_empty() {
            let parts = rest.iter().position(|b| *b == 0).filter(|n| rest.len() >= n + 21);
            let (head, tail) = rest.split_at(parts.ok_or_else(|| wrong("pasta estragada"))?);
            let id: Id = tail[1..21].try_into().map_err(|_| wrong("pasta estragada"))?;
            rest = &tail[21..];
            let head = String::from_utf8_lossy(head);
            let (mode, name) = head.split_once(' ').ok_or_else(|| wrong("pasta estragada"))?;
            if name.is_empty() || name.contains(['/', '\\']) || matches!(name, "." | "..") || name.eq_ignore_ascii_case(".git") {
                return Err(wrong(format!("nome proibido no repositório: {name:?}")));
            }
            let path = inside.join(name);
            // Cada nome é novo e as pastas são nossas: nada passa por um link.
            let full = root.join(&path);
            if fs::symlink_metadata(&full).is_ok() {
                return Err(wrong(format!("nome repetido no repositório: {name:?}")));
            }
            let made = |r: std::io::Result<()>| r.map_err(|e| Error::io(&full, e));
            match mode {
                "40000" | "040000" => {
                    made(fs::create_dir(&full))?;
                    self.write(&id, root, &path, modules)?;
                }
                "160000" => {
                    made(fs::create_dir(&full))?;
                    modules.push((path, id));
                }
                "120000" => {
                    let target = self.get(&id, BLOB)?.1;
                    made(symlink(Path::new(String::from_utf8_lossy(&target).as_ref()), &full))?;
                }
                _ => {
                    made(fs::write(&full, self.get(&id, BLOB)?.1.as_slice()))?;
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let mode = if mode == "100755" { 0o755 } else { 0o644 };
                        made(fs::set_permissions(&full, fs::Permissions::from_mode(mode)))?;
                    }
                }
            }
        }
        Ok(())
    }
}

/// Monta um objeto a partir de outro: copiar um trecho ou pôr bytes novos.
fn apply(base: &[u8], change: &[u8]) -> Option<Vec<u8>> {
    let mut bytes = change.iter().copied();
    let mut size = || {
        let (mut n, mut shift) = (0usize, 0);
        loop {
            let b = bytes.next()?;
            n |= usize::from(b & 0x7f).checked_shl(shift)?;
            shift += 7;
            if b & 0x80 == 0 {
                return Some(n);
            }
        }
    };
    let (from, to) = (size()?, size()?);
    if from != base.len() {
        return None;
    }
    let mut out = Vec::with_capacity(to.min(64 * 1024 * 1024));
    while let Some(op) = bytes.next() {
        if op & 0x80 == 0 {
            if op == 0 {
                return None;
            }
            for _ in 0..op {
                out.push(bytes.next()?);
            }
            continue;
        }
        let mut number = |bits: std::ops::Range<u8>| {
            let mut n = 0;
            for (i, bit) in bits.enumerate() {
                if op & 1 << bit != 0 {
                    n |= usize::from(bytes.next()?) << (8 * i);
                }
            }
            Some(n)
        };
        let (at, len) = (number(0..4)?, number(4..7)?);
        let len = if len == 0 { 0x10000 } else { len };
        out.extend_from_slice(base.get(at..at.checked_add(len)?)?);
        if out.len() > to {
            return None;
        }
    }
    (out.len() == to).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_addresses() {
        let read = |t: &str| Repo::read(t).unwrap().unwrap();
        let repo = |version: Option<&str>, folder: &str| Repo { url: "https://a.com/b.git".into(), version: version.map(String::from), folder: folder.into(), commit: None };
        assert_eq!(read("https://a.com/b.git"), repo(None, ""));
        assert_eq!(read("https://a.com/b.git#v1:docs/x"), repo(Some("v1"), "docs/x"));
        assert_eq!(read("https://a.com/b.git#:docs"), repo(None, "docs"));
        assert_eq!(read("https://a.com/b.git?branch=dev&subdir=x"), repo(Some("refs/heads/dev"), "x"));
        assert!(Repo::read("https://a.com/b.tar").is_none() && Repo::read("pasta").is_none());
        assert!(Repo::read("git@a.com:b.git").unwrap().is_err() && Repo::read("https://a.com/b.git?x=1").unwrap().is_err());
    }

    #[test]
    fn submodule_addresses() {
        let text = "[submodule \"a\"]\n\tpath = libs/a\n\turl = ../a.git\n[submodule \"b\"]\n\turl = https://x/b.git\n\tpath = b\n";
        assert_eq!(module_url(text, Path::new("libs/a")).unwrap(), "../a.git");
        assert_eq!(module_url(text, Path::new("b")).unwrap(), "https://x/b.git");
        assert!(module_url(text, Path::new("c")).is_none());
        assert_eq!(join_url("https://x/eu/fora.git", "../a.git"), "https://x/eu/a.git");
    }

    #[test]
    fn differences() {
        // Tamanhos 5 e 6; copia 3 a partir do 1 e põe "xyz".
        assert_eq!(apply(b"abcde", &[5, 6, 0x91, 1, 3, 3, b'x', b'y', b'z']).unwrap(), b"bcdxyz");
        for bad in [&[4, 6][..], &[5, 6, 0x91, 4, 3], &[5, 1, 0x91, 0, 3], &[5, 2, 3, b'x'], &[5, 1, 0]] {
            assert!(apply(b"abcde", bad).is_none(), "{bad:?}");
        }
        assert_eq!(request(&["command=fetch", "done"]), "0012command=fetch\n00010009done\n0000");
    }
}
