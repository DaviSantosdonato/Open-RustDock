//! `secret`.

use std::io::{IsTerminal, Read};
use std::path::Path;

use anyhow::{bail, Context, Result};
use rd_core::vault::Vault;
use rd_engine::util::friendly_time;
use rd_engine::Engine;

use crate::args::SecretCmd;
use crate::output::{each, Table};
use crate::parse;

/// Na tela, não mostra o que é digitado. De um arquivo ou de outro programa,
/// guarda tudo como veio.
fn value(file: &Path) -> Result<Vec<u8>> {
    if file != Path::new("-") {
        return std::fs::read(file).with_context(|| format!("ler {}", file.display()));
    }
    if std::io::stdin().is_terminal() {
        return Ok(rpassword::prompt_password("Valor do segredo: ").context("não deu para ler o segredo")?.into_bytes());
    }
    let mut bytes = Vec::new();
    std::io::stdin().take(1024 * 1024).read_to_end(&mut bytes)?;
    Ok(bytes)
}

pub fn run(engine: &Engine, command: SecretCmd) -> Result<i32> {
    match command {
        SecretCmd::Create { name, file, labels, trocar } => {
            let labels = parse::labels(&labels)?;
            if !trocar {
                println!("{}", engine.create_secret(&name, &value(&file)?, labels)?.id);
                return Ok(0);
            }
            if !labels.is_empty() {
                bail!("--trocar muda só o valor; tire o --label");
            }
            let secret = engine.change_secret(&name, &value(&file)?)?;
            println!("{}", secret.id);
            let users = engine.secret_users(&secret)?;
            if !users.is_empty() {
                eprintln!("Para usarem o valor novo, reinicie: {}", users.join(", "));
            }
            Ok(0)
        }
        SecretCmd::Ls { quiet } => {
            let all = engine.list_secrets();
            if quiet {
                all.iter().for_each(|s| println!("{}", s.name));
            } else if all.is_empty() {
                println!("nenhum segredo ainda; crie com `rustdock secret create <nome>`");
            } else {
                let mut table = Table::new(["NOME", "EM USO", "CRIADO", "MUDADO"], &[1]);
                for s in &all {
                    table.row([s.name.clone(), engine.secret_users(s)?.len().to_string(), friendly_time(&s.created), friendly_time(&s.updated)]);
                }
                table.print();
            }
            Ok(0)
        }
        SecretCmd::Inspect { names } => {
            let all = names.iter().map(|n| Ok(engine.secret_view(&engine.get_secret(n)?))).collect::<Result<Vec<_>>>()?;
            println!("{}", serde_json::to_string_pretty(&all)?);
            Ok(0)
        }
        SecretCmd::Rm { names } => each(&names, |name| Ok(engine.remove_secret(name)?.name)),
        SecretCmd::Key { pasta } => {
            let root = engine.store.root();
            let file = match pasta {
                Some(folder) => Some(Vault::move_key(root, &std::path::absolute(folder)?)?),
                None => Vault::key_file(root)?,
            };
            match file {
                Some(file) => println!("{}\nGuarde uma cópia em lugar seguro: sem ela, os segredos não abrem.", file.display()),
                None => println!("Ainda não há chave; ela nasce junto com o primeiro segredo."),
            }
            Ok(0)
        }
    }
}
