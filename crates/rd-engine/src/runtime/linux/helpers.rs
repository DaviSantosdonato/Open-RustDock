//! Peças de baixo nível do runtime Linux (namespaces, mounts, usuários, PTY,
//! sinais e exec). Tudo em libc + std, sem dependências externas.

use std::collections::BTreeMap;
use std::ffi::{CStr, CString, OsStr};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};

// ---------------------------------------------------------------------------
// Pipes e handshakes (userns / rede)
// ---------------------------------------------------------------------------

pub fn pipe_cloexec() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0 as libc::c_int; 2];
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

pub struct Handshake {
    pub child_r: OwnedFd,
    pub child_w: OwnedFd,
    pub parent_r: OwnedFd,
    pub parent_w: OwnedFd,
}

pub fn handshake_pipe() -> io::Result<Handshake> {
    let (child_r, parent_w) = pipe_cloexec()?;
    let (parent_r, child_w) = pipe_cloexec()?;
    Ok(Handshake { child_r, child_w, parent_r, parent_w })
}

pub fn write_byte(fd: RawFd, b: u8) -> io::Result<()> {
    loop {
        let n = unsafe { libc::write(fd, &b as *const u8 as *const libc::c_void, 1) };
        if n == 1 {
            return Ok(());
        }
        if n < 0 {
            let e = io::Error::last_os_error();
            if e.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(e);
        }
        return Err(io::Error::new(io::ErrorKind::WriteZero, "escrita curta no pipe"));
    }
}

pub fn read_byte(fd: RawFd) -> io::Result<u8> {
    let mut b = [0u8; 1];
    loop {
        let n = unsafe { libc::read(fd, b.as_mut_ptr() as *mut libc::c_void, 1) };
        if n == 1 {
            return Ok(b[0]);
        }
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "o processo filho terminou antes de sincronizar"));
        }
        let e = io::Error::last_os_error();
        if e.raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        return Err(e);
    }
}

/// Escreve os mapas de UID/GID do usuário atual num novo user namespace.
pub fn write_id_maps(pid: u32) -> io::Result<()> {
    let euid = unsafe { libc::geteuid() };
    let egid = unsafe { libc::getegid() };
    let base = format!("/proc/{pid}");
    let uid_map = format!("{base}/uid_map");
    let gid_map = format!("{base}/gid_map");
    let setgroups = format!("{base}/setgroups");
    fs::write(&uid_map, format!("0 {euid} 1\n")).map_err(|e| io::Error::new(e.kind(), format!("uid_map: {e}")))?;
    let _ = fs::write(&setgroups, "deny\n");
    fs::write(&gid_map, format!("0 {egid} 1\n")).map_err(|e| io::Error::new(e.kind(), format!("gid_map: {e}")))?;
    Ok(())
}

/// Código do processo filho no handshake do userns (chamado dentro do pre_exec).
unsafe fn child_userns_handshake(hs_r: RawFd, hs_w: RawFd) -> io::Result<()> {
    write_byte(hs_w, b'1')?;
    let b = read_byte(hs_r)?;
    if b != b'G' {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "sincronização inesperada do userns"));
    }
    Ok(())
}

/// Configura o `pre_exec` de um `Command`: `unshare(flags)`, handshake de
/// userns (se pedido) e mantém abertos os descritores que precisam sobreviver
/// ao exec (ex.: pipes de sincronização lidos pelo `__init`).
///
/// # Safety
/// O closure roda entre fork e exec; só chamamos funções async-signal-safe.
pub unsafe fn install_pre_exec(cmd: &mut Command, flags: libc::c_int, userns_hs: Option<(RawFd, RawFd)>, keep_open: Vec<RawFd>) {
    cmd.pre_exec(move || {
        if flags != 0 && libc::unshare(flags) != 0 {
            return Err(io::Error::last_os_error());
        }
        if let Some((r, w)) = userns_hs {
            child_userns_handshake(r, w)?;
        }
        for fd in &keep_open {
            libc::fcntl(*fd, libc::F_SETFD, 0);
        }
        Ok(())
    });
}

/// Flags de namespaces do Linux. `None` nos que não devem ser criados.
#[derive(Clone, Copy)]
pub struct NsFlags {
    pub mount: bool,
    pub uts: bool,
    pub ipc: bool,
    pub pid: bool,
    pub net: bool,
    pub user: bool,
}

impl NsFlags {
    pub fn bits(&self) -> libc::c_int {
        let mut f = 0;
        if self.mount {
            f |= libc::CLONE_NEWNS;
        }
        if self.uts {
            f |= libc::CLONE_NEWUTS;
        }
        if self.ipc {
            f |= libc::CLONE_NEWIPC;
        }
        if self.pid {
            f |= libc::CLONE_NEWPID;
        }
        if self.net {
            f |= libc::CLONE_NEWNET;
        }
        if self.user {
            f |= libc::CLONE_NEWUSER;
        }
        f
    }
}

// ---------------------------------------------------------------------------
// Standard streams a partir de fds
// ---------------------------------------------------------------------------

pub fn dup_cloexec(fd: RawFd) -> io::Result<OwnedFd> {
    let n = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(n) })
}

pub fn stdio_from_fd(fd: RawFd) -> io::Result<Stdio> {
    Ok(Stdio::from(dup_cloexec(fd)?))
}

// ---------------------------------------------------------------------------
// PTY
// ---------------------------------------------------------------------------

/// Abre um par pty (master, slave) novo. Sem libutil: só ioctl no /dev/ptmx.
pub fn open_pty() -> io::Result<(File, File)> {
    let m = unsafe { libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC) };
    if m < 0 {
        return Err(io::Error::last_os_error());
    }
    let master = unsafe { File::from_raw_fd(m) };
    if unsafe { libc::grantpt(master.as_raw_fd()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { libc::unlockpt(master.as_raw_fd()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let mut n: libc::c_uint = 0;
    if unsafe { libc::ioctl(master.as_raw_fd(), libc::TIOCGPTN as _, &mut n) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let slave = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOCTTY)
        .open(format!("/dev/pts/{n}"))?;
    Ok((master, slave))
}

/// Copia o tamanho do terminal de `from` para o pty `master` (best-effort).
pub fn copy_winsize(from: RawFd, master_fd: RawFd) {
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    if unsafe { libc::ioctl(from, libc::TIOCGWINSZ as _, &mut ws) } == 0 && ws.ws_row > 0 && ws.ws_col > 0 {
        unsafe {
            libc::ioctl(master_fd, libc::TIOCSWINSZ as _, &ws);
        }
    }
}

/// Deixa o terminal `fd` em modo bruto (sem eco/canonical) e restaura ao sair.
pub struct RawMode {
    fd: RawFd,
    orig: Option<libc::termios>,
}

impl RawMode {
    pub fn enable(fd: RawFd) -> Self {
        unsafe {
            if libc::isatty(fd) != 1 {
                return RawMode { fd, orig: None };
            }
            let mut t: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(fd, &mut t) != 0 {
                return RawMode { fd, orig: None };
            }
            let orig = t;
            libc::cfmakeraw(&mut t);
            libc::tcsetattr(fd, libc::TCSANOW, &t);
            RawMode { fd, orig: Some(orig) }
        }
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        if let Some(t) = &self.orig {
            unsafe {
                libc::tcsetattr(self.fd, libc::TCSANOW, t);
            }
        }
    }
}

pub fn is_tty(fd: RawFd) -> bool {
    unsafe { libc::isatty(fd) == 1 }
}

// ---------------------------------------------------------------------------
// Sinais
// ---------------------------------------------------------------------------

static PENDING_SIGNAL: AtomicI32 = AtomicI32::new(0);

extern "C" fn on_forward_signal(sig: libc::c_int) {
    PENDING_SIGNAL.store(sig, Ordering::SeqCst);
}

/// Instala handlers que só anotam o sinal; o laço principal reenvia ao filho.
pub fn install_forward_handlers() {
    for sig in [
        libc::SIGHUP,
        libc::SIGINT,
        libc::SIGQUIT,
        libc::SIGTERM,
        libc::SIGUSR1,
        libc::SIGUSR2,
        libc::SIGWINCH,
    ] {
        unsafe {
            let mut act: libc::sigaction = std::mem::zeroed();
            act.sa_sigaction = on_forward_signal as usize;
            act.sa_flags = 0;
            libc::sigemptyset(&mut act.sa_mask);
            libc::sigaction(sig, &act, std::ptr::null_mut());
        }
    }
}

pub fn take_pending_signal() -> Option<i32> {
    let s = PENDING_SIGNAL.swap(0, Ordering::SeqCst);
    if s != 0 {
        Some(s)
    } else {
        None
    }
}

pub fn reset_signal_handlers() {
    for sig in [libc::SIGHUP, libc::SIGINT, libc::SIGQUIT, libc::SIGTERM, libc::SIGUSR1, libc::SIGUSR2, libc::SIGWINCH] {
        unsafe {
            libc::signal(sig, libc::SIG_DFL);
        }
    }
}

pub fn status_to_code(status: ExitStatus) -> i32 {
    if let Some(c) = status.code() {
        return c;
    }
    if let Some(s) = status.signal() {
        return 128 + s;
    }
    1
}

/// Converte o status "cru" do waitpid em código de saída estilo shell.
pub fn raw_status_to_code(status: libc::c_int) -> i32 {
    if libc::WIFEXITED(status) {
        libc::WEXITSTATUS(status)
    } else if libc::WIFSIGNALED(status) {
        128 + libc::WTERMSIG(status)
    } else {
        1
    }
}

/// Espera um filho tratando EINTR, reenviando sinais pendentes para ele.
/// Enquanto espera, também colhe (reap) netos órfãos quando `reap_orphans`.
pub fn wait_with_signals(pid: libc::pid_t, reap_orphans: bool) -> i32 {
    loop {
        let mut status: libc::c_int = 0;
        let r = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
        if r == pid {
            return raw_status_to_code(status);
        }
        if r < 0 {
            let e = io::Error::last_os_error();
            if e.raw_os_error() != Some(libc::EINTR) {
                return 1;
            }
        }
        if reap_orphans {
            loop {
                let mut st: libc::c_int = 0;
                let rr = unsafe { libc::waitpid(-1, &mut st, libc::WNOHANG) };
                if rr == pid {
                    return raw_status_to_code(st);
                }
                if rr <= 0 {
                    break;
                }
            }
        }
        if let Some(sig) = take_pending_signal() {
            // NÃO encaminha SIGWINCH como sinal (terminal); só avisa o filho em tty.
            if sig != libc::SIGWINCH {
                unsafe {
                    libc::kill(pid, sig);
                }
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(8));
    }
}

// ---------------------------------------------------------------------------
// Montagens e rootfs
// ---------------------------------------------------------------------------

pub fn cpath(s: &OsStr) -> io::Result<CString> {
    CString::new(s.as_bytes()).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "caminho contém byte NUL"))
}

pub fn cstr(s: &str) -> CString {
    CString::new(s).unwrap_or_else(|_| CString::new("").unwrap())
}

fn last_os(what: &str) -> io::Error {
    let e = io::Error::last_os_error();
    io::Error::new(e.kind(), format!("{what}: {e}"))
}

/// Torna a árvore de montagens privada (mudanças não vazam para o host).
pub fn make_mounts_private() -> io::Result<()> {
    let root = cstr("/");
    let r = unsafe { libc::mount(std::ptr::null(), root.as_ptr(), std::ptr::null(), libc::MS_REC | libc::MS_PRIVATE, std::ptr::null()) };
    if r != 0 {
        return Err(last_os("mount --make-rprivate /"));
    }
    Ok(())
}

pub fn set_hostname(name: &str) -> io::Result<()> {
    let c = cstr(name);
    if unsafe { libc::sethostname(c.as_ptr(), name.len()) } != 0 {
        return Err(last_os("sethostname"));
    }
    Ok(())
}

/// Bind mount de `src` em `dst` (arquivo ou pasta). `ro` remonta somente leitura.
pub fn bind_mount(src: &Path, dst: &Path, ro: bool) -> io::Result<()> {
    let s = cpath(src.as_os_str())?;
    let d = cpath(dst.as_os_str())?;
    let r = unsafe { libc::mount(s.as_ptr(), d.as_ptr(), std::ptr::null(), libc::MS_BIND | libc::MS_REC, std::ptr::null()) };
    if r != 0 {
        return Err(io::Error::new(
            io::Error::last_os_error().kind(),
            format!("não deu para montar {} em {}: {}", src.display(), dst.display(), io::Error::last_os_error()),
        ));
    }
    if ro {
        let r = unsafe {
            libc::mount(
                std::ptr::null(),
                d.as_ptr(),
                std::ptr::null(),
                libc::MS_BIND | libc::MS_REMOUNT | libc::MS_RDONLY,
                std::ptr::null(),
            )
        };
        if r != 0 {
            return Err(last_os("remontar somente leitura"));
        }
    }
    Ok(())
}

/// Pasta `rel` do contêiner vista do host, criada se faltar. Segue os links
/// como o contêiner seguiria: `/` e `..` param na raiz dele. Sem isso, uma
/// imagem com `/etc -> /etc` faria o motor escrever no `/etc` do host.
pub fn ensure_dir_in_root(rootfs: &Path, rel: &str) -> io::Result<PathBuf> {
    let parts = |path: &Path| -> Vec<std::ffi::OsString> {
        path.components()
            .rev()
            .filter(|c| !matches!(c, std::path::Component::CurDir))
            .map(|c| c.as_os_str().to_os_string())
            .collect()
    };
    let mut pending = parts(Path::new(rel));
    let mut inside: Vec<std::ffi::OsString> = Vec::new();
    let mut links = 0;
    while let Some(part) = pending.pop() {
        if part == "/" {
            inside.clear();
            continue;
        }
        if part == ".." {
            inside.pop();
            continue;
        }
        let here = inside.iter().fold(rootfs.to_path_buf(), |p, c| p.join(c)).join(&part);
        match fs::symlink_metadata(&here) {
            Ok(meta) if meta.file_type().is_symlink() => {
                links += 1;
                if links > 40 {
                    return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("links demais em {rel}")));
                }
                pending.extend(parts(&fs::read_link(&here)?));
                continue;
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => fs::create_dir(&here)?,
            Err(e) => return Err(e),
        }
        inside.push(part);
    }
    Ok(inside.iter().fold(rootfs.to_path_buf(), |p, c| p.join(c)))
}

/// Garante um arquivo "vazio" no rootfs para servir de alvo de bind mount.
/// Remove symlink/dir que esteja no caminho (ex.: `/etc/resolv.conf` linkado).
pub fn ensure_file_target(rootfs: &Path, rel: &str) -> io::Result<PathBuf> {
    let rel = Path::new(rel);
    let name = rel.file_name().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("destino inválido: {}", rel.display())))?;
    let parent = rel.parent().unwrap_or(Path::new("/")).to_string_lossy();
    let p = ensure_dir_in_root(rootfs, &parent)?.join(name);
    if let Ok(meta) = fs::symlink_metadata(&p) {
        if meta.file_type().is_symlink() {
            fs::remove_file(&p)?;
        } else if meta.is_dir() {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("{} é uma pasta; não dá para montar arquivo por cima", p.display())));
        }
    }
    if !p.exists() {
        File::create(&p)?;
    }
    Ok(p)
}

pub fn write_sys_file(rootfs: &Path, rel: &str, content: &str) -> io::Result<()> {
    let target = ensure_file_target(rootfs, rel)?;
    let tmp = target.with_file_name(format!(
        ".{}.rdtmp",
        target.file_name().and_then(|n| n.to_str()).unwrap_or("f")
    ));
    fs::write(&tmp, content)?;
    let _ = fs::set_permissions(&tmp, std::os::unix::fs::PermissionsExt::from_mode(0o644));
    fs::rename(&tmp, &target)?;
    Ok(())
}

/// Monta `/dev` mínimo (null, zero, full, random, urandom, tty, ptmx) por bind.
pub fn bind_minimal_dev(rootfs: &Path) -> io::Result<()> {
    ensure_dir_in_root(rootfs, "/dev")?;
    for name in ["null", "zero", "full", "random", "urandom", "tty", "ptmx"] {
        let host = PathBuf::from("/dev").join(name);
        if !host.exists() {
            continue;
        }
        let target = ensure_file_target(rootfs, &format!("/dev/{name}"))?;
        bind_mount(&host, &target, false).map_err(|e| io::Error::new(e.kind(), format!("/dev/{name}: {e}")))?;
    }
    Ok(())
}

/// Pivota a raiz do processo para `rootfs` (que precisa ser um ponto de montagem).
/// A raiz antiga é desmontada e removida.
pub fn pivot_into(rootfs: &Path) -> io::Result<()> {
    std::env::set_current_dir(rootfs).map_err(|e| io::Error::new(e.kind(), format!("chdir {}: {e}", rootfs.display())))?;
    let dot = cstr(".");
    let r = unsafe { libc::mount(dot.as_ptr(), dot.as_ptr(), std::ptr::null(), libc::MS_BIND | libc::MS_REC, std::ptr::null()) };
    if r != 0 {
        return Err(last_os("transformar rootfs em ponto de montagem"));
    }
    // O diretório atual ainda aponta para a pasta por baixo da montagem nova;
    // sem entrar de novo pelo caminho, o pivot_root responde EBUSY.
    std::env::set_current_dir(rootfs).map_err(|e| io::Error::new(e.kind(), format!("chdir {}: {e}", rootfs.display())))?;
    let old = cstr(".rd-oldroot");
    let _ = fs::remove_dir_all(".rd-oldroot");
    fs::create_dir(".rd-oldroot")?;
    let rc = unsafe { libc::syscall(libc::SYS_pivot_root, dot.as_ptr(), old.as_ptr()) };
    if rc != 0 {
        return Err(last_os("pivot_root"));
    }
    std::env::set_current_dir("/").map_err(|e| io::Error::new(e.kind(), format!("chdir /: {e}")))?;
    let old_abs = cstr("/.rd-oldroot");
    unsafe {
        libc::umount2(old_abs.as_ptr(), libc::MNT_DETACH);
    }
    let _ = fs::remove_dir("/.rd-oldroot");
    Ok(())
}

/// Troca o `/proc` pelo do PID namespace atual. Só o filho do fork está no
/// namespace novo; o `/proc` montado pelo pai mostra os processos do host.
pub fn remount_proc() -> io::Result<()> {
    let tgt = cstr("/proc");
    let fst = cstr("proc");
    unsafe {
        libc::umount2(tgt.as_ptr(), libc::MNT_DETACH);
    }
    let flags = libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC;
    if unsafe { libc::mount(fst.as_ptr(), tgt.as_ptr(), fst.as_ptr(), flags, std::ptr::null()) } != 0 {
        return Err(last_os("montar /proc do contêiner"));
    }
    protect_proc()
}

/// Partes do `/proc` que valem para o computador inteiro: ajustes do kernel
/// ficam somente leitura e a memória do host some.
fn protect_proc() -> io::Result<()> {
    for path in ["/proc/sys", "/proc/sysrq-trigger", "/proc/irq", "/proc/bus", "/proc/fs"] {
        if Path::new(path).exists() {
            bind_mount(Path::new(path), Path::new(path), true)?;
        }
    }
    for path in ["/proc/kcore", "/proc/keys", "/proc/timer_list", "/proc/sched_debug"] {
        if Path::new(path).exists() {
            bind_mount(Path::new("/dev/null"), Path::new(path), false)?;
        }
    }
    Ok(())
}

/// Monta `/proc`, `/dev/pts` e `/dev/shm` já dentro da nova raiz.
pub fn mount_pseudo_fs(with_devpts: bool) -> io::Result<()> {
    let _ = fs::create_dir_all("/proc");
    let src = cstr("proc");
    let tgt = cstr("/proc");
    let fst = cstr("proc");
    let r = unsafe {
        libc::mount(
            src.as_ptr(),
            tgt.as_ptr(),
            fst.as_ptr(),
            libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC,
            std::ptr::null(),
        )
    };
    if r != 0 {
        return Err(last_os("montar /proc (o kernel permite PROC em user namespace só com PID namespace novo)"));
    }
    if with_devpts {
        let _ = fs::create_dir_all("/dev/pts");
        let s = cstr("devpts");
        let t = cstr("/dev/pts");
        let f = cstr("devpts");
        // sem newinstance: compartilha a instância de devpts do host, então os
        // ptys abertos pelo supervisor aparecem em /dev/pts/N também aqui.
        let r = unsafe { libc::mount(s.as_ptr(), t.as_ptr(), f.as_ptr(), libc::MS_NOSUID | libc::MS_NOEXEC, std::ptr::null()) };
        let _ = r;
        let _ = fs::create_dir_all("/dev/shm");
        let s = cstr("tmpfs");
        let t = cstr("/dev/shm");
        let f = cstr("tmpfs");
        let opts = cstr("mode=1777");
        let r = unsafe {
            libc::mount(
                s.as_ptr(),
                t.as_ptr(),
                f.as_ptr(),
                libc::MS_NOSUID | libc::MS_NODEV,
                opts.as_ptr() as *const libc::c_void,
            )
        };
        if r != 0 {
            return Err(last_os("montar tmpfs em /dev/shm"));
        }
    }
    Ok(())
}

/// Monta `/sys` do host como somente leitura no rootfs (best-effort).
pub fn bind_sys_readonly(rootfs: &Path) {
    if !Path::new("/sys").is_dir() {
        return;
    }
    let Ok(target) = ensure_dir_in_root(rootfs, "/sys") else { return };
    let _ = bind_mount(Path::new("/sys"), &target, true);
}

// ---------------------------------------------------------------------------
// Usuários e grupos
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct ResolvedUser {
    pub uid: u32,
    pub gid: u32,
    pub groups: Vec<u32>,
    pub name: Option<String>,
    pub home: Option<String>,
    pub shell: Option<String>,
}

struct PasswdEntry {
    name: String,
    uid: u32,
    gid: u32,
    home: String,
    shell: String,
}

fn read_passwd() -> Vec<PasswdEntry> {
    let mut out = Vec::new();
    if let Ok(text) = fs::read_to_string("/etc/passwd") {
        for line in text.lines() {
            let f: Vec<&str> = line.split(':').collect();
            if f.len() < 7 {
                continue;
            }
            if let (Ok(uid), Ok(gid)) = (f[2].parse::<u32>(), f[3].parse::<u32>()) {
                out.push(PasswdEntry { name: f[0].to_string(), uid, gid, home: f[5].to_string(), shell: f[6].to_string() });
            }
        }
    }
    out
}

fn read_groups() -> Vec<(String, u32, Vec<String>)> {
    let mut out = Vec::new();
    if let Ok(text) = fs::read_to_string("/etc/group") {
        for line in text.lines() {
            let f: Vec<&str> = line.split(':').collect();
            if f.len() < 4 {
                continue;
            }
            if let Ok(gid) = f[2].parse::<u32>() {
                let members: Vec<String> = f[3].split(',').filter(|m| !m.is_empty()).map(|m| m.to_string()).collect();
                out.push((f[0].to_string(), gid, members));
            }
        }
    }
    out
}

fn parse_id_number(s: &str) -> Option<u32> {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()) {
        s.parse().ok()
    } else {
        None
    }
}

/// Resolve `user[:group]` (nomes ou números) usando o `/etc/passwd` e
/// `/etc/group` do rootfs atual (chamar depois do chroot/pivot ou apontando
/// para os arquivos do rootfs).
pub fn resolve_user(spec: &str) -> io::Result<ResolvedUser> {
    let spec = spec.trim();
    if spec.is_empty() {
        return Ok(ResolvedUser { uid: 0, gid: 0, groups: vec![], name: Some("root".into()), home: Some("/root".into()), shell: None });
    }
    let (user_part, group_part) = match spec.split_once(':') {
        Some((u, g)) => (u, Some(g)),
        None => (spec, None),
    };
    let passwd = read_passwd();
    let groups_db = read_groups();

    let (uid, default_gid, name, home, shell) = if let Some(n) = parse_id_number(user_part) {
        match passwd.iter().find(|p| p.uid == n) {
            Some(p) => (p.uid, p.gid, Some(p.name.clone()), Some(p.home.clone()), Some(p.shell.clone())),
            None => (n, if n == 0 { 0 } else { n }, None, None, None),
        }
    } else {
        let p = passwd
            .iter()
            .find(|p| p.name == user_part)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("usuário '{user_part}' não existe no /etc/passwd da imagem")))?;
        (p.uid, p.gid, Some(p.name.clone()), Some(p.home.clone()), Some(p.shell.clone()))
    };

    let gid = match group_part {
        None => default_gid,
        Some(g) if g.trim().is_empty() => default_gid,
        Some(g) => {
            let g = g.trim();
            if let Some(n) = parse_id_number(g) {
                n
            } else {
                groups_db
                    .iter()
                    .find(|(gn, _, _)| gn == g)
                    .map(|(_, id, _)| *id)
                    .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("grupo '{g}' não existe no /etc/group da imagem")))?
            }
        }
    };

    let mut extra: Vec<u32> = Vec::new();
    if let Some(n) = &name {
        for (_, g, members) in &groups_db {
            if members.iter().any(|m| m == n) && !extra.contains(g) {
                extra.push(*g);
            }
        }
    }
    let mut all = vec![gid];
    for g in extra {
        if !all.contains(&g) {
            all.push(g);
        }
    }
    Ok(ResolvedUser { uid, gid, groups: all, name, home, shell })
}

/// Poderes de root que um contêiner mantém (os números são os do kernel):
/// CHOWN, DAC_OVERRIDE, FOWNER, FSETID, KILL, SETGID, SETUID, SETPCAP,
/// NET_BIND_SERVICE, NET_RAW, SYS_CHROOT, AUDIT_WRITE e SETFCAP. É a lista do
/// Docker sem MKNOD: não há filtro de dispositivos, e com ele daria para criar
/// um nó do disco do host e ler tudo.
const KEPT_CAPABILITIES: [libc::c_ulong; 13] = [0, 1, 3, 4, 5, 6, 7, 8, 10, 13, 18, 29, 31];

/// Tira os outros poderes de vez: depois do exec, nem o root do contêiner
/// consegue montar discos, carregar módulos ou mexer na rede do host.
fn drop_capabilities() -> io::Result<()> {
    for cap in 0..64 {
        if KEPT_CAPABILITIES.contains(&cap) {
            continue;
        }
        if unsafe { libc::prctl(libc::PR_CAPBSET_DROP, cap, 0, 0, 0) } != 0 {
            let e = io::Error::last_os_error();
            // Passou do último poder que este kernel conhece.
            if e.raw_os_error() == Some(libc::EINVAL) {
                break;
            }
            return Err(e);
        }
    }
    Ok(())
}

/// Aplica uid/gid (e grupos extras) ao processo atual. Precisa ser root.
pub fn apply_user(user: &ResolvedUser) -> io::Result<()> {
    drop_capabilities()?;
    let gs: Vec<libc::gid_t> = user.groups.iter().map(|g| *g as libc::gid_t).collect();
    if unsafe { libc::setgroups(gs.len(), gs.as_ptr()) } != 0 {
        return Err(last_os("setgroups"));
    }
    if unsafe { libc::setgid(user.gid as libc::gid_t) } != 0 {
        return Err(last_os(&format!("setgid {}", user.gid)));
    }
    if unsafe { libc::setuid(user.uid as libc::uid_t) } != 0 {
        return Err(last_os(&format!("setuid {}", user.uid)));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// exec
// ---------------------------------------------------------------------------

/// Procura `prog` no PATH (ou usa direto se tiver `/`) e faz `execve`.
/// Só retorna em caso de erro (devolve o erro).
pub fn exec_search(argv: &[String], env: &BTreeMap<String, String>) -> io::Error {
    if argv.is_empty() {
        return io::Error::new(io::ErrorKind::InvalidInput, "comando vazio");
    }
    let prog = &argv[0];
    let candidate: PathBuf = if prog.contains('/') {
        PathBuf::from(prog)
    } else {
        let path = env.get("PATH").cloned().unwrap_or_else(|| "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".to_string());
        let mut found: Option<PathBuf> = None;
        for dir in path.split(':') {
            let d = if dir.is_empty() { "/" } else { dir };
            let c = Path::new(d).join(prog);
            if let Ok(meta) = fs::metadata(&c) {
                if meta.is_file() && (meta.mode() & 0o111) != 0 {
                    found = Some(c);
                    break;
                }
            }
        }
        match found {
            Some(p) => p,
            None => {
                return io::Error::new(io::ErrorKind::NotFound, format!("comando não encontrado no PATH: {prog} (a imagem tem o interpretador certo?)"));
            }
        }
    };
    let c_prog = match CString::new(candidate.as_os_str().as_bytes()) {
        Ok(c) => c,
        Err(_) => return io::Error::new(io::ErrorKind::InvalidInput, "caminho do comando contém NUL"),
    };
    let mut c_args: Vec<CString> = Vec::new();
    for a in argv {
        match CString::new(a.as_bytes()) {
            Ok(c) => c_args.push(c),
            Err(_) => return io::Error::new(io::ErrorKind::InvalidInput, "argumento contém byte NUL"),
        }
    }
    let mut c_env: Vec<CString> = Vec::new();
    for (k, v) in env {
        match CString::new(format!("{k}={v}")) {
            Ok(c) => c_env.push(c),
            Err(_) => return io::Error::new(io::ErrorKind::InvalidInput, "variável de ambiente contém byte NUL"),
        }
    }
    let mut arg_ptrs: Vec<*const libc::c_char> = c_args.iter().map(|c| c.as_ptr()).collect();
    arg_ptrs.push(std::ptr::null());
    let mut env_ptrs: Vec<*const libc::c_char> = c_env.iter().map(|c| c.as_ptr()).collect();
    env_ptrs.push(std::ptr::null());
    unsafe {
        libc::execve(c_prog.as_ptr(), arg_ptrs.as_ptr(), env_ptrs.as_ptr());
    }
    io::Error::last_os_error()
}

/// Executa (substitui o processo atual) ou morre com 126/127 explicando o erro.
pub fn exec_or_die(argv: &[String], env: &BTreeMap<String, String>, prefix: &str) -> ! {
    let prog = argv.first().cloned().unwrap_or_default();
    let err = exec_search(argv, env);
    let code = match err.raw_os_error() {
        Some(libc::ENOENT) => 127,
        Some(libc::EACCES) => 126,
        _ => 126,
    };
    let _ = writeln!(io::stderr(), "{prefix}{prog}: {err}");
    unsafe { libc::_exit(code) };
}

/// Faz fork + exec do comando, já com stdin/stdout/stderr do processo atual.
/// O pai recebe o pid; o filho só retorna se o exec falhar (aí sai com 126/127).
pub fn fork_exec(argv: &[String], env: &BTreeMap<String, String>, prefix: &str) -> io::Result<libc::pid_t> {
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        return Err(last_os("fork"));
    }
    if pid == 0 {
        exec_or_die(argv, env, prefix);
    }
    Ok(pid)
}

/// Fecha todos os fds >= 3 que não estejam em `keep` (usado nos filhos antes do exec).
pub fn close_extra_fds(keep: &[RawFd]) {
    if let Ok(rd) = fs::read_dir("/proc/self/fd") {
        let mut fds: Vec<RawFd> = rd.flatten().filter_map(|e| e.file_name().to_str().and_then(|s| s.parse().ok())).collect();
        fds.retain(|f| *f >= 3 && !keep.contains(f));
        for f in fds {
            unsafe {
                libc::close(f);
            }
        }
    }
}

/// Descobre o nome real do peer: não usado; mantém `CStr` importado para utils.
#[allow(dead_code)]
pub fn cstr_to_string(c: &CStr) -> String {
    c.to_string_lossy().to_string()
}

#[allow(dead_code)]
pub fn child_stdout_null(cmd: &mut Command) {
    cmd.stdout(Stdio::null()).stderr(Stdio::null());
}

#[allow(dead_code)]
pub fn _unused(_: Child) {}

#[cfg(test)]
mod rootfs_paths {
    use super::*;

    #[test]
    fn links_never_leave_the_rootfs() {
        let base = std::env::temp_dir().join(format!("rd-paths-{}", std::process::id()));
        let (root, host) = (base.join("root"), base.join("host"));
        fs::create_dir_all(root.join("usr/lib")).unwrap();
        fs::create_dir_all(&host).unwrap();
        let link = |to: &Path, at: &str| std::os::unix::fs::symlink(to, root.join(at)).unwrap();
        link(&host, "etc");
        link(Path::new("../../../../.."), "sobe");
        link(Path::new("usr/lib"), "lib");
        link(Path::new("/volta"), "volta");

        write_sys_file(&root, "/etc/resolv.conf", "x").unwrap();
        assert_eq!(fs::read_dir(&host).unwrap().count(), 0);
        assert_eq!(ensure_dir_in_root(&root, "/sobe/../a").unwrap(), root.join("a"));
        assert_eq!(ensure_dir_in_root(&root, "/lib/x").unwrap(), root.join("usr/lib/x"));
        assert!(ensure_dir_in_root(&root, "/volta").is_err());
        fs::remove_dir_all(&base).unwrap();
    }
}
