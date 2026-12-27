//! A conversa com quem pediu o build: nós pedimos, ele entrega os arquivos,
//! os segredos, os logins e recebe o resultado.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime};

use bytes::Bytes;
use h2::client::SendRequest;
use http::{HeaderMap, HeaderName, HeaderValue};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::mpsc;

use super::grpc::{self, ask, call, fault, Fault, Input, Output, Result, UNKNOWN};
use super::wire::{self, Credentials, Empty, Name, Packet, Stat};

const PIECE: usize = 128 * 1024;

/// O tipo do arquivo, no jeito do Go.
const DIR: u32 = 1 << 31;
const LINK: u32 = 1 << 27;
const SPECIAL: u32 = 1 << 26 | 1 << 25 | 1 << 24 | 1 << 21 | 1 << 19;
const EXTRA: [(u32, u32); 3] = [(1 << 23, 0o4000), (1 << 22, 0o2000), (1 << 20, 0o1000)];

pub struct Session(SendRequest<Bytes>);

/// Que arquivos pedir de uma pasta. Sem nada, todos.
#[derive(Default)]
pub struct Wanted {
    pub only: Vec<String>,
    pub except: Vec<String>,
}

fn broken(what: &Path, e: std::io::Error) -> Fault {
    fault(UNKNOWN, format!("{}: {e}", what.display()))
}

/// Cabeçalhos só levam letras simples: com acento, tudo vai codificado.
fn headers(list: &[(&'static str, &[String])]) -> Result<HeaderMap> {
    let mut out = HeaderMap::new();
    for (name, values) in list {
        let plain = values.iter().all(|v| v.is_ascii());
        for value in *values {
            let value = if plain { value.clone() } else { encode(value) };
            let value = HeaderValue::from_str(&value).map_err(|_| fault(UNKNOWN, format!("nome inválido: {value:?}")))?;
            out.append(HeaderName::from_static(name), value);
        }
        if !plain {
            if let Ok(name) = HeaderName::try_from(format!("{name}-encoded")) {
                out.insert(name, HeaderValue::from_static("1"));
            }
        }
    }
    Ok(out)
}

fn encode(text: &str) -> String {
    let plain = |b: u8| b.is_ascii_alphanumeric() || b"-_.~".contains(&b);
    text.bytes().map(|b| if plain(b) { char::from(b).to_string() } else { format!("%{b:02X}") }).collect()
}

/// Um caminho que veio de fora não pode sair da pasta.
fn safe(path: &str) -> Result<PathBuf> {
    let clean: PathBuf = Path::new(path).components().filter(|c| !matches!(c, Component::RootDir | Component::CurDir)).collect();
    let good = clean.components().all(|c| matches!(c, Component::Normal(_)));
    good.then_some(clean).ok_or_else(|| fault(UNKNOWN, format!("caminho inválido: {path}")))
}

/// A pasta que recebe os arquivos.
struct Receiver<'a> {
    root: &'a Path,
    dirs: HashSet<PathBuf>,
    /// Os que faltam, com o que já chegou de cada um.
    files: HashMap<u32, (PathBuf, Stat, Option<File>)>,
    /// Por último, quando tudo já existe.
    hard_links: Vec<(PathBuf, PathBuf)>,
    times: Vec<(PathBuf, SystemTime)>,
}

impl Receiver<'_> {
    /// Devolve se é preciso pedir o conteúdo.
    fn entry(&mut self, id: u32, stat: Stat) -> Result<bool> {
        let rel = safe(&stat.path)?;
        if rel.as_os_str().is_empty() {
            return Ok(false);
        }
        // Só dentro de pastas que nós criamos: nunca através de um link.
        if rel.parent().is_some_and(|p| !p.as_os_str().is_empty() && !self.dirs.contains(p)) {
            return Err(fault(UNKNOWN, format!("{} veio antes da pasta dele", stat.path)));
        }
        let path = self.root.join(&rel);
        if stat.mode & DIR != 0 {
            fs::create_dir(&path).map_err(|e| broken(&path, e))?;
            self.times.push((path, time(&stat)));
            self.dirs.insert(rel);
            // A permissão pode não deixar escrever: fica para o fim também.
            return Ok(false);
        }
        if stat.mode & LINK != 0 {
            symlink(&stat.link, &path).map_err(|e| broken(&path, e))?;
            return Ok(false);
        }
        if stat.mode & SPECIAL != 0 {
            return Ok(false);
        }
        if !stat.link.is_empty() {
            self.hard_links.push((self.root.join(safe(&stat.link)?), path));
            return Ok(false);
        }
        self.files.insert(id, (path, stat, None));
        Ok(true)
    }

    fn data(&mut self, id: u32, data: &[u8]) -> Result<()> {
        let Some((path, stat, file)) = self.files.get_mut(&id) else { return Err(fault(UNKNOWN, "chegou um arquivo que ninguém pediu")) };
        if file.is_none() {
            *file = Some(File::create_new(&*path).map_err(|e| broken(path, e))?);
        }
        let Some(open) = file else { return Ok(()) };
        if !data.is_empty() {
            return open.write_all(data).map_err(|e| broken(path, e));
        }
        let extra: u32 = EXTRA.iter().filter(|(go, _)| stat.mode & go != 0).map(|(_, unix)| unix).sum();
        let mode = fs::Permissions::from_mode(stat.mode & 0o777 | extra);
        open.set_permissions(mode).and_then(|()| open.set_modified(time(stat))).map_err(|e| broken(path, e))?;
        self.files.remove(&id);
        Ok(())
    }

    fn finish(self) -> Result<()> {
        for (from, to) in self.hard_links {
            fs::hard_link(&from, &to).map_err(|e| broken(&to, e))?;
        }
        for (path, time) in self.times.iter().rev() {
            let _ = File::open(path).and_then(|f| f.set_modified(*time));
        }
        Ok(())
    }
}

fn time(stat: &Stat) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_nanos(u64::try_from(stat.modified).unwrap_or(0))
}

impl Session {
    /// Devolve também quem mantém a conversa andando, que precisa rodar.
    pub async fn open(stream: impl AsyncRead + AsyncWrite + Unpin) -> Result<(Session, impl std::future::Future<Output = ()>)> {
        let mut builder = h2::client::Builder::new();
        builder.initial_window_size(4 << 20).initial_connection_window_size(16 << 20).max_frame_size(256 * 1024);
        let (send, conn) = builder.handshake(stream).await?;
        Ok((Session(send), async move {
            let _ = conn.await;
        }))
    }

    /// Copia a pasta `name` de quem pediu para `root`, que está vazia.
    pub async fn fetch(&self, name: &str, wanted: &Wanted, root: &Path, on_bytes: &(dyn Fn(u64) + Sync)) -> Result<()> {
        let names = [name.to_string()];
        let mut list: Vec<(&'static str, &[String])> = vec![("dir-name", &names)];
        if !wanted.only.is_empty() {
            list.push(("followpaths", &wanted.only));
        }
        if !wanted.except.is_empty() {
            list.push(("exclude-patterns", &wanted.except));
        }
        let (mut output, mut input) = call(&self.0, "moby.filesync.v1.FileSync/DiffCopy", headers(&list)?).await?;
        // Pedir e receber andam separados: um cheio não pode travar o outro.
        let (requests, mut queue) = mpsc::unbounded_channel::<Packet>();
        let sender = tokio::spawn(async move {
            while let Some(packet) = queue.recv().await {
                output.send(&packet).await?;
            }
            output.finish()
        });
        let mut to = Receiver { root, dirs: HashSet::new(), files: HashMap::new(), hard_links: Vec::new(), times: Vec::new() };
        let (mut next, mut listed, mut asked_end, mut bytes) = (0, false, false, 0);
        while let Some(packet) = input.next::<Packet>().await? {
            match packet.kind {
                wire::STAT => match packet.stat {
                    Some(stat) => {
                        if to.entry(next, stat)? {
                            let _ = requests.send(Packet { kind: wire::REQUEST, id: next, ..Default::default() });
                        }
                        next += 1;
                    }
                    None => listed = true,
                },
                wire::DATA => {
                    bytes += packet.data.len() as u64;
                    on_bytes(bytes);
                    to.data(packet.id, &packet.data)?;
                }
                wire::END => break,
                wire::ERROR => return Err(fault(UNKNOWN, String::from_utf8_lossy(&packet.data))),
                _ => {}
            }
            if listed && to.files.is_empty() && !asked_end {
                asked_end = true;
                let _ = requests.send(Packet { kind: wire::END, ..Default::default() });
            }
        }
        drop(requests);
        let _ = sender.await;
        if !asked_end {
            return Err(fault(UNKNOWN, "a cópia dos arquivos parou no meio"));
        }
        to.finish()
    }

    /// Traz o que a pessoa mandou pela entrada.
    pub async fn upload(&self, path: &str, to: &Path) -> Result<()> {
        let head = headers(&[("urlpath", &[path.to_string()]), ("urlhost", &["buildkit-session".to_string()])])?;
        let (mut output, mut input) = call(&self.0, "moby.upload.v1.Upload/Pull", head).await?;
        let mut file = File::create(to).map_err(|e| broken(to, e))?;
        while let Some(piece) = input.next::<wire::Bytes>().await? {
            file.write_all(&piece.data).map_err(|e| broken(to, e))?;
        }
        // Quem mandou já pode ter fechado o lado dele.
        let _ = output.finish();
        Ok(())
    }

    pub async fn secret(&self, id: &str) -> Result<Option<Vec<u8>>> {
        match ask::<wire::Bytes>(&self.0, "moby.buildkit.secrets.v1.Secrets/GetSecret", HeaderMap::new(), &Name { name: id.into() }).await {
            Ok(secret) => Ok(Some(secret.data)),
            Err(e) if matches!(e.code, grpc::NOT_FOUND | grpc::UNIMPLEMENTED) => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub async fn login(&self, host: &str) -> Result<Option<(String, String)>> {
        match ask::<Credentials>(&self.0, "moby.filesync.v1.Auth/Credentials", HeaderMap::new(), &Name { name: host.into() }).await {
            Ok(c) => Ok(Some((c.user, c.secret)).filter(|(user, _)| !user.is_empty())),
            Err(e) if e.code == grpc::UNIMPLEMENTED => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub async fn has_agent(&self, id: &str) -> bool {
        ask::<Empty>(&self.0, "moby.sshforward.v1.SSH/CheckAgent", HeaderMap::new(), &Name { name: id.into() }).await.is_ok()
    }

    /// Leva cada conexão do socket até o agente de quem pediu.
    pub async fn forward_agent(&self, id: String, listener: UnixListener) {
        while let Ok((local, _)) = listener.accept().await {
            let Ok(head) = headers(&[("buildkit.ssh.id", &[id.clone()])]) else { return };
            let Ok((output, input)) = call(&self.0, "moby.sshforward.v1.SSH/ForwardAgent", head).await else { return };
            tokio::spawn(exchange(local, output, input));
        }
    }

    /// Entrega uma pasta, para o `-o pasta`. `id` é a posição do destino.
    pub async fn send_folder(&self, id: usize, root: &Path) -> Result<()> {
        let (stats, paths) = tokio::task::block_in_place(|| list(root))?;
        let head = headers(&[("buildkit-attachable-exporter-id", &[id.to_string()])])?;
        let (mut output, mut input) = call(&self.0, "moby.filesync.v1.FileSend/DiffCopy", head).await?;
        let (requests, mut queue) = mpsc::unbounded_channel::<Option<u32>>();
        let sender = tokio::spawn(async move {
            for stat in stats {
                output.send(&Packet { kind: wire::STAT, stat: Some(stat), ..Default::default() }).await?;
            }
            output.send(&Packet { kind: wire::STAT, ..Default::default() }).await?;
            while let Some(Some(id)) = queue.recv().await {
                let path = paths.get(id as usize).ok_or_else(|| fault(UNKNOWN, "pediram um arquivo que não existe"))?;
                let mut file = File::open(path).map_err(|e| broken(path, e))?;
                loop {
                    let mut data = vec![0; PIECE];
                    let n = file.read(&mut data).map_err(|e| broken(path, e))?;
                    data.truncate(n);
                    output.send(&Packet { kind: wire::DATA, id, data, ..Default::default() }).await?;
                    if n == 0 {
                        break;
                    }
                }
            }
            output.send(&Packet { kind: wire::END, ..Default::default() }).await?;
            output.finish()
        });
        while let Some(packet) = input.next::<Packet>().await? {
            match packet.kind {
                wire::REQUEST => drop(requests.send(Some(packet.id))),
                wire::END => drop(requests.send(None)),
                wire::ERROR => return Err(fault(UNKNOWN, String::from_utf8_lossy(&packet.data))),
                _ => {}
            }
        }
        drop(requests);
        sender.await.map_err(|e| fault(UNKNOWN, e.to_string()))?
    }

    /// Entrega um arquivo só, para o `-o type=tar`.
    pub async fn send_file(&self, id: usize, path: &Path) -> Result<()> {
        let head = headers(&[("buildkit-attachable-exporter-id", &[id.to_string()])])?;
        let (mut output, mut input) = call(&self.0, "moby.filesync.v1.FileSend/DiffCopy", head).await?;
        let mut file = File::open(path).map_err(|e| broken(path, e))?;
        loop {
            let mut data = vec![0; PIECE];
            let n = file.read(&mut data).map_err(|e| broken(path, e))?;
            if n == 0 {
                break;
            }
            data.truncate(n);
            output.send(&wire::Bytes { data }).await?;
        }
        output.finish()?;
        while input.next::<wire::Bytes>().await?.is_some() {}
        Ok(())
    }
}

/// Leva os bytes de um lado para o outro até alguém fechar.
async fn exchange(local: UnixStream, mut output: Output, mut input: Input) {
    let (mut from, mut to) = local.into_split();
    let up = tokio::spawn(async move {
        let mut buffer = vec![0; 16 * 1024];
        while let Ok(n) = from.read(&mut buffer).await {
            if n == 0 || output.send(&wire::Bytes { data: buffer[..n].to_vec() }).await.is_err() {
                break;
            }
        }
        let _ = output.finish();
    });
    while let Ok(Some(piece)) = input.next::<wire::Bytes>().await {
        if to.write_all(&piece.data).await.is_err() {
            break;
        }
    }
    up.abort();
}

/// Tudo o que há na pasta, em ordem, e onde está cada um.
fn list(root: &Path) -> Result<(Vec<Stat>, Vec<PathBuf>)> {
    fn walk(root: &Path, dir: &Path, stats: &mut Vec<Stat>, paths: &mut Vec<PathBuf>, seen: &mut HashMap<(u64, u64), String>) -> Result<()> {
        let mut all: Vec<PathBuf> = fs::read_dir(dir).map_err(|e| broken(dir, e))?.filter_map(|e| Some(e.ok()?.path())).collect();
        all.sort();
        for path in all {
            let meta = fs::symlink_metadata(&path).map_err(|e| broken(&path, e))?;
            let (kind, name) = (meta.file_type(), path.strip_prefix(root).unwrap_or(&path).to_string_lossy().into_owned());
            if !(kind.is_dir() || kind.is_file() || kind.is_symlink()) {
                continue;
            }
            let extra: u32 = EXTRA.iter().filter(|(_, unix)| meta.mode() & unix != 0).map(|(go, _)| go).sum();
            let mut stat = Stat {
                path: name.clone(),
                mode: meta.mode() & 0o777 | extra,
                uid: meta.uid(),
                gid: meta.gid(),
                size: 0,
                modified: meta.mtime().saturating_mul(1_000_000_000).saturating_add(meta.mtime_nsec()),
                link: String::new(),
            };
            if kind.is_dir() {
                stat.mode |= DIR;
            } else if kind.is_symlink() {
                stat.mode |= LINK;
                stat.link = fs::read_link(&path).map_err(|e| broken(&path, e))?.to_string_lossy().into_owned();
            } else if let Some(first) = seen.get(&(meta.dev(), meta.ino())).filter(|_| meta.nlink() > 1) {
                stat.link = first.clone();
            } else {
                stat.size = meta.len() as i64;
                seen.insert((meta.dev(), meta.ino()), name);
            }
            stats.push(stat);
            paths.push(path.clone());
            if kind.is_dir() {
                walk(root, &path, stats, paths, seen)?;
            }
        }
        Ok(())
    }
    let (mut stats, mut paths) = (Vec::new(), Vec::new());
    walk(root, root, &mut stats, &mut paths, &mut HashMap::new())?;
    Ok((stats, paths))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_never_leave_the_folder() {
        assert_eq!(safe("/a/./b").unwrap(), Path::new("a/b"));
        assert!(safe("../a").is_err() && safe("a/../../b").is_err());
        let root = std::env::temp_dir().join(format!("rd-recebe-{}", rd_core::store::random_hex(6)));
        fs::create_dir(&root).unwrap();
        let mut to = Receiver { root: &root, dirs: HashSet::new(), files: HashMap::new(), hard_links: Vec::new(), times: Vec::new() };
        let stat = |path: &str, mode: u32, link: &str| Stat { path: path.into(), mode, link: link.into(), ..Default::default() };
        assert!(!to.entry(0, stat("a", DIR | 0o755, "")).unwrap());
        assert!(!to.entry(1, stat("fora", LINK | 0o777, "/etc")).unwrap());
        // Por dentro de um link não entra nada.
        assert!(to.entry(2, stat("fora/x", 0o644, "")).is_err());
        assert!(to.entry(3, stat("a/x", 0o750, "")).unwrap());
        to.data(3, b"oi").unwrap();
        to.data(3, b"").unwrap();
        assert!(!to.entry(4, stat("b", 0o644, "a/x")).unwrap());
        assert!(to.data(9, b"").is_err());
        to.finish().unwrap();
        assert_eq!((fs::read(root.join("b")).unwrap(), fs::metadata(root.join("a/x")).unwrap().mode() & 0o777), (b"oi".to_vec(), 0o750));
        let (stats, _) = list(&root).unwrap();
        assert_eq!(stats.iter().map(|s| s.path.as_str()).collect::<Vec<_>>(), ["a", "a/x", "b", "fora"]);
        assert_eq!((stats[2].link.as_str(), stats[3].link.as_str()), ("a/x", "/etc"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn accents_travel_encoded() {
        let all = headers(&[("dir-name", &["ação".to_string()]), ("followpaths", &["a b".to_string(), "c".into()])]).unwrap();
        assert_eq!((all["dir-name"].to_str().unwrap(), all["dir-name-encoded"].to_str().unwrap()), ("a%C3%A7%C3%A3o", "1"));
        assert_eq!(all.get_all("followpaths").iter().count(), 2);
    }
}
