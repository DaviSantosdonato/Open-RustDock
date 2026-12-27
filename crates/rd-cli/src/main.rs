//! O programa `rustdock`.

mod args;
mod commands;
mod compose;
mod desktop_api;
mod motor;
mod output;
mod parse;
mod update;

use anyhow::Result;
use clap::Parser;
use rd_engine::{runtime, Engine};

use args::{Cli, Cmd};
use commands::{build, compose as compose_command, containers, create, images, networks, registry, system, volumes};

fn main() {
    let code = run().unwrap_or_else(|e| {
        eprintln!("erro: {}", output::explain(&e));
        1
    });
    std::process::exit(code);
}

fn run() -> Result<i32> {
    #[cfg(target_os = "linux")]
    if let Some(code) = motor::as_mount() {
        return Ok(code);
    }
    let command = Cli::parse().command;
    if only_prints(&command) {
        output::end_quietly_when_nobody_reads();
    }
    let engine = Engine::open;
    match command {
        // Chamados pelo próprio motor: nada pode ser escrito na tela antes.
        Cmd::Init => Ok(runtime::init_main()),
        Cmd::ExecInternal => Ok(runtime::exec_main()?),
        Cmd::Supervise { id } => Ok(runtime::supervise(&engine()?, &id, false)?),
        Cmd::DesktopApi => desktop_api::run(),
        Cmd::EngineReplace => motor::replace(),

        Cmd::Run(a) => create::run(&engine()?, &a),
        Cmd::Create(a) => create::create(&engine()?, &a),
        Cmd::Start(a) => containers::start(&engine()?, &a),
        Cmd::Stop(a) => containers::stop(&engine()?, &a),
        Cmd::Restart(a) => containers::restart(&engine()?, &a),
        Cmd::Kill(a) => containers::kill(&engine()?, &a),
        Cmd::Rm(a) => containers::remove(&engine()?, &a),
        Cmd::Wait(a) => containers::wait(&engine()?, &a),
        Cmd::Exec(a) => containers::exec(&engine()?, a),
        Cmd::Ps(a) => containers::list(&engine()?, &a),
        Cmd::Logs(a) => containers::logs(&engine()?, &a),

        Cmd::Build(a) => build::build(&engine()?, a),
        Cmd::Images(a) => images::list(&engine()?, &a),
        Cmd::Rmi(a) => images::remove(&engine()?, &a),
        Cmd::Tag(a) => images::tag(&engine()?, &a),
        Cmd::History(a) => images::history(&engine()?, &a),
        Cmd::Inspect(a) => images::inspect(&engine()?, &a),

        Cmd::Pull(a) => registry::pull(&engine()?, &a),
        Cmd::Push(a) => registry::push(&engine()?, &a),
        Cmd::Search(a) => registry::search(&engine()?, &a),
        Cmd::Login(a) => registry::login(&engine()?, a),
        Cmd::Logout(a) => registry::logout(&engine()?, &a),

        Cmd::Compose(a) => compose_command::run(&engine()?, a),
        Cmd::Volume(c) => volumes::run(&engine()?, c),
        Cmd::Network(c) => networks::run(&engine()?, c),
        Cmd::System(c) => system::run(&engine()?, c),
        Cmd::Info => system::info(&engine()?),
        Cmd::Version => system::version(),
        Cmd::SelfTest => system::self_test(),
        Cmd::Update(a) => update::run(a.check),
    }
}

/// Não deixam nada pela metade se forem interrompidos no meio da escrita.
fn only_prints(command: &Cmd) -> bool {
    use args::{ComposeArgs, ComposeCmd, NetworkCmd, SystemCmd, VolumeCmd};
    matches!(
        command,
        Cmd::Ps(_)
            | Cmd::Logs(_)
            | Cmd::Images(_)
            | Cmd::History(_)
            | Cmd::Inspect(_)
            | Cmd::Search(_)
            | Cmd::Info
            | Cmd::Version
            | Cmd::Compose(ComposeArgs { command: ComposeCmd::Ps { .. } | ComposeCmd::Logs { .. } | ComposeCmd::Config { .. } | ComposeCmd::Ls { .. }, .. })
            | Cmd::Volume(VolumeCmd::Ls { .. } | VolumeCmd::Inspect { .. })
            | Cmd::Network(NetworkCmd::Ls { .. } | NetworkCmd::Inspect { .. })
            | Cmd::System(SystemCmd::Df)
    )
}
