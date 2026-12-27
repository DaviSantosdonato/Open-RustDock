//! Protocolo JSON local usado pelo aplicativo desktop. Não abre portas de rede.
use anyhow::{anyhow, bail, Result};
use clap::Parser;
use rd_core::registry::ProgressEvent;
use rd_engine::{state_view, Engine, PullPolicy};
use serde::Deserialize;
use serde_json::{json, Value};
use std::io::{BufRead, Read, Write};
use std::time::{Duration, Instant};

const VERSION: u32 = 1;
const MAX_REQUEST: u64 = 64 * 1024;

#[derive(Debug, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Snapshot {},
    /// Manda o estado agora e a cada mudança, até o aplicativo fechar a entrada.
    Watch {},
    Pull {
        image: String,
    },
    Run {
        image: String,
        #[serde(default)]
        name: String,
        /// Como no terminal: `8080:80`, `CHAVE=valor`, `origem:destino`.
        #[serde(default)]
        ports: Vec<String>,
        #[serde(default)]
        env: Vec<String>,
        #[serde(default)]
        volumes: Vec<String>,
        #[serde(default)]
        network: String,
        #[serde(default)]
        always_on: bool,
        #[serde(default)]
        command: String,
    },
    Start {
        id: String,
    },
    Stop {
        id: String,
    },
    Restart {
        id: String,
    },
    Remove {
        id: String,
    },
    Logs {
        id: String,
    },
    Inspect {
        id: String,
    },
    RemoveImage {
        image: String,
    },
    CreateVolume {
        name: String,
    },
    RemoveVolume {
        name: String,
    },
    CreateNetwork {
        name: String,
    },
    RemoveNetwork {
        name: String,
    },
}

fn required(value: &str, field: &str) -> Result<()> {
    if value.trim().is_empty() {
        bail!("{field} vazio");
    }
    Ok(())
}

fn line(value: &Value) -> std::io::Result<()> {
    let mut out = std::io::stdout().lock();
    serde_json::to_writer(&mut out, value)?;
    writeln!(out)?;
    out.flush()
}

/// Avisa o andamento do download, sem inundar o aplicativo de mensagens.
#[derive(Default)]
struct Progress {
    last: Option<Instant>,
}

impl Progress {
    fn sink(mut self) -> impl FnMut(ProgressEvent) {
        move |event| {
            let (text, done) = match event {
                ProgressEvent::Resolving { .. } => ("Procurando a imagem".to_string(), 0.0),
                ProgressEvent::Downloading { done, total } => {
                    let recent = self.last.is_some_and(|t| t.elapsed() < Duration::from_millis(120));
                    if recent && done < total {
                        return;
                    }
                    let mb = |n: u64| n.div_ceil(1_000_000);
                    (format!("Baixando {} de {} MB", mb(done), mb(total)), done as f64 / total.max(1) as f64)
                }
                ProgressEvent::Extracting { .. } => ("Preparando os arquivos".to_string(), 1.0),
                _ => return,
            };
            self.last = Some(Instant::now());
            let _ = line(&json!({"version": VERSION, "progress": {"text": text, "done": done}}));
        }
    }
}

fn snapshot(engine: &Engine) -> Result<Value> {
    let err = |e: rd_core::Error| anyhow!(e.to_string());
    let containers = engine.list_containers(true).map_err(err)?;
    Ok(json!({
        "info": engine.info().map_err(err)?,
        "runtime_supported": rd_engine::runtime::is_supported(),
        "containers": containers.iter().map(state_view).collect::<Vec<_>>(),
        "images": engine.list_images().map_err(err)?,
        "volumes": engine.list_volumes().map_err(err)?,
        "networks": engine.list_networks().map_err(err)?,
    }))
}

fn watch(engine: &Engine) -> Result<Value> {
    std::thread::spawn(|| {
        let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
        std::process::exit(0);
    });
    let mut last = Value::Null;
    loop {
        let start = Instant::now();
        // Um arquivo pode estar no meio de uma troca: a próxima volta pega.
        if let Ok(now) = snapshot(engine) {
            if now != last {
                line(&json!({"version": VERSION, "ok": true, "data": now}))?;
                last = now;
            }
        }
        // Medir volumes grandes custa: descansa sempre bem mais do que trabalha.
        std::thread::sleep((start.elapsed() * 20).max(Duration::from_secs(1)));
    }
}

fn execute(request: Request) -> Result<Value> {
    let engine = Engine::open().map_err(|e| anyhow!(e.to_string()))?;
    let err = |e: rd_core::Error| anyhow!(e.to_string());
    Ok(match request {
        Request::Snapshot {} => snapshot(&engine)?,
        Request::Watch {} => return watch(&engine),
        Request::Pull { image } => {
            required(&image, "imagem")?;
            engine.pull(&image, None, &mut Progress::default().sink()).map_err(err)?;
            json!({"message": format!("Imagem {image} baixada")})
        }
        Request::Run { image, name, ports, env, volumes, network, always_on, command } => {
            rd_engine::runtime::ensure_supported().map_err(err)?;
            required(&image, "imagem")?;
            // Valida tudo pelo mesmo caminho do terminal antes de baixar.
            let mut args = vec!["rustdock".to_string(), "create".into(), "--pull=missing".into()];
            for (flag, value) in [("name", &name), ("network", &network)] {
                if !value.trim().is_empty() {
                    args.push(format!("--{flag}={}", value.trim()));
                }
            }
            for (flag, values) in [("publish", &ports), ("env", &env), ("volume", &volumes)] {
                args.extend(values.iter().filter(|v| !v.trim().is_empty()).map(|v| format!("--{flag}={}", v.trim())));
            }
            if always_on {
                args.push("--restart=always".into());
            }
            args.push("--".into());
            args.push(image.trim().to_string());
            args.extend(crate::parse::split_words(&command).map_err(|e| anyhow!(e))?);
            let cli = crate::args::Cli::try_parse_from(args).map_err(|e| anyhow!(e.to_string()))?;
            let crate::args::Cmd::Create(create) = cli.command else { bail!("pedido inválido") };
            if !name.trim().is_empty() && engine.get_container(name.trim()).is_ok() {
                bail!("já existe um contêiner chamado {}", name.trim());
            }
            engine
                .ensure_image(image.trim(), None, PullPolicy::Missing, Some(&mut Progress::default().sink()))
                .map_err(err)?;
            let opts = crate::commands::prepare_create(&engine, &create.common)?;
            let id = engine.create_container(opts).map_err(err)?.config.id;
            if let Err(e) = engine.start_container(&id) {
                // Quem clicou em criar não quer um contêiner quebrado na lista.
                let _ = engine.remove_container(&id, true, false);
                bail!("o contêiner não iniciou: {e}");
            }
            json!({"message": "Contêiner iniciado", "id": id})
        }
        Request::Start { id } => {
            required(&id, "contêiner")?;
            engine.start_container(&id).map_err(err)?;
            json!({"message": "Contêiner iniciado"})
        }
        Request::Stop { id } => {
            required(&id, "contêiner")?;
            engine.stop_container(&id, None).map_err(err)?;
            json!({"message": "Contêiner parado"})
        }
        Request::Restart { id } => {
            required(&id, "contêiner")?;
            engine.restart_container(&id, None).map_err(err)?;
            json!({"message": "Contêiner reiniciado"})
        }
        Request::Remove { id } => {
            required(&id, "contêiner")?;
            engine.remove_container(&id, true, false).map_err(err)?;
            json!({"message": "Contêiner removido"})
        }
        Request::Logs { id } => {
            required(&id, "contêiner")?;
            let mut lines = Vec::new();
            engine
                .container_logs(&id, Some(300), false, &mut |line| {
                    lines.push(line.to_string())
                })
                .map_err(err)?;
            json!({"text": lines.join("\n")})
        }
        Request::Inspect { id } => {
            required(&id, "contêiner")?;
            json!(engine.get_container(&id).map_err(err)?)
        }
        Request::RemoveImage { image } => {
            required(&image, "imagem")?;
            engine.remove_image(&image, false).map_err(err)?;
            json!({"message": "Imagem removida"})
        }
        Request::CreateVolume { name } => {
            required(&name, "nome")?;
            engine.ensure_volume(Some(&name), false).map_err(err)?;
            json!({"message": "Volume criado"})
        }
        Request::RemoveVolume { name } => {
            required(&name, "nome")?;
            engine.remove_volume(&name, false).map_err(err)?;
            json!({"message": "Volume removido"})
        }
        Request::CreateNetwork { name } => {
            required(&name, "nome")?;
            engine.create_network(&name, None).map_err(err)?;
            json!({"message": "Rede criada"})
        }
        Request::RemoveNetwork { name } => {
            required(&name, "nome")?;
            engine.remove_network(&name).map_err(err)?;
            json!({"message": "Rede removida"})
        }
    })
}

fn read_request() -> Result<Request> {
    let mut bytes = Vec::new();
    std::io::stdin().lock().take(MAX_REQUEST + 1).read_until(b'\n', &mut bytes)?;
    if bytes.len() as u64 > MAX_REQUEST {
        bail!("requisição grande demais");
    }
    Ok(serde_json::from_slice(&bytes)?)
}

pub fn run() -> Result<i32> {
    let result = read_request().and_then(execute);
    let (response, code) = match result {
        Ok(data) => (json!({"version": VERSION, "ok": true, "data": data}), 0),
        Err(e) => (
            json!({"version": VERSION, "ok": false, "error": e.to_string()}),
            1,
        ),
    };
    line(&response)?;
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_unknown_fields_and_actions() {
        assert!(serde_json::from_str::<Request>(r#"{"action":"snapshot","extra":1}"#).is_err());
        assert!(serde_json::from_str::<Request>(r#"{"action":"unknown"}"#).is_err());
        assert!(serde_json::from_str::<Request>(
            r#"{"action":"run","image":"alpine","ports":8080}"#
        )
        .is_err());
    }
    #[test]
    fn accepts_snapshot_and_optional_run_fields() {
        assert!(matches!(
            serde_json::from_str::<Request>(r#"{"action":"snapshot"}"#).unwrap(),
            Request::Snapshot {}
        ));
        assert!(serde_json::from_str::<Request>(r#"{"action":"run","image":"alpine"}"#).is_ok());
    }
}
