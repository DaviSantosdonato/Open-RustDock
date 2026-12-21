#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

mod backend;

use eframe::egui::{self, Align, Color32, Frame, Layout, RichText, Sense, Stroke, Vec2};
use serde_json::{json, Value};
use std::sync::mpsc::{self, Receiver, Sender};

const BG: Color32 = Color32::from_rgb(13, 20, 34);
const PANEL: Color32 = Color32::from_rgb(20, 30, 48);
const CARD: Color32 = Color32::from_rgb(26, 39, 59);
const LINE: Color32 = Color32::from_rgb(43, 61, 84);
const TEXT: Color32 = Color32::from_rgb(232, 240, 251);
const MUTED: Color32 = Color32::from_rgb(151, 171, 196);
const GREEN: Color32 = Color32::from_rgb(64, 209, 155);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Overview,
    Containers,
    Images,
    Volumes,
    Networks,
}
impl Page {
    const ALL: [Self; 5] = [
        Self::Overview,
        Self::Containers,
        Self::Images,
        Self::Volumes,
        Self::Networks,
    ];
    fn label(self) -> &'static str {
        match self {
            Self::Overview => "Visão geral",
            Self::Containers => "Contêineres",
            Self::Images => "Imagens",
            Self::Volumes => "Volumes",
            Self::Networks => "Redes",
        }
    }
    fn key(self) -> &'static str {
        match self {
            Self::Overview | Self::Containers => "containers",
            Self::Images => "images",
            Self::Volumes => "volumes",
            Self::Networks => "networks",
        }
    }
}

#[derive(Clone)]
enum Dialog {
    Run,
    Pull,
    Volume,
    Network,
    Settings,
    Confirm { title: String, payload: Value },
    Output { title: String, text: String },
}
enum Job {
    Refresh,
    Action,
    Logs(String),
    Inspect(String),
}
struct Reply {
    job: Job,
    result: Result<Value, String>,
}

struct DockApp {
    logo: Option<egui::TextureHandle>,
    connection: backend::Connection,
    draft_connection: backend::Connection,
    page: Page,
    snapshot: Value,
    busy: bool,
    tx: Sender<Reply>,
    rx: Receiver<Reply>,
    dialog: Option<Dialog>,
    input: String,
    name: String,
    host_port: String,
    container_port: String,
    filter: String,
    notice: Option<(bool, String)>,
    connected: bool,
}

impl DockApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let mut style = (*cc.egui_ctx.style()).clone();
        style.visuals = egui::Visuals::dark();
        style.visuals.panel_fill = BG;
        style.visuals.window_fill = PANEL;
        style.visuals.extreme_bg_color = BG;
        style.visuals.override_text_color = Some(TEXT);
        style.visuals.widgets.inactive.bg_fill = CARD;
        style.visuals.widgets.hovered.bg_fill = Color32::from_rgb(36, 59, 88);
        style.visuals.selection.bg_fill = Color32::from_rgb(32, 91, 165);
        style.spacing.item_spacing = Vec2::new(9.0, 9.0);
        style.spacing.button_padding = Vec2::new(12.0, 8.0);
        cc.egui_ctx.set_style(style);
        let (tx, rx) = mpsc::channel();
        let connection = backend::load();
        let logo = image::load_from_memory(include_bytes!("../../../brand/logo.png"))
            .ok()
            .map(|img| {
                let rgba = img
                    .resize_exact(96, 96, image::imageops::FilterType::Lanczos3)
                    .to_rgba8();
                let pixels = egui::ColorImage::from_rgba_unmultiplied([96, 96], rgba.as_raw());
                cc.egui_ctx
                    .load_texture("rustdock-logo", pixels, egui::TextureOptions::LINEAR)
            });
        let mut app = Self {
            logo,
            draft_connection: connection.clone(),
            connection,
            page: Page::Overview,
            snapshot: Value::Null,
            busy: false,
            tx,
            rx,
            dialog: None,
            input: String::new(),
            name: String::new(),
            host_port: String::new(),
            container_port: String::new(),
            filter: String::new(),
            notice: None,
            connected: false,
        };
        app.refresh(&cc.egui_ctx);
        app
    }

    fn submit(&mut self, ctx: &egui::Context, job: Job, payload: Value) {
        if self.busy {
            return;
        }
        self.busy = true;
        let connection = self.connection.clone();
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = std::panic::catch_unwind(|| backend::request(&connection, &payload))
                .unwrap_or_else(|_| Err("A tarefa do motor falhou inesperadamente".into()));
            let _ = tx.send(Reply { job, result });
            ctx.request_repaint();
        });
    }
    fn refresh(&mut self, ctx: &egui::Context) {
        self.submit(ctx, Job::Refresh, json!({"action":"snapshot"}));
    }
    fn receive(&mut self, ctx: &egui::Context) {
        while let Ok(reply) = self.rx.try_recv() {
            self.busy = false;
            match (reply.job, reply.result) {
                (Job::Refresh, Ok(data)) => {
                    self.snapshot = data;
                    self.connected = true;
                }
                (Job::Refresh, Err(e)) => {
                    self.connected = false;
                    self.notice = Some((false, e));
                }
                (Job::Action, Ok(data)) => {
                    self.notice =
                        Some((true, data["message"].as_str().unwrap_or("Concluído").into()));
                    self.refresh(ctx);
                }
                (Job::Logs(title), Ok(data)) => {
                    self.dialog = Some(Dialog::Output {
                        title,
                        text: data["text"].as_str().unwrap_or("").into(),
                    });
                }
                (Job::Inspect(title), Ok(data)) => {
                    self.dialog = Some(Dialog::Output {
                        title,
                        text: serde_json::to_string_pretty(&data).unwrap_or_default(),
                    });
                }
                (_, Err(e)) => {
                    self.notice = Some((false, e));
                }
            }
        }
    }
    fn open(&mut self, dialog: Dialog) {
        self.input.clear();
        self.name.clear();
        self.host_port.clear();
        self.container_port.clear();
        if matches!(dialog, Dialog::Settings) {
            self.draft_connection = self.connection.clone();
        }
        self.dialog = Some(dialog);
    }
    fn items(&self, page: Page) -> Vec<Value> {
        self.snapshot[page.key()]
            .as_array()
            .cloned()
            .unwrap_or_default()
    }
    fn navigate(&mut self, page: Page) {
        self.page = page;
        self.filter.clear();
    }
}

fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("")
}
fn short(v: &str) -> String {
    v.chars().take(12).collect()
}
fn size(n: u64) -> String {
    if n >= 1_073_741_824 {
        format!("{:.1} GB", n as f64 / 1_073_741_824.0)
    } else if n >= 1_048_576 {
        format!("{:.1} MB", n as f64 / 1_048_576.0)
    } else if n >= 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else {
        format!("{n} B")
    }
}
fn dot(ui: &mut egui::Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(12.0), Sense::hover());
    ui.painter().circle_filled(rect.center(), 4.5, color);
}
fn panel_frame() -> Frame {
    Frame::new()
        .fill(PANEL)
        .stroke(Stroke::new(1.0_f32, LINE))
        .corner_radius(14)
        .inner_margin(16)
}
fn primary(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.add(
        egui::Button::new(RichText::new(text).strong().color(Color32::WHITE))
            .fill(Color32::from_rgb(33, 107, 218))
            .corner_radius(9),
    )
}
fn title(ui: &mut egui::Ui, text: &str, sub: &str) {
    ui.label(RichText::new(text).size(29.0).strong().color(TEXT));
    ui.label(RichText::new(sub).size(14.0).color(MUTED));
    ui.add_space(12.0);
}
fn confirm(title: &str, payload: Value) -> Dialog {
    Dialog::Confirm {
        title: title.into(),
        payload,
    }
}

impl DockApp {
    fn sidebar(&mut self, ui: &mut egui::Ui) {
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            if let Some(logo) = &self.logo {
                ui.image((logo.id(), Vec2::splat(42.0)));
            }
            ui.vertical(|ui| {
                ui.label(RichText::new("RustDock").size(22.0).strong());
                ui.label(RichText::new("DESKTOP").size(10.0).color(MUTED));
            });
        });
        ui.add_space(27.0);
        ui.label(RichText::new("WORKSPACE").size(10.0).strong().color(MUTED));
        ui.add_space(6.0);
        for (idx, page) in Page::ALL.into_iter().enumerate() {
            let active = self.page == page;
            let label = format!("{}   {}", ["◈", "▣", "▧", "▤", "◎"][idx], page.label());
            let button = egui::Button::new(RichText::new(label).size(15.0).color(if active {
                Color32::WHITE
            } else {
                MUTED
            }))
            .fill(if active {
                Color32::from_rgb(31, 65, 108)
            } else {
                PANEL
            })
            .corner_radius(9);
            if ui.add_sized([ui.available_width(), 41.0], button).clicked() {
                self.navigate(page);
            }
        }
        ui.add_space(22.0);
        ui.separator();
        if ui
            .add_enabled(!self.busy, egui::Button::new("Conexão"))
            .clicked()
        {
            self.open(Dialog::Settings);
        }
        ui.add_space(14.0);
        ui.horizontal(|ui| {
            dot(
                ui,
                if self.connected {
                    GREEN
                } else {
                    Color32::from_rgb(237, 157, 72)
                },
            );
            ui.label(
                RichText::new(if self.connected {
                    "Motor conectado"
                } else {
                    "Sem conexão"
                })
                .color(MUTED)
                .size(12.0),
            );
        });
    }
    fn overview(&mut self, ui: &mut egui::Ui) {
        title(ui, "Visão geral", "Estado do seu ambiente Open-RustDock");
        ui.columns(2, |cols| {
            for (col, pages) in cols.iter_mut().zip([
                [Page::Containers, Page::Volumes],
                [Page::Images, Page::Networks],
            ]) {
                for page in pages {
                    let count = self.items(page).len();
                    panel_frame().show(col, |ui| {
                        ui.label(RichText::new(page.label()).color(MUTED));
                        ui.label(
                            RichText::new(count.to_string())
                                .size(35.0)
                                .strong()
                                .color(TEXT),
                        );
                        if ui.small_button("Abrir →").clicked() {
                            self.navigate(page);
                        }
                    });
                    col.add_space(10.0);
                }
            }
        });
        ui.add_space(15.0);
        panel_frame().show(ui, |ui| {
            ui.label(RichText::new("Motor").size(18.0).strong());
            let info = &self.snapshot["info"];
            if self.connected {
                ui.label(format!(
                    "{} / {} · versão {}",
                    s(info, "os"),
                    s(info, "arch"),
                    s(info, "version")
                ));
                ui.label(RichText::new(s(info, "store")).color(MUTED));
                if self.snapshot["runtime_supported"].as_bool() == Some(false) {
                    ui.colored_label(
                        Color32::YELLOW,
                        "Execução de contêineres exige Linux ou WSL.",
                    );
                }
            } else {
                ui.label("Conecte o motor em Conexão para ver os dados.");
            }
        });
        ui.add_space(16.0);
        if ui
            .add_enabled(
                self.connected && !self.busy,
                egui::Button::new("Criar contêiner"),
            )
            .clicked()
        {
            self.open(Dialog::Run);
        }
    }
    fn list(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let page = self.page;
        let sub = match page {
            Page::Containers => "Inicie, acompanhe e gerencie seus contêineres.",
            Page::Images => "Imagens disponíveis no armazenamento do motor.",
            Page::Volumes => "Dados persistentes dos contêineres.",
            Page::Networks => "Redes disponíveis para os contêineres.",
            Page::Overview => "",
        };
        title(ui, page.label(), sub);
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.filter)
                    .hint_text("Buscar nesta lista")
                    .desired_width(230.0),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let label = match page {
                    Page::Containers => "+ Criar",
                    Page::Images => "+ Baixar",
                    Page::Volumes => "+ Volume",
                    Page::Networks => "+ Rede",
                    _ => "",
                };
                if ui
                    .add_enabled(
                        self.connected && !self.busy,
                        egui::Button::new(label).fill(Color32::from_rgb(33, 107, 218)),
                    )
                    .clicked()
                {
                    self.open(match page {
                        Page::Containers => Dialog::Run,
                        Page::Images => Dialog::Pull,
                        Page::Volumes => Dialog::Volume,
                        _ => Dialog::Network,
                    });
                }
            });
        });
        ui.add_space(10.0);
        let filter = self.filter.to_lowercase();
        let items: Vec<_> = self
            .items(page)
            .into_iter()
            .filter(|v| v.to_string().to_lowercase().contains(&filter))
            .collect();
        if items.is_empty() {
            panel_frame().show(ui, |ui| {
                ui.label(
                    RichText::new(if !self.connected {
                        "Sem conexão com o motor."
                    } else if !filter.is_empty() {
                        "Nenhum resultado para a busca."
                    } else {
                        "Ainda não há itens aqui."
                    })
                    .color(MUTED),
                );
            });
        }
        let mut action: Option<(Job, Value)> = None;
        let mut dialog = None;
        egui::ScrollArea::vertical().show(ui, |ui| {
            for item in items {
                panel_frame().show(ui, |ui| match page {
                    Page::Containers => {
                        let id = s(&item, "id").to_string();
                        let running = s(&item, "status") == "running";
                        ui.horizontal(|ui| {
                            dot(ui, if running { GREEN } else { MUTED });
                            ui.label(RichText::new(s(&item, "name")).size(18.0).strong());
                            ui.label(RichText::new(s(&item, "status_label")).color(if running {
                                GREEN
                            } else {
                                MUTED
                            }));
                        });
                        ui.label(
                            RichText::new(format!("{}  ·  {}", s(&item, "image"), short(&id)))
                                .color(MUTED),
                        );
                        if let Some(ports) = item["ports"].as_array() {
                            if !ports.is_empty() {
                                ui.label(
                                    ports
                                        .iter()
                                        .filter_map(Value::as_str)
                                        .collect::<Vec<_>>()
                                        .join("  · "),
                                );
                            }
                        }
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            if ui
                                .add_enabled(
                                    !self.busy,
                                    egui::Button::new(if running { "Parar" } else { "Iniciar" }),
                                )
                                .clicked()
                            {
                                action = Some((
                                    Job::Action,
                                    json!({"action": if running {"stop"} else {"start"}, "id":id}),
                                ));
                            }
                            if running
                                && ui
                                    .add_enabled(!self.busy, egui::Button::new("Reiniciar"))
                                    .clicked()
                            {
                                action = Some((Job::Action, json!({"action":"restart","id":id})));
                            }
                            if ui
                                .add_enabled(!self.busy, egui::Button::new("Logs"))
                                .clicked()
                            {
                                action = Some((
                                    Job::Logs(format!("Logs · {}", s(&item, "name"))),
                                    json!({"action":"logs","id":id}),
                                ));
                            }
                            if ui
                                .add_enabled(!self.busy, egui::Button::new("Detalhes"))
                                .clicked()
                            {
                                action = Some((
                                    Job::Inspect("Detalhes do contêiner".into()),
                                    json!({"action":"inspect","id":id}),
                                ));
                            }
                            if ui
                                .add_enabled(!self.busy && !running, egui::Button::new("Remover"))
                                .clicked()
                            {
                                dialog = Some(confirm(
                                    "Remover este contêiner?",
                                    json!({"action":"remove","id":id}),
                                ));
                            }
                        });
                    }
                    Page::Images => {
                        let image = format!("{}:{}", s(&item, "name"), s(&item, "tag"));
                        ui.label(RichText::new(&image).size(18.0).strong());
                        ui.label(
                            RichText::new(format!(
                                "{}  ·  {}",
                                short(s(&item, "id")),
                                size(item["size"].as_u64().unwrap_or(0))
                            ))
                            .color(MUTED),
                        );
                        if ui
                            .add_enabled(!self.busy, egui::Button::new("Remover"))
                            .clicked()
                        {
                            dialog = Some(confirm(
                                "Remover esta imagem?",
                                json!({"action":"remove_image","image":format!("{}:{}", s(&item, "repository"), s(&item, "tag"))}),
                            ));
                        }
                    }
                    Page::Volumes | Page::Networks => {
                        let name = s(&item, "name").to_string();
                        ui.label(RichText::new(&name).size(18.0).strong());
                        let detail = if page == Page::Volumes {
                            format!(
                                "{} · {} uso(s)",
                                size(item["size"].as_u64().unwrap_or(0)),
                                item["in_use"].as_u64().unwrap_or(0)
                            )
                        } else {
                            format!("{} · {}", s(&item, "kind"), s(&item, "subnet"))
                        };
                        ui.label(RichText::new(detail).color(MUTED));
                        if ui
                            .add_enabled(
                                !self.busy && item["builtin"].as_bool() != Some(true),
                                egui::Button::new("Remover"),
                            )
                            .clicked()
                        {
                            let op = if page == Page::Volumes {
                                "remove_volume"
                            } else {
                                "remove_network"
                            };
                            dialog = Some(confirm(
                                "Remover este item?",
                                json!({"action":op,"name":name}),
                            ));
                        }
                    }
                    Page::Overview => {}
                });
                ui.add_space(9.0);
            }
        });
        if let Some(d) = dialog {
            self.open(d);
        }
        if let Some((j, p)) = action {
            self.submit(ctx, j, p);
        }
    }
}

impl DockApp {
    fn dialogs(&mut self, ctx: &egui::Context) {
        let Some(dialog) = self.dialog.clone() else {
            return;
        };
        let caption = match &dialog {
            Dialog::Run => "Criar contêiner",
            Dialog::Pull => "Baixar imagem",
            Dialog::Volume => "Criar volume",
            Dialog::Network => "Criar rede",
            Dialog::Settings => "Conexão com o motor",
            Dialog::Confirm { title, .. } | Dialog::Output { title, .. } => title,
        };
        let mut open = true;
        let mut close = false;
        let mut send: Option<Value> = None;
        let mut save = false;
        egui::Window::new(caption).id(egui::Id::new("dock-dialog")).open(&mut open)
            .collapsible(false).resizable(matches!(dialog, Dialog::Output { .. }))
            .default_width(420.0).show(ctx, |ui| {
                match &dialog {
                    Dialog::Run => {
                        ui.label("Imagem");
                        ui.add(egui::TextEdit::singleline(&mut self.input).hint_text("alpine:latest").desired_width(f32::INFINITY));
                        ui.label("Nome (opcional)");
                        ui.text_edit_singleline(&mut self.name);
                        ui.label("Portas TCP locais (opcional)");
                        ui.horizontal(|ui| {
                            ui.add(egui::TextEdit::singleline(&mut self.host_port).hint_text("Host").desired_width(100.0));
                            ui.label("→");
                            ui.add(egui::TextEdit::singleline(&mut self.container_port).hint_text("Contêiner").desired_width(100.0));
                        });
                        if primary(ui, "Criar e iniciar").clicked() && !self.input.trim().is_empty() {
                            let parse = |v: &str| v.trim().parse::<u16>().ok().filter(|p| *p > 0);
                            let h = parse(&self.host_port);
                            let c = parse(&self.container_port);
                            let empty = self.host_port.trim().is_empty() && self.container_port.trim().is_empty();
                            if !empty && (h.is_none() || c.is_none()) {
                                self.notice = Some((false, "Informe as duas portas entre 1 e 65535.".into()));
                            } else {
                                send = Some(json!({"action":"run","image":self.input.trim(),"name":self.name.trim(),"host_port":h,"container_port":c}));
                                close = true;
                            }
                        }
                    }
                    Dialog::Pull | Dialog::Volume | Dialog::Network => {
                        let is_pull = matches!(dialog, Dialog::Pull);
                        ui.label(if is_pull { "Referência da imagem" } else { "Nome" });
                        ui.add(egui::TextEdit::singleline(&mut self.input)
                            .hint_text(if is_pull { "nginx:latest" } else { "meu-item" }).desired_width(f32::INFINITY));
                        if primary(ui, if is_pull { "Baixar" } else { "Criar" }).clicked() && !self.input.trim().is_empty() {
                            send = Some(match dialog {
                                Dialog::Pull => json!({"action":"pull","image":self.input.trim()}),
                                Dialog::Volume => json!({"action":"create_volume","name":self.input.trim()}),
                                _ => json!({"action":"create_network","name":self.input.trim()}),
                            });
                            close = true;
                        }
                    }
                    Dialog::Settings => {
                        #[cfg(windows)]
                        if ui.checkbox(&mut self.draft_connection.wsl, "Usar WSL").changed() {
                            self.draft_connection.executable = if self.draft_connection.wsl {
                                "rustdock".into()
                            } else {
                                backend::Connection::default().executable
                            };
                        }
                        if self.draft_connection.wsl {
                            ui.label("Distribuição WSL (vazio usa a padrão)");
                            ui.text_edit_singleline(&mut self.draft_connection.distro);
                        }
                        ui.label("Executável do RustDock");
                        ui.add(egui::TextEdit::singleline(&mut self.draft_connection.executable).desired_width(f32::INFINITY));
                        ui.label(RichText::new("No WSL, informe rustdock ou o caminho completo dentro da distribuição.").color(MUTED).size(12.0));
                        if primary(ui, "Salvar e conectar").clicked() { save = true; }
                    }
                    Dialog::Confirm { payload, .. } => {
                        ui.label("Esta ação remove o item do armazenamento local.");
                        ui.horizontal(|ui| {
                            if ui.button("Cancelar").clicked() { close = true; }
                            if ui.add(egui::Button::new("Remover").fill(Color32::from_rgb(164, 54, 62))).clicked() {
                                send = Some(payload.clone()); close = true;
                            }
                        });
                    }
                    Dialog::Output { text, .. } => {
                        egui::ScrollArea::both().max_height(440.0).show(ui, |ui| {
                            let content = if text.is_empty() { "Nenhuma saída disponível." } else { text };
                            ui.add(egui::TextEdit::multiline(&mut content.to_owned()).font(egui::TextStyle::Monospace)
                                .desired_width(f32::INFINITY).interactive(false));
                        });
                        if ui.button("Fechar").clicked() { close = true; }
                    }
                }
            });
        if save {
            match backend::save(&self.draft_connection) {
                Ok(()) => {
                    self.connection = self.draft_connection.clone();
                    self.connected = false;
                    self.snapshot = Value::Null;
                    close = true;
                    self.refresh(ctx);
                }
                Err(e) => self.notice = Some((false, e)),
            }
        }
        if close || !open {
            self.dialog = None;
        }
        if let Some(payload) = send {
            self.submit(ctx, Job::Action, payload);
        }
    }
}

impl eframe::App for DockApp {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.receive(ctx);
        egui::SidePanel::left("navigation")
            .exact_width(220.0)
            .resizable(false)
            .frame(Frame::new().fill(PANEL).inner_margin(14))
            .show(ctx, |ui| self.sidebar(ui));
        egui::CentralPanel::default()
            .frame(Frame::new().fill(BG).inner_margin(24))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("OPEN WORLD  /  RUSTDOCK")
                            .size(10.0)
                            .strong()
                            .color(MUTED),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if self.busy {
                            ui.spinner();
                            ui.label(RichText::new("Processando").color(MUTED));
                        } else if ui
                            .add_enabled(self.dialog.is_none(), egui::Button::new("Atualizar"))
                            .clicked()
                        {
                            self.refresh(ctx);
                        }
                    });
                });
                ui.separator();
                if let Some((ok, msg)) = self.notice.clone() {
                    ui.horizontal(|ui| {
                        ui.colored_label(
                            if ok {
                                GREEN
                            } else {
                                Color32::from_rgb(255, 156, 112)
                            },
                            msg,
                        );
                        if ui.small_button("Fechar").clicked() {
                            self.notice = None;
                        }
                    });
                    ui.separator();
                }
                ui.add_space(10.0);
                if self.page == Page::Overview {
                    self.overview(ui);
                } else {
                    self.list(ui, ctx);
                }
            });
        self.dialogs(ctx);
    }
}

fn main() -> eframe::Result {
    let icon = image::load_from_memory(include_bytes!("../../../brand/logo.png"))
        .ok()
        .map(|img| {
            let rgba = img
                .resize_exact(64, 64, image::imageops::FilterType::Lanczos3)
                .to_rgba8();
            egui::IconData {
                rgba: rgba.into_raw(),
                width: 64,
                height: 64,
            }
        });
    let viewport = egui::ViewportBuilder::default()
        .with_inner_size([1080.0, 720.0])
        .with_min_inner_size([760.0, 500.0]);
    let viewport = if let Some(icon) = icon {
        viewport.with_icon(icon)
    } else {
        viewport
    };
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        "Open-RustDock",
        options,
        Box::new(|cc| Ok(Box::new(DockApp::new(cc)))),
    )
}
