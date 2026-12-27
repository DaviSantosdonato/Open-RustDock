//! Open RustDock — CLI.

mod args;
mod commands;
mod motor;
mod parse;
mod table;
mod desktop_api;
mod update;

use anyhow::Result;
use clap::Parser;

use args::{Cli, Cmd};

fn main() {
    let code = match real_main() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("erro: {e:#}");
            1
        }
    };
    std::process::exit(code);
}

fn real_main() -> Result<i32> {
    #[cfg(target_os = "linux")]
    if let Some(code) = motor::as_mount() {
        return Ok(code);
    }
    let cli = Cli::parse();
    match cli.command {
        // Subcomandos internos: nada de abrir motor nem imprimir nada antes.
        Cmd::Supervise { id } => commands::cmd_supervise(&id),
        Cmd::Init { spec } => commands::cmd_init(&spec),
        Cmd::ExecInternal { spec } => commands::cmd_exec_internal(&spec),
        Cmd::Step { spec } => commands::cmd_step(&spec),

        Cmd::Run(a) => commands::cmd_run(&commands::open_engine()?, &a),
        Cmd::Create(a) => commands::cmd_create(&commands::open_engine()?, &a),
        Cmd::Start(a) => commands::cmd_start(&commands::open_engine()?, &a),
        Cmd::Ps(a) => commands::cmd_ps(&commands::open_engine()?, &a),
        Cmd::Stop(a) => commands::cmd_stop(&commands::open_engine()?, &a),
        Cmd::Restart(a) => commands::cmd_restart(&commands::open_engine()?, &a),
        Cmd::Kill(a) => commands::cmd_kill(&commands::open_engine()?, &a),
        Cmd::Rm(a) => commands::cmd_rm(&commands::open_engine()?, &a),
        Cmd::Logs(a) => commands::cmd_logs(&commands::open_engine()?, &a),
        Cmd::Exec(a) => commands::cmd_exec(&commands::open_engine()?, &a),
        Cmd::Wait(a) => commands::cmd_wait(&commands::open_engine()?, &a),
        Cmd::Build(a) => commands::cmd_build(&commands::open_engine()?, &a),

        Cmd::Pull(a) => commands::cmd_pull(&commands::open_engine()?, &a),
        Cmd::Push(a) => commands::cmd_push(&commands::open_engine()?, &a),
        Cmd::Images(a) => commands::cmd_images(&commands::open_engine()?, &a),
        Cmd::Rmi(a) => commands::cmd_rmi(&commands::open_engine()?, &a),
        Cmd::Tag(a) => commands::cmd_tag(&commands::open_engine()?, &a),
        Cmd::Inspect(a) => commands::cmd_inspect(&commands::open_engine()?, &a),
        Cmd::History(a) => commands::cmd_history(&commands::open_engine()?, &a),
        Cmd::Search(a) => commands::cmd_search(&commands::open_engine()?, &a),
        Cmd::Login(a) => commands::cmd_login(&commands::open_engine()?, &a),
        Cmd::Logout(a) => commands::cmd_logout(&commands::open_engine()?, &a),

        Cmd::Volume(c) => commands::cmd_volume(&commands::open_engine()?, &c),
        Cmd::Network(c) => commands::cmd_network(&commands::open_engine()?, &c),
        Cmd::System(c) => commands::cmd_system(&commands::open_engine()?, &c),

        Cmd::Info => commands::cmd_info(&commands::open_engine()?),
        Cmd::Version => commands::cmd_version(),
        Cmd::SelfTest => commands::cmd_self_test(),
        Cmd::Update(a) => update::run(a.check),
        Cmd::DesktopApi => desktop_api::run(),
        Cmd::EngineReplace => motor::replace(),
    }
}
