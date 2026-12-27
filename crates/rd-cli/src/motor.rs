//! Papéis do motor dentro do Linux mínimo que o aplicativo instala no Windows.
use anyhow::{bail, Result};
use std::io::Read;

/// Esse Linux não tem mais nenhum programa, e o WSL chama `/bin/mount` para
/// ligar os discos do Windows. O `mount` de lá é um link para este executável,
/// que faz só isso: `mount -i -t 9p C:\ /mnt/c -o opções`.
#[cfg(target_os = "linux")]
pub fn as_mount() -> Option<i32> {
    let mut args = std::env::args();
    if !args.next()?.ends_with("/mount") {
        return None;
    }
    let (mut kind, mut options, mut paths) = (String::new(), String::new(), Vec::new());
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-t" => kind = args.next().unwrap_or_default(),
            "-o" => options = args.next().unwrap_or_default(),
            flag if flag.starts_with('-') => {}
            _ => paths.push(arg),
        }
    }
    let [source, target] = paths.as_slice() else {
        eprintln!("mount: uso: mount -t tipo origem destino -o opções");
        return Some(1);
    };
    let (flags, data) = mount_options(&options);
    let c = |s: &str| std::ffi::CString::new(s).unwrap_or_default();
    let (source, target, kind, data) = (c(source), c(target), c(&kind), c(&data));
    let done = unsafe { libc::mount(source.as_ptr(), target.as_ptr(), kind.as_ptr(), flags, data.as_ptr().cast()) };
    if done != 0 {
        eprintln!("mount: {}", std::io::Error::last_os_error());
        return Some(32);
    }
    Some(0)
}

/// Separa o que é opção do kernel do que é do sistema de arquivos.
#[cfg(target_os = "linux")]
fn mount_options(options: &str) -> (libc::c_ulong, String) {
    let mut flags = 0;
    let mut data = Vec::new();
    for option in options.split(',') {
        match option {
            "" | "rw" | "defaults" => {}
            "ro" => flags |= libc::MS_RDONLY,
            "noatime" => flags |= libc::MS_NOATIME,
            "relatime" => flags |= libc::MS_RELATIME,
            "nosuid" => flags |= libc::MS_NOSUID,
            "nodev" => flags |= libc::MS_NODEV,
            "noexec" => flags |= libc::MS_NOEXEC,
            other => data.push(other),
        }
    }
    (flags, data.join(","))
}

/// Atualiza o motor: grava ao lado e troca de uma vez, para uma queda no meio
/// não deixar o motor pela metade. Contêineres rodando seguem com o antigo.
pub fn replace() -> Result<i32> {
    let me = std::env::current_exe()?;
    let new = me.with_extension("novo");
    let mut bytes = Vec::new();
    std::io::stdin().lock().read_to_end(&mut bytes)?;
    if !bytes.starts_with(b"\x7fELF") {
        bail!("o arquivo recebido não é um motor válido");
    }
    std::fs::write(&new, bytes)?;
    std::fs::set_permissions(&new, std::fs::metadata(&me)?.permissions())?;
    std::fs::rename(&new, &me)?;
    Ok(0)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    #[test]
    fn splits_kernel_flags_from_drive_options() {
        let (flags, data) = super::mount_options(r"rw,msize=65536,noatime,aname=drvfs;path=C:\;uid=0");
        assert_eq!(flags, libc::MS_NOATIME);
        assert_eq!(data, r"msize=65536,aname=drvfs;path=C:\;uid=0");
    }
}
