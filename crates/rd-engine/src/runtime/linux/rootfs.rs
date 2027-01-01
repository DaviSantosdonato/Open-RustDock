//! Os arquivos que o contêiner enxerga: imagem, volumes e o mínimo de `/dev`,
//! `/proc` e `/sys` que um programa espera encontrar.

use std::ffi::{CStr, OsString};
use std::fs::{self, File};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Component, Path, PathBuf};

use super::devices::nodes;
use super::sys::{check, cpath, cstring, fork, invalid, unshare, wait, Doing};
use super::terminal::Pty;
use crate::runtime::{InitSpec, Rootfs};

const NO_TRICKS: libc::c_ulong = libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC;

fn mount(source: &Path, target: &Path, kind: Option<&CStr>, flags: libc::c_ulong, options: &str) -> io::Result<()> {
    let (from, to, opts) = (cpath(source)?, cpath(target)?, cstring(options)?);
    let kind = kind.map_or(std::ptr::null(), CStr::as_ptr);
    check(unsafe { libc::mount(from.as_ptr(), to.as_ptr(), kind, flags, opts.as_ptr().cast()) })
        .map(drop)
        .doing(format_args!("montar {} em {}", source.display(), target.display()))
}

fn mount_new(kind: &CStr, target: &Path, flags: libc::c_ulong, options: &str) -> io::Result<()> {
    mount(Path::new(kind.to_str().unwrap_or("none")), target, Some(kind), flags, options)
}

/// O que for montado aqui dentro não aparece no computador.
pub fn detach_from_host() -> io::Result<()> {
    mount(Path::new("none"), Path::new("/"), None, libc::MS_REC | libc::MS_PRIVATE, "")
}

fn bind(source: &Path, target: &Path, read_only: bool) -> io::Result<()> {
    mount(source, target, None, libc::MS_BIND | libc::MS_REC, "")?;
    if read_only {
        make_read_only(target)?;
    }
    Ok(())
}

/// Somente leitura também no que estiver montado mais para dentro.
fn make_read_only(target: &Path) -> io::Result<()> {
    let path = cpath(target)?;
    let mut attr: libc::mount_attr = unsafe { std::mem::zeroed() };
    attr.attr_set = libc::MOUNT_ATTR_RDONLY;
    let size = std::mem::size_of::<libc::mount_attr>();
    let done = unsafe { libc::syscall(libc::SYS_mount_setattr, libc::AT_FDCWD, path.as_ptr(), libc::AT_RECURSIVE, &attr, size) };
    if done == 0 {
        return Ok(());
    }
    // Kernel anterior ao 5.12.
    mount(Path::new("none"), target, None, libc::MS_BIND | libc::MS_REMOUNT | libc::MS_RDONLY, "")
}

fn overlay_options(lower: &Path, upper: &Path, work: &Path) -> String {
    let safe = |p: &Path| p.display().to_string().replace('\\', "\\\\").replace(':', "\\:").replace(',', "\\,");
    format!("lowerdir={},upperdir={},workdir={}", safe(lower), safe(upper), safe(work))
}

/// As camadas de um contêiner juntas em `merged`. Sem `work`, só para leitura.
pub fn mount_layers(lower: &Path, upper: &Path, work: Option<&Path>, merged: &Path) -> io::Result<()> {
    let safe = |p: &Path| p.display().to_string().replace('\\', "\\\\").replace(':', "\\:").replace(',', "\\,");
    let (options, flags) = match work {
        Some(work) => (overlay_options(lower, upper, work), 0),
        None => (format!("lowerdir={}:{}", safe(upper), safe(lower)), libc::MS_RDONLY),
    };
    mount_new(c"overlay", merged, flags, &options)
}

/// Uma pasta ou um arquivo do computador em `target`, dentro de `root`.
pub fn bind_inside(root: &Path, source: &Path, target: &str, read_only: bool) -> io::Result<()> {
    let rel = Path::new(target);
    let place = if source.is_dir() { dir_inside(root, rel) } else { file_inside(root, rel) };
    bind(source, &place.doing(format_args!("preparar {target}"))?, read_only)
}

/// Este disco aceita overlay? Só tentando dá para saber: um overlay sobre
/// outro, por exemplo, é recusado.
pub fn overlay_works(dir: &Path) -> bool {
    if !super::is_root() {
        return false;
    }
    let base = dir.join(format!("overlay-{}", rd_core::store::random_hex(4)));
    let part = |name: &str| base.join(name);
    let made = ["lower", "upper", "work", "merged"].iter().all(|n| fs::create_dir_all(part(n)).is_ok());
    let works = made
        && match fork() {
            Ok(Some(pid)) => wait(pid) == 0,
            Ok(None) => {
                let options = overlay_options(&part("lower"), &part("upper"), &part("work"));
                let tried = unshare(libc::CLONE_NEWNS)
                    .and_then(|()| detach_from_host())
                    .and_then(|()| mount_new(c"overlay", &part("merged"), 0, &options));
                unsafe { libc::_exit(i32::from(tried.is_err())) }
            }
            Err(_) => false,
        };
    let _ = fs::remove_dir_all(&base);
    works
}

/// Pasta `rel` vista de dentro do contêiner, criada se faltar. Segue os links
/// como o contêiner seguiria: `/` e `..` param na raiz dele. Sem isso, uma
/// imagem com `/etc` apontando para fora faria o motor escrever no host.
fn dir_inside(root: &Path, rel: &Path) -> io::Result<PathBuf> {
    fn parts(path: &Path) -> Vec<OsString> {
        path.components().rev().filter(|c| *c != Component::CurDir).map(|c| c.as_os_str().to_owned()).collect()
    }
    let mut pending = parts(rel);
    let mut here = root.to_path_buf();
    let mut links = 0;
    while let Some(part) = pending.pop() {
        if part == "/" {
            here = root.to_path_buf();
        } else if part == ".." {
            if here != root {
                here.pop();
            }
        } else {
            let next = here.join(&part);
            match fs::symlink_metadata(&next) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    links += 1;
                    if links > 40 {
                        return Err(invalid(format!("links demais em {}", rel.display())));
                    }
                    pending.extend(parts(&fs::read_link(&next)?));
                }
                Ok(_) => here = next,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    fs::create_dir(&next).doing(format_args!("criar {}", next.display()))?;
                    here = next;
                }
                Err(e) => return Err(e),
            }
        }
    }
    Ok(here)
}

/// Arquivo vazio para receber uma montagem por cima.
fn file_inside(root: &Path, rel: &Path) -> io::Result<PathBuf> {
    let name = rel.file_name().ok_or_else(|| invalid(format!("destino inválido: {}", rel.display())))?;
    let path = dir_inside(root, rel.parent().unwrap_or(Path::new("/")))?.join(name);
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_dir() => Err(invalid(format!("{} é uma pasta no contêiner", rel.display()))),
        Ok(meta) if !meta.file_type().is_symlink() => Ok(path),
        Ok(_) => {
            fs::remove_file(&path)?;
            File::create(&path).map(|_| path)
        }
        Err(_) => File::create(&path).map(|_| path),
    }
}

/// Os segredos ficam em uma pasta na memória que só este contêiner tem: nada
/// deles passa pelo disco.
fn place_secrets(root: &Path, spec: &InitSpec) -> io::Result<()> {
    if spec.secrets.is_empty() {
        return Ok(());
    }
    let desk = root.parent().unwrap_or(root).join("segredos");
    fs::create_dir_all(&desk)?;
    mount_new(c"tmpfs", &desk, NO_TRICKS, "mode=700").doing("preparar os segredos")?;
    for (i, (secret, value)) in spec.extra.secrets.iter().zip(&spec.secrets).enumerate() {
        let file = desk.join(i.to_string());
        fs::write(&file, hex::decode(value).map_err(|e| invalid(e.to_string()))?)?;
        fs::set_permissions(&file, fs::Permissions::from_mode(secret.mode))?;
        if (secret.uid, secret.gid) != (0, 0) {
            std::os::unix::fs::chown(&file, Some(secret.uid), Some(secret.gid)).doing(format_args!("dar o segredo {} ao usuário {}", secret.name, secret.uid))?;
        }
        bind_inside(root, &file, &secret.target, true)?;
    }
    // Os arquivos continuam onde foram entregues.
    let desk = cpath(&desk)?;
    check(unsafe { libc::umount2(desk.as_ptr(), libc::MNT_DETACH) }).map(drop)
}

/// Monta tudo e troca a raiz deste processo pela do contêiner. Precisa rodar
/// já como processo 1, senão `/proc` mostraria os processos do computador.
/// Com `tty`, devolve o terminal criado lá dentro.
pub fn enter(spec: &InitSpec) -> io::Result<Option<Pty>> {
    let extra = &spec.extra;
    // Antes de trocar qualquer coisa, enquanto o outro contêiner é alcançável.
    let shared = spec.share_ipc.map(shared_memory).transpose()?;
    let root = match &spec.rootfs {
        Rootfs::Folder(dir) => {
            bind(dir, dir, false)?;
            dir
        }
        Rootfs::Overlay { lower, upper, work, merged } => {
            mount_new(c"overlay", merged, 0, &overlay_options(lower, upper, work)).doing("juntar as camadas da imagem")?;
            merged
        }
    };
    mount_new(c"proc", &dir_inside(root, Path::new("proc"))?, NO_TRICKS, "")?;
    let pty = mount_dev(root, spec, shared)?;
    mount_sys(root, extra.privileged)?;
    for m in &spec.mounts {
        let rel = Path::new(&m.target);
        if m.in_memory {
            let target = dir_inside(root, rel).doing(format_args!("preparar {}", m.target))?;
            let read_only = if m.read_only { libc::MS_RDONLY } else { 0 };
            let source = m.source.to_string_lossy();
            // O tmpfs não conhece esta; é uma opção da montagem.
            let (flags, options): (Vec<&str>, Vec<&str>) = source.split(',').partition(|o| *o == "noexec");
            let no_exec = if flags.is_empty() { 0 } else { libc::MS_NOEXEC };
            mount_new(c"tmpfs", &target, libc::MS_NOSUID | libc::MS_NODEV | read_only | no_exec, &options.join(","))?;
            continue;
        }
        bind_inside(root, &m.source, &m.target, m.read_only)?;
    }
    place_secrets(root, spec)?;
    for (name, value) in &extra.sysctls {
        let path = root.join("proc/sys").join(name.replace('.', "/"));
        fs::write(&path, value).doing(format_args!("mudar o ajuste {name}"))?;
    }
    if !spec.bridges.is_empty() {
        // Como no Docker: dentro do contêiner qualquer usuário pode atender na
        // porta 80 e usar o ping.
        for (name, value) in [("ip_unprivileged_port_start", "0"), ("ping_group_range", "0 2147483647")] {
            if !extra.sysctls.contains_key(&format!("net.ipv4.{name}")) {
                let _ = fs::write(root.join("proc/sys/net/ipv4").join(name), value);
            }
        }
    }
    if extra.read_only {
        dir_inside(root, Path::new(&spec.program.workdir))?;
        mount(Path::new("none"), root, None, libc::MS_BIND | libc::MS_REMOUNT | libc::MS_RDONLY, "").doing("travar os arquivos")?;
    }
    change_root(root)?;
    if !extra.privileged {
        protect_proc()?;
    }
    Ok(pty)
}

/// O `/dev/shm` de outro contêiner, pronto para montar aqui.
fn shared_memory(pid: i32) -> io::Result<OwnedFd> {
    const OPEN_TREE_CLONE: libc::c_uint = 1;
    let (here, there) = (File::open("/proc/self/ns/mnt")?, File::open(format!("/proc/{pid}/ns/mnt"))?);
    check(unsafe { libc::setns(there.as_raw_fd(), libc::CLONE_NEWNS) })?;
    let tree = unsafe { libc::syscall(libc::SYS_open_tree, libc::AT_FDCWD, c"/dev/shm".as_ptr(), OPEN_TREE_CLONE | libc::O_CLOEXEC as libc::c_uint) };
    let tree = check(tree as libc::c_int);
    check(unsafe { libc::setns(here.as_raw_fd(), libc::CLONE_NEWNS) })?;
    tree.map(|fd| unsafe { OwnedFd::from_raw_fd(fd) }).doing("dividir a memória com o outro contêiner")
}

fn add_device(root: &Path, from: &Path, to: &Path) -> io::Result<()> {
    bind(from, &file_inside(root, to)?, false).doing(format_args!("entregar {}", from.display()))
}

fn mount_dev(root: &Path, spec: &InitSpec, shared: Option<OwnedFd>) -> io::Result<Option<Pty>> {
    let dev = dir_inside(root, Path::new("dev"))?;
    mount_new(c"tmpfs", &dev, libc::MS_NOSUID, "mode=755,size=64k")?;
    for name in ["null", "zero", "full", "random", "urandom", "tty"] {
        let target = dev.join(name);
        File::create(&target)?;
        bind(&Path::new("/dev").join(name), &target, false)?;
    }
    for (link, to) in [("fd", "/proc/self/fd"), ("stdin", "/proc/self/fd/0"), ("stdout", "/proc/self/fd/1"), ("stderr", "/proc/self/fd/2"), ("ptmx", "pts/ptmx")] {
        symlink(to, dev.join(link))?;
    }
    for name in ["pts", "shm", "mqueue"] {
        fs::create_dir(dev.join(name))?;
    }
    // Terminais próprios: os do computador não aparecem aqui dentro.
    mount_new(c"devpts", &dev.join("pts"), libc::MS_NOSUID | libc::MS_NOEXEC, "newinstance,ptmxmode=0666,mode=0620")?;
    let shm = dev.join("shm");
    match shared {
        Some(tree) => {
            const FROM_THE_FILE: libc::c_uint = 4;
            let to = cpath(&shm)?;
            let done = unsafe { libc::syscall(libc::SYS_move_mount, tree.as_raw_fd(), c"".as_ptr(), libc::AT_FDCWD, to.as_ptr(), FROM_THE_FILE) };
            check(done as libc::c_int).doing("dividir a memória com o outro contêiner")?;
        }
        None if spec.extra.ipc_mode.as_deref() == Some("host") => bind(Path::new("/dev/shm"), &shm, false)?,
        None => mount_new(c"tmpfs", &shm, NO_TRICKS, &format!("mode=1777,size={}", spec.extra.shm_size.unwrap_or(64 << 20)))?,
    }
    let _ = mount_new(c"mqueue", &dev.join("mqueue"), NO_TRICKS, "");
    if spec.extra.privileged {
        const OURS: [&str; 5] = ["pts", "shm", "mqueue", "console", "ptmx"];
        for entry in fs::read_dir("/dev")?.flatten().filter(|e| !OURS.iter().any(|n| e.file_name() == *n)) {
            for node in nodes(&entry.path()).unwrap_or_default() {
                if !dev.join(node.strip_prefix("/dev").unwrap_or(&node)).exists() {
                    add_device(root, &node, &node)?;
                }
            }
        }
    }
    for d in &spec.extra.devices {
        let (from, to) = (Path::new(&d.host), Path::new(&d.container));
        for node in nodes(from).doing(format_args!("abrir {}", d.host))? {
            let rest = node.strip_prefix(from).unwrap_or(Path::new(""));
            add_device(root, &node, &if rest.as_os_str().is_empty() { to.to_path_buf() } else { to.join(rest) })?;
        }
    }
    if !spec.program.tty {
        return Ok(None);
    }
    // O terminal principal também atende por /dev/console.
    let pty = Pty::open(&dev).doing("criar o terminal")?;
    let console = dev.join("console");
    File::create(&console)?;
    bind(&dev.join("pts/0"), &console, false)?;
    Ok(Some(pty))
}

/// `/sys` só para leitura, com os limites deste contêiner. Sem root o kernel
/// pode recusar, e quase nenhum programa precisa dele.
fn mount_sys(root: &Path, privileged: bool) -> io::Result<()> {
    let sys = dir_inside(root, Path::new("sys"))?;
    let flags = if privileged { NO_TRICKS } else { NO_TRICKS | libc::MS_RDONLY };
    if mount_new(c"sysfs", &sys, flags, "").is_ok() {
        let _ = mount_new(c"cgroup2", &sys.join("fs/cgroup"), flags, "");
        if !privileged {
            hide(&sys.join("firmware"));
        }
    }
    Ok(())
}

/// Esconde uma pasta com outra vazia, ou um arquivo com o `/dev/null`.
fn hide(path: &Path) {
    if path.is_dir() {
        let _ = mount_new(c"tmpfs", path, NO_TRICKS | libc::MS_RDONLY, "");
    } else if path.exists() {
        let _ = bind(Path::new("/dev/null"), path, false);
    }
}

/// Partes do `/proc` que valem para o computador inteiro: os ajustes do kernel
/// ficam somente leitura (senão nada roda) e a memória do host some.
fn protect_proc() -> io::Result<()> {
    for name in ["sys", "sysrq-trigger", "irq", "bus", "fs"] {
        let path = Path::new("/proc").join(name);
        if path.exists() {
            bind(&path, &path, true)?;
        }
    }
    for name in ["kcore", "keys", "timer_list", "sched_debug", "latency_stats", "acpi", "scsi"] {
        hide(&Path::new("/proc").join(name));
    }
    Ok(())
}

fn change_root(root: &Path) -> io::Result<()> {
    std::env::set_current_dir(root)?;
    // Com a mesma pasta nas duas pontas, a raiz antiga fica por baixo da nova
    // e sai em seguida, sem precisar de uma pasta extra na imagem.
    check(unsafe { libc::syscall(libc::SYS_pivot_root, c".".as_ptr(), c".".as_ptr()) } as libc::c_int).doing("trocar a raiz")?;
    check(unsafe { libc::umount2(c".".as_ptr(), libc::MNT_DETACH) }).doing("soltar a raiz do computador")?;
    std::env::set_current_dir("/")
}

/// Pasta de trabalho, criada se faltar, como o Docker faz.
pub fn work_in(dir: &str) -> io::Result<()> {
    let dir = Path::new(if dir.is_empty() { "/" } else { dir });
    if !dir.exists() {
        fs::create_dir_all(dir).doing(format_args!("criar a pasta {}", dir.display()))?;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o755));
    }
    std::env::set_current_dir(dir).doing(format_args!("entrar em {}", dir.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_never_leave_the_container() {
        let base = std::env::temp_dir().join(format!("rd-paths-{}", std::process::id()));
        let (root, host) = (base.join("root"), base.join("host"));
        fs::create_dir_all(root.join("usr/lib")).unwrap();
        fs::create_dir_all(&host).unwrap();
        let link = |to: &Path, at: &str| symlink(to, root.join(at)).unwrap();
        link(&host, "etc");
        link(Path::new("../../../../.."), "sobe");
        link(Path::new("usr/lib"), "lib");
        link(Path::new("/volta"), "volta");
        link(&host.join("fora"), "arquivo");

        file_inside(&root, Path::new("/etc/resolv.conf")).unwrap();
        file_inside(&root, Path::new("/arquivo")).unwrap();
        assert_eq!(fs::read_dir(&host).unwrap().count(), 0, "nada pode aparecer no host");
        assert_eq!(dir_inside(&root, Path::new("/sobe/../a")).unwrap(), root.join("a"));
        assert_eq!(dir_inside(&root, Path::new("/lib/x")).unwrap(), root.join("usr/lib/x"));
        assert!(dir_inside(&root, Path::new("/volta")).is_err());
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn overlay_paths_with_separators() {
        let o = overlay_options(Path::new("/a:b"), Path::new("/c,d"), Path::new("/e"));
        assert_eq!(o, "lowerdir=/a\\:b,upperdir=/c\\,d,workdir=/e");
    }
}
