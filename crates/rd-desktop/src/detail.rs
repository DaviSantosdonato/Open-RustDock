//! Um contêiner por dentro: registros, terminal, arquivos e uso.

use super::*;
use std::collections::VecDeque;
use theme::Column;

/// Quantas linhas dos registros ficam na memória.
const MAX_LINES: usize = 5000;
const FILES: [Column; 5] = [
    Column("Nome", 220.0, 2.0, 9),
    Column("Permissões", 90.0, 0.0, 3),
    Column("Mudou", 90.0, 0.0, 5),
    Column("Tamanho", 80.0, 0.0, 6),
    Column("Ações", 70.0, 0.0, 9),
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tab {
    Logs,
    Inspect,
    Mounts,
    Terminal,
    Files,
    Usage,
}

pub const TABS: [(Tab, &str); 6] = [
    (Tab::Logs, "Registros"),
    (Tab::Inspect, "Inspecionar"),
    (Tab::Mounts, "Pastas ligadas"),
    (Tab::Terminal, "Terminal"),
    (Tab::Files, "Arquivos"),
    (Tab::Usage, "Uso"),
];

/// Um arquivo aberto para ler e mudar.
struct Editing {
    path: String,
    text: String,
    saved: String,
}

pub struct Detail {
    pub id: String,
    /// Separa os avisos deste dos de um que já foi fechado.
    serial: u64,
    tab: Tab,
    stream: Option<Stream>,
    /// De que vez que o contêiner ligou são os registros.
    run: Option<String>,
    lines: VecDeque<String>,
    find: String,
    full: Option<Result<Value, String>>,
    terminal: Option<Result<Terminal, String>>,
    folder: String,
    files: Option<Result<Vec<Value>, String>>,
    asked: bool,
    editing: Option<Editing>,
}

impl Detail {
    pub fn dirty(&self) -> bool {
        self.editing.as_ref().is_some_and(|e| e.text != e.saved)
    }

    pub fn reload_files(&mut self) {
        self.asked = false;
    }

    pub fn heard(&mut self, serial: u64, heard: Heard) {
        if serial != self.serial {
            return;
        }
        match heard {
            Heard::Lines(lines) => {
                self.lines.extend(lines);
                self.lines.drain(..self.lines.len().saturating_sub(MAX_LINES));
            }
            Heard::Full(result) => self.full = Some(result),
            Heard::Files(folder, result) if folder == self.folder => {
                self.files = Some(result.map(|v| v.as_array().cloned().unwrap_or_default()));
            }
            Heard::Text(path, Ok(v)) => {
                let text = text(&v, "text").to_string();
                self.editing = Some(Editing { path, saved: text.clone(), text });
            }
            Heard::Saved(path, text, Ok(_)) => {
                if let Some(e) = self.editing.as_mut().filter(|e| e.path == path) {
                    e.saved = text;
                }
            }
            _ => {}
        }
    }
}

/// O que chega do motor para a tela aberta.
pub enum Heard {
    Lines(Vec<String>),
    Full(Result<Value, String>),
    Files(String, Result<Value, String>),
    Text(String, Result<Value, String>),
    Saved(String, String, Result<Value, String>),
}

impl Heard {
    /// O erro que vale avisar em voz alta.
    pub fn trouble(&self) -> Option<&str> {
        match self {
            Heard::Text(_, Err(e)) | Heard::Saved(_, _, Err(e)) => Some(e),
            _ => None,
        }
    }
}

/// Junta a resposta em linhas; cada uma vem como `{"line": "..."}`.
fn read_lines(rest: &mut Vec<u8>, bytes: &[u8]) -> Vec<String> {
    rest.extend_from_slice(bytes);
    let Some(end) = rest.iter().rposition(|b| *b == b'\n') else { return Vec::new() };
    let whole: Vec<u8> = rest.drain(..=end).collect();
    let line = |l: &[u8]| {
        let v: Value = serde_json::from_slice(l).ok()?;
        v["line"].as_str().or_else(|| v["error"].as_str()).map(String::from)
    };
    whole.split(|b| *b == b'\n').filter_map(line).collect()
}

fn join(folder: &str, name: &str) -> String {
    format!("{}/{name}", folder.trim_end_matches('/'))
}

/// `drwxr-xr-x`, como o `ls` mostra.
fn permissions(mode: u32) -> String {
    let kind = match mode & 0o170000 {
        0o040000 => 'd',
        0o120000 => 'l',
        0o020000 => 'c',
        0o060000 => 'b',
        0o010000 => 'p',
        0o140000 => 's',
        _ => '-',
    };
    let bits = (0..9).map(|i| if mode & (0o400 >> i) != 0 { b"rwx"[i % 3] as char } else { '-' });
    std::iter::once(kind).chain(bits).collect()
}

/// Uma soma que só cresce vira quanto por segundo, entre uma medida e outra.
pub fn rate(history: &VecDeque<(Instant, Value)>, key: &str) -> Vec<(Instant, f64)> {
    let pairs = history.iter().zip(history.iter().skip(1));
    pairs
        .map(|((t0, a), (t1, b))| {
            let time = t1.duration_since(*t0).as_secs_f64().max(0.001);
            (*t1, b[key].as_u64().unwrap_or(0).saturating_sub(a[key].as_u64().unwrap_or(0)) as f64 / time)
        })
        .collect()
}

impl App {
    pub fn show_detail(&mut self, id: &str, tab: Tab) {
        if self.unsaved() {
            return;
        }
        if let Some(d) = self.detail.as_mut().filter(|d| d.id == id) {
            d.tab = tab;
            return;
        }
        // Quem veio de um pod volta para os pods.
        let of_cluster = self.list("containers").iter().any(|c| text(c, "id") == id && c["kube"] == true);
        self.page = if of_cluster { Page::Kubernetes } else { Page::Containers };
        self.next_job += 1;
        self.detail = Some(Detail {
            id: id.into(),
            serial: self.next_job,
            tab,
            stream: None,
            run: None,
            lines: VecDeque::new(),
            find: String::new(),
            full: None,
            terminal: None,
            folder: "/".into(),
            files: None,
            asked: false,
            editing: None,
        });
    }

    /// Há um texto mudado e não salvo? Se houver, avisa.
    pub fn unsaved(&mut self) -> bool {
        let dirty = self.detail.as_ref().is_some_and(Detail::dirty);
        if dirty {
            self.say("Salve ou descarte o arquivo aberto primeiro", true);
        }
        dirty
    }

    fn hear(&self, ctx: &egui::Context, serial: u64, payload: Value, wrap: impl FnOnce(Result<Value, String>) -> Heard + Send + 'static) {
        self.ask(ctx, payload, move |r| Message::Heard(serial, wrap(r)));
    }

    pub fn detail(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let p = self.palette;
        let Some(id) = self.detail.as_ref().map(|d| d.id.clone()) else { return };
        let Some(c) = self.list("containers").iter().find(|c| text(c, "id") == id).cloned() else { return };
        let (color, about) = condition(&p, &c);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let above = if c["kube"] == true { "Kubernetes" } else { "Contêineres" };
            if theme::link(ui, &p, above, egui::FontId::proportional(13.0), p.primary_ink).clicked() && !self.unsaved() {
                self.detail = None;
            }
            ui.label(theme::note(&p, "/"));
            ui.label(theme::note(&p, text(&c, "name")));
        });
        if self.detail.is_none() {
            return;
        }
        ui.horizontal(|ui| {
            theme::dot(ui, color, is_on(&c), &about);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                self.container_buttons(ui, ctx, &c);
                ui.add_space(6.0);
                ui.label(theme::muted(&p, &about));
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.add(egui::Label::new(theme::strong(text(&c, "name"), 22.0)).truncate());
                });
            });
        });
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.label(RichText::new(ph::STACK).size(14.0).color(p.text3));
            ui.label(theme::muted(&p, text(&c, "image")));
            ui.add_space(8.0);
            self.short_id(ui, &id);
            ui.add_space(8.0);
            self.ports(ui, ctx, &c);
        });
        ui.add_space(2.0);
        let Some(d) = self.detail.as_mut() else { return };
        theme::tabs(ui, &p, &TABS, &mut d.tab);
        ui.add_space(6.0);
        match d.tab {
            Tab::Logs => self.logs(ui, ctx, &c),
            Tab::Inspect => self.inspect(ui, ctx),
            Tab::Mounts => self.mounts(ui, ctx),
            Tab::Terminal => self.terminal(ui, ctx, &c),
            Tab::Files => self.files(ui, ctx),
            Tab::Usage => self.usage(ui, &c),
        }
    }

    fn logs(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, c: &Value) {
        let p = self.palette;
        let live = self.watch.is_some();
        let run = text(c, "started_at").to_string();
        let Some(d) = self.detail.as_mut() else { return };
        // Cada vez que ele liga, os registros recomeçam daqui.
        if live && d.run.as_ref() != Some(&run) {
            d.run = Some(run);
            d.lines.clear();
            let (tx, ctx, serial, mut rest) = (self.tx.clone(), ctx.clone(), d.serial, Vec::new());
            let stream = Stream::open(&self.connection, &json!({"action": "follow", "id": d.id}), move |bytes| {
                let lines = read_lines(&mut rest, bytes.unwrap_or(b"\n"));
                if !lines.is_empty() {
                    let _ = tx.send(Message::Heard(serial, Heard::Lines(lines)));
                    ctx.request_repaint();
                }
            });
            match stream {
                Ok(stream) => d.stream = Some(stream),
                Err(e) => d.lines.push_back(e),
            }
        }
        let mut copied = false;
        ui.horizontal(|ui| {
            theme::search(ui, &p, &mut d.find, "Buscar nos registros", 260.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if theme::icon(ui, &p, ph::BROOM, "Limpar a tela").clicked() {
                    d.lines.clear();
                }
                if theme::icon(ui, &p, ph::COPY, "Copiar tudo").clicked() {
                    let all: Vec<String> = d.lines.iter().map(|l| terminal::plain(l)).collect();
                    ui.ctx().copy_text(all.join("\n"));
                    copied = true;
                }
            });
        });
        let wanted = d.find.trim().to_lowercase();
        let shown: Vec<&String> = d.lines.iter().filter(|l| wanted.is_empty() || terminal::plain(l).to_lowercase().contains(&wanted)).collect();
        theme::well(&p).show(ui, |ui| {
            if shown.is_empty() {
                let about = if d.lines.is_empty() { "Nada escrito ainda." } else { "Nada encontrado." };
                ui.label(theme::muted(&p, about));
                ui.allocate_space(ui.available_size());
                return;
            }
            ui.spacing_mut().item_spacing.y = 2.0;
            let row = ui.text_style_height(&egui::TextStyle::Monospace);
            ScrollArea::both().auto_shrink(false).stick_to_bottom(true).show_rows(ui, row, shown.len(), |ui, range| {
                for line in &shown[range] {
                    ui.add(egui::Label::new(terminal::colored(&p, line)).selectable(true).extend());
                }
            });
        });
        if copied {
            self.say("Registros copiados", false);
        }
    }

    /// Tudo sobre o contêiner, lido uma vez por visita.
    fn know_all(&mut self, ctx: &egui::Context) -> Option<Result<Value, String>> {
        let d = self.detail.as_mut()?;
        if d.full.is_none() && self.watch.is_some() {
            d.full = Some(Ok(Value::Null));
            let (serial, payload) = (d.serial, json!({"action": "inspect", "id": d.id}));
            self.hear(ctx, serial, payload, Heard::Full);
            return None;
        }
        d.full.clone().filter(|f| *f != Ok(Value::Null))
    }

    fn inspect(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let p = self.palette;
        let shown = match self.know_all(ctx) {
            Some(Ok(v)) => serde_json::to_string_pretty(&v).unwrap_or_default(),
            Some(Err(e)) => e,
            None => "Carregando...".into(),
        };
        ui.horizontal(|ui| {
            ui.label(theme::muted(&p, "Tudo o que o motor sabe dele."));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if theme::icon(ui, &p, ph::COPY, "Copiar tudo").clicked() {
                    ui.ctx().copy_text(shown.clone());
                    self.say("Copiado", false);
                }
            });
        });
        theme::well(&p).show(ui, |ui| {
            ScrollArea::both().auto_shrink(false).show(ui, |ui| {
                ui.add(egui::Label::new(RichText::new(shown).monospace().color(p.text2)).selectable(true).extend());
            });
        });
    }

    fn mounts(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        const MOUNTS: [Column; 3] = [Column("No computador", 220.0, 1.0, 9), Column("No contêiner", 200.0, 1.0, 9), Column("Tipo", 150.0, 0.0, 8)];
        let p = self.palette;
        let all = match self.know_all(ctx) {
            Some(Ok(v)) => v["config"]["mounts"].as_array().cloned().unwrap_or_default(),
            Some(Err(e)) => return drop(ui.label(theme::muted(&p, e))),
            None => return drop(ui.label(theme::muted(&p, "Carregando..."))),
        };
        if all.is_empty() {
            ui.add_space(40.0);
            ui.vertical_centered(|ui| ui.label(theme::muted(&p, "Este contêiner não usa pastas do computador nem volumes.")));
            return;
        }
        theme::Table::show(ui, &p, &MOUNTS, |ui, table| {
            for m in &all {
                let target = text(m, "target");
                table.row(ui, &p, target, false, |ui, column| match column {
                    0 => {
                        let source = match text(m, "kind") {
                            "tmpfs" => "na memória".into(),
                            "bind" if cfg!(windows) => backend::windows_path(text(m, "source")),
                            _ => text(m, "source").to_string(),
                        };
                        ui.add(egui::Label::new(theme::strong(source, 13.5)).truncate());
                    }
                    1 if theme::link(ui, &p, target, egui::FontId::proportional(13.5), p.primary_ink).on_hover_text("Ver os arquivos").clicked() => {
                        self.browse(target);
                    }
                    1 => {}
                    _ => {
                        let kind = match text(m, "kind") {
                            "bind" => "pasta",
                            "volume" => "volume",
                            _ => "memória",
                        };
                        let only = if m["read_only"].as_bool() == Some(true) { ", só leitura" } else { "" };
                        theme::cell(ui, &p, format!("{kind}{only}"));
                    }
                });
            }
        });
    }

    fn terminal(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, c: &Value) {
        let p = self.palette;
        let live = self.watch.is_some();
        let Some(d) = self.detail.as_mut() else { return };
        if text(c, "status") != "running" {
            d.terminal = None;
            ui.add_space(40.0);
            ui.vertical_centered(|ui| ui.label(theme::muted(&p, "Ligue o contêiner para usar o terminal.")));
            return;
        }
        if d.terminal.is_none() && live {
            d.terminal = Some(Terminal::open(&self.connection, &d.id, ctx));
        }
        let ended = matches!(&d.terminal, Some(Ok(t)) if t.ended());
        let (mut again, mut outside) = (false, false);
        ui.horizontal(|ui| {
            ui.label(theme::muted(&p, if ended { "O terminal foi fechado." } else { "Comandos rodam dentro do contêiner." }));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if cfg!(windows) {
                    outside = theme::icon(ui, &p, ph::ARROW_SQUARE_OUT, "Abrir em outra janela").clicked();
                }
                again = theme::icon(ui, &p, ph::ARROW_CLOCKWISE, "Começar de novo").clicked();
            });
        });
        if again {
            d.terminal = None;
        }
        theme::well(&p).show(ui, |ui| match &mut d.terminal {
            Some(Ok(t)) => t.show(ui, &p),
            Some(Err(e)) => drop(ui.label(theme::muted(&p, e.as_str()))),
            None => drop(ui.allocate_space(ui.available_size())),
        });
        #[cfg(windows)]
        if outside {
            if let Err(e) = backend::terminal(&self.connection, text(c, "id")) {
                self.say(e, true);
            }
        }
    }

    fn browse(&mut self, folder: &str) {
        if let Some(d) = self.detail.as_mut() {
            d.tab = Tab::Files;
            d.folder = folder.into();
            d.files = None;
            d.asked = false;
        }
    }

    fn files(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let p = self.palette;
        let live = self.watch.is_some();
        let Some(d) = self.detail.as_mut() else { return };
        if d.editing.is_some() {
            return self.edit(ui, ctx);
        }
        let (id, folder, serial) = (d.id.clone(), d.folder.clone(), d.serial);
        if !d.asked && live {
            d.asked = true;
            let asked = folder.clone();
            self.hear(ctx, serial, json!({"action": "list_files", "id": id, "path": folder}), move |r| Heard::Files(asked, r));
        }
        let Some(d) = self.detail.as_mut() else { return };
        let files = d.files.clone();
        // Arquivos soltos na janela entram na pasta aberta.
        let dropped: Vec<_> = ctx.input(|i| i.raw.dropped_files.iter().filter_map(|f| f.path.clone()).collect());
        for path in dropped {
            self.copy_in(ctx, &id, &path, &folder);
        }
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 5.0;
            if theme::link(ui, &p, "/", theme::bold(14.0), p.primary_ink).clicked() {
                self.browse("/");
            }
            let mut path = String::new();
            for part in folder.split('/').filter(|s| !s.is_empty()) {
                path = format!("{path}/{part}");
                if path.matches('/').count() > 1 {
                    ui.label(theme::muted(&p, "/"));
                }
                if theme::link(ui, &p, part, theme::bold(14.0), p.primary_ink).clicked() {
                    self.browse(&path);
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if theme::icon(ui, &p, ph::ARROW_CLOCKWISE, "Ler de novo").clicked() {
                    self.browse(&folder);
                }
                #[cfg(windows)]
                if theme::secondary(ui, &p, ph::UPLOAD_SIMPLE, "Trazer arquivo").on_hover_text("Ou arraste para esta janela").clicked() {
                    let (tx, ctx, id, folder) = (self.tx.clone(), ctx.clone(), id.clone(), folder.clone());
                    std::thread::spawn(move || {
                        if let Some(path) = rfd::FileDialog::new().set_title("Escolha o arquivo").pick_file() {
                            let _ = tx.send(Message::Bring { id, path, folder });
                            ctx.request_repaint();
                        }
                    });
                }
                #[cfg(not(windows))]
                ui.label(theme::note(&p, "Arraste um arquivo para cá"));
            });
        });
        let files = match files {
            Some(Ok(files)) => files,
            Some(Err(e)) => return drop(ui.label(theme::muted(&p, e))),
            None => return drop(ui.label(theme::muted(&p, "Lendo a pasta..."))),
        };
        if files.is_empty() {
            ui.add_space(40.0);
            ui.vertical_centered(|ui| ui.label(theme::muted(&p, "Pasta vazia.")));
            return;
        }
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            theme::Table::show(ui, &p, &FILES, |ui, table| {
                for f in &files {
                    let (name, link) = (text(f, "name"), text(f, "link"));
                    let (path, dir) = (join(&folder, name), f["folder"].as_bool() == Some(true));
                    table.row(ui, &p, name, false, |ui, column| match column {
                        0 => {
                            let (icon, ink) = if dir { (ph::FOLDER, p.primary_ink) } else if link.is_empty() { (ph::FILE, p.text3) } else { (ph::LINK, p.text3) };
                            ui.label(RichText::new(icon).size(17.0).color(ink));
                            ui.add_space(3.0);
                            let shown = if link.is_empty() { name.to_string() } else { format!("{name}  →  {link}") };
                            if theme::link(ui, &p, &shown, egui::FontId::proportional(14.0), p.text).clicked() {
                                // Um link costuma levar a uma pasta quando fica na raiz.
                                if dir || !link.is_empty() && !link.contains('.') && folder == "/" {
                                    self.browse(&path);
                                } else {
                                    let asked = path.clone();
                                    self.hear(ctx, serial, json!({"action": "read_file", "id": id, "path": path}), move |r| Heard::Text(asked, r));
                                }
                            }
                        }
                        1 => {
                            ui.label(RichText::new(permissions(f["mode"].as_u64().unwrap_or(0) as u32)).monospace().size(12.0).color(p.text3));
                        }
                        2 => theme::cell(ui, &p, when::ago(f["mtime"].as_i64())),
                        3 if !dir => theme::cell(ui, &p, size(f["size"].as_u64().unwrap_or(0))),
                        4 => {
                            if theme::solid(ui, &p, ph::TRASH, "Apagar", p.danger_ink).clicked() {
                                self.open(Dialog::Confirm {
                                    title: format!("Apagar {name}?"),
                                    text: if dir { "A pasta e tudo o que está nela são apagados do contêiner." } else { "O arquivo é apagado do contêiner." }.into(),
                                    yes: "Apagar",
                                    payloads: vec![json!({"action": "remove_file", "id": id, "path": path})],
                                });
                            }
                            if theme::icon(ui, &p, ph::DOWNLOAD_SIMPLE, "Copiar para o computador").clicked() {
                                self.copy_out(ctx, &id, &path);
                            }
                        }
                        _ => {}
                    });
                }
            });
        });
    }

    pub fn copy_in(&mut self, ctx: &egui::Context, id: &str, from: &std::path::Path, folder: &str) {
        let from = from.to_string_lossy();
        let from = if cfg!(windows) { backend::linux_path(&from) } else { from.into_owned() };
        self.act(ctx, "", "Copiando para o contêiner", json!({"action": "copy_in", "id": id, "from": from, "to": format!("{}/", folder.trim_end_matches('/'))}));
    }

    fn copy_out(&mut self, ctx: &egui::Context, id: &str, path: &str) {
        #[cfg(windows)]
        {
            let (tx, ctx, id, path) = (self.tx.clone(), ctx.clone(), id.to_string(), path.to_string());
            std::thread::spawn(move || {
                if let Some(folder) = rfd::FileDialog::new().set_title("Escolha onde guardar").pick_folder() {
                    let _ = tx.send(Message::Take { id, path, folder });
                    ctx.request_repaint();
                }
            });
        }
        #[cfg(not(windows))]
        {
            let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
            let folder = Some(home.join("Downloads")).filter(|f| f.is_dir()).unwrap_or(home);
            self.take(ctx, id, path, &folder);
        }
    }

    pub fn take(&mut self, ctx: &egui::Context, id: &str, path: &str, folder: &std::path::Path) {
        // Não passa por cima do que a pessoa já tem.
        let name = path.rsplit('/').next().unwrap_or_default();
        if folder.join(name).exists() {
            return self.say(format!("Já existe {name} em {}", folder.display()), true);
        }
        let to = folder.to_string_lossy();
        let to = if cfg!(windows) { backend::linux_path(&to) } else { to.into_owned() };
        self.act(ctx, "", "Copiando para o computador", json!({"action": "copy_out", "id": id, "path": path, "to": to}));
    }

    fn edit(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let p = self.palette;
        let Some(d) = self.detail.as_mut() else { return };
        let (id, serial, dirty) = (d.id.clone(), d.serial, d.dirty());
        let Some(e) = d.editing.as_mut() else { return };
        let (mut save, mut close) = (dirty && ui.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, egui::Key::S)), false);
        ui.horizontal(|ui| {
            ui.label(RichText::new(ph::FILE_TEXT).size(17.0).color(p.primary_ink));
            ui.label(theme::strong(&e.path, 14.0));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_enabled_ui(dirty, |ui| save |= theme::primary(ui, ph::FLOPPY_DISK, "Salvar").clicked());
                close = theme::secondary(ui, &p, "", if dirty { "Descartar" } else { "Fechar" }).clicked();
            });
        });
        theme::well(&p).show(ui, |ui| {
            ScrollArea::both().auto_shrink(false).show(ui, |ui| {
                ui.add(egui::TextEdit::multiline(&mut e.text).code_editor().frame(false).desired_width(f32::INFINITY));
            });
        });
        if save {
            let (path, text) = (e.path.clone(), e.text.clone());
            let payload = json!({"action": "write_file", "id": id, "path": path, "text": text});
            self.hear(ctx, serial, payload, move |r| Heard::Saved(path, text, r));
        } else if close {
            d.editing = None;
        }
    }

    fn usage(&mut self, ui: &mut egui::Ui, c: &Value) {
        let p = self.palette;
        let id = text(c, "id");
        if !is_on(c) {
            ui.add_space(40.0);
            ui.vertical_centered(|ui| ui.label(theme::muted(&p, "Ligue o contêiner para ver quanto ele gasta.")));
            return;
        }
        let mut history = self.history.get(id).cloned().unwrap_or_default();
        // O motor só avisa quando muda: até agora vale a última medida.
        if let Some((_, last)) = history.back().cloned() {
            history.push_back((Instant::now(), last));
        }
        // Cresce junto com o que já foi medido, até 5 minutos.
        let minutes = history.front().map_or(0.0, |(t, _)| t.elapsed().as_secs_f32() / 60.0).ceil().clamp(1.0, 5.0);
        let last = history.back().map(|(_, v)| v.clone()).unwrap_or_default();
        let plain = |key: &str| -> Vec<(Instant, f64)> { history.iter().map(|(t, v)| (*t, v[key].as_f64().unwrap_or(0.0))).collect() };
        let total = |key: &str| size(last[key].as_u64().unwrap_or(0));
        let second = egui::Color32::from_rgb(0x2b, 0xbd, 0xee);
        let blocks: [(&str, String, String, Vec<(Vec<(Instant, f64)>, egui::Color32)>, f64); 4] = [
            ("CPU", percent(last["cpu"].as_f64().unwrap_or(0.0)), format!("{} programas rodando", last["programs"].as_u64().unwrap_or(0)), vec![(plain("cpu"), p.primary)], 1.0),
            ("Memória", total("memory"), format!("de {}", total("limit")), vec![(plain("memory"), p.primary)], 1e6),
            ("Rede", total("received"), format!("recebidos  ·  {} enviados", total("sent")), vec![(rate(&history, "received"), p.primary), (rate(&history, "sent"), second)], 1e3),
            ("Disco", total("read"), format!("lidos  ·  {} gravados", total("written")), vec![(rate(&history, "read"), p.primary), (rate(&history, "written"), second)], 1e3),
        ];
        let height = ((ui.available_height() - 210.0) / 2.0).clamp(70.0, 200.0);
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            for pair in blocks.chunks(2) {
                ui.columns(2, |cols| {
                    for (ui, (name, value, about, lines, least)) in cols.iter_mut().zip(pair) {
                        theme::card(&p).show(ui, |ui| {
                            ui.label(theme::note(&p, *name));
                            ui.horizontal(|ui| {
                                ui.label(theme::strong(value, 17.0));
                                ui.label(theme::muted(&p, about));
                            });
                            let top = lines.iter().flat_map(|(l, _)| l).map(|(_, v)| *v).fold(*least, f64::max) * 1.2;
                            let place = |(t, v): &(Instant, f64)| (1.0 - t.elapsed().as_secs_f32() / (minutes * 60.0), (*v / top) as f32);
                            let points: Vec<Vec<(f32, f32)>> = lines.iter().map(|(l, _)| l.iter().map(place).filter(|(x, _)| *x >= 0.0).collect()).collect();
                            let drawn: Vec<(&[(f32, f32)], egui::Color32)> = points.iter().zip(lines).map(|(l, (_, color))| (l.as_slice(), *color)).collect();
                            theme::chart(ui, &p, height, &drawn);
                        });
                    }
                });
                ui.add_space(8.0);
            }
            ui.label(theme::note(&p, if minutes < 2.0 { "Último minuto".into() } else { format!("Últimos {minutes} minutos") }));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_survive_being_cut_in_the_middle() {
        let whole = "{\"line\":\"olá\"}\n{\"line\":\"fim\"}\n{\"version\":1,\"ok\":true,\"data\":null}\n".as_bytes();
        for cut in 0..whole.len() {
            let mut rest = Vec::new();
            let mut lines = read_lines(&mut rest, &whole[..cut]);
            lines.extend(read_lines(&mut rest, &whole[cut..]));
            assert_eq!(lines, ["olá", "fim"]);
        }
    }

    #[test]
    fn shows_permissions_like_ls() {
        assert_eq!((permissions(0o040755), permissions(0o100640)), ("drwxr-xr-x".into(), "-rw-r-----".into()));
        assert_eq!((join("/", "etc"), join("/etc", "hosts")), ("/etc".into(), "/etc/hosts".into()));
    }

    #[test]
    fn totals_become_speed() {
        let start = Instant::now();
        let history = VecDeque::from([(start, json!({"n": 100})), (start + Duration::from_secs(2), json!({"n": 300})), (start + Duration::from_secs(4), json!({"n": 0}))]);
        // Voltou ao zero: o contêiner reiniciou, não andou para trás.
        assert_eq!(rate(&history, "n").iter().map(|(_, v)| *v).collect::<Vec<_>>(), [100.0, 0.0]);
    }
}
