//! `network`.

use anyhow::Result;
use rd_engine::filter::Filters;
use rd_engine::util::docker_time;
use rd_engine::Engine;
use serde_json::{json, Value};

use super::inspect::inspect;
use crate::args::{ListArgs, NetworkCmd};
use crate::output::{confirm, each, short_id, yes_no, Table};
use crate::parse;
use crate::template::Template;

pub fn run(engine: &Engine, command: NetworkCmd) -> Result<i32> {
    let or_dash = |text: &Option<String>| text.clone().unwrap_or_else(|| "-".into());
    match command {
        NetworkCmd::Create { subnet, name, labels, driver: _ } => {
            let n = engine.create_labeled_network(&name, subnet.as_deref(), parse::labels(&labels)?)?;
            println!("rede criada: {} (sub-rede {}, gateway {})", n.name, or_dash(&n.subnet), or_dash(&n.gateway));
        }
        NetworkCmd::Ls { quiet, list } => return self::list(engine, &list, quiet),
        NetworkCmd::Inspect(mut a) => {
            a.kind = Some("network".into());
            return inspect(engine, &a);
        }
        NetworkCmd::Connect { alias, network, container } => {
            for warning in engine.connect_network(&network, &container, &alias)? {
                eprintln!("aviso: {warning}");
            }
        }
        NetworkCmd::Disconnect { network, container, force: _ } => engine.disconnect_network(&network, &container)?,
        NetworkCmd::Rm { names } => {
            return each(&names, |name| {
                engine.remove_network(name)?;
                Ok(name.into())
            })
        }
        NetworkCmd::Prune(a) => {
            let unused = engine.filter_networks(&Filters::from_words(&["dangling=true".into()])?)?;
            if unused.is_empty() {
                println!("nenhuma rede sem uso para remover");
                return Ok(0);
            }
            let names: Vec<String> = unused.into_iter().map(|n| n.name).collect();
            if !a.force && !confirm(&format!("Isto apaga as redes que nenhum contêiner usa: {}. Continuar?", names.join(", ")))? {
                return Ok(0);
            }
            return each(&names, |name| {
                engine.remove_network(name)?;
                Ok(name.into())
            });
        }
    }
    Ok(0)
}

fn list(engine: &Engine, a: &ListArgs, quiet: bool) -> Result<i32> {
    let networks = engine.filter_networks(&Filters::from_words(&a.filter)?)?;
    if quiet {
        networks.iter().for_each(|n| println!("{}", n.name));
        return Ok(0);
    }
    if let Some(format) = &a.format {
        let rows = networks.iter().map(|n| {
            let view = engine.network_view(n)?;
            let labels: Vec<String> = n.labels.iter().map(|(k, v)| format!("{k}={v}")).collect();
            Ok(json!({"ID": short_id(&n.id()), "Name": n.name, "Driver": view["Driver"], "Scope": "local", "IPv6": "false", "Internal": "false", "Labels": labels.join(","), "CreatedAt": docker_time(&n.created)}))
        });
        let rows: Vec<Value> = rows.collect::<Result<_>>()?;
        let titles = json!({"ID": "NETWORK ID", "Name": "NAME", "Driver": "DRIVER", "Scope": "SCOPE", "IPv6": "IPV6", "Internal": "INTERNAL", "Labels": "LABELS", "CreatedAt": "CREATED AT"});
        return Template::new(format)?.print(&rows, &titles).map(|()| 0);
    }
    let or_dash = |text: Option<String>| text.unwrap_or_else(|| "-".into());
    let usage = engine.network_usage()?;
    let mut table = Table::new(["NOME", "TIPO", "SUB-REDE", "GATEWAY", "EMBUTIDA", "CONTÊINERES"], &[5]);
    for n in networks {
        let containers = usage.get(&n.name).copied().unwrap_or(0).to_string();
        table.row([n.name, n.kind, or_dash(n.subnet), or_dash(n.gateway), yes_no(n.builtin), containers]);
    }
    table.print();
    Ok(0)
}
