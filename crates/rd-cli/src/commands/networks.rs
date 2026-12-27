//! `network`.

use anyhow::Result;
use rd_engine::Engine;
use serde_json::json;

use crate::args::NetworkCmd;
use crate::output::{yes_no, Table};

pub fn run(engine: &Engine, command: NetworkCmd) -> Result<i32> {
    let or_dash = |text: &Option<String>| text.clone().unwrap_or_else(|| "-".into());
    match command {
        NetworkCmd::Create { subnet, name } => {
            let n = engine.create_network(&name, subnet.as_deref())?;
            println!("rede criada: {} (sub-rede {}, gateway {})", n.name, or_dash(&n.subnet), or_dash(&n.gateway));
        }
        NetworkCmd::Ls { quiet: true } => engine.list_networks()?.iter().for_each(|n| println!("{}", n.name)),
        NetworkCmd::Ls { quiet: false } => {
            let usage = engine.network_usage()?;
            let mut table = Table::new(["NOME", "TIPO", "SUB-REDE", "GATEWAY", "EMBUTIDA", "CONTÊINERES"], &[5]);
            for n in engine.list_networks()? {
                let containers = usage.get(&n.name).copied().unwrap_or(0).to_string();
                table.row([n.name, n.kind, or_dash(&n.subnet), or_dash(&n.gateway), yes_no(n.builtin), containers]);
            }
            table.print();
        }
        NetworkCmd::Inspect { name } => {
            let network = engine.get_network(&name)?;
            let mut view = json!(network);
            view["containers"] = json!(engine.network_usage()?.get(&network.name).copied().unwrap_or(0));
            println!("{}", serde_json::to_string_pretty(&view)?);
        }
        NetworkCmd::Rm { name } => {
            engine.remove_network(&name)?;
            println!("{name}");
        }
    }
    Ok(0)
}
