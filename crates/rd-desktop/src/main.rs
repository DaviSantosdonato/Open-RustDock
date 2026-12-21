#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

mod backend;

use eframe::egui::{
    self, Align, Color32, Frame, Layout, RichText, Stroke, Vec2, TextStyle,
};
use serde_json::{json, Value};
use std::sync::mpsc::{self, Receiver, Sender};

const CYAN: Color32 = Color32::from_rgb(0, 229, 255);
const CYAN_DIM: Color32 = Color32::from_rgb(0, 180, 200);
const BG: Color32 = Color32::from_rgb(249, 248, 244); // creme #f9f8f4
const SURFACE: Color32 = Color32::from_rgb(255, 255, 255);
const SURFACE_HOVER: Color32 = Color32::from_rgb(246, 245, 240);
const INK: Color32 = Color32::from_rgb(27, 31, 39); // #1b1f27
const INK_SOFT: Color32 = Color32::from_rgb(71, 80, 94);
const INK_MUTED: Color32 = Color32::from_rgb(123, 132, 146);
const LINE: Color32 = Color32::from_rgb(229, 226, 216);
const GREEN: Color32 = Color32::from_rgb(34, 181, 104);
const RED: Color32 = Color32::from_rgb(214, 64, 69);
const AMBER: Color32 = Color32::from_rgb(242, 183, 74);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Overview,
    Containers,
    Images,
    Volumes,
    Networks,
    Settings,
}
impl Page {
    const ALL: [Self; 6] = [
        Self::Overview,
        Self::Containers,
        Self::Images,
        Self::Volumes,
        Self::Networks,
        Self::Settings,
    ];
    fn label(self) -> &'static str {
        match self {
            Self::Overview => "Visão geral",
            Self::Containers => "Contêineres",
            Self::Images => "Imagens",
            Self::Volumes => "Volumes",
            Self::Networks => "Redes",
            Self::Settings => "Conexão",
        }
    }
    fn icon(self) -> &'static str {
        match self {
            Self::Overview => "📊",
            Self::Containers => "📦",
            Self::Images => "🖼️",
            Self::Volumes => "💾",
            Self::Networks => "🌐",
            Self::Settings => "⚙️",
        }
    }
    fn key(self) -> &'static str {
        match self {
            Self::Overview | Self::Containers => "containers",
            Self::Images => "images",
            Self::Volumes => "volumes",
            Self::Networks => "networks",
            Self::Settings => "containers",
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
    Notice { title: String, text: String, ok: bool },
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
    logo: Option<eframe::egui::TextureHandle>,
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
    toast: Option<(bool, String)>,
}

impl DockApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let mut style = (*cc.egui_ctx.style()).clone();
        style.visuals = egui::Visuals::light();
        style.visuals.panel_fill = BG;
        style.visuals.window_fill = SURFACE;
        style.visuals.extreme_bg_color = BG;
        style.visuals.widgets.inactive.bg_fill = SURFACE;
        style.visuals.widgets.hovered.bg_fill = SURFACE_HOVER;
        style.visuals.widgets.active.bg_fill = Color32::from_rgb(240, 238, 230);
        style.visuals.selection.bg_fill = CYAN;
        style.visuals.selection.stroke = Stroke::new(0.0, Color32::TRANSPARENT);
        style.visuals.faint_bg_color = Color32::from_rgb(241, 239, 234);
        style.visuals.hyperlink_color = CYAN;
        style.spacing.item_spacing = Vec2::new(10.0, 10.0);
        style.spacing.button_padding = Vec2::new(14.0, 10.0);
        style.text_styles.get_mut(&TextStyle::Body).unwrap().size = 14.0;
        style.text_styles.get_mut(&TextStyle::Small).unwrap().size = 12.0;
        style.text_styles.get_mut(&TextStyle::Monospace).unwrap().size = 12.0;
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
            toast: None,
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
                    self.toast = Some((
                        true,
                        data["message"].as_str().unwrap_or("Concluído").into(),
                    ));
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
                    self.toast = Some((false, e));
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

    // ---------- helpers como métodos ----------

    fn status_pill(&self, ui: &mut egui::Ui, running: bool, status_label: &str) {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(if running { "●" } else { "●" })
                    .color(if running { GREEN } else { INK_MUTED })
                    .size(10.0),
            );
            ui.label(
                RichText::new(status_label)
                    .size(12.0)
                    .strong()
                    .color(if running { GREEN } else { INK_MUTED }),
            );
        });
    }

    fn btn_primary(&self, ui: &mut egui::Ui, text: &str) -> egui::Response {
        ui.add(
            egui::Button::new(RichText::new(text).strong().color(Color32::WHITE))
                .fill(CYAN)
                .rounding(8.0),
        )
    }

    fn btn_secondary(&self, ui: &mut egui::Ui, text: &str) -> egui::Response {
        ui.add(
            egui::Button::new(RichText::new(text).strong().color(INK))
                .fill(SURFACE_HOVER)
                .stroke(Stroke::new(1.0, LINE))
                .rounding(8.0),
        )
    }

    fn btn_danger(&self, ui: &mut egui::Ui, text: &str) -> egui::Response {
        ui.add(
            egui::Button::new(RichText::new(text).strong().color(Color32::WHITE))
                .fill(RED)
                .rounding(8.0),
        )
    }

    fn section(&self, ui: &mut egui::Ui, text: &str) {
        ui.label(RichText::new(text).size(10.0).strong().color(INK_MUTED));
        ui.add_space(4.0);
    }

    fn text_edit(ui: &mut egui::Ui, text: &mut String, hint: &str) -> egui::Response {
        Frame::none()
            .fill(SURFACE)
            .inner_margin(8.0)
            .rounding(8.0)
            .stroke(Stroke::new(1.0, LINE))
            .show(ui, |ui| {
                ui.add(
                    egui::TextEdit::singleline(text)
                        .hint_text(hint)
                        .desired_width(f32::INFINITY),
                )
            })
            .inner
    }

    // ---------- páginas ----------

    fn sidebar(&mut self, ui: &mut egui::Ui) {
        ui.add_space(16.0);
        ui.vertical_centered(|ui| {
            if let Some(logo) = &self.logo {
                ui.image((logo.id(), Vec2::splat(48.0)));
                ui.add_space(8.0);
            }
            ui.label(
                RichText::new("Open RustDock")
                    .size(20.0)
                    .strong()
                    .color(INK),
            );
            ui.label(
                RichText::new("Contêineres em Rust")
                    .size(11.0)
                    .color(INK_MUTED),
            );
        });
        ui.add_space(24.0);

        ui.label(RichText::new("Navegação").size(10.0).strong().color(INK_MUTED));
        ui.add_space(8.0);
        for page in Page::ALL {
            let active = self.page == page;
            let clicked = ui
                .add_sized(
                    [ui.available_width(), 40.0],
                    egui::Button::new(
                        RichText::new(format!("{} {}", page.icon(), page.label()))
                            .size(14.0)
                            .strong()
                            .color(if active { Color32::WHITE } else { INK_SOFT }),
                    )
                    .fill(if active { CYAN } else { SURFACE })
                    .stroke(if active {
                        Stroke::new(0.0, Color32::TRANSPARENT)
                    } else {
                        Stroke::new(1.0, LINE)
                    })
                    .rounding(10.0),
                )
                .clicked();
            if clicked {
                self.navigate(page);
            }
            ui.add_space(6.0);
        }

        ui.add_space(24.0);
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(if self.connected {
                    "● Motor conectado"
                } else {
                    "● Sem conexão"
                })
                .size(12.0)
                .strong()
                .color(if self.connected { GREEN } else { RED }),
            );
        });
        ui.add_space(8.0);
        if self.btn_secondary(ui, "Conexão").clicked() {
            self.open(Dialog::Settings);
        }
    }

    fn overview(&mut self, ui: &mut egui::Ui) {
        ui.label(
            RichText::new("Visão geral")
                .size(28.0)
                .strong()
                .color(INK),
        );
        ui.label(
            RichText::new("Estado do seu ambiente Open RustDock")
                .size(15.0)
                .color(INK_MUTED),
        );
        ui.add_space(16.0);

        let containers = self.items(Page::Containers).len();
        let images = self.items(Page::Images).len();
        let volumes = self.items(Page::Volumes).len();
        let networks = self.items(Page::Networks).len();
        let running = self
            .items(Page::Containers)
            .iter()
            .filter(|v| v["status"].as_str() == Some("running"))
            .count();

        egui::Grid::new("stats")
            .min_col_width(140.0)
            .show(ui, |ui| {
                let stats = [
                    ("Contêineres", containers.to_string(), "📦", running > 0),
                    ("Em execução", running.to_string(), "▶", true),
                    ("Imagens", images.to_string(), "🖼️", false),
                    ("Volumes", volumes.to_string(), "💾", false),
                    ("Redes", networks.to_string(), "🌐", false),
                ];
                for (label, value, icon, accent) in stats {
                    Frame::none()
                        .fill(SURFACE)
                        .inner_margin(16.0)
                        .rounding(14.0)
                        .stroke(Stroke::new(1.0, LINE))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(icon).size(24.0));
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.label(
                                        RichText::new(value)
                                            .size(24.0)
                                            .strong()
                                            .color(if accent { CYAN } else { INK }),
                                    );
                                    ui.label(
                                        RichText::new(label).size(12.0).color(INK_MUTED),
                                    );
                                });
                            });
                        });
                    ui.end_row();
                }
            });
        ui.add_space(24.0);

        Frame::none()
            .fill(SURFACE)
            .inner_margin(20.0)
            .rounding(16.0)
            .stroke(Stroke::new(1.0, LINE))
            .show(ui, |ui| {
                ui.label(RichText::new("Motor").size(16.0).strong().color(INK));
                ui.add_space(8.0);
                let info = &self.snapshot["info"];
                if self.connected {
                    let rows = [
                        ("Versão".to_string(), s(info, "version").to_string()),
                        ("Plataforma".to_string(), format!("{} / {}", s(info, "os"), s(info, "arch"))),
                        ("Runtime".to_string(), s(info, "runtime").to_string()),
                        ("Rootless".to_string(), if s(info, "rootless") == "true" { "sim" } else { "não" }.to_string()),
                        ("Cgroups".to_string(), s(info, "cgroup").to_string()),
                        ("Armazenamento".to_string(), s(info, "store").to_string()),
                    ];
                    for (label, value) in rows {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(label).size(13.0).color(INK_MUTED));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.label(
                                    RichText::new(value)
                                        .size(13.0)
                                        .color(INK)
                                        .monospace(),
                                );
                            });
                        });
                        ui.add_space(6.0);
                    }
                    if self.snapshot["runtime_supported"].as_bool() == Some(false) {
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(
                                "Execução de contêineres exige Linux ou WSL2.",
                            )
                            .size(12.0)
                            .color(AMBER),
                        );
                    }
                } else {
                    ui.label("Conecte o motor em Conexão para ver os dados.");
                }
            });

        ui.add_space(24.0);
        if self.btn_primary(ui, "Criar primeiro contêiner").clicked() {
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
            _ => "",
        };

        ui.label(RichText::new(page.label()).size(24.0).strong().color(INK));
        ui.label(RichText::new(sub).size(14.0).color(INK_MUTED));
        ui.add_space(12.0);

        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.filter)
                    .hint_text("Buscar nesta lista")
                    .desired_width(260.0),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let label = match page {
                    Page::Containers => "+ Criar contêiner",
                    Page::Images => "+ Baixar imagem",
                    Page::Volumes => "+ Criar volume",
                    Page::Networks => "+ Criar rede",
                    _ => "",
                };
                if !label.is_empty() && self.btn_primary(ui, label).clicked() {
                    self.open(match page {
                        Page::Containers => Dialog::Run,
                        Page::Images => Dialog::Pull,
                        Page::Volumes => Dialog::Volume,
                        _ => Dialog::Network,
                    });
                }
            });
        });
        ui.add_space(12.0);

        let filter = self.filter.to_lowercase();
        let items: Vec<_> = self
            .items(page)
            .into_iter()
            .filter(|v| v.to_string().to_lowercase().contains(&filter))
            .collect();

        if items.is_empty() {
            Frame::none()
                .fill(SURFACE)
                .inner_margin(32.0)
                .rounding(16.0)
                .stroke(Stroke::new(1.0, LINE))
                .show(ui, |ui| {
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new(if !self.connected {
                                "Sem conexão com o motor."
                            } else if !filter.is_empty() {
                                "Nenhum resultado para a busca."
                            } else {
                                "Ainda não há itens aqui."
                            })
                            .size(15.0)
                            .color(INK_SOFT),
                        );
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(if page == Page::Containers {
                                "Use + Criar contêiner para começar."
                            } else if page == Page::Images {
                                "Use + Baixar imagem para adicionar uma imagem."
                            } else {
                                ""
                            })
                            .size(12.0)
                            .color(INK_MUTED),
                        );
                    });
                });
            return;
        }

        egui::ScrollArea::vertical().show(ui, |ui| {
            for item in items {
                self.render_item(ui, ctx, page, &item);
                ui.add_space(8.0);
            }
        });
    }

    fn render_item(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, page: Page, item: &Value) {
        match page {
            Page::Containers => {
                let id = s(item, "id").to_string();
                let running = s(item, "status") == "running";
                Frame::none()
                    .fill(SURFACE)
                    .inner_margin(14.0)
                    .rounding(12.0)
                    .stroke(Stroke::new(1.0, LINE))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            self.status_pill(ui, running, s(item, "status_label"));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if self.btn_action(ui, if running { "⏹ Parar" } else { "▶ Iniciar" }, if running { RED } else { GREEN }).clicked() {
                                    self.submit(
                                        ctx,
                                        Job::Action,
                                        json!({"action": if running { "stop" } else { "start" }, "id": id}),
                                    );
                                }
                                if running && self.btn_action(ui, "🔄 Reiniciar", CYAN).clicked() {
                                    self.submit(ctx, Job::Action, json!({"action":"restart","id":id}));
                                }
                                if self.btn_action(ui, "📜 Logs", Color32::TRANSPARENT).clicked() {
                                    self.submit(
                                        ctx,
                                        Job::Logs(format!("Logs · {}", s(item, "name"))),
                                        json!({"action":"logs","id":id}),
                                    );
                                }
                                if self.btn_action(ui, "🔍 Detalhes", Color32::TRANSPARENT).clicked() {
                                    self.submit(
                                        ctx,
                                        Job::Inspect("Detalhes do contêiner".into()),
                                        json!({"action":"inspect","id":id}),
                                    );
                                }
                                if !running && self.btn_danger_action(ui, "🗑️ Remover").clicked() {
                                    self.open(Dialog::Confirm {
                                        title: "Remover contêiner".into(),
                                        payload: json!({"action":"remove","id":id}),
                                    });
                                }
                            });
                        });
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(s(item, "name")).size(16.0).strong().color(INK),
                        );
                        ui.label(
                            RichText::new(format!("{} · {}", s(item, "image"), short(&id)))
                                .size(12.0)
                                .color(INK_MUTED),
                        );
                        if let Some(ports) = item["ports"].as_array() {
                            if !ports.is_empty() {
                                ui.label(
                                    RichText::new(
                                        ports
                                            .iter()
                                            .filter_map(Value::as_str)
                                            .collect::<Vec<_>>()
                                            .join("  · ")
                                    )
                                    .size(11.0)
                                    .color(CYAN_DIM),
                                );
                            }
                        }
                    });
            }
            Page::Images => {
                let image = format!("{}:{}", s(item, "name"), s(item, "tag"));
                Frame::none()
                    .fill(SURFACE)
                    .inner_margin(14.0)
                    .rounding(12.0)
                    .stroke(Stroke::new(1.0, LINE))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(&image).size(15.0).strong().color(INK));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if self.btn_secondary(ui, "🗑️ Remover").clicked() {
                                    self.open(Dialog::Confirm {
                                        title: "Remover imagem".into(),
                                        payload: json!({"action":"remove_image","image":format!("{}:{}", s(item, "repository"), s(item, "tag"))}),
                                    });
                                }
                            });
                        });
                        ui.label(
                            RichText::new(format!(
                                "{} · {}",
                                short(s(item, "id")),
                                size(item["size"].as_u64().unwrap_or(0))
                            ))
                            .color(INK_MUTED),
                        );
                    });
            }
            Page::Volumes | Page::Networks => {
                let name = s(item, "name").to_string();
                let is_builtin = item["builtin"].as_bool() == Some(true);
                Frame::none()
                    .fill(SURFACE)
                    .inner_margin(14.0)
                    .rounding(12.0)
                    .stroke(Stroke::new(1.0, LINE))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(&name).size(15.0).strong().color(INK));
                            if !is_builtin {
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if self.btn_secondary(ui, "🗑️ Remover").clicked() {
                                        let op = if page == Page::Volumes {
                                            "remove_volume"
                                        } else {
                                            "remove_network"
                                        };
                                        self.open(Dialog::Confirm {
                                            title: "Remover item".into(),
                                            payload: json!({"action":op,"name":name}),
                                        });
                                    }
                                });
                            }
                        });
                        let detail = if page == Page::Volumes {
                            format!(
                                "{} · {} uso(s)",
                                size(item["size"].as_u64().unwrap_or(0)),
                                item["in_use"].as_u64().unwrap_or(0)
                            )
                        } else {
                            format!("{} · {}", s(item, "kind"), s(item, "subnet"))
                        };
                        ui.label(RichText::new(detail).color(INK_MUTED));
                        if is_builtin {
                            ui.label(
                                RichText::new("embutida").size(11.0).color(INK_MUTED),
                            );
                        }
                    });
            }
            _ => {}
        }
    }

    fn btn_action(&self, ui: &mut egui::Ui, text: &str, fill: Color32) -> egui::Response {
        if fill == Color32::TRANSPARENT {
            ui.add(
                egui::Button::new(
                    RichText::new(text).size(12.0).strong().color(INK),
                )
                .fill(SURFACE_HOVER)
                .stroke(Stroke::new(1.0, LINE))
                .rounding(6.0),
            )
        } else {
            ui.add(
                egui::Button::new(RichText::new(text).size(12.0).strong().color(Color32::WHITE))
                    .fill(fill)
                    .rounding(6.0),
            )
        }
    }

    fn btn_danger_action(&self, ui: &mut egui::Ui, text: &str) -> egui::Response {
        ui.add(
            egui::Button::new(
                RichText::new(text).size(12.0).strong().color(RED),
            )
            .fill(Color32::from_rgb(251, 228, 228))
            .rounding(6.0),
        )
    }

    // ---------- diálogos ----------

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
            Dialog::Confirm { title, .. } | Dialog::Output { title, .. } => title.as_str(),
            Dialog::Notice { title, .. } => title.as_str(),
        };
        let mut open = true;
        let mut close = false;
        let mut send: Option<Value> = None;
        let mut save = false;

        egui::Window::new(caption)
            .id(egui::Id::new("dock-dialog"))
            .open(&mut open)
            .collapsible(false)
            .resizable(matches!(dialog, Dialog::Output { .. }))
            .default_width(460.0)
            .show(ctx, |ui| {
                self.draw_dialog_content(ui, &dialog, &mut close, &mut send, &mut save);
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
                Err(e) => self.toast = Some((false, e)),
            }
        }
        if close || !open {
            self.dialog = None;
        }
        if let Some(payload) = send {
            self.submit(ctx, Job::Action, payload);
        }
    }

    fn draw_dialog_content(
        &mut self,
        ui: &mut egui::Ui,
        dialog: &Dialog,
        close: &mut bool,
        send: &mut Option<Value>,
        save: &mut bool,
    ) {
        match dialog {
            Dialog::Run => {
                self.section(ui, "Imagem");
                Self::text_edit(ui, &mut self.input, "alpine:latest");
                ui.add_space(8.0);
                self.section(ui, "Nome (opcional)");
                Self::text_edit(ui, &mut self.name, "meu-contêiner");
                ui.add_space(8.0);
                self.section(ui, "Portas TCP locais (opcional)");
                ui.horizontal(|ui| {
                    Self::text_edit(ui, &mut self.host_port, "Host");
                    ui.label("→");
                    Self::text_edit(ui, &mut self.container_port, "Contêiner");
                });
                ui.add_space(16.0);
                // Captura valores antes dos closures para evitar borrow conflicts
                let input_val = self.input.trim().to_string();
                let host_val = self.host_port.trim().to_string();
                let container_val = self.container_port.trim().to_string();
                ui.horizontal(|ui| {
                    if self.btn_secondary(ui, "Cancelar").clicked() {
                        *close = true;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if self.btn_primary(ui, "Criar e iniciar").clicked()
                            && !input_val.is_empty()
                        {
                            let parse = |v: &str| v.trim().parse::<u16>().ok().filter(|p| *p > 0);
                            let h = parse(&host_val);
                            let c = parse(&container_val);
                            let empty = host_val.is_empty() && container_val.is_empty();
                            if !empty && (h.is_none() || c.is_none()) {
                                self.toast = Some((
                                    false,
                                    "Informe as duas portas entre 1 e 65535.".into(),
                                ));
                            } else {
                                *send = Some(json!({
                                    "action": "run",
                                    "image": input_val,
                                    "name": self.name.trim(),
                                    "host_port": h,
                                    "container_port": c
                                }));
                                *close = true;
                            }
                        }
                    });
                });
            }
            Dialog::Pull | Dialog::Volume | Dialog::Network => {
                let is_pull = matches!(dialog, Dialog::Pull);
                self.section(
                    ui,
                    if is_pull { "Referência da imagem" } else { "Nome" },
                );
                Self::text_edit(ui, &mut self.input, if is_pull { "nginx:latest" } else { "meu-item" });
                ui.add_space(16.0);
                let input_val = self.input.trim().to_string();
                ui.horizontal(|ui| {
                    if self.btn_secondary(ui, "Cancelar").clicked() {
                        *close = true;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if self.btn_primary(ui, if is_pull { "Baixar" } else { "Criar" }).clicked()
                            && !input_val.is_empty()
                        {
                            *send = Some(match dialog {
                                Dialog::Pull => json!({"action":"pull","image":&input_val}),
                                Dialog::Volume => json!({"action":"create_volume","name":&input_val}),
                                _ => json!({"action":"create_network","name":&input_val}),
                            });
                            *close = true;
                        }
                    });
                });
            }
            Dialog::Settings => {
                #[cfg(windows)]
                {
                    ui.label("Usar WSL 2:");
                    if ui.checkbox(&mut self.draft_connection.wsl, "").changed() {
                        self.draft_connection.executable = if self.draft_connection.wsl {
                            "rustdock".into()
                        } else {
                            backend::Connection::default().executable
                        };
                    }
                    ui.add_space(8.0);
                    if self.draft_connection.wsl {
                        self.section(ui, "Distribuição WSL (vazio usa a padrão)");
                        Self::text_edit(ui, &mut self.draft_connection.distro, "ex.: Ubuntu");
                        ui.add_space(8.0);
                    }
                }
                self.section(ui, "Executável do RustDock");
                Self::text_edit(ui, &mut self.draft_connection.executable, "caminho para rustdock");
                ui.label(
                    RichText::new(
                        "No WSL, informe rustdock ou o caminho completo dentro da distribuição.",
                    )
                    .size(11.0)
                    .color(INK_MUTED),
                );
                ui.add_space(16.0);
                ui.horizontal(|ui| {
                    if self.btn_secondary(ui, "Cancelar").clicked() {
                        *close = true;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if self.btn_primary(ui, "Salvar e conectar").clicked() {
                            *save = true;
                        }
                    });
                });
            }
            Dialog::Confirm { payload, .. } => {
                ui.label("Esta ação remove o item do armazenamento local.");
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if self.btn_secondary(ui, "Cancelar").clicked() {
                        *close = true;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if self.btn_danger(ui, "Remover").clicked() {
                            *send = Some(payload.clone());
                            *close = true;
                        }
                    });
                });
            }
            Dialog::Output { text, .. } => {
                egui::ScrollArea::both()
                    .max_height(400.0)
                    .show(ui, |ui| {
                        let content = if text.is_empty() {
                            "Nenhuma saída disponível."
                        } else {
                            text
                        };
                        ui.add(
                            egui::TextEdit::multiline(&mut content.to_owned())
                                .font(egui::TextStyle::Monospace)
                                .desired_width(f32::INFINITY)
                                .interactive(false),
                        );
                    });
                ui.add_space(12.0);
                if self.btn_secondary(ui, "Fechar").clicked() {
                    *close = true;
                }
            }
            Dialog::Notice { text, ok, .. } => {
                ui.vertical_centered(|ui| {
                    ui.label(
                        RichText::new(if *ok { "✓" } else { "✗" })
                            .size(32.0)
                            .color(if *ok { GREEN } else { RED }),
                    );
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(text)
                            .size(15.0)
                            .color(INK)
                            .strong(),
                    );
                });
                ui.add_space(16.0);
                if self.btn_secondary(ui, "OK").clicked() {
                    *close = true;
                }
            }
        }
    }

    // ---------- toast ----------

    fn draw_toast(&self, ctx: &egui::Context) {
        if let Some((ok, msg)) = &self.toast {
            let area = egui::Area::new(egui::Id::new("toast"))
                .fixed_pos(egui::pos2(
                    ctx.screen_rect().right() - 320.0,
                    20.0,
                ));
            area.show(ctx, |ui| {
                Frame::none()
                    .fill(if *ok { Color32::from_rgb(225, 245, 234) } else { Color32::from_rgb(251, 228, 228) })
                    .inner_margin(12.0)
                    .rounding(10.0)
                    .stroke(Stroke::new(1.0, if *ok { GREEN } else { RED }))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(if *ok { "✓" } else { "✗" })
                                    .color(if *ok { GREEN } else { RED })
                                    .strong(),
                            );
                            ui.add_space(8.0);
                            ui.label(RichText::new(msg).color(INK));
                        });
                    });
            });
        }
    }
}

impl eframe::App for DockApp {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.receive(ctx);
        self.draw_toast(ctx);

        egui::TopBottomPanel::top("topbar")
            .frame(Frame::none().fill(BG).inner_margin(0.0))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        if let Some(logo) = &self.logo {
                            ui.image((logo.id(), Vec2::splat(32.0)));
                            ui.add_space(8.0);
                        }
                        ui.label(
                            RichText::new("OPEN WORLD / RUSTDOCK")
                                .size(11.0)
                                .strong()
                                .color(CYAN_DIM),
                        );
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if self.busy {
                            ui.spinner();
                            ui.label(RichText::new("Processando").color(INK_MUTED).size(12.0));
                        } else if ui
                            .add_enabled(self.dialog.is_none(), egui::Button::new("Atualizar"))
                            .clicked()
                        {
                            self.refresh(ctx);
                        }
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(if self.connected { "● Conectado" } else { "● Desconectado" })
                                .size(12.0)
                                .strong()
                                .color(if self.connected { GREEN } else { RED }),
                        );
                    });
                });
            });

        egui::SidePanel::left("navigation")
            .exact_width(200.0)
            .resizable(false)
            .frame(Frame::none().fill(BG).inner_margin(0.0))
            .show(ctx, |ui| self.sidebar(ui));

        egui::CentralPanel::default()
            .frame(Frame::none().fill(BG).inner_margin(24.0))
            .show(ctx, |ui| {
                ui.separator();
                ui.add_space(8.0);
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
        .with_inner_size([1100.0, 750.0])
        .with_min_inner_size([800.0, 550.0]);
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
        "Open RustDock",
        options,
        Box::new(|cc| Ok(Box::new(DockApp::new(cc)))),
    )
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


