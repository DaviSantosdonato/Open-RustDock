//! Protocolo JSON local usado pelo aplicativo desktop. Não abre portas de rede.
use anyhow::{anyhow, bail, Result};
use rd_engine::container::PortSpec;
use rd_engine::{create_options_from_image, state_view, Engine, PullPolicy};
use serde::Deserialize;
use serde_json::{json, Value};
use std::io::{Read, Write};

const VERSION: u32 = 1;
const MAX_REQUEST: u64 = 64 * 1024;

#[derive(Debug, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Snapshot {},
    Pull {
        image: String,
    },
    Run {
        image: String,
        name: Option<String>,
        host_port: Option<u16>,
        container_port: Option<u16>,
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

fn execute(request: Request) -> Result<Value> {
    let engine = Engine::open().map_err(|e| anyhow!(e.to_string()))?;
    let err = |e: rd_core::Error| anyhow!(e.to_string());
    Ok(match request {
        Request::Snapshot {} => {
            let containers = engine.list_containers(true).map_err(err)?;
            json!({
                "info": engine.info().map_err(err)?,
                "runtime_supported": rd_engine::runtime::is_supported(),
                "containers": containers.iter().map(state_view).collect::<Vec<_>>(),
                "images": engine.list_images().map_err(err)?,
                "volumes": engine.list_volumes().map_err(err)?,
                "networks": engine.list_networks().map_err(err)?,
            })
        }
        Request::Pull { image } => {
            required(&image, "imagem")?;
            engine.pull(&image, None, &mut |_| {}).map_err(err)?;
            json!({"message": format!("Imagem {image} baixada")})
        }
        Request::Run {
            image,
            name,
            host_port,
            container_port,
        } => {
            rd_engine::runtime::ensure_supported().map_err(err)?;
            required(&image, "imagem")?;
            if host_port.is_some() != container_port.is_some()
                || host_port == Some(0)
                || container_port == Some(0)
            {
                bail!("informe as duas portas, de 1 a 65535, ou deixe ambas vazias");
            }
            let resolved = engine
                .ensure_image(&image, None, PullPolicy::Missing, None)
                .map_err(err)?;
            let mut opts = create_options_from_image(&image, &resolved);
            opts.name = name.filter(|n| !n.trim().is_empty());
            if let (Some(host_port), Some(container_port)) = (host_port, container_port) {
                opts.ports.push(PortSpec {
                    host_ip: "127.0.0.1".into(),
                    host_port,
                    container_port,
                    protocol: "tcp".into(),
                });
            }
            let record = engine.create_container(opts).map_err(err)?;
            let id = record.config.id;
            engine
                .start_container(&id)
                .map_err(|e| anyhow!("contêiner criado ({id}), mas não iniciou: {e}"))?;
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
            engine.remove_container(&id, false, false).map_err(err)?;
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
    std::io::stdin()
        .take(MAX_REQUEST + 1)
        .read_to_end(&mut bytes)?;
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
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    serde_json::to_writer(&mut out, &response)?;
    writeln!(out)?;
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
            r#"{"action":"run","image":"alpine","host_port":70000}"#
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
