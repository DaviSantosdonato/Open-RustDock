//! O programa `rustdock`.

#![recursion_limit = "256"]

mod args;
mod commands;
mod compose;
mod context;
mod desktop_api;
// Quem atende o Hub só existe no Linux.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod hub;
#[cfg(target_os = "linux")]
mod kube;
mod motor;
mod output;
mod parse;
mod remote;
#[cfg(target_os = "linux")]
mod serve;
// Quem atende o time só existe no Linux.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod team;
mod template;
mod update;
#[cfg(windows)]
mod wsl;

use anyhow::Result;
use clap::Parser;
use rd_engine::{runtime, Engine};

use args::{Cli, Cmd};
use commands::{build, compose as compose_command, containers, create, files, flaws, images, inspect, networks, registry, secrets, service, system, trust, volumes, watch};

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
    act(std::env::args().skip(1).collect())
}

/// As opções que vêm antes do comando, para tirar delas o próprio comando.
fn after_globals(args: &[String]) -> &[String] {
    let mut at = 0;
    while let Some(word) = args.get(at).filter(|w| w.starts_with('-')) {
        at += if ["-H", "--host", "-c", "--context"].contains(&word.as_str()) { 2 } else { 1 };
    }
    args.get(at..).unwrap_or_default()
}

fn act(args: Vec<String>) -> Result<i32> {
    let cli = Cli::parse_from(std::iter::once("rustdock".to_string()).chain(args.iter().cloned()));
    let command = match cli.command {
        Cmd::Container(c) => c.into(),
        Cmd::Image(c) => c.into(),
        other => other,
    };
    if !remote::stays_here(&command) {
        if let Some((_, host)) = context::choose(cli.host, cli.context.clone())? {
            return remote::run(&host, command, after_globals(&args).to_vec());
        }
        #[cfg(windows)]
        return wsl::run(&command, after_globals(&args).to_vec());
    }
    if only_prints(&command) {
        output::end_quietly_when_nobody_reads();
    }
    let told = team::record::typed(&command).filter(|_| std::env::var_os(team::record::TOLD).is_none());
    let Some((what, on)) = told else { return obey(command, cli.context) };
    let note = |result: &str, why: &str| team::record::write(&rd_core::auth::default_home(), &team::record::at_terminal(), what, &on, result, why);
    if team::record::is_long(&command) {
        note("começou", "");
        return obey(command, cli.context);
    }
    let result = obey(command, cli.context);
    match &result {
        Ok(0) => note("ok", ""),
        Ok(_) => note("erro", ""),
        Err(e) => note("erro", &output::explain(e)),
    }
    result
}

fn obey(command: Cmd, context: Option<String>) -> Result<i32> {
    let engine = Engine::open;
    match command {
        // Chamados pelo próprio motor: nada pode ser escrito na tela antes.
        Cmd::Init => Ok(runtime::init_main()),
        Cmd::ExecInternal => Ok(runtime::exec_main()?),
        Cmd::Supervise { id } => Ok(runtime::supervise(&engine()?, &id, false)?),
        Cmd::DesktopApi => desktop_api::run(),
        #[cfg(target_os = "linux")]
        Cmd::Serve { socket, no_restart, metrics, while_stdin, while_needed } => {
            let until = match (while_stdin, while_needed) {
                (true, _) => serve::Until::AppCloses,
                (_, true) => serve::Until::NotNeeded,
                _ => serve::Until::Told,
            };
            serve::serve(socket, !no_restart, metrics, until)
        },
        #[cfg(target_os = "linux")]
        Cmd::Dial { socket } => serve::dial(socket),
        #[cfg(target_os = "linux")]
        Cmd::Bridge => team::bridge::run(&engine()?),
        #[cfg(target_os = "linux")]
        Cmd::Kube(c) => kube::command::run(&engine()?, c),
        #[cfg(not(target_os = "linux"))]
        Cmd::Serve { .. } | Cmd::Dial { .. } | Cmd::Bridge | Cmd::Kube(_) => {
            runtime::ensure_supported()?;
            Ok(1)
        }
        Cmd::Hub(c) => hub::run(&engine()?, c),
        // É de quem entra no servidor de outro: não precisa de motor aqui.
        Cmd::Team(args::TeamCmd::Login { servidor, confere, usuario, senha_stdin, pasta }) => {
            let folder = pasta.unwrap_or_else(|| team::login::folder(&servidor));
            team::login::run(&team::login::Ask { server: servidor, print: confere, user: usuario, password_stdin: senha_stdin, folder })
        }
        Cmd::Team(c) => team::command::run(&engine()?, c),
        Cmd::Context(c) => context::run(c, context),
        Cmd::Remote(c) => remote::there::run(c, |words| act(["--context".into(), context::HERE.into()].into_iter().chain(words).collect())),
        Cmd::Service { command } => service::run(command),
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
        Cmd::Attach(a) => {
            // Antes de o motor abrir outras linhas de execução, que herdam isto.
            #[cfg(target_os = "linux")]
            containers::hold_signals();
            containers::attach(&engine()?, &a)
        }
        Cmd::Pause(a) => containers::pause(&engine()?, &a),
        Cmd::Unpause(a) => containers::unpause(&engine()?, &a),
        Cmd::Rename(a) => containers::rename(&engine()?, &a),
        Cmd::Port(a) => containers::port(&engine()?, &a),
        Cmd::ContainerPrune(a) => containers::prune(&engine()?, &a),
        Cmd::Cp(a) => files::copy(&engine()?, &a),
        Cmd::Diff(a) => files::diff(&engine()?, &a),
        Cmd::Commit(a) => files::commit(&engine()?, &a),
        Cmd::Export(a) => files::export(&engine()?, &a),
        Cmd::Stats(a) => watch::stats(&engine()?, &a),
        Cmd::Top(a) => watch::top(&engine()?, &a),
        Cmd::Events(a) => watch::events(&engine()?, &a),
        Cmd::Container(_) | Cmd::Image(_) => unreachable!("trocados acima pelo comando de verdade"),

        Cmd::Build(a) if team::guest().is_some() => build::build(&engine()?.for_guest(&team::guest().unwrap_or_default())?, a),
        Cmd::Build(a) => build::build(&engine()?, a),
        Cmd::Builder(c) => build::cache(&engine()?, c),
        Cmd::Images(a) => images::list(&engine()?, &a),
        Cmd::Rmi(a) => images::remove(&engine()?, &a),
        Cmd::Tag(a) => images::tag(&engine()?, &a),
        Cmd::History(a) => images::history(&engine()?, &a),
        Cmd::Inspect(a) => inspect::inspect(&engine()?, &a),
        Cmd::ImagePrune { all, force } => images::prune(&engine()?, all, force),
        Cmd::Save(a) => files::save(&engine()?, &a),
        Cmd::Load(a) => files::load(&engine()?, &a),
        Cmd::Import(a) => files::import(&engine()?, &a),

        Cmd::Pull(a) => registry::pull(&engine()?, &a),
        Cmd::Push(a) => registry::push(&engine()?, &a),
        Cmd::Search(a) => registry::search(&engine()?, &a),
        Cmd::Login(a) => registry::login(&engine()?, a),
        Cmd::Logout(a) => registry::logout(&engine()?, &a),

        Cmd::Compose(a) => compose_command::run(&engine()?, a),
        Cmd::Volume(c) => volumes::run(&engine()?, c),
        Cmd::Secret(c) => secrets::run(&engine()?, c),
        Cmd::Trust(c) => trust::run(&engine()?, c),
        Cmd::Flaws(c) => flaws::run(&engine()?, c),
        Cmd::Network(c) => networks::run(&engine()?, c),
        Cmd::System(c) => system::run(&engine()?, c),
        Cmd::Info => system::info(&engine()?),
        Cmd::Version => system::version(),
        Cmd::SelfTest => system::self_test(),
        Cmd::Update(a) if !a.containers.is_empty() => containers::update(&engine()?, &a),
        Cmd::Update(a) => update::run(a.check),
    }
}

/// Não deixam nada pela metade se forem interrompidos no meio da escrita.
fn only_prints(command: &Cmd) -> bool {
    use args::{BuilderCmd, ComposeArgs, ComposeCmd, NetworkCmd, SystemCmd, VolumeCmd};
    matches!(
        command,
        Cmd::Ps(_)
            | Cmd::Logs(_)
            | Cmd::Images(_)
            | Cmd::History(_)
            | Cmd::Inspect(_)
            | Cmd::Search(_)
            | Cmd::Diff(_)
            | Cmd::Port(_)
            | Cmd::Stats(_)
            | Cmd::Top(_)
            | Cmd::Events(_)
            | Cmd::Info
            | Cmd::Version
            | Cmd::Team(args::TeamCmd::Ls | args::TeamCmd::Status | args::TeamCmd::History { .. })
            | Cmd::Hub(args::HubCmd::Ls | args::HubCmd::Status)
            | Cmd::Compose(ComposeArgs { command: ComposeCmd::Ps { .. } | ComposeCmd::Logs { .. } | ComposeCmd::Config { .. } | ComposeCmd::Ls { .. } | ComposeCmd::Images { .. } | ComposeCmd::Volumes { .. } | ComposeCmd::Port { .. } | ComposeCmd::Top { .. } | ComposeCmd::Stats { .. } | ComposeCmd::Version { .. }, .. })
            | Cmd::Volume(VolumeCmd::Ls { .. } | VolumeCmd::Inspect { .. })
            | Cmd::Secret(args::SecretCmd::Ls { .. } | args::SecretCmd::Inspect { .. })
            | Cmd::Flaws(args::FlawsCmd::Ls)
            | Cmd::Trust(args::TrustCmd::Ls | args::TrustCmd::Verify { .. })
            | Cmd::Network(NetworkCmd::Ls { .. } | NetworkCmd::Inspect { .. })
            | Cmd::Builder(BuilderCmd::Du)
            | Cmd::System(SystemCmd::Df | SystemCmd::Info | SystemCmd::Events(_))
    )
}
