#![cfg_attr(all(windows, not(feature = "roteiro")), windows_subsystem = "windows")]

mod backend;
#[cfg(windows)]
mod docker;
mod engine;
mod install;
#[cfg(feature = "roteiro")]
mod script;
mod theme;

use backend::{Connection, Watch};
use eframe::egui::{self, Align, Frame, Layout, Margin, RichText, ScrollArea, Sense, Vec2};
use egui_phosphor::regular as ph;
use engine::Problem;
use serde_json::{json, Value};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};
use theme::Palette;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Containers,
    Images,
    Volumes,
    Networks,
    Settings,
}

/// Imagens prontas para quem está começando: imagem, porta, para que serve.
const STARTERS: [(&str, &str, &str, &str); 3] = [
    ("nginx:alpine", "8080:80", "Site", "Servidor web nginx"),
    ("postgres:17-alpine", "5432:5432", "Banco de dados", "PostgreSQL"),
    ("redis:alpine", "6379:6379", "Memória rápida", "Redis"),
];

#[derive(Clone, Default)]
struct NewContainer {
    image: String,
    name: String,
    host_port: String,
    port: String,
    env: String,
    folder: String,
    target: String,
    network: String,
    command: String,
    always_on: bool,
}

enum Dialog {
    New(Box<NewContainer>),
    Name { title: &'static str, label: &'static str, hint: &'static str, action: &'static str, value: String },
    Confirm { title: String, text: String, payload: Value },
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

struct Detail {
    id: String,
    logs: String,
    asked: Option<Instant>,
    waiting: bool,
    full: Option<String>,
}

enum Status {
    Starting,
    Ready,
    Failed(Problem),
}

enum Message {
    Prepared(u64, Result<Watch, Problem>),
    Changed(u64, Result<Value, String>),
    Progress(u64, String, Option<f32>),
    /// O arquivo de projeto escolhido.
    #[cfg(windows)]
    Picked(std::path::PathBuf),
    Done(u64, Result<Value, String>),
    Logs(String, Result<Value, String>),
    Inspect(String, Result<Value, String>),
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
    page: Page,
    search: String,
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

impl NewContainer {
    fn payload(&self, windows: bool) -> Result<Value, String> {
        if self.image.trim().is_empty() {
            return Err("Diga qual imagem usar".into());
        }
        let (host, port) = (self.host_port.trim(), self.port.trim());
        let mut ports = Vec::new();
        match (host.is_empty(), port.is_empty()) {
            (true, true) => {}
            (false, false) => {
                for n in [host, port] {
                    if n.parse::<u16>().ok().filter(|n| *n > 0).is_none() {
                        return Err(format!("{n} não é uma porta. Use um número de 1 a 65535"));
                    }
                }
                ports.push(format!("127.0.0.1:{host}:{port}"));
            }
            _ => return Err("Preencha as duas portas ou nenhuma".into()),
        }
        let (folder, target) = (self.folder.trim(), self.target.trim());
        let volumes: Vec<String> = match (folder.is_empty(), target.is_empty()) {
            (true, true) => Vec::new(),
            (false, false) => {
                let folder = if windows { backend::linux_path(folder) } else { folder.to_string() };
                vec![format!("{folder}:{target}")]
            }
            _ => return Err("Preencha a pasta do computador e a do contêiner, ou nenhuma".into()),
        };
        let env: Vec<&str> = self.env.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        if let Some(bad) = env.iter().find(|l| !l.contains('=')) {
            return Err(format!("Escreva a variável assim: NOME=valor (está {bad})"));
        }
        Ok(json!({
            "action": "run", "image": self.image.trim(), "name": self.name.trim(), "ports": ports, "env": env,
            "volumes": volumes, "network": self.network, "always_on": self.always_on, "command": self.command,
        }))
    }
}

impl App {
    fn new(ctx: &egui::Context, connection: Connection) -> Self {
        let palette = if connection.light { theme::LIGHT } else { theme::DARK };
        theme::install_fonts(ctx);
        theme::apply(ctx, &palette);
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
            page: Page::Containers,
            search: String::new(),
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
                backend::watch(&connection, move |state| {
                    let _ = tx.send(Message::Changed(round, state));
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

    /// Escolhe o arquivo do Compose e sobe o que ele descreve.
    fn open_project(&mut self, _ctx: &egui::Context) {
        #[cfg(windows)]
        {
            let (tx, ctx) = (self.tx.clone(), _ctx.clone());
            std::thread::spawn(move || {
                let picker = rfd::FileDialog::new().set_title("Escolha o arquivo do projeto").add_filter("Compose (compose.yaml)", &["yaml", "yml"]);
                if let Some(path) = picker.pick_file() {
                    let _ = tx.send(Message::Picked(path));
                    ctx.request_repaint();
                }
            });
        }
        #[cfg(not(windows))]
        self.open(Dialog::Name { title: "Abrir projeto", label: "Arquivo do projeto", hint: "/home/eu/loja/compose.yaml", action: "compose_up", value: String::new() });
    }

    fn receive(&mut self, _ctx: &egui::Context) {
        while let Ok(message) = self.rx.try_recv() {
            match message {
                Message::Prepared(round, _) | Message::Changed(round, _) if round != self.round => {}
                Message::Prepared(_, Ok(watch)) => self.watch = Some(watch),
                Message::Prepared(_, Err(problem)) => self.status = Status::Failed(problem),
                Message::Changed(_, Ok(data)) => {
                    self.data = data;
                    self.status = Status::Ready;
                    let gone = |d: &Detail| !self.list("containers").iter().any(|c| text(c, "id") == d.id);
                    if self.detail.as_ref().is_some_and(gone) {
                        self.detail = None;
                    }
                }
                Message::Changed(_, Err(e)) => {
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
                Message::Picked(path) => {
                    let file = backend::linux_path(&path.to_string_lossy());
                    self.act(_ctx, "", "Lendo o projeto", json!({"action": "compose_up", "file": file}));
                }
                Message::Done(id, result) => {
                    self.jobs.retain(|j| j.id != id);
                    match result {
                        Ok(v) => self.say(text(&v, "message"), false),
                        Err(e) => self.say(e, true),
                    }
                }
                Message::Logs(id, result) => {
                    if let Some(d) = self.detail.as_mut().filter(|d| d.id == id) {
                        d.waiting = false;
                        match result {
                            Ok(v) => d.logs = text(&v, "text").into(),
                            Err(e) => d.logs = e,
                        }
                    }
                }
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
                Message::Inspect(id, result) => {
                    if let Some(d) = self.detail.as_mut().filter(|d| d.id == id) {
                        d.full = Some(match result {
                            Ok(v) => serde_json::to_string_pretty(&v).unwrap_or_default(),
                            Err(e) => e,
                        });
                    }
                }
            }
        }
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

    fn sidebar(&mut self, ui: &mut egui::Ui) {
        let p = self.palette;
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            if let Some(logo) = &self.logo {
                ui.image((logo.id(), Vec2::splat(34.0)));
            }
            ui.label(theme::strong("Open RustDock", 15.0));
        });
        ui.add_space(18.0);
        ui.spacing_mut().item_spacing.y = 3.0;
        for (page, icon, name, key) in [
            (Page::Containers, ph::CUBE, "Contêineres", "containers"),
            (Page::Images, ph::STACK, "Imagens", "images"),
            (Page::Volumes, ph::DATABASE, "Volumes", "volumes"),
            (Page::Networks, ph::SHARE_NETWORK, "Redes", "networks"),
        ] {
            let selected = self.page == page;
            if theme::nav(ui, &p, icon, name, self.list(key).len(), selected).clicked() {
                self.go(page);
            }
        }
        ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.add_space(8.0);
                let (color, label) = match self.status {
                    Status::Ready => (p.success, "Motor ligado"),
                    Status::Starting => (p.warning, "Ligando o motor"),
                    Status::Failed(_) => (p.danger, "Motor desligado"),
                };
                theme::dot(ui, color);
                ui.label(theme::note(&p, label));
            });
            ui.add_space(6.0);
            if theme::nav(ui, &p, ph::GEAR_SIX, "Ajustes", 0, self.page == Page::Settings).clicked() {
                self.go(Page::Settings);
            }
            if let Some(version) = &self.updated {
                let text = format!("Versão {version} pronta");
                if theme::nav(ui, &p, ph::ARROW_CLOCKWISE, "Reiniciar e atualizar", 0, false).on_hover_text(text).clicked() {
                    self.restart(ui.ctx());
                }
            }
        });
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
        self.page = page;
        self.detail = None;
        self.search.clear();
    }

    /// Título, busca e o botão principal da página.
    fn header(&mut self, ui: &mut egui::Ui, title: &str, action: Option<(&str, Dialog)>) {
        let p = self.palette;
        ui.horizontal(|ui| {
            ui.label(theme::strong(title, 24.0));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if let Some((label, dialog)) = action {
                    if theme::primary(ui, ph::PLUS, label).clicked() {
                        self.open(dialog);
                    }
                    if self.page == Page::Containers {
                        let button = theme::secondary(ui, &p, ph::FOLDER_OPEN, "Abrir projeto");
                        if button.on_hover_text("Sobe os contêineres de um compose.yaml").clicked() {
                            let ctx = ui.ctx().clone();
                            self.open_project(&ctx);
                        }
                    }
                    ui.add(
                        egui::TextEdit::singleline(&mut self.search)
                            .hint_text(RichText::new(format!("{}  Buscar", ph::MAGNIFYING_GLASS)).color(p.text3))
                            .margin(Margin::symmetric(10, 7))
                            .desired_width(190.0),
                    );
                }
            });
        });
        ui.add_space(12.0);
    }

    fn containers(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        self.header(ui, "Contêineres", Some(("Novo", Dialog::New(Box::default()))));
        let items = self.list("containers").to_vec();
        if items.is_empty() {
            return self.welcome(ui);
        }
        let found: Vec<&Value> =
            items.iter().filter(|c| self.matches(&[text(c, "name"), text(c, "image"), text(c, "project")])).collect();
        let mut done: Vec<&str> = Vec::new();
        for c in &found {
            let project = text(c, "project");
            if project.is_empty() {
                self.container(ui, ctx, c);
            } else if !done.contains(&project) {
                done.push(project);
                let all: Vec<&Value> = items.iter().filter(|c| text(c, "project") == project).collect();
                self.project(ui, ctx, project, &all);
                Frame::new().inner_margin(Margin { left: 24, ..Margin::ZERO }).show(ui, |ui| {
                    for c in found.iter().filter(|c| text(c, "project") == project) {
                        self.container(ui, ctx, c);
                    }
                });
            }
        }
        self.nothing_found(ui, found.len());
    }

    /// A linha de um projeto do Compose, que mexe em todos os contêineres dele.
    fn project(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, name: &str, all: &[&Value]) {
        let p = self.palette;
        let on = all.iter().filter(|c| is_on(c)).count();
        let busy = self.busy(name);
        let order = |action: &str| json!({"action": action, "project": name});
        theme::card(&p).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.set_min_height(38.0);
                ui.label(RichText::new(ph::STACK_SIMPLE).size(20.0).color(p.primary_ink));
                ui.add_space(4.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add_enabled_ui(!busy, |ui| {
                        let more = theme::icon(ui, &p, ph::DOTS_THREE_VERTICAL, "Mais");
                        egui::Popup::menu(&more).show(|ui| {
                            ui.set_min_width(220.0);
                            if menu_item(ui, ph::ARROWS_CLOCKWISE, "Aplicar mudanças do arquivo") {
                                self.act(ctx, name, "Atualizando", order("compose_up"));
                            }
                            if on > 0 && menu_item(ui, ph::ARROW_CLOCKWISE, "Reiniciar tudo") {
                                self.act(ctx, name, "Reiniciando", order("compose_restart"));
                            }
                            if menu_item(ui, ph::TRASH, "Remover projeto") {
                                self.open(Dialog::Confirm {
                                    title: format!("Remover o projeto {name}?"),
                                    text: "Os contêineres e as redes dele são apagados. O arquivo, as imagens e os volumes com os dados ficam.".into(),
                                    payload: order("compose_down"),
                                });
                            }
                        });
                        if on > 0 && theme::icon(ui, &p, ph::STOP, "Parar tudo").clicked() {
                            self.act(ctx, name, "Parando", order("compose_stop"));
                        }
                        if on < all.len() && theme::icon(ui, &p, ph::PLAY, "Iniciar tudo").clicked() {
                            self.act(ctx, name, "Iniciando", order("compose_start"));
                        }
                    });
                    if busy {
                        ui.add(egui::Spinner::new().size(18.0).color(p.primary));
                    }
                    ui.with_layout(Layout::top_down(Align::Min), |ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        ui.add(egui::Label::new(theme::strong(name, 15.0)).truncate());
                        ui.add(egui::Label::new(theme::muted(&p, format!("Projeto  ·  {on} de {} rodando", all.len()))).truncate());
                    });
                });
            });
        });
    }

    fn container(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, c: &Value) {
        let p = self.palette;
        let (id, name, image) = (text(c, "id"), text(c, "name"), text(c, "image"));
        {
            let running = is_on(c);
            let busy = self.busy(id) || !text(c, "project").is_empty() && self.busy(text(c, "project"));
            theme::card(&p).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.set_min_height(38.0);
                    let failed = !running && !c["stopped"].as_bool().unwrap_or(false) && (c["exit_code"].as_i64().unwrap_or(0) != 0 || !text(c, "error").is_empty());
                    theme::dot(ui, if running { p.success } else if failed { p.danger } else { p.text3 });
                    ui.add_space(4.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.add_enabled_ui(!busy, |ui| self.container_buttons(ui, ctx, c, running));
                        if busy {
                            ui.add(egui::Spinner::new().size(18.0).color(p.primary));
                        }
                        ui.with_layout(Layout::top_down(Align::Min), |ui| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            let title = ui.add(egui::Label::new(theme::strong(name, 15.0)).truncate().sense(Sense::click()));
                            if title.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                self.show_detail(id);
                            }
                            let state = if text(c, "status") == "restarting" {
                                "caiu, ligando de novo".to_string()
                            } else if running {
                                match text(c, "health") {
                                    "" => "rodando".to_string(),
                                    "healthy" => "rodando, saudável".to_string(),
                                    "unhealthy" => "rodando, com problema".to_string(),
                                    _ => "rodando, verificando".to_string(),
                                }
                            } else if failed {
                                format!("parou com erro {}", c["exit_code"].as_i64().unwrap_or(1))
                            } else {
                                text(c, "status_label").to_string()
                            };
                            ui.add(egui::Label::new(theme::muted(&p, format!("{image}  ·  {state}"))).truncate());
                        });
                    });
                });
            });
        }
    }

    /// Da direita para a esquerda, na ordem em que aparecem.
    fn container_buttons(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, c: &Value, running: bool) {
        let p = self.palette;
        let (id, name) = (text(c, "id"), text(c, "name"));
        let more = theme::icon(ui, &p, ph::DOTS_THREE_VERTICAL, "Mais");
        egui::Popup::menu(&more).show(|ui| {
            ui.set_min_width(170.0);
            if running && menu_item(ui, ph::ARROW_CLOCKWISE, "Reiniciar") {
                self.act(ctx, id, "Reiniciando", json!({"action": "restart", "id": id}));
            }
            #[cfg(windows)]
            if running && menu_item(ui, ph::TERMINAL_WINDOW, "Abrir terminal") {
                if let Err(e) = backend::terminal(&self.connection, id) {
                    self.say(e, true);
                }
            }
            if menu_item(ui, ph::TRASH, "Remover") {
                self.open(Dialog::Confirm {
                    title: format!("Remover {name}?"),
                    text: "O que estiver só dentro do contêiner é apagado. Os volumes e as pastas ligadas ficam.".into(),
                    payload: json!({"action": "remove", "id": id}),
                });
            }
        });
        if theme::icon(ui, &p, ph::ARTICLE, "Registros").clicked() {
            self.show_detail(id);
        }
        if running {
            if theme::icon(ui, &p, ph::STOP, "Parar").clicked() {
                self.act(ctx, id, "Parando", json!({"action": "stop", "id": id}));
            }
            for port in c["ports"].as_array().into_iter().flatten().filter_map(|v| host_port(v.as_str()?)).take(1) {
                if theme::secondary(ui, &p, ph::ARROW_SQUARE_OUT, &format!("Abrir :{port}")).clicked() {
                    ctx.open_url(egui::OpenUrl::new_tab(format!("http://localhost:{port}")));
                }
            }
        } else if theme::icon(ui, &p, ph::PLAY, "Iniciar").clicked() {
            self.act(ctx, id, "Iniciando", json!({"action": "start", "id": id}));
        }
    }

    fn show_detail(&mut self, id: &str) {
        self.detail = Some(Detail { id: id.into(), logs: String::new(), asked: None, waiting: false, full: None });
    }

    fn welcome(&mut self, ui: &mut egui::Ui) {
        let p = self.palette;
        ui.add_space(36.0);
        ui.vertical_centered(|ui| {
            ui.label(RichText::new(ph::CUBE).size(44.0).color(p.primary_ink));
            ui.label(theme::strong("Crie seu primeiro contêiner", 18.0));
            ui.label(theme::muted(&p, "Escolha um pronto, clique em Novo para usar qualquer imagem ou abra um projeto do Compose."));
        });
        ui.add_space(20.0);
        ui.columns(3, |cols| {
            for (ui, (image, ports, title, about)) in cols.iter_mut().zip(STARTERS) {
                let card = theme::card(&p).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(theme::strong(title, 15.0));
                    ui.label(theme::muted(&p, about));
                });
                let card = card.response.interact(Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
                if card.hovered() {
                    ui.painter().rect_stroke(card.rect, 12.0, egui::Stroke::new(1.0_f32, p.primary), egui::StrokeKind::Inside);
                }
                if card.clicked() {
                    let (host, port) = ports.split_once(':').unwrap_or_default();
                    let password = if image.starts_with("postgres") { "POSTGRES_PASSWORD=" } else { "" };
                    self.open(Dialog::New(Box::new(NewContainer {
                        image: image.into(),
                        host_port: host.into(),
                        port: port.into(),
                        env: password.into(),
                        ..Default::default()
                    })));
                }
            }
        });
    }

    fn nothing_found(&self, ui: &mut egui::Ui, shown: usize) {
        if shown == 0 {
            ui.add_space(40.0);
            ui.vertical_centered(|ui| ui.label(theme::muted(&self.palette, "Nada encontrado com essa busca.")));
        }
    }

    /// Imagens, volumes e redes: uma linha com nome, detalhe e remover.
    fn simple_list(&mut self, ui: &mut egui::Ui) {
        let p = self.palette;
        let (title, key, button, dialog, empty) = match self.page {
            Page::Images => (
                "Imagens",
                "images",
                "Baixar",
                Dialog::Name { title: "Baixar imagem", label: "Imagem", hint: "ubuntu:24.04", action: "pull", value: String::new() },
                "As imagens que você baixar aparecem aqui.",
            ),
            Page::Volumes => (
                "Volumes",
                "volumes",
                "Novo",
                Dialog::Name { title: "Novo volume", label: "Nome", hint: "dados-do-banco", action: "create_volume", value: String::new() },
                "Um volume guarda dados que continuam existindo quando o contêiner é removido.",
            ),
            _ => (
                "Redes",
                "networks",
                "Nova",
                Dialog::Name { title: "Nova rede", label: "Nome", hint: "minha-rede", action: "create_network", value: String::new() },
                "Contêineres na mesma rede se encontram pelo nome.",
            ),
        };
        self.header(ui, title, Some((button, dialog)));
        let items = self.list(key).to_vec();
        if items.is_empty() {
            ui.add_space(40.0);
            ui.vertical_centered(|ui| ui.label(theme::muted(&p, empty)));
            return;
        }
        let mut shown = 0;
        for v in &items {
            let (name, about, payload, warning) = match self.page {
                Page::Images => {
                    let name = format!("{}:{}", text(v, "name"), text(v, "tag"));
                    let payload = json!({"action": "remove_image", "image": name});
                    (name, size(v["size"].as_u64().unwrap_or(0)), Some(payload), "Dá para baixar de novo quando precisar.")
                }
                Page::Volumes => {
                    let used = match v["in_use"].as_u64().unwrap_or(0) {
                        0 => "sem uso".to_string(),
                        1 => "usado por 1 contêiner".to_string(),
                        n => format!("usado por {n} contêineres"),
                    };
                    let about = format!("{}  ·  {used}", size(v["size"].as_u64().unwrap_or(0)));
                    let payload = json!({"action": "remove_volume", "name": text(v, "name")});
                    (text(v, "name").to_string(), about, Some(payload), "Os dados guardados nele são apagados de vez.")
                }
                _ => {
                    let builtin = v["builtin"].as_bool().unwrap_or(false);
                    let about = match (text(v, "name"), v["subnet"].as_str()) {
                        ("host", _) => "usa a rede do próprio computador".to_string(),
                        ("none", _) => "sem rede".to_string(),
                        (_, Some(subnet)) if builtin => format!("padrão  ·  {subnet}"),
                        (_, subnet) => subnet.unwrap_or("").to_string(),
                    };
                    let payload = (!builtin).then(|| json!({"action": "remove_network", "name": text(v, "name")}));
                    (text(v, "name").to_string(), about, payload, "Os contêineres não são removidos.")
                }
            };
            if !self.matches(&[&name]) {
                continue;
            }
            shown += 1;
            let busy = self.busy(&name);
            theme::card(&p).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.set_min_height(38.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if busy {
                            ui.add(egui::Spinner::new().size(18.0).color(p.primary));
                        } else if let Some(payload) = payload {
                            if theme::icon(ui, &p, ph::TRASH, "Remover").clicked() {
                                self.open(Dialog::Confirm { title: format!("Remover {name}?"), text: warning.into(), payload });
                            }
                        }
                        if self.page == Page::Images && theme::secondary(ui, &p, ph::PLAY, "Usar").clicked() {
                            self.open(Dialog::New(Box::new(NewContainer { image: name.clone(), ..Default::default() })));
                        }
                        ui.with_layout(Layout::top_down(Align::Min), |ui| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            ui.add(egui::Label::new(theme::strong(&name, 15.0)).truncate());
                            ui.add(egui::Label::new(theme::muted(&p, about)).truncate());
                        });
                    });
                });
            });
        }
        self.nothing_found(ui, shown);
    }

    fn detail(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let p = self.palette;
        let Some(id) = self.detail.as_ref().map(|d| d.id.clone()) else { return };
        let Some(c) = self.list("containers").iter().find(|c| text(c, "id") == id).cloned() else { return };
        let running = is_on(&c);
        ui.horizontal(|ui| {
            if theme::icon(ui, &p, ph::ARROW_LEFT, "Voltar").clicked() {
                self.detail = None;
            }
            theme::dot(ui, if running { p.success } else { p.text3 });
            ui.label(theme::strong(text(&c, "name"), 20.0));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let busy = self.busy(&id);
                ui.add_enabled_ui(!busy, |ui| self.container_buttons(ui, ctx, &c, running));
            });
        });
        let Some(d) = self.detail.as_mut() else { return };
        ui.add_space(4.0);
        let mut inspect = false;
        ui.horizontal(|ui| {
            if ui.selectable_label(d.full.is_none(), "Registros").clicked() {
                d.full = None;
            }
            if ui.selectable_label(d.full.is_some(), "Detalhes").clicked() && d.full.is_none() {
                d.full = Some("Carregando...".into());
                inspect = true;
            }
        });
        if inspect {
            let asked = id.clone();
            self.ask(ctx, json!({"action": "inspect", "id": id}), move |r| Message::Inspect(asked, r));
        }
        let Some(d) = self.detail.as_mut() else { return };
        // Ao vivo enquanto roda; parado, basta ler uma vez.
        let stale = d.asked.is_none_or(|t| running && t.elapsed() > Duration::from_millis(1500));
        let read = d.full.is_none() && stale && !d.waiting;
        if read {
            d.waiting = true;
            d.asked = Some(Instant::now());
        }
        let shown = match (&d.full, d.logs.is_empty()) {
            (Some(full), _) => full.clone(),
            (None, true) if d.waiting => "Lendo os registros...".into(),
            (None, true) => "Este contêiner ainda não escreveu nada.".into(),
            (None, false) => d.logs.clone(),
        };
        let follow = d.full.is_none();
        if read {
            let asked = id.clone();
            self.ask(ctx, json!({"action": "logs", "id": id}), move |r| Message::Logs(asked, r));
        }
        if running && follow {
            ctx.request_repaint_after(Duration::from_millis(1600));
        }
        Frame::new().fill(p.input).stroke(egui::Stroke::new(1.0_f32, p.border)).corner_radius(12).inner_margin(12).show(ui, |ui| {
            ScrollArea::both().auto_shrink(false).stick_to_bottom(follow).id_salt(follow).show(ui, |ui| {
                ui.add(egui::Label::new(RichText::new(shown).monospace().color(p.text2)).selectable(true).extend());
            });
        });
    }

    fn settings(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        self.header(ui, "Ajustes", None);
        let p = self.palette;
        theme::card(&p).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(theme::strong("Tema", 15.0));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    for (label, light) in [("Claro", true), ("Escuro", false)] {
                        if ui.selectable_label(self.connection.light == light, label).clicked() && self.connection.light != light {
                            self.connection.light = light;
                            self.draft.light = light;
                            self.palette = if light { theme::LIGHT } else { theme::DARK };
                            theme::apply(ctx, &self.palette);
                            if let Err(e) = backend::save(&self.connection) {
                                self.say(e, true);
                            }
                        }
                    }
                });
            });
        });
        theme::card(&p).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(theme::strong("Motor", 15.0));
            let info = &self.data["info"];
            if info.is_object() {
                ui.label(theme::muted(&p, format!("Versão {}  ·  Linux {}", text(info, "version"), text(info, "kernel"))));
            }
            if cfg!(windows) {
                ui.label(theme::muted(&p, "O aplicativo cuida do próprio Linux no WSL 2. Seus outros Linux não são alterados."));
                ui.checkbox(&mut self.draft.wsl, "Usar um motor que eu instalei em outro Linux");
            }
            if self.draft.wsl || !cfg!(windows) {
                if cfg!(windows) {
                    theme::field(ui, &p, "Linux do WSL", &mut self.draft.distro, "Ubuntu");
                }
                theme::field(ui, &p, "Caminho do motor", &mut self.draft.executable, "/usr/local/bin/rustdock");
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if theme::secondary(ui, &p, ph::ARROW_CLOCKWISE, "Salvar e religar").clicked() {
                    match backend::save(&self.draft) {
                        Ok(()) => {
                            self.connection = self.draft.clone();
                            self.connect(ctx);
                        }
                        Err(e) => self.say(e, true),
                    }
                }
            });
        });
        #[cfg(windows)]
        if !self.connection.wsl {
            theme::card(&p).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(theme::strong("Programas do Docker", 15.0));
                ui.label(theme::muted(&p, "O docker, o docker compose e outros programas podem usar este motor. Ponha este endereço na variável DOCKER_HOST:"));
                ui.horizontal(|ui| {
                    ui.add(egui::Label::new(RichText::new(docker::ADDRESS).monospace()).selectable(true));
                    if theme::icon(ui, &p, ph::COPY, "Copiar").clicked() {
                        ui.ctx().copy_text(docker::ADDRESS.into());
                        self.say("Endereço copiado", false);
                    }
                });
                if ui.checkbox(&mut self.at_login, "Ligar o motor junto com o Windows").on_hover_text("Religa os contêineres com reinício automático, sem abrir a janela").changed() {
                    if let Err(e) = install::start_with_windows(self.at_login) {
                        self.at_login = !self.at_login;
                        self.say(e, true);
                    }
                }
            });
        }
        theme::card(&p).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(theme::strong("Atualizações", 15.0));
                    ui.label(theme::muted(&p, match &self.updated {
                        Some(version) => format!("A versão {version} está pronta e abre da próxima vez."),
                        None => "O aplicativo procura versões novas e se atualiza sozinho.".into(),
                    }));
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if self.updated.is_some() {
                        if theme::primary(ui, ph::ARROW_CLOCKWISE, "Reiniciar").clicked() {
                            self.restart(ctx);
                        }
                    } else if theme::secondary(ui, &p, ph::ARROW_CLOCKWISE, if self.updating { "Procurando" } else { "Procurar agora" }).clicked() {
                        self.look_for_update(ctx, true);
                    }
                });
            });
        });
        ui.label(theme::note(&p, format!("Open RustDock {}  ·  Open World", env!("CARGO_PKG_VERSION"))));
    }

    /// O que aparece no lugar da lista enquanto não há motor.
    fn engine_state(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let p = self.palette;
        ui.add_space((ui.available_height() * 0.28).max(20.0));
        ui.vertical_centered(|ui| match &self.status {
            Status::Failed(Problem::NoWsl) => {
                ui.label(RichText::new(ph::WINDOWS_LOGO).size(40.0).color(p.primary_ink));
                ui.label(theme::strong("Falta uma peça do Windows", 18.0));
                ui.label(theme::muted(&p, "Contêineres precisam do WSL 2, que é gratuito e da Microsoft. O Windows vai pedir sua permissão e reiniciar."));
                ui.add_space(8.0);
                #[cfg(windows)]
                if theme::primary(ui, ph::DOWNLOAD_SIMPLE, "Instalar o WSL 2").clicked() {
                    match engine::install_wsl() {
                        Ok(()) => self.say("Quando terminar, reinicie o computador e abra o RustDock de novo", false),
                        Err(e) => self.say(e, true),
                    }
                }
                if theme::secondary(ui, &p, "", "Já instalei").clicked() {
                    self.connect(ctx);
                }
            }
            Status::Failed(Problem::Other(e)) => {
                ui.label(RichText::new(ph::WARNING_CIRCLE).size(40.0).color(p.danger_ink));
                ui.label(theme::strong("O motor não ligou", 18.0));
                ui.label(theme::muted(&p, e));
                ui.add_space(8.0);
                if theme::primary(ui, ph::ARROW_CLOCKWISE, "Tentar de novo").clicked() {
                    self.connect(ctx);
                }
            }
            _ => {
                ui.add(egui::Spinner::new().size(34.0).color(p.primary));
                ui.add_space(6.0);
                ui.label(theme::strong("Ligando o motor", 18.0));
                ui.label(theme::muted(&p, "Na primeira vez leva alguns segundos."));
            }
        });
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        let p = self.palette;
        let Some(mut dialog) = self.dialog.take() else { return };
        let focus = std::mem::take(&mut self.focus);
        let (mut close, mut go) = (false, false);
        let networks: Vec<String> =
            self.list("networks").iter().filter(|n| text(n, "name") != "bridge").map(|n| text(n, "name").to_string()).collect();
        let frame = Frame::window(&ctx.style()).inner_margin(20);
        let modal = egui::Modal::new("dialog".into()).frame(frame).show(ctx, |ui| {
            ui.set_width(440.0);
            ui.spacing_mut().item_spacing.y = 10.0;
            let confirm = match &mut dialog {
                Dialog::Confirm { title, text, .. } => {
                    ui.label(theme::strong(title.as_str(), 18.0));
                    ui.label(theme::muted(&p, text.as_str()));
                    "Remover"
                }
                Dialog::Name { title, label, hint, action, value } => {
                    ui.label(theme::strong(*title, 18.0));
                    let field = theme::field(ui, &p, label, value, hint);
                    if focus {
                        field.request_focus();
                    }
                    match *action {
                        "pull" => "Baixar",
                        "compose_up" => "Subir",
                        _ => "Criar",
                    }
                }
                Dialog::New(n) => {
                    ui.label(theme::strong("Novo contêiner", 18.0));
                    let field = theme::field(ui, &p, "Imagem", &mut n.image, "nginx:alpine");
                    if focus {
                        field.request_focus();
                    }
                    theme::field(ui, &p, "Nome (opcional)", &mut n.name, "meu-site");
                    ui.columns(2, |cols| {
                        theme::field(&mut cols[0], &p, "Porta no computador", &mut n.host_port, "8080");
                        theme::field(&mut cols[1], &p, "Porta no contêiner", &mut n.port, "80");
                    });
                    let needs = !n.env.is_empty();
                    egui::CollapsingHeader::new("Mais opções").default_open(needs).show_unindented(ui, |ui| {
                        ui.label(theme::muted(&p, "Variáveis, uma por linha"));
                        ui.add(
                            egui::TextEdit::multiline(&mut n.env)
                                .hint_text(RichText::new("NOME=valor").color(p.text3))
                                .margin(Margin::symmetric(10, 7))
                                .desired_rows(2)
                                .desired_width(f32::INFINITY),
                        );
                        ui.columns(2, |cols| {
                            theme::field(&mut cols[0], &p, "Pasta ou volume", &mut n.folder, if cfg!(windows) { r"C:\meu-site" } else { "/home/eu/site" });
                            theme::field(&mut cols[1], &p, "Pasta no contêiner", &mut n.target, "/usr/share/nginx/html");
                        });
                        theme::field(ui, &p, "Comando (opcional)", &mut n.command, "o padrão da imagem");
                        ui.horizontal(|ui| {
                            ui.label(theme::muted(&p, "Rede"));
                            egui::ComboBox::from_id_salt("rede")
                                .selected_text(if n.network.is_empty() { "padrão" } else { n.network.as_str() })
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(&mut n.network, String::new(), "padrão");
                                    for name in &networks {
                                        ui.selectable_value(&mut n.network, name.clone(), name);
                                    }
                                });
                        });
                        ui.checkbox(&mut n.always_on, "Religar sozinho se ele cair");
                    });
                    "Criar"
                }
            };
            ui.add_space(6.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                go = match dialog {
                    Dialog::Confirm { .. } => theme::danger(ui, &p, ph::TRASH, confirm).clicked(),
                    // Enter confirma, menos dentro do campo de várias linhas.
                    _ => {
                        let typing = ui.memory(|m| m.focused().is_some());
                        let enter = ui.input(|i| i.key_pressed(egui::Key::Enter) && !i.modifiers.any());
                        theme::primary(ui, "", confirm).clicked() || (enter && !typing)
                    }
                };
                close = theme::secondary(ui, &p, "", "Cancelar").clicked();
            });
        });
        if go {
            match self.submit(ctx, &dialog) {
                Ok(()) => return,
                Err(e) => self.say(e, true),
            }
        }
        // Clicar fora não joga no lixo o que a pessoa digitou.
        let leave = match dialog {
            Dialog::Confirm { .. } => modal.should_close(),
            _ => ctx.input(|i| i.key_pressed(egui::Key::Escape)),
        };
        if !close && !leave {
            self.dialog = Some(dialog);
        }
    }

    fn submit(&mut self, ctx: &egui::Context, dialog: &Dialog) -> Result<(), String> {
        match dialog {
            Dialog::New(n) => {
                let payload = n.payload(cfg!(windows))?;
                self.go(Page::Containers);
                self.act(ctx, "", &format!("Criando {}", n.image.trim()), payload);
            }
            Dialog::Name { action, value, .. } => {
                let value = value.trim();
                if value.is_empty() {
                    return Err("Preencha o campo".into());
                }
                let (field, doing) = match *action {
                    "pull" => ("image", format!("Baixando {value}")),
                    "compose_up" => ("file", "Lendo o projeto".to_string()),
                    _ => ("name", format!("Criando {value}")),
                };
                self.act(ctx, value, &doing, json!({"action": action, field: value}));
            }
            Dialog::Confirm { payload, .. } => {
                let target = ["id", "image", "name", "project"].iter().find_map(|k| payload[k].as_str()).unwrap_or("").to_string();
                self.act(ctx, &target, "Removendo", payload.clone());
            }
        }
        Ok(())
    }

    /// Downloads em andamento e o último aviso, sempre no mesmo lugar.
    fn notices(&mut self, ctx: &egui::Context) {
        let p = self.palette;
        if let Some((message, error, since)) = &self.toast {
            // Erro fica até a pessoa fechar.
            if !error {
                // Texto maior, mais tempo para ler.
                let stay = Duration::from_millis(3000 + 60 * message.chars().count() as u64);
                match stay.checked_sub(since.elapsed()) {
                    Some(left) => ctx.request_repaint_after(left),
                    None => self.toast = None,
                }
            }
        }
        let jobs: Vec<_> = self.jobs.iter().filter(|j| j.told || j.target.is_empty()).collect();
        if jobs.is_empty() && self.toast.is_none() {
            return;
        }
        let mut dismiss = false;
        egui::Area::new("avisos".into())
            .order(egui::Order::Tooltip)
            .anchor(egui::Align2::RIGHT_BOTTOM, Vec2::new(-20.0, -20.0))
            .show(ctx, |ui| {
                ui.set_width(340.0);
                for job in jobs {
                    Frame::popup(ui.style()).fill(p.surface).inner_margin(14).show(ui, |ui| {
                        ui.set_width(310.0);
                        ui.horizontal(|ui| {
                            ui.add(egui::Spinner::new().size(16.0).color(p.primary));
                            ui.label(&job.text);
                        });
                        if let Some(done) = job.progress {
                            theme::progress(ui, &p, done);
                        }
                    });
                }
                if let Some((message, error, _)) = &self.toast {
                    Frame::popup(ui.style()).fill(p.surface).inner_margin(14).show(ui, |ui| {
                        ui.set_width(310.0);
                        ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                            dismiss = theme::icon(ui, &p, ph::X, "Fechar").clicked();
                            ui.with_layout(Layout::left_to_right(Align::Min), |ui| {
                                ui.add_space(2.0);
                                let (icon, color) = if *error { (ph::WARNING_CIRCLE, p.danger_ink) } else { (ph::CHECK_CIRCLE, p.success) };
                                ui.vertical(|ui| {
                                    ui.add_space(6.0);
                                    ui.horizontal_top(|ui| {
                                        ui.label(RichText::new(icon).size(18.0).color(color));
                                        ui.add(egui::Label::new(message.as_str()).wrap());
                                    });
                                });
                            });
                        });
                    });
                }
            });
        if dismiss {
            self.toast = None;
        }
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

impl App {
    fn draw(&mut self, ctx: &egui::Context) {
        let p = self.palette;
        egui::SidePanel::left("menu")
            .exact_width(216.0)
            .resizable(false)
            .show_separator_line(false)
            .frame(Frame::new().fill(p.sidebar).inner_margin(12))
            .show(ctx, |ui| self.sidebar(ui));
        egui::CentralPanel::default().frame(Frame::new().fill(p.bg).inner_margin(24)).show(ctx, |ui| {
            if self.page != Page::Settings && !matches!(self.status, Status::Ready) {
                return self.engine_state(ui, ctx);
            }
            if self.detail.is_some() {
                return self.detail(ui, ctx);
            }
            ScrollArea::vertical().auto_shrink(false).show(ui, |ui| match self.page {
                Page::Containers => self.containers(ui, ctx),
                Page::Settings => self.settings(ui, ctx),
                _ => self.simple_list(ui),
            });
        });
        self.dialogs(ctx);
        self.notices(ctx);
    }
}

fn menu_item(ui: &mut egui::Ui, icon: &str, label: &str) -> bool {
    let size = Vec2::new(ui.min_size().x, 32.0);
    ui.add(egui::Button::new(format!("{icon}   {label}")).frame_when_inactive(false).min_size(size)).clicked()
}

/// Ligado, ou caiu e está sendo ligado de novo: dá para parar.
fn is_on(container: &Value) -> bool {
    matches!(text(container, "status"), "running" | "restarting")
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
    let icon = image::load_from_memory(include_bytes!("../../../brand/logo.png")).ok().map(|img| {
        let rgba = img.resize_exact(64, 64, image::imageops::FilterType::Lanczos3).to_rgba8();
        egui::IconData { rgba: rgba.into_raw(), width: 64, height: 64 }
    });
    let mut viewport = egui::ViewportBuilder::default().with_inner_size([1080.0, 700.0]).with_min_inner_size([760.0, 500.0]);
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
            "volumes": [{"name": "dados", "size": 5, "in_use": 1}],
            "networks": [{"name": "bridge", "builtin": true, "subnet": "172.17.0.0/16"}, {"name": "loja"}],
        });
        for data in [Value::Null, full] {
            app.data = data;
            for page in [Page::Containers, Page::Images, Page::Volumes, Page::Networks, Page::Settings] {
                app.go(page);
                show(&mut app);
            }
        }
        for dialog in [
            Dialog::New(Box::default()),
            Dialog::New(Box::new(NewContainer { env: "A=".into(), ..Default::default() })),
            Dialog::Name { title: "t", label: "l", hint: "h", action: "pull", value: String::new() },
            Dialog::Confirm { title: "t".into(), text: "x".into(), payload: json!({}) },
        ] {
            app.open(dialog);
            show(&mut app);
        }
    }

    #[test]
    fn sizes_read_like_the_rest_of_the_system() {
        assert_eq!((size(900), size(8_400_000), size(52_000_000)), ("900 B".into(), "8,4 MB".into(), "52 MB".into()));
    }
}
