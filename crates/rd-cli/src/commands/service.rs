//! `service`: o motor ligado junto com o Linux, pelo systemd.

use std::path::Path;
use std::process::Command;

use anyhow::{bail, Context, Result};
use rd_core::store::Store;

use crate::args::ServiceCmd;

const UNIT: &str = "/etc/systemd/system/rustdock.service";

fn systemctl(args: &[&str]) -> Result<()> {
    let out = Command::new("systemctl").args(args).output().context("chamar o systemctl")?;
    if !out.status.success() {
        bail!("systemctl {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

fn unit(program: &Path, home: &Path) -> Result<String> {
    // O systemd corta em espaços e troca o que vem depois de % e $.
    let quoted = |p: &Path| -> Result<String> {
        let text = p.to_str().filter(|t| !t.contains(['"', '\\', '\n', '%', '$'])).with_context(|| format!("caminho com letras que o systemd não aceita: {}", p.display()))?;
        Ok(text.to_string())
    };
    Ok(format!(
        "[Unit]\nDescription=Open RustDock\nAfter=network-online.target\nWants=network-online.target\n\n\
         [Service]\nExecStart=\"{}\" serve\nEnvironment=\"RUSTDOCK_HOME={}\"\nRestart=on-failure\n\
         # Os contêineres continuam quando só o serviço para ou é atualizado.\nKillMode=process\n\n\
         [Install]\nWantedBy=multi-user.target\n",
        quoted(program)?,
        quoted(home)?
    ))
}

pub fn run(command: ServiceCmd) -> Result<i32> {
    if !cfg!(target_os = "linux") {
        bail!("isto é para o Linux; no Windows, ligue \"Abrir junto com o Windows\" nos Ajustes do aplicativo");
    }
    if !Path::new("/run/systemd/system").is_dir() {
        bail!("este Linux não usa o systemd; faça `rustdock serve` rodar na inicialização do jeito dele");
    }
    let exists = Path::new(UNIT).exists();
    match command {
        ServiceCmd::Install => {
            let text = unit(&std::env::current_exe()?, Store::open_default()?.root())?;
            std::fs::write(UNIT, text).with_context(|| format!("gravar {UNIT} (precisa de root)"))?;
            systemctl(&["daemon-reload"])?;
            systemctl(&["enable", "rustdock.service"])?;
            systemctl(&["restart", "rustdock.service"])?;
            println!("pronto: o motor liga junto com o computador e religa os contêineres com --restart");
            println!("programas do Docker podem usar DOCKER_HOST=unix:///run/rustdock.sock");
        }
        ServiceCmd::Remove if !exists => println!("o serviço não está instalado"),
        ServiceCmd::Remove => {
            systemctl(&["disable", "--now", "rustdock.service"])?;
            let _ = std::fs::remove_file("/run/rustdock.sock");
            std::fs::remove_file(UNIT).with_context(|| format!("apagar {UNIT}"))?;
            systemctl(&["daemon-reload"])?;
            println!("o motor não liga mais sozinho; os contêineres que estão rodando continuam");
        }
        ServiceCmd::Status => {
            let on = systemctl(&["is-active", "--quiet", "rustdock.service"]).is_ok();
            println!("{}", if !exists { "não instalado" } else if on { "ligado" } else { "instalado, mas parado" });
            return Ok(i32::from(!on));
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_the_unit() {
        let text = unit(Path::new("/opt/meu motor/rustdock"), Path::new("/root/.rustdock")).unwrap();
        assert!(text.contains("ExecStart=\"/opt/meu motor/rustdock\" serve\n") && text.contains("KillMode=process\n"));
        assert!(unit(Path::new("/a\"b"), Path::new("/")).is_err());
    }
}
