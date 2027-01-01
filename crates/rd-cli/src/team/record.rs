//! O histórico: quem mudou o quê, quando, e o que foi negado. Nunca guarda
//! variáveis, senhas nem comandos inteiros.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::Who;
use crate::args::{Cmd, ComposeCmd, FlawsCmd, HubCmd, KubeCmd, NetworkCmd, SecretCmd, SystemCmd, TeamCmd, TrustCmd, VolumeCmd};

/// Quem chama o próprio programa de novo já contou o que está fazendo.
pub const TOLD: &str = "RUSTDOCK_HISTORY_TOLD";
const LIMIT: u64 = 10 * 1024 * 1024;
const FILES: usize = 10;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Entry {
    pub at: String,
    /// Vazio é este computador.
    pub who: String,
    /// `terminal`, `aplicativo`, `programa`, ou o endereço de quem veio pela rede.
    pub from: String,
    pub what: String,
    pub on: String,
    /// `ok`, `erro`, `negado` ou `começou`, para o que pode durar horas.
    pub result: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub why: String,
}

fn file(root: &Path, n: usize) -> PathBuf {
    root.join(if n == 0 { "history.jsonl".to_string() } else { format!("history.{n}.jsonl") })
}

/// Uma linha só, sem nada que mexa no terminal de quem lê depois.
fn clean(text: &str) -> String {
    crate::output::short_line(text, 200)
}

pub fn write(store: &Path, who: &Who, what: &str, on: &str, result: &str, why: &str) {
    if !store.is_dir() {
        return;
    }
    let root = store.join("team");
    let at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let entry = Entry { at, who: who.name.clone(), from: clean(&who.from), what: what.into(), on: clean(on), result: result.into(), why: clean(why) };
    let Ok(mut line) = serde_json::to_vec(&entry) else { return };
    line.push(b'\n');
    // Falhar aqui não pode impedir o trabalho da pessoa.
    let _ = std::fs::create_dir_all(&root);
    let _ = rd_core::store::locked(&root.join("history.lock"), || {
        let now = file(&root, 0);
        if std::fs::metadata(&now).is_ok_and(|m| m.len() > LIMIT) {
            for n in (0..FILES - 1).rev() {
                let _ = std::fs::rename(file(&root, n), file(&root, n + 1));
            }
        }
        let mut options = std::fs::OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let _ = options.open(&now).and_then(|mut f| f.write_all(&line));
        Ok(())
    });
}

/// Os últimos que servem, do mais novo para o mais antigo.
pub fn last(store: &Path, count: usize, fits: impl Fn(&Entry) -> bool) -> Vec<Entry> {
    let root = store.join("team");
    let mut out = Vec::new();
    for n in 0..FILES {
        let Ok(f) = std::fs::File::open(file(&root, n)) else { continue };
        let mut some: std::collections::VecDeque<Entry> = Default::default();
        // Uma linha cortada por falta de luz não esconde as outras.
        for entry in BufReader::new(f).split(b'\n').map_while(Result::ok).filter_map(|l| serde_json::from_slice(&l).ok()).filter(&fits) {
            some.push_back(entry);
            if some.len() > count - out.len() {
                some.pop_front();
            }
        }
        out.extend(some.into_iter().rev());
        if out.len() >= count {
            break;
        }
    }
    out
}

/// O que um pedido da API muda, em palavras. Nada para os que só olham.
pub fn asked(method: &str, parts: &[&str]) -> Option<(&'static str, String)> {
    let joined = |p: &[&str]| p.join("/");
    let (what, on) = match (method, parts) {
        ("GET" | "HEAD", ["containers", id, "export"]) => ("exportar contêiner", id.to_string()),
        ("GET", ["containers", id, "archive"]) => ("copiar arquivos de dentro", id.to_string()),
        ("GET", ["images", "get"]) => ("salvar imagens", String::new()),
        ("GET", ["images", name @ .., "get"]) => ("salvar imagens", joined(name)),
        ("GET" | "HEAD", _) => return None,
        ("POST", ["containers", "create"]) => ("criar contêiner", String::new()),
        ("POST", ["containers", "prune"]) => ("limpar contêineres parados", String::new()),
        ("DELETE", ["containers", id]) => ("remover contêiner", id.to_string()),
        ("PUT", ["containers", id, "archive"]) => ("copiar arquivos para dentro", id.to_string()),
        ("POST", ["containers", id, what]) => {
            let what = match *what {
                "start" => "iniciar contêiner",
                "stop" => "parar contêiner",
                "restart" => "reiniciar contêiner",
                "kill" => "mandar sinal ao contêiner",
                "pause" => "pausar contêiner",
                "unpause" => "retomar contêiner",
                "rename" => "renomear contêiner",
                "update" => "mudar limites do contêiner",
                "exec" => "abrir programa no contêiner",
                "attach" => "ligar o terminal ao contêiner",
                _ => return None,
            };
            (what, id.to_string())
        }
        ("POST", ["commit"]) => ("guardar contêiner como imagem", String::new()),
        ("POST", ["images", "create"]) => ("baixar imagem", String::new()),
        ("POST", ["images", "load"]) => ("carregar imagens", String::new()),
        ("POST", ["images", "prune"]) => ("limpar imagens", String::new()),
        ("POST", ["images", name @ .., "tag"]) => ("dar nome à imagem", joined(name)),
        ("POST", ["images", name @ .., "push"]) => ("enviar imagem", joined(name)),
        ("DELETE", ["images", name @ ..]) => ("remover imagem", joined(name)),
        ("POST", ["networks", "create"]) => ("criar rede", String::new()),
        ("POST", ["networks", "prune"]) => ("limpar redes", String::new()),
        ("POST", ["networks", id, "connect"]) => ("ligar contêiner à rede", id.to_string()),
        ("POST", ["networks", id, "disconnect"]) => ("tirar contêiner da rede", id.to_string()),
        ("DELETE", ["networks", id]) => ("remover rede", id.to_string()),
        ("POST", ["volumes", "create"]) => ("criar volume", String::new()),
        ("POST", ["volumes", "prune"]) => ("limpar volumes", String::new()),
        ("DELETE", ["volumes", name]) => ("remover volume", name.to_string()),
        ("POST", ["secrets", "create"]) => ("criar segredo", String::new()),
        ("DELETE", ["secrets", name]) => ("remover segredo", name.to_string()),
        ("POST", ["build"]) => ("construir imagem", String::new()),
        ("POST", ["build", "prune"]) => ("limpar o cache de build", String::new()),
        // O começo de um programa já foi contado quando ele foi pedido, e o
        // build novo conta por conta própria.
        _ => return None,
    };
    Some((what, on))
}

/// O que um comando do terminal muda, em palavras.
pub fn typed(command: &Cmd) -> Option<(&'static str, String)> {
    let many = |list: &[String]| list.join(", ");
    let named = |c: &crate::args::CommonRunArgs| c.name.as_ref().map_or(c.image().to_string(), |n| format!("{n} ({})", c.image()));
    Some(match command {
        Cmd::Run(a) => ("criar contêiner", named(&a.common)),
        Cmd::Create(a) => ("criar contêiner", named(&a.common)),
        Cmd::Start(a) => ("iniciar contêiner", many(&a.containers)),
        Cmd::Stop(a) => ("parar contêiner", many(&a.containers)),
        Cmd::Restart(a) => ("reiniciar contêiner", many(&a.containers)),
        Cmd::Kill(a) => ("mandar sinal ao contêiner", many(&a.containers)),
        Cmd::Rm(a) => ("remover contêiner", many(&a.containers)),
        Cmd::Pause(a) => ("pausar contêiner", many(&a.containers)),
        Cmd::Unpause(a) => ("retomar contêiner", many(&a.containers)),
        Cmd::Rename(a) => ("renomear contêiner", format!("{} para {}", a.container, a.name)),
        Cmd::Update(a) if !a.containers.is_empty() => ("mudar limites do contêiner", many(&a.containers)),
        // Só o nome do programa: o resto pode ter uma senha.
        Cmd::Exec(a) => ("abrir programa no contêiner", a.words.iter().take(2).cloned().collect::<Vec<_>>().join(": ")),
        Cmd::Attach(a) => ("ligar o terminal ao contêiner", a.container.clone()),
        Cmd::Cp(a) => ("copiar arquivos", format!("{} para {}", a.source, a.target)),
        Cmd::Commit(a) => ("guardar contêiner como imagem", a.container.clone()),
        Cmd::Export(a) => ("exportar contêiner", a.container.clone()),
        Cmd::ContainerPrune(_) => ("limpar contêineres parados", String::new()),
        Cmd::Build(a) => ("construir imagem", many(&a.tags)),
        Cmd::Pull(a) => ("baixar imagem", a.image.clone()),
        Cmd::Push(a) => ("enviar imagem", a.image.clone()),
        Cmd::Rmi(a) => ("remover imagem", many(&a.images)),
        Cmd::Tag(a) => ("dar nome à imagem", format!("{} para {}", a.source, a.target)),
        Cmd::Load(_) => ("carregar imagens", String::new()),
        Cmd::Import(_) => ("importar imagem", String::new()),
        Cmd::ImagePrune { .. } => ("limpar imagens", String::new()),
        Cmd::Login(a) => ("entrar em um registro", a.server.clone()),
        Cmd::Logout(a) => ("sair de um registro", a.server.clone()),
        Cmd::Volume(VolumeCmd::Create { name, .. }) => ("criar volume", name.clone().unwrap_or_default()),
        Cmd::Volume(VolumeCmd::Rm { names, .. }) => ("remover volume", many(names)),
        Cmd::Volume(VolumeCmd::Prune { .. }) => ("limpar volumes", String::new()),
        Cmd::Secret(SecretCmd::Create { name, trocar, .. }) => (if *trocar { "trocar segredo" } else { "criar segredo" }, name.clone()),
        Cmd::Secret(SecretCmd::Rm { names }) => ("remover segredo", many(names)),
        Cmd::Secret(SecretCmd::Key { pasta: Some(_) }) => ("mudar a chave dos segredos de lugar", String::new()),
        Cmd::Flaws(FlawsCmd::Update { distros, .. }) => ("atualizar lista de falhas", many(distros)),
        Cmd::Trust(TrustCmd::Sign { images, .. }) => ("assinar imagem", many(images)),
        Cmd::Trust(TrustCmd::Require { images, .. }) => ("exigir assinatura", images.clone()),
        Cmd::Trust(TrustCmd::Allow { images }) => ("dispensar assinatura", images.clone()),
        Cmd::Trust(TrustCmd::Rm { images }) => ("apagar regra de assinatura", images.clone()),
        Cmd::Network(NetworkCmd::Create { name, .. }) => ("criar rede", name.clone()),
        Cmd::Network(NetworkCmd::Rm { names, .. }) => ("remover rede", many(names)),
        Cmd::Network(NetworkCmd::Connect { network, container, .. }) => ("ligar contêiner à rede", format!("{container} em {network}")),
        Cmd::Network(NetworkCmd::Disconnect { network, container, .. }) => ("tirar contêiner da rede", format!("{container} de {network}")),
        Cmd::System(SystemCmd::Prune { .. }) => ("limpar tudo o que não é usado", String::new()),
        Cmd::Compose(a) => {
            let what = match &a.command {
                ComposeCmd::Up(_) => "subir projeto",
                ComposeCmd::Create(_) => "criar projeto",
                ComposeCmd::Down { .. } => "remover projeto",
                ComposeCmd::Start { .. } => "iniciar projeto",
                ComposeCmd::Stop { .. } => "parar projeto",
                ComposeCmd::Restart { .. } => "reiniciar projeto",
                ComposeCmd::Rm { .. } | ComposeCmd::Kill { .. } | ComposeCmd::Pause { .. } | ComposeCmd::Unpause { .. } | ComposeCmd::Scale { .. } | ComposeCmd::Run { .. } | ComposeCmd::Exec { .. } | ComposeCmd::Cp { .. } | ComposeCmd::Build { .. } | ComposeCmd::Pull { .. } | ComposeCmd::Push { .. } => "mexer em projeto",
                _ => return None,
            };
            (what, a.project_name.clone().unwrap_or_default())
        }
        Cmd::Hub(HubCmd::On { rede: true, .. }) => ("abrir o Hub para o time", String::new()),
        Cmd::Hub(HubCmd::On { local: true, .. }) => ("fechar o Hub para o time", String::new()),
        Cmd::Hub(HubCmd::On { .. }) => ("ligar o Hub", String::new()),
        Cmd::Hub(HubCmd::Off) => ("desligar o Hub", String::new()),
        Cmd::Hub(HubCmd::Push { image, .. }) => ("guardar imagem no Hub", image.clone()),
        Cmd::Hub(HubCmd::Rm { images }) => ("apagar imagem do Hub", many(images)),
        Cmd::Hub(HubCmd::Prune) => ("limpar o Hub", String::new()),
        Cmd::Kube(KubeCmd::On { .. }) => ("ligar o Kubernetes", String::new()),
        Cmd::Kube(KubeCmd::Off) => ("desligar o Kubernetes", String::new()),
        Cmd::Kube(KubeCmd::Reset { .. }) => ("apagar o cluster do Kubernetes", String::new()),
        Cmd::Kube(KubeCmd::Invite { .. }) => ("convidar servidor para o cluster", String::new()),
        Cmd::Kube(KubeCmd::Join { server, .. }) => ("entrar no cluster de outro servidor", server.clone()),
        Cmd::Kube(KubeCmd::Leave) => ("sair do cluster de outro servidor", String::new()),
        Cmd::Kube(KubeCmd::Apply { file, .. }) => ("aplicar arquivo do Kubernetes", file.clone()),
        Cmd::Kube(KubeCmd::Delete { .. }) => ("remover do Kubernetes", String::new()),
        Cmd::Team(c) => match c {
            TeamCmd::On { .. } => ("ligar o acesso do time", String::new()),
            TeamCmd::Off => ("desligar o acesso do time", String::new()),
            TeamCmd::Add { name, papel, equipe, .. } => ("criar usuário", format!("{name} ({}{})", papel.name(), in_team(equipe))),
            TeamCmd::Role { name, papel } => ("mudar o papel do usuário", format!("{name} ({})", papel.name())),
            TeamCmd::Group { name, equipe } => ("mudar a equipe do usuário", format!("{name}{}", in_team(equipe))),
            TeamCmd::Sso(crate::args::SsoCmd::Status) | TeamCmd::Login { .. } => return None,
            TeamCmd::Sso(crate::args::SsoCmd::Off) => ("desligar o login da empresa", String::new()),
            TeamCmd::Sso(crate::args::SsoCmd::Oidc { endereco, .. } | crate::args::SsoCmd::Ldap { endereco, .. }) => ("ligar o login da empresa", endereco.clone()),
            TeamCmd::Renew { name, .. } => ("trocar a chave do usuário", name.clone()),
            TeamCmd::Password { name, tirar: false } => ("dar senha do Hub", name.clone()),
            TeamCmd::Password { name, tirar: true } => ("tirar a senha do Hub", name.clone()),
            TeamCmd::Block { name } => ("bloquear usuário", name.clone()),
            TeamCmd::Unblock { name } => ("desbloquear usuário", name.clone()),
            TeamCmd::Rm { names } => ("remover usuário", many(names)),
            TeamCmd::Status | TeamCmd::Ls | TeamCmd::History { .. } => return None,
        },
        _ => return None,
    })
}

/// O que um pedido do aplicativo muda. Nada para os que só olham.
pub fn clicked(request: &serde_json::Value) -> Option<(&'static str, String)> {
    let get = |name: &str| request[name].as_str().unwrap_or_default().to_string();
    let both = |a: &str, between: &str, b: &str| format!("{}{between}{}", get(a), get(b));
    Some(match request["action"].as_str()? {
        "pull" => ("baixar imagem", get("image")),
        "run" if get("name").is_empty() => ("criar contêiner", get("image")),
        "run" => ("criar contêiner", format!("{} ({})", get("name"), get("image"))),
        "start" => ("iniciar contêiner", get("id")),
        "stop" => ("parar contêiner", get("id")),
        "restart" => ("reiniciar contêiner", get("id")),
        "remove" => ("remover contêiner", get("id")),
        "pause" => ("pausar contêiner", get("id")),
        "unpause" => ("retomar contêiner", get("id")),
        "terminal" => ("abrir programa no contêiner", get("id")),
        "write_file" => ("mudar um arquivo de dentro", both("id", ":", "path")),
        "remove_file" => ("apagar um arquivo de dentro", both("id", ":", "path")),
        "copy_out" => ("copiar arquivos de dentro", both("id", ":", "path")),
        "copy_in" => ("copiar arquivos para dentro", both("id", ":", "to")),
        "prune_images" => ("limpar imagens", String::new()),
        "remove_image" => ("remover imagem", get("image")),
        "create_volume" => ("criar volume", get("name")),
        "remove_volume" => ("remover volume", get("name")),
        "create_network" => ("criar rede", get("name")),
        "remove_network" => ("remover rede", get("name")),
        "compose_up" => ("subir projeto", get("file")),
        "compose_start" => ("iniciar projeto", get("project")),
        "compose_stop" => ("parar projeto", get("project")),
        "compose_restart" => ("reiniciar projeto", get("project")),
        "compose_down" => ("remover projeto", get("project")),
        "hub_send" => ("enviar imagem", get("to")),
        "login" => ("entrar em um registro", get("server")),
        "logout" => ("sair de um registro", get("server")),
        "hub_on" if request["net"] == true => ("abrir o Hub para o time", String::new()),
        "hub_on" if request["net"] == false => ("fechar o Hub para o time", String::new()),
        "hub_on" => ("ligar o Hub", String::new()),
        "hub_off" => ("desligar o Hub", String::new()),
        "hub_keep" => ("guardar imagem no Hub", get("name")),
        "flaws" if request["update"] == true => ("atualizar lista de falhas", get("image")),
        "hub_sign" => ("assinar imagem", get("image")),
        "hub_remove" => ("apagar imagem do Hub", both("name", ":", "tag")),
        "hub_prune" => ("limpar o Hub", String::new()),
        "kube_on" => ("ligar o Kubernetes", String::new()),
        "kube_off" => ("desligar o Kubernetes", String::new()),
        "kube_reset" => ("apagar o cluster do Kubernetes", String::new()),
        "kube_apply" => ("aplicar arquivo do Kubernetes", get("file")),
        "kube_delete" => ("remover do Kubernetes", both("kind", " ", "name")),
        "kube_scale" => ("mudar o número de pods", both("kind", " ", "name")),
        "kube_restart" => ("trocar os pods", both("kind", " ", "name")),
        "team_on" => ("ligar o acesso do time", String::new()),
        "team_off" => ("desligar o acesso do time", String::new()),
        "team_add" => ("criar usuário", format!("{} ({}{})", get("name"), get("role"), in_team(&get("team")))),
        "team_role" => ("mudar o papel do usuário", format!("{} ({})", get("name"), get("role"))),
        "team_group" => ("mudar a equipe do usuário", format!("{}{}", get("name"), in_team(&get("team")))),
        "team_renew" => ("trocar a chave do usuário", get("name")),
        "team_password" => ("dar senha do Hub", get("name")),
        "team_block" if request["blocked"] == true => ("bloquear usuário", get("name")),
        "team_block" => ("desbloquear usuário", get("name")),
        "team_remove" => ("remover usuário", get("name")),
        _ => return None,
    })
}

/// Muda quando há algo novo, sem precisar ler o histórico.
pub fn mark(store: &Path) -> u64 {
    (0..2).map(|n| std::fs::metadata(file(&store.join("team"), n)).map_or(0, |m| m.len())).sum()
}

/// Estes podem não voltar: o histórico anota no começo.
pub fn is_long(command: &Cmd) -> bool {
    matches!(command, Cmd::Run(_) | Cmd::Exec(_) | Cmd::Attach(_) | Cmd::Start(_) | Cmd::Compose(_))
}

fn in_team(team: &str) -> String {
    if team.is_empty() { String::new() } else { format!(", equipe {team}") }
}

/// Quem está neste terminal, com o endereço se veio por SSH.
pub fn at_terminal() -> Who {
    let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    let from = match var("SSH_CONNECTION") {
        Some(c) => format!("ssh {}", c.split(' ').next().unwrap_or("")),
        None => "terminal".into(),
    };
    let user = var("SUDO_USER").or_else(|| var("USER")).filter(|u| u != "root");
    Who::here(&user.map_or(from.clone(), |u| format!("{from}, {u}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn keeps_secrets_out() {
        let typed = |line: &str| super::typed(&crate::args::Cli::parse_from(line.split(' ')).command);
        let (what, on) = typed("rustdock run -d --name web -e SENHA=segredo nginx --token segredo").unwrap();
        assert_eq!((what, on.as_str()), ("criar contêiner", "web (nginx)"));
        assert_eq!(typed("rustdock exec web mysql -psegredo").unwrap().1, "web: mysql");
        assert_eq!(typed("rustdock login -u ana -p segredo ghcr.io").unwrap().1, "ghcr.io");
        assert!(typed("rustdock ps").is_none() && typed("rustdock logs web").is_none());
        assert!(asked("GET", &["containers", "json"]).is_none() && asked("POST", &["containers", "x", "wait"]).is_none());
        assert_eq!(asked("DELETE", &["images", "a", "b"]).unwrap().1, "a/b");
    }

    #[test]
    fn turns_the_page_and_keeps_the_order() {
        let root = std::env::temp_dir().join(format!("rd-hist-{}", rd_core::store::random_hex(6)));
        std::fs::create_dir(&root).unwrap();
        let ana = Who { name: "ana".into(), role: crate::team::Role::Leitor, team: String::new(), from: "10.0.0.2".into() };
        write(&root, &ana, "um", "a\nb\u{1b}[31m", "ok", "");
        let first = file(&root.join("team"), 0);
        std::fs::OpenOptions::new().append(true).open(&first).unwrap().write_all(b"{cortado\n").unwrap();
        // Enche o arquivo: o próximo vai para outro.
        std::fs::OpenOptions::new().write(true).open(&first).unwrap().set_len(LIMIT + 1).unwrap();
        write(&root, &Who::here("terminal"), "dois", "", "negado", "porque não");
        let all = last(&root, 10, |_| true);
        assert_eq!(all.iter().map(|e| e.what.as_str()).collect::<Vec<_>>(), ["dois", "um"]);
        assert!(!all[1].on.contains(['\n', '\u{1b}']));
        assert_eq!(last(&root, 1, |e| e.who == "ana")[0].what, "um");
        std::fs::remove_dir_all(root).unwrap();
    }
}
