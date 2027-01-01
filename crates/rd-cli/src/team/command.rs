//! `rustdock team`.

use std::path::PathBuf;

use anyhow::{Context, Result};
use rd_engine::Engine;

use super::company::{Company, Kind};
use super::{record, turn_off, turn_on, Role, Team, Wish};
use crate::args::{SsoArgs, SsoCmd, TeamCmd};
use crate::output::Table;

/// O horário daqui, sem os segundos quebrados.
fn local(time: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(time).map_or(time.into(), |t| t.with_timezone(&chrono::Local).format("%d/%m/%Y %H:%M:%S").to_string())
}

fn date(day: &str) -> String {
    chrono::NaiveDate::parse_from_str(day, "%Y-%m-%d").map_or(day.into(), |d| d.format("%d/%m/%Y").to_string())
}

fn place(folder: Option<PathBuf>) -> Result<PathBuf> {
    folder.map_or_else(|| std::env::current_dir().context("achar a pasta de agora"), Ok)
}

fn tell_key(name: &str, folder: &std::path::Path) {
    println!("A chave de {name} está em {}", folder.display());
    println!("Ela vale como uma senha: entregue só para {name}. O LEIA-ME.txt explica como usar.");
}

fn secret(question: &str, stdin: bool) -> Result<String> {
    if !stdin {
        return rpassword::prompt_password(question).context("não deu para ler o segredo");
    }
    let mut text = String::new();
    std::io::stdin().read_line(&mut text)?;
    Ok(text.trim_end_matches(['\r', '\n']).into())
}

/// Confere com a empresa antes de guardar: um endereço errado só apareceria
/// quando alguém tentasse entrar.
fn start_sso(team: &Team, mut company: Company, more: SsoArgs) -> Result<i32> {
    company.hours = more.horas;
    company.rules = more.grupos.iter().map(|g| g.parse().with_context(|| format!("--grupo {g}"))).collect::<Result<_>>()?;
    if let Some(file) = more.ca {
        company.ca = std::fs::read_to_string(&file).with_context(|| format!("ler {}", file.display()))?;
    }
    company.check()?;
    #[cfg(target_os = "linux")]
    match company.kind {
        Kind::Oidc => super::company::oidc::Provider::open(&company).map(drop)?,
        Kind::Ldap => super::company::ldap::test(&company)?,
    }
    team.set_company(Some(&company))?;
    println!("Login da empresa ligado.");
    if company.rules.iter().any(|r| r.role == Role::Administrador) {
        println!("Aviso: um administrador manda no computador inteiro, como o root.");
    }
    sso(team, SsoCmd::Status)
}

fn sso(team: &Team, command: SsoCmd) -> Result<i32> {
    match command {
        SsoCmd::Oidc { endereco, cliente, com_segredo, escopos, campo, mais } => {
            let secret = if com_segredo { secret("Segredo do aplicativo: ", mais.senha_stdin)? } else { String::new() };
            let company = Company { kind: Kind::Oidc, address: endereco.trim_end_matches('/').into(), secret, client: cliente, scopes: escopos, claim: campo, ..Default::default() };
            return start_sso(team, company, mais);
        }
        SsoCmd::Ldap { endereco, base, conta, campo, mais } => {
            let secret = if conta.is_empty() { String::new() } else { secret(&format!("Senha de {conta}: "), mais.senha_stdin)? };
            let company = Company { kind: Kind::Ldap, address: endereco.trim_end_matches('/').into(), secret, base, account: conta, attribute: campo, ..Default::default() };
            return start_sso(team, company, mais);
        }
        SsoCmd::Off => {
            team.set_company(None)?;
            println!("Login da empresa desligado. Quem entrou por ele saiu.");
        }
        SsoCmd::Status => {
            let Some(company) = team.company() else {
                println!("Login da empresa: desligado");
                return Ok(1);
            };
            println!("Login da empresa: {}, cada entrada vale {} horas", company.address, company.hours);
            for rule in &company.rules {
                let group = if rule.team.is_empty() { String::new() } else { format!(", equipe {}", rule.team) };
                println!("  {}: {}{group}", if rule.group == "*" { "qualquer pessoa" } else { &rule.group }, rule.role.name());
            }
            #[cfg(target_os = "linux")]
            {
                let config = team.config();
                let address = super::keys::usual_address(&team.root, &config).unwrap_or_else(|| "localhost".into());
                println!("Para entrar, cada pessoa usa:\n  rustdock team login {address}:{} --confere {}", config.port, super::keys::own_print(&team.root)?);
                if !config.on {
                    println!("O acesso do time está desligado; ligue com: rustdock team on");
                }
            }
        }
    }
    Ok(0)
}

pub fn run(engine: &Engine, command: TeamCmd) -> Result<i32> {
    let team = Team::of(engine);
    match command {
        TeamCmd::On { porta, rede, local, nomes } => {
            let open = if rede { Some(true) } else if local { Some(false) } else { None };
            let config = turn_on(engine, Wish { port: porta, open, names: nomes })?;
            if config.open {
                println!("O time entra pela porta {}, também de outros computadores.", config.port);
                #[cfg(target_os = "linux")]
                println!("Endereços: {}", super::keys::addresses(&team.root, &config).join(", "));
                super::warn_inside_windows(&team.root);
            } else {
                println!("O time entra em localhost:{}, só neste computador. Para abrir na rede: rustdock team on --rede", config.port);
            }
            if team.users()?.is_empty() {
                println!("Ainda não há ninguém: rustdock team add NOME --papel operador");
            }
        }
        TeamCmd::Off => {
            turn_off(engine)?;
            println!("Acesso do time desligado. Os usuários continuam guardados.");
        }
        TeamCmd::Status => {
            let view = team.view()?;
            let place = if view["open"] == true { "na rede" } else { "só neste computador" };
            let shown = match view["state"].as_str().unwrap_or("") {
                "on" => format!("ligado na porta {}, {place}", view["port"]),
                "off" => "desligado".into(),
                "error" => format!("com problema: {}", view["error"].as_str().unwrap_or("")),
                _ => "ligado, mas o motor não está atendendo".into(),
            };
            println!("Acesso do time: {shown}");
            println!("  Usuários: {}", view["users"].as_array().map_or(0, Vec::len));
            return Ok(i32::from(view["state"] != "on"));
        }
        TeamCmd::Ls => {
            let seen = team.seen();
            let mut table = Table::new(["NOME", "PAPEL", "EQUIPE", "ESTADO", "CHAVE ATÉ", "VISTO"], &[]);
            let today = chrono::Utc::now().format("%Y-%m-%d").to_string();
            for (name, user) in team.users()? {
                let state = if user.blocked { "bloqueado" } else if user.until < today { "chave vencida" } else { "ativo" };
                let last = seen.get(&name).map_or("nunca".into(), |t| local(t));
                let group = if user.role == Role::Administrador { "todas".into() } else if user.team.is_empty() { "nenhuma".into() } else { user.team };
                table.row([name, user.role.name().into(), group, state.into(), date(&user.until), last]);
            }
            table.print();
        }
        TeamCmd::Add { name, papel, equipe, dias, pasta } => {
            let folder = team.add(&name, papel, &equipe, dias, &place(pasta)?)?;
            println!("{name} entrou no time como {}{}.", papel.name(), if equipe.is_empty() { String::new() } else { format!(", na equipe {equipe}") });
            if papel == Role::Administrador {
                println!("Aviso: um administrador manda no computador inteiro, como o root.");
            }
            tell_key(&name, &folder);
            if !team.config().on {
                println!("O acesso está desligado; ligue com: rustdock team on");
            }
        }
        TeamCmd::Role { name, papel } => {
            team.set_role(&name, papel)?;
            println!("{name} agora é {}.", papel.name());
        }
        TeamCmd::Group { name, equipe } => {
            team.group(&name, &equipe)?;
            if equipe.is_empty() {
                println!("{name} não é mais de nenhuma equipe.");
            } else {
                println!("{name} agora é da equipe {equipe}. O que foi criado antes continua onde estava.");
            }
        }
        TeamCmd::Renew { name, dias, pasta } => {
            let folder = team.renew(&name, dias, &place(pasta)?)?;
            println!("A chave antiga de {name} parou de valer.");
            tell_key(&name, &folder);
        }
        TeamCmd::Password { name, tirar: true } => {
            team.edit(&name, |u| u.hub.clear())?;
            println!("{name} não entra mais no Hub.");
        }
        TeamCmd::Password { name, tirar: false } => {
            let password = team.new_password(&name)?;
            let hub = crate::hub::Hub::of(engine);
            let config = hub.config();
            println!("Senha de {name} no Hub: {password}");
            println!("Ela só aparece agora; se perder, peça outra com este mesmo comando. A anterior, se havia, parou de valer.");
            #[cfg(target_os = "linux")]
            {
                let address = hub.net_address(&config);
                println!("Para entrar com o rustdock, em outro computador:\n  rustdock login {address} -u {name} --confere {}", super::keys::own_print(&team.root)?);
                println!("Com o docker no Linux, ponha antes o ca.pem da chave de {name} em:\n  /etc/docker/certs.d/{address}/ca.crt");
            }
            if !(config.on && config.net) {
                println!("O Hub ainda não está aberto para o time; abra com: rustdock hub on --rede");
            }
        }
        TeamCmd::Block { name } => {
            team.edit(&name, |u| u.blocked = true)?;
            println!("{name} não entra mais, até você desbloquear.");
        }
        TeamCmd::Unblock { name } => {
            team.edit(&name, |u| u.blocked = false)?;
            println!("{name} pode entrar de novo.");
        }
        TeamCmd::Rm { names } => {
            return crate::output::each(&names, |name| {
                team.remove(name)?;
                Ok(name.to_string())
            })
        }
        TeamCmd::Sso(command) => return sso(&team, command),
        TeamCmd::Login { .. } => unreachable!("atendido antes, sem motor"),
        TeamCmd::History { count, usuario, negados, json } => {
            let fits = |e: &record::Entry| usuario.as_ref().is_none_or(|u| e.who == *u) && (!negados || e.result == "negado");
            let list = record::last(engine.store.root(), count.max(1), fits);
            if json {
                for entry in list.iter().rev() {
                    println!("{}", serde_json::to_string(entry)?);
                }
                return Ok(0);
            }
            let mut table = Table::new(["QUANDO", "QUEM", "DE ONDE", "O QUE FEZ", "EM QUÊ", "RESULTADO"], &[]);
            for e in list.into_iter().rev() {
                let who = if e.who.is_empty() { "este computador".into() } else { e.who };
                let result = if e.why.is_empty() { e.result } else { format!("{}: {}", e.result, e.why) };
                table.row([local(&e.at), who, e.from, e.what, crate::output::short_line(&e.on, 48), result]);
            }
            table.print();
        }
    }
    Ok(0)
}
