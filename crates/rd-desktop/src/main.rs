#![cfg_attr(all(windows, not(feature = "roteiro")), windows_subsystem = "windows")]

mod backend;
#[cfg(windows)]
mod bridge;
#[cfg(windows)]
mod command;
mod containers;
mod detail;
mod dialogs;
#[cfg(windows)]
mod docker;
mod engine;
mod hub;
mod install;
mod kube;
mod lists;
mod markdown;
#[cfg(feature = "roteiro")]
mod script;
mod settings;
mod shell;
mod team;
mod terminal;
mod theme;
mod when;

use backend::{Connection, News, Stream, Watch};
use detail::{Detail, Heard, Tab};
use dialogs::{Dialog, NewContainer, STARTERS};
use eframe::egui::{self, Align, Frame, Layout, Margin, RichText, ScrollArea, Sense, Vec2};
use egui_phosphor::regular as ph;
use engine::Problem;
use lists::image_name;
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};
use terminal::Terminal;
use theme::Palette;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Containers,
    Images,
    Hub,
    Volumes,
    Networks,
    Kubernetes,
    Team,
    Settings,
}

/// O que fazer com o arquivo que a pessoa escolher.
#[derive(Clone, Copy)]
enum Choice {
    Compose,
    Kube,
}

/// Um pedido em andamento.
struct Job {
    id: u64,
    /// Contêiner, imagem, volume ou rede de que se trata.
    target: String,
    text: String,
    progress: Option<f32>,
    /// O motor já contou o que está fazendo: vale mostrar.
    told: bool,
}

enum Status {
    Starting,
    Ready,
    Failed(Problem),
}

enum Message {
    Prepared(u64, Result<Watch, Problem>),
    Changed(u64, News),
    Progress(u64, String, Option<f32>),
    #[cfg(windows)]
    Picked(std::path::PathBuf, Choice),
    Done(u64, Result<Value, String>),
    /// O que o Docker Hub respondeu.
    Hub(hub::Ask, u64, Result<Value, String>),
    /// O histórico do time.
    Team(Result<Value, String>),
    /// A senha nova de alguém no Hub.
    Password(Result<Value, String>),
    /// As falhas que a busca achou nesta imagem.
    Flaws(String, Result<Value, String>),
    /// A pasta escolhida para a chave de alguém.
    #[cfg(windows)]
    Folder(std::path::PathBuf),
    /// Algo para o contêiner que está aberto na tela.
    Heard(u64, Heard),
    /// Um arquivo do computador para uma pasta do contêiner.
    #[cfg(windows)]
    Bring { id: String, path: std::path::PathBuf, folder: String },
    /// Um arquivo do contêiner para uma pasta do computador.
    #[cfg(windows)]
    Take { id: String, path: String, folder: std::path::PathBuf },
    /// A versão nova já está no lugar desta.
    Updated(Result<Option<String>, String>, bool),
}

struct App {
    connection: Connection,
    draft: Connection,
    palette: Palette,
    logo: Option<egui::TextureHandle>,
    status: Status,
    /// Muda a cada nova ligação, para ignorar avisos da anterior.
    round: u64,
    watch: Option<Watch>,
    data: Value,
    /// Quanto cada contêiner gasta agora e nos últimos minutos.
    usage: Value,
    history: HashMap<String, VecDeque<(Instant, Value)>>,
    page: Page,
    /// A aba aberta na página do Kubernetes.
    view: kube::View,
    hub: hub::Model,
    team: team::Model,
    search: String,
    /// A busca do topo, que procura em tudo.
    find: String,
    finding: bool,
    only_running: bool,
    /// Linhas marcadas e projetos fechados.
    selected: BTreeSet<String>,
    closed: BTreeSet<String>,
    dialog: Option<Dialog>,
    focus: bool,
    detail: Option<Detail>,
    jobs: Vec<Job>,
    next_job: u64,
    toast: Option<(String, bool, Instant)>,
    /// A versão que abre da próxima vez.
    updated: Option<String>,
    updating: bool,
    asked: Option<Instant>,
    /// Abrir junto com o Windows.
    #[cfg(windows)]
    at_login: bool,
    tx: Sender<Message>,
    rx: Receiver<Message>,
    #[cfg(feature = "roteiro")]
    script: script::Script,
}

fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("")
}

fn size(bytes: u64) -> String {
    let (mut n, mut unit) = (bytes as f64, "B");
    for next in ["KB", "MB", "GB", "TB"] {
        if n < 1000.0 {
            break;
        }
        n /= 1000.0;
        unit = next;
    }
    if n < 10.0 && unit != "B" { format!("{n:.1} {unit}").replace('.', ",") } else { format!("{n:.0} {unit}") }
}

/// A porta do computador em `8080->80/tcp` ou `127.0.0.1:8080->80/tcp`.
fn host_port(port: &str) -> Option<&str> {
    let host = port.split_once("->")?.0;
    let number = host.rsplit(':').next()?;
    (!number.is_empty() && port.ends_with("/tcp")).then_some(number)
}

impl App {
    fn new(ctx: &egui::Context, connection: Connection) -> Self {
        let palette = if connection.light { theme::LIGHT } else { theme::DARK };
        theme::install_fonts(ctx);
        theme::apply(ctx, &palette);
        // Quem aperta devagar também quer clicar.
        ctx.options_mut(|o| o.input_options.max_click_duration = f64::INFINITY);
        let logo = image::load_from_memory(include_bytes!("../../../brand/logo.png")).ok().map(|img| {
            let img = img.resize_exact(96, 96, image::imageops::FilterType::Lanczos3).to_rgba8();
            let img = egui::ColorImage::from_rgba_unmultiplied([96, 96], &img);
            ctx.load_texture("logo", img, egui::TextureOptions::LINEAR)
        });
        let (tx, rx) = mpsc::channel();
        Self {
            draft: connection.clone(),
            connection,
            palette,
            logo,
            status: Status::Starting,
            round: 0,
            watch: None,
            data: Value::Null,
            usage: Value::Null,
            history: HashMap::new(),
            page: Page::Containers,
            view: kube::View::Pods,
            hub: hub::Model::default(),
            team: team::Model::default(),
            search: String::new(),
            find: String::new(),
            finding: false,
            only_running: false,
            selected: BTreeSet::new(),
            closed: BTreeSet::new(),
            dialog: None,
            focus: false,
            detail: None,
            jobs: Vec::new(),
            next_job: 0,
            toast: None,
            updated: None,
            updating: false,
            asked: None,
            #[cfg(windows)]
            at_login: install::starts_with_windows(),
            tx,
            rx,
            #[cfg(feature = "roteiro")]
            script: script::Script::load(),
        }
    }

    /// Prepara o motor e passa a receber cada mudança dele.
    fn connect(&mut self, ctx: &egui::Context) {
        self.round += 1;
        self.watch = None;
        self.data = Value::Null;
        self.detail = None;
        self.status = Status::Starting;
        let (round, connection, tx, ctx) = (self.round, self.connection.clone(), self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let ready = if connection.wsl { Ok(()) } else { engine::prepare() };
            #[cfg(windows)]
            if ready.is_ok() && !connection.wsl {
                docker::start();
            }
            let result = ready.and_then(|()| {
                let (tx, ctx) = (tx.clone(), ctx.clone());
                backend::watch(&connection, move |news| {
                    let _ = tx.send(Message::Changed(round, news));
                    ctx.request_repaint();
                })
                .map_err(Problem::Other)
            });
            let _ = tx.send(Message::Prepared(round, result));
            ctx.request_repaint();
        });
    }

    fn act(&mut self, ctx: &egui::Context, target: &str, doing: &str, payload: Value) {
        self.next_job += 1;
        let id = self.next_job;
        self.jobs.push(Job { id, target: target.into(), text: doing.into(), progress: None, told: false });
        let (connection, tx, ctx) = (self.connection.clone(), self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let result = backend::request(&connection, &payload, |p| {
                let done = p["done"].as_f64().map(|n| n as f32);
                let _ = tx.send(Message::Progress(id, text(p, "text").into(), done));
                ctx.request_repaint();
            });
            let _ = tx.send(Message::Done(id, result));
            ctx.request_repaint();
        });
    }

    fn ask(&self, ctx: &egui::Context, payload: Value, wrap: impl FnOnce(Result<Value, String>) -> Message + Send + 'static) {
        let (connection, tx, ctx) = (self.connection.clone(), self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(wrap(backend::request(&connection, &payload, |_| {})));
            ctx.request_repaint();
        });
    }

    fn say(&mut self, message: impl Into<String>, error: bool) {
        self.toast = Some((message.into(), error, Instant::now()));
    }

    /// Escolhe o arquivo e sobe o que ele descreve.
    fn pick(&mut self, _ctx: &egui::Context, choice: Choice) {
        #[cfg(windows)]
        {
            let (tx, ctx) = (self.tx.clone(), _ctx.clone());
            std::thread::spawn(move || {
                let (title, kind) = match choice {
                    Choice::Compose => ("Escolha o arquivo do projeto", "Compose (compose.yaml)"),
                    Choice::Kube => ("Escolha o arquivo do Kubernetes", "Kubernetes (yaml)"),
                };
                let picker = rfd::FileDialog::new().set_title(title).add_filter(kind, &["yaml", "yml"]);
                if let Some(path) = picker.pick_file() {
                    let _ = tx.send(Message::Picked(path, choice));
                    ctx.request_repaint();
                }
            });
        }
        #[cfg(not(windows))]
        self.open(match choice {
            Choice::Compose => Dialog::Name { title: "Abrir projeto", label: "Arquivo do projeto", hint: "/home/eu/loja/compose.yaml", action: "compose_up", value: String::new() },
            Choice::Kube => Dialog::Name { title: "Aplicar arquivo", label: "Arquivo do Kubernetes", hint: "/home/eu/loja/web.yaml", action: "kube_apply", value: String::new() },
        });
    }

    fn receive(&mut self, _ctx: &egui::Context) {
        while let Ok(message) = self.rx.try_recv() {
            match message {
                Message::Prepared(round, _) | Message::Changed(round, _) if round != self.round => {}
                Message::Prepared(_, Ok(watch)) => self.watch = Some(watch),
                Message::Prepared(_, Err(problem)) => self.status = Status::Failed(problem),
                Message::Changed(_, News::Usage(usage)) => self.measure(usage),
                Message::Changed(_, News::State(Ok(data))) => {
                    let config = text(&data["kube"], "config");
                    if !config.is_empty() && config != text(&self.data["kube"], "config") {
                        if let Err(e) = backend::save_kubeconfig(config) {
                            self.say(format!("Não deu para guardar o arquivo do kubectl: {e}"), true);
                        }
                    }
                    self.data = data;
                    self.status = Status::Ready;
                    let gone = |d: &Detail| !self.list("containers").iter().any(|c| text(c, "id") == d.id);
                    if self.detail.as_ref().is_some_and(gone) {
                        self.detail = None;
                    }
                }
                Message::Changed(_, News::State(Err(e))) => {
                    self.watch = None;
                    self.status = Status::Failed(Problem::Other(e));
                }
                Message::Progress(id, text, done) => {
                    if let Some(job) = self.jobs.iter_mut().find(|j| j.id == id) {
                        job.text = text;
                        job.progress = done;
                        job.told = true;
                    }
                }
                #[cfg(windows)]
                Message::Picked(path, choice) => {
                    let file = backend::linux_path(&path.to_string_lossy());
                    let (doing, action) = match choice {
                        Choice::Compose => ("Lendo o projeto", "compose_up"),
                        Choice::Kube => ("Aplicando o arquivo", "kube_apply"),
                    };
                    self.act(_ctx, "", doing, json!({"action": action, "file": file}));
                }
                Message::Done(id, result) => {
                    self.jobs.retain(|j| j.id != id);
                    if let Some(d) = &mut self.detail {
                        d.reload_files();
                    }
                    match result {
                        Ok(v) => self.say(text(&v, "message"), false),
                        Err(e) => self.say(e, true),
                    }
                }
                Message::Hub(what, serial, result) => self.heard_hub(what, serial, result),
                Message::Team(result) => self.heard_team(result),
                Message::Password(result) => self.heard_password(result),
                Message::Flaws(about, result) => {
                    // Se a janela já fechou, ninguém espera a resposta.
                    if let Some(Dialog::Flaws { image, found }) = &mut self.dialog {
                        if *image == about {
                            *found = Some(result);
                        }
                    }
                }
                #[cfg(windows)]
                Message::Folder(path) => {
                    if let Some(Dialog::Person { folder, .. }) = &mut self.dialog {
                        *folder = path.display().to_string();
                    }
                }
                Message::Heard(serial, heard) => {
                    if let Some(e) = heard.trouble().map(String::from) {
                        self.say(e, true);
                    }
                    if let Some(d) = &mut self.detail {
                        d.heard(serial, heard);
                    }
                }
                #[cfg(windows)]
                Message::Bring { id, path, folder } => self.copy_in(_ctx, &id, &path, &folder),
                #[cfg(windows)]
                Message::Take { id, path, folder } => self.take(_ctx, &id, &path, &folder),
                Message::Updated(result, manual) => {
                    self.updating = false;
                    match result {
                        Ok(Some(version)) => {
                            if manual {
                                self.say(format!("Versão {version} pronta. Reinicie para usar"), false);
                            }
                            self.updated = Some(version);
                        }
                        Ok(None) if manual => self.say("Você já está na versão mais recente", false),
                        Err(e) if manual => self.say(e, true),
                        _ => {}
                    }
                }
            }
        }
    }

    fn measure(&mut self, usage: Value) {
        const KEEP: Duration = Duration::from_secs(5 * 60 + 10);
        let empty = serde_json::Map::new();
        let now = usage["containers"].as_object().unwrap_or(&empty);
        self.history.retain(|id, _| now.contains_key(id));
        for (id, sample) in now {
            let line = self.history.entry(id.clone()).or_default();
            line.push_back((Instant::now(), sample.clone()));
            while line.front().is_some_and(|(t, _)| t.elapsed() > KEEP) {
                line.pop_front();
            }
        }
        self.usage = usage;
    }

    fn list(&self, key: &str) -> &[Value] {
        self.data[key].as_array().map_or(&[], Vec::as_slice)
    }

    fn busy(&self, target: &str) -> bool {
        self.jobs.iter().any(|j| j.target == target)
    }

    fn open(&mut self, dialog: Dialog) {
        self.dialog = Some(dialog);
        self.focus = true;
    }

    fn matches(&self, fields: &[&str]) -> bool {
        let wanted = self.search.trim().to_lowercase();
        wanted.is_empty() || fields.iter().any(|f| f.to_lowercase().contains(&wanted))
    }

    /// Procura e já põe no lugar, sem interromper: vale na próxima abertura.
    fn look_for_update(&mut self, ctx: &egui::Context, manual: bool) {
        if self.updating || self.updated.is_some() {
            return;
        }
        (self.updating, self.asked) = (true, Some(Instant::now()));
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let result = update().map_err(|e| format!("Não deu para atualizar: {e:#}"));
            let _ = tx.send(Message::Updated(result, manual));
            ctx.request_repaint();
        });
    }

    fn update_now_and_then(&mut self, ctx: &egui::Context) {
        const EVERY: Duration = Duration::from_secs(60 * 60);
        if install::is_homemade() || self.updated.is_some() {
            return;
        }
        if self.asked.is_none_or(|t| t.elapsed() >= EVERY) {
            self.look_for_update(ctx, false);
        }
        ctx.request_repaint_after(EVERY);
    }

    fn restart(&mut self, ctx: &egui::Context) {
        match install::me().ok_or_else(|| "Não deu para achar o programa".to_string()).and_then(|me| std::process::Command::new(me).spawn().map_err(|e| e.to_string())) {
            Ok(_) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            Err(e) => self.say(format!("Feche e abra de novo para atualizar. {e}"), true),
        }
    }

    fn go(&mut self, page: Page) {
        if self.unsaved() {
            return;
        }
        self.selected.clear();
        self.page = page;
        self.detail = None;
        self.search.clear();
    }

    /// O nome da página e, à direita, os botões dela.
    fn title(&mut self, ui: &mut egui::Ui, title: &str, buttons: impl FnOnce(&mut App, &mut egui::Ui)) {
        ui.horizontal(|ui| {
            ui.set_min_height(34.0);
            ui.label(theme::strong(title, 24.0));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| buttons(self, ui));
        });
        ui.add_space(8.0);
    }
}

impl eframe::App for App {
    #[cfg(feature = "roteiro")]
    fn raw_input_hook(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        self.script.play(ctx, input);
    }

    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.receive(ctx);
        self.update_now_and_then(ctx);
        self.draw(ctx);
        #[cfg(feature = "roteiro")]
        ctx.request_repaint_after(Duration::from_millis(50));
    }
}

fn menu_item(ui: &mut egui::Ui, icon: &str, label: &str) -> bool {
    let size = Vec2::new(ui.min_size().x, 32.0);
    ui.add(egui::Button::new(format!("{icon}   {label}")).frame_when_inactive(false).min_size(size)).clicked()
}

/// Ligado, ou caiu e está sendo ligado de novo: dá para parar.
fn is_on(container: &Value) -> bool {
    matches!(text(container, "status"), "running" | "restarting" | "paused")
}

/// A cor e a frase do estado de um contêiner.
fn condition(p: &Palette, c: &Value) -> (egui::Color32, String) {
    let code = c["exit_code"].as_i64().unwrap_or(0);
    match (text(c, "status"), text(c, "health")) {
        ("restarting", _) => (p.warning, "caiu, ligando de novo".into()),
        ("paused", _) => (p.warning, "pausado".into()),
        ("running", "") => (p.success, "rodando".into()),
        ("running", "healthy") => (p.success, "rodando, saudável".into()),
        ("running", "unhealthy") => (p.danger, "rodando, com problema".into()),
        ("running", _) => (p.warning, "rodando, verificando".into()),
        _ if c["stopped"].as_bool() != Some(true) && (code != 0 || !text(c, "error").is_empty()) => (p.danger, format!("parou com erro {code}")),
        _ => (p.text3, text(c, "status_label").into()),
    }
}

fn percent(n: f64) -> String {
    // A soma de nada dá -0.
    let n = n.abs();
    if n < 10.0 { format!("{n:.2}%").replace('.', ",") } else { format!("{n:.0}%") }
}

/// Baixa e troca, se houver versão nova.
fn update() -> Result<Option<String>, Box<dyn std::error::Error + Send + Sync>> {
    if install::is_homemade() {
        return Err("esta cópia foi compilada em casa".into());
    }
    let new = rd_update::check()?;
    if !new.newer {
        return Ok(None);
    }
    let me = install::me().ok_or("não achei o programa")?;
    if cfg!(windows) {
        new.install("open-rustdock-windows-x64.exe", &me)?;
    } else {
        new.install_pack("open-rustdock-linux-x64.tar.gz", &me, install::PROGRAMS)?;
    }
    install::note_version(&new.version);
    Ok(Some(new.version))
}

fn main() -> eframe::Result {
    install::me();
    #[cfg(windows)]
    match std::env::args().nth(1).as_deref() {
        Some("--desinstalar") => std::process::exit(install::uninstall(std::env::args().any(|a| a == "--quieto"))),
        Some(install::BACKGROUND) => {
            install::command();
            if engine::prepare().is_ok() {
                docker::start();
                loop {
                    std::thread::park();
                }
            }
            return Ok(());
        }
        _ => {}
    }
    if install::first_run() {
        return Ok(());
    }
    if let Some(me) = install::me().filter(|_| !install::is_homemade()) {
        rd_update::clean(&me);
    }
    #[cfg(windows)]
    install::command();
    let icon = image::load_from_memory(include_bytes!("../../../brand/logo.png")).ok().map(|img| {
        let rgba = img.resize_exact(64, 64, image::imageops::FilterType::Lanczos3).to_rgba8();
        egui::IconData { rgba: rgba.into_raw(), width: 64, height: 64 }
    });
    let mut viewport = egui::ViewportBuilder::default().with_inner_size([1180.0, 740.0]).with_min_inner_size([760.0, 500.0]);
    #[cfg(feature = "roteiro")]
    {
        viewport = viewport.with_position(script::place()).with_active(false).with_taskbar(false);
    }
    if let Some(icon) = icon {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions { viewport, ..Default::default() };
    eframe::run_native("Open RustDock", options, Box::new(|cc| {
        let mut app = App::new(&cc.egui_ctx, backend::load());
        app.connect(&cc.egui_ctx);
        Ok(Box::new(app))
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_port_to_open() {
        assert_eq!(host_port("8080->80/tcp"), Some("8080"));
        assert_eq!(host_port("127.0.0.1:3000->3000/tcp"), Some("3000"));
        assert_eq!(host_port("80/tcp"), None);
    }

    #[test]
    fn says_how_each_container_is() {
        let say = |c: Value| condition(&theme::DARK, &c).1;
        assert_eq!(say(json!({"status": "running", "health": "unhealthy"})), "rodando, com problema");
        assert_eq!(say(json!({"status": "exited", "exit_code": 3})), "parou com erro 3");
        // Parado pela pessoa: o código do sinal não é um erro.
        assert_eq!(say(json!({"status": "exited", "exit_code": 137, "stopped": true, "status_label": "parado"})), "parado");
        assert_eq!((percent(0.5), percent(153.2)), ("0,50%".into(), "153%".into()));
    }

    #[test]
    fn checks_the_form_before_asking_the_engine() {
        let ok = NewContainer { image: "nginx".into(), host_port: "8080".into(), port: "80".into(), folder: r"C:\site".into(), target: "/w".into(), ..Default::default() };
        let v = ok.payload(true).unwrap();
        assert_eq!(v["ports"][0], "127.0.0.1:8080:80");
        assert_eq!(v["volumes"][0], "/mnt/c/site:/w");
        assert!(NewContainer::default().payload(true).is_err());
        assert!(NewContainer { port: String::new(), ..ok.clone() }.payload(true).is_err());
        assert!(NewContainer { port: "70000".into(), ..ok.clone() }.payload(true).is_err());
        assert!(NewContainer { env: "SEM_VALOR".into(), ..ok }.payload(true).is_err());
    }

    /// Toda página e toda janelinha tem que desenhar, sem travar nem quebrar.
    #[test]
    fn every_screen_draws() {
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx, Connection::default());
        let show = |app: &mut App| {
            for _ in 0..3 {
                let _ = ctx.run(egui::RawInput::default(), |ctx| app.draw(ctx));
            }
        };
        show(&mut app);
        app.status = Status::Failed(Problem::NoWsl);
        show(&mut app);
        app.status = Status::Ready;
        let full = json!({
            "info": {"version": "1", "kernel": "6"},
            "containers": [
                {"id": "a", "name": "site", "image": "nginx", "status": "running", "ports": ["8080->80/tcp"]},
                {"id": "b", "name": "banco", "image": "postgres", "status": "exited", "status_label": "parado", "exit_code": 1, "ports": []},
                {"id": "c", "name": "loja-web-1", "image": "web", "status": "running", "health": "healthy", "project": "loja", "ports": []},
                {"id": "d", "name": "loja-db-1", "image": "db", "status": "exited", "status_label": "parado", "project": "loja", "ports": []},
            ],
            "images": [{"name": "nginx", "tag": "alpine", "size": 5}],
            "volumes": [{"name": "dados", "size": 5, "in_use": 1, "created": "2026-01-01T00:00:00Z"}],
            "networks": [{"name": "bridge", "builtin": true, "subnet": "172.17.0.0/16"}, {"name": "loja"}],
            "account": "eu",
            "hub": {"state": "on", "address": "localhost:5000", "size": 7, "loose": 3, "repos": [{"name": "loja", "tags": [{"name": "1", "size": 5}]}]},
            "team": {"state": "on", "port": 2376, "open": false, "history": 1, "users": [{"name": "ana", "role": "operador", "team": "loja", "until": "2027-12-31"}, {"name": "rui", "role": "leitor", "blocked": true, "until": "2027-12-31"}]},
            "kube": {
                "state": "on", "address": "https://127.0.0.1:6443",
                "pods": [{"name": "web-1", "ns": "default", "status": "Running", "ready": 1, "wanted": 1, "restarts": 0, "container": "a"}, {"name": "x", "ns": "a", "status": "CrashLoopBackOff"}],
                "loads": [{"kind": "Deployment", "name": "web", "ns": "default", "ready": 1, "wanted": 2, "images": "nginx"}, {"kind": "CronJob", "name": "copia", "ns": "a", "schedule": "0 3 * * *"}],
                "services": [{"name": "web", "ns": "default", "type": "NodePort", "ip": "10.96.0.9", "ports": [{"port": 80, "node": 30080, "protocol": "TCP"}, {"port": 53, "protocol": "UDP"}]}],
            },
        });
        let usage = |n: u64| json!({"cpus": 4, "memory": 8_000_000_000u64, "containers": {"a": {"cpu": 1.5, "memory": n, "limit": 9, "received": n}}});
        app.measure(usage(1));
        app.measure(usage(2));
        for data in [Value::Null, full] {
            app.data = data;
            for page in [Page::Containers, Page::Images, Page::Volumes, Page::Networks, Page::Kubernetes, Page::Team, Page::Settings] {
                app.go(page);
                show(&mut app);
            }
        }
        app.page = Page::Hub;
        for (open, about) in [(false, false), (false, true), (true, false), (true, true)] {
            app.pretend_hub(open, about);
            for tab in [hub::Tab::Explore, hub::Tab::Account, hub::Tab::Mine] {
                app.hub.tab = tab;
                show(&mut app);
            }
        }
        app.pretend_hub(false, false);
        for state in ["off", "waiting", "error"] {
            app.data["hub"]["state"] = json!(state);
            show(&mut app);
        }
        app.page = Page::Team;
        for state in ["on", "off", "waiting", "error"] {
            app.data["team"]["state"] = json!(state);
            show(&mut app);
        }
        app.team.tab = team::Tab::Past;
        for past in [Err("x".into()), Ok(json!([])), Ok(json!([{"who": "ana", "at": "2026-12-31T00:00:00Z", "what": "parar contêiner", "on": "web", "result": "negado", "why": "é leitor"}, {"result": "ok"}]))] {
            app.heard_team(past);
            show(&mut app);
        }
        app.page = Page::Kubernetes;
        for view in [kube::View::Pods, kube::View::Loads, kube::View::Services] {
            app.view = view;
            show(&mut app);
        }
        for state in ["off", "starting", "stopping", "waiting", "error"] {
            app.data["kube"]["state"] = json!(state);
            show(&mut app);
        }
        app.page = Page::Containers;
        app.selected.insert("a".into());
        app.closed.insert("loja".into());
        show(&mut app);
        for id in ["a", "b"] {
            for (tab, _) in detail::TABS {
                app.show_detail(id, tab);
                show(&mut app);
            }
        }
        let serial = app.next_job;
        app.show_detail("b", Tab::Files);
        for heard in [
            Heard::Files("/".into(), Ok(json!([{"name": "etc", "folder": true, "mode": 0o040755}, {"name": "sh", "link": "bin", "mode": 0o120777}]))),
            Heard::Text("/a".into(), Ok(json!({"text": "oi"}))),
        ] {
            app.detail.as_mut().unwrap().heard(serial, heard);
            show(&mut app);
        }
        assert!(!app.unsaved());
        app.detail = None;
        (app.find, app.finding) = ("e".into(), true);
        show(&mut app);
        for dialog in [
            Dialog::New(Box::default()),
            Dialog::New(Box::new(NewContainer { env: "A=".into(), ..Default::default() })),
            Dialog::Name { title: "t", label: "l", hint: "h", action: "pull", value: String::new() },
            Dialog::login(),
            Dialog::Person { name: String::new(), role: "operador", team: "loja".into(), folder: "x".into(), renew: false },
            Dialog::Group { name: "ana".into(), team: "loja".into() },
            Dialog::HubPassword { name: "ana".into(), had: true, given: Value::Null },
            Dialog::Flaws { image: "web".into(), found: None },
            Dialog::Flaws { image: "web".into(), found: Some(Err("não deu".into())) },
            Dialog::Flaws { image: "web".into(), found: Some(Ok(json!({"missing": "Debian", "megabytes": 100}))) },
            Dialog::Flaws { image: "web".into(), found: Some(Ok(json!({"name": "Debian", "summary": "1 alta", "old": 9, "report": {"release": "12", "packages": 3, "date": "2026-12-30T00:00:00Z", "flaws": [{"id": "CVE-2026-1", "level": "high", "score": 7.5, "about": "Um problema", "package": "openssl", "version": "1", "fixed": "2"}, {"id": "CVE-2026-2", "level": "unknown", "score": null, "about": "", "package": "zlib", "version": "1", "fixed": ""}]}}))) },
            Dialog::HubPassword { name: "ana".into(), had: false, given: json!({"password": "rdh_0", "address": "10.0.0.5:5443", "print": "00"}) },
            Dialog::Person { name: "ana".into(), role: "", team: String::new(), folder: "x".into(), renew: true },
            app.sending("nginx:alpine", dialogs::Target::Mine),
            app.sending("", dialogs::Target::DockerHub),
            Dialog::Confirm { title: "t".into(), text: "x".into(), yes: "s", payloads: vec![] },
        ] {
            app.open(dialog);
            show(&mut app);
        }
    }

    /// Clicar no nome abre o contêiner, esteja ele em que linha estiver.
    #[test]
    fn a_click_on_the_name_opens_it() {
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx, Connection::default());
        app.status = Status::Ready;
        app.data = json!({"containers": [{"id": "a", "name": "relatorio", "status": "running"}, {"id": "b", "name": "loja-web-1", "project": "loja", "status": "running"}]});
        let (mut opened, mut time) = (BTreeSet::new(), 0.0);
        for y in (240..560).step_by(8) {
            let pos = egui::pos2(320.0, y as f32);
            let button = |pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
            for events in [vec![egui::Event::PointerMoved(pos)], vec![button(true)], vec![], vec![button(false)], vec![]] {
                // Tempo de a dica aparecer no meio do clique.
                time += 0.6;
                let input = egui::RawInput { time: Some(time), screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(1180.0, 740.0))), events, ..Default::default() };
                let _ = ctx.run(input, |ctx| app.draw(ctx));
            }
            opened.extend(app.detail.take().map(|d| d.id));
            app.closed.clear();
        }
        assert_eq!(opened, BTreeSet::from(["a".into(), "b".into()]));
    }

    #[test]
    fn sizes_read_like_the_rest_of_the_system() {
        assert_eq!((size(900), size(8_400_000), size(52_000_000)), ("900 B".into(), "8,4 MB".into(), "52 MB".into()));
    }
}
