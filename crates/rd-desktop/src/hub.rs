//! A página do Hub: procurar e baixar do Docker Hub, e guardar as próprias
//! imagens no Hub deste computador.

use super::*;
use dialogs::Target;
use markdown::plain;
use theme::Column;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Explore,
    Account,
    Mine,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    Tags,
    About,
}

/// O que se pergunta ao Docker Hub, cada um com a sua resposta.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    Found,
    Official,
    Account,
    About,
    Tags,
}

/// Uma resposta que chega depois.
#[derive(Default)]
struct Load {
    serial: u64,
    /// Ainda falta chegar algo, a primeira página ou a seguinte.
    waiting: bool,
    value: Option<Result<Value, String>>,
}

impl Load {
    fn ready(&self) -> Option<&Value> {
        self.value.as_ref()?.as_ref().ok()
    }

    fn list(&self) -> &[Value] {
        self.ready().and_then(|v| v["list"].as_array().or(v.as_array())).map_or(&[], Vec::as_slice)
    }

    fn total(&self) -> u64 {
        self.ready().and_then(|v| v["total"].as_u64()).unwrap_or(0)
    }
}

/// Uma imagem aberta.
struct Open {
    name: String,
    part: Part,
    filter: String,
    typed: Option<Instant>,
    page: usize,
    about: Load,
    tags: Load,
}

impl Open {
    fn new(name: &str) -> Open {
        Open { name: name.into(), part: Part::Tags, filter: String::new(), typed: None, page: 1, about: Load::default(), tags: Load::default() }
    }
}

pub struct Model {
    pub tab: Tab,
    text: String,
    typed: Option<Instant>,
    /// O que já foi perguntado, e até que página.
    asked: String,
    page: usize,
    category: String,
    found: Load,
    official: Load,
    account: Load,
    /// De quem é a lista da conta.
    owner: String,
    open: Option<Open>,
}

impl Default for Model {
    fn default() -> Self {
        Model {
            tab: Tab::Explore,
            text: String::new(),
            typed: None,
            asked: String::new(),
            page: 1,
            category: String::new(),
            found: Load::default(),
            official: Load::default(),
            account: Load::default(),
            owner: String::new(),
            open: None,
        }
    }
}

impl Model {
    fn load(&mut self, what: Ask) -> Option<&mut Load> {
        Some(match what {
            Ask::Found => &mut self.found,
            Ask::Official => &mut self.official,
            Ask::Account => &mut self.account,
            Ask::About => &mut self.open.as_mut()?.about,
            Ask::Tags => &mut self.open.as_mut()?.tags,
        })
    }
}

/// Espera a pessoa parar de digitar antes de perguntar.
fn paused(ctx: &egui::Context, typed: Option<Instant>) -> bool {
    const PAUSE: Duration = Duration::from_millis(500);
    let Some(typed) = typed else { return false };
    match PAUSE.checked_sub(typed.elapsed()) {
        Some(left) => {
            ctx.request_repaint_after(left);
            false
        }
        None => true,
    }
}

const TAGS: [Column; 6] = [
    Column("Versão", 150.0, 1.5, 9),
    Column("Neste computador", 124.0, 0.3, 6),
    Column("Download", 76.0, 0.0, 7),
    Column("Enviada", 84.0, 0.0, 5),
    Column("Roda em", 130.0, 1.0, 3),
    Column("Ações", 70.0, 0.0, 9),
];
const KEPT: [Column; 5] = [
    Column("Imagem", 180.0, 2.0, 9),
    Column("Versão", 90.0, 0.8, 9),
    Column("Guardada", 84.0, 0.0, 4),
    Column("Tamanho", 76.0, 0.0, 5),
    Column("Ações", 168.0, 0.0, 9),
];

/// `1,2 mil`, `46 mi`, `5,4 bi`.
fn many(n: u64) -> String {
    let (n, unit) = match n {
        0..1_000 => return n.to_string(),
        1_000..1_000_000 => (n as f64 / 1e3, "mil"),
        1_000_000..1_000_000_000 => (n as f64 / 1e6, "mi"),
        _ => (n as f64 / 1e9, "bi"),
    };
    if n < 10.0 { format!("{n:.1} {unit}").replace('.', ",") } else { format!("{n:.0} {unit}") }
}

/// O nome da área, em português.
fn category(name: &str) -> &str {
    match name {
        "Languages & frameworks" => "Linguagens",
        "Databases & storage" => "Bancos de dados",
        "Operating systems" => "Sistemas",
        "Web servers" => "Servidores web",
        "Monitoring & observability" => "Monitoramento",
        "Developer tools" => "Ferramentas",
        "Message queues" => "Filas de mensagens",
        "Networking" => "Redes",
        "Security" => "Segurança",
        "Integration & delivery" => "Integração e entrega",
        "Content management system" => "Sites e conteúdo",
        "Machine learning & AI" => "Inteligência artificial",
        "Data science" => "Ciência de dados",
        "Web analytics" => "Análise de acessos",
        "API management" => "APIs",
        "Internet of things" => "Internet das coisas",
        other => other,
    }
}

fn numbers(repo: &Value) -> String {
    let n = |key: &str| repo[key].as_u64().unwrap_or(0);
    let mut out = format!("{}  {}", ph::DOWNLOAD_SIMPLE, many(n("pulls")));
    if n("stars") > 0 {
        out.push_str(&format!("     {}  {}", ph::STAR, many(n("stars"))));
    }
    let when = text(repo, "updated");
    if !when.is_empty() {
        out.push_str(&format!("     {}  {}", ph::CLOCK, when::ago(when::seconds(when))));
    }
    out
}

fn badge(ui: &mut egui::Ui, p: &Palette, repo: &Value) {
    if repo["official"] == true {
        theme::badge(ui, "Oficial", p.success_subtle, p.success_ink);
    } else if repo["private"] == true {
        theme::badge(ui, "Privada", p.primary_subtle, p.primary_ink);
    }
}

fn card(ui: &mut egui::Ui, p: &Palette, repo: &Value) {
    ui.spacing_mut().item_spacing = Vec2::new(8.0, 5.0);
    ui.horizontal(|ui| {
        theme::initial(ui, text(repo, "name"), 30.0);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            badge(ui, p, repo);
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| ui.add(egui::Label::new(theme::strong(text(repo, "name"), 14.0)).truncate()));
        });
    });
    let mut job = egui::text::LayoutJob::simple(plain(text(repo, "description")), egui::FontId::proportional(12.5), p.text2, ui.available_width());
    job.wrap.max_rows = 2;
    let galley = ui.painter().layout_job(job);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 36.0), Sense::hover());
    ui.painter().galley(rect.min, galley, p.text2);
    ui.label(theme::note(p, numbers(repo)));
}

/// O botão da página seguinte, ou a espera por ela.
fn more(ui: &mut egui::Ui, p: &Palette, waiting: bool) -> bool {
    ui.add_space(8.0);
    ui.vertical_centered(|ui| {
        if waiting {
            ui.add(egui::Spinner::new().size(22.0).color(p.primary));
            return false;
        }
        theme::secondary(ui, p, ph::ARROW_DOWN, "Mostrar mais").clicked()
    })
    .inner
}

impl App {
    fn ask_hub(&mut self, ctx: &egui::Context, what: Ask, payload: Value) {
        self.next_job += 1;
        let serial = self.next_job;
        let Some(load) = self.hub.load(what) else { return };
        (load.serial, load.waiting) = (serial, true);
        // A página seguinte se junta ao que já está na tela.
        if payload["page"].as_u64().unwrap_or(1) == 1 {
            load.value = None;
        }
        self.ask(ctx, payload, move |result| Message::Hub(what, serial, result));
    }

    pub fn heard_hub(&mut self, what: Ask, serial: u64, result: Result<Value, String>) {
        // A resposta de uma pergunta que já foi trocada por outra não serve.
        let Some(load) = self.hub.load(what).filter(|l| l.serial == serial) else { return };
        load.waiting = false;
        match (&mut load.value, result) {
            (Some(Ok(before)), Ok(mut next)) => {
                let next = next["list"].as_array_mut().map(std::mem::take).unwrap_or_default();
                if let Some(list) = before["list"].as_array_mut() {
                    list.extend(next);
                }
            }
            (Some(Ok(_)), Err(e)) => {
                // O que já apareceu continua, e dá para pedir de novo.
                match &mut self.hub.open {
                    Some(o) if what == Ask::Tags => o.page -= 1,
                    _ => self.hub.page -= 1,
                }
                self.say(e, true);
            }
            (_, result) => load.value = Some(result),
        }
    }

    /// Procura no Docker Hub, vindo de qualquer lugar do aplicativo.
    pub fn look_in_hub(&mut self, ctx: &egui::Context, text: &str) {
        self.go(Page::Hub);
        if self.page == Page::Hub {
            (self.hub.tab, self.hub.open, self.hub.text) = (Tab::Explore, None, text.into());
            self.search_hub(ctx, 1);
        }
    }

    fn search_hub(&mut self, ctx: &egui::Context, page: usize) {
        let text = self.hub.text.trim().to_string();
        self.hub.typed = None;
        if text.is_empty() {
            (self.hub.asked, self.hub.found) = (text, Load::default());
            return;
        }
        (self.hub.asked, self.hub.page) = (text.clone(), page);
        self.ask_hub(ctx, Ask::Found, json!({"action": "hub_search", "text": text, "page": page}));
    }

    fn ask_official(&mut self, ctx: &egui::Context) {
        self.ask_hub(ctx, Ask::Official, json!({"action": "hub_official"}));
    }

    fn ask_account(&mut self, ctx: &egui::Context) {
        self.ask_hub(ctx, Ask::Account, json!({"action": "hub_mine"}));
    }

    fn ask_about(&mut self, ctx: &egui::Context) {
        let Some(o) = &self.hub.open else { return };
        let payload = json!({"action": "hub_details", "name": o.name});
        self.ask_hub(ctx, Ask::About, payload);
    }

    fn ask_tags(&mut self, ctx: &egui::Context, page: usize) {
        let Some(o) = &mut self.hub.open else { return };
        (o.page, o.typed) = (page, None);
        let payload = json!({"action": "hub_tags", "name": o.name, "text": o.filter.trim(), "page": page});
        self.ask_hub(ctx, Ask::Tags, payload);
    }

    fn open_in_hub(&mut self, ctx: &egui::Context, name: &str) {
        self.hub.open = Some(Open::new(name));
        self.ask_about(ctx);
        self.ask_tags(ctx, 1);
    }

    /// O endereço do Hub próprio, se ele estiver ligado.
    pub fn own_hub(&self) -> Option<&str> {
        (self.data["hub"]["state"] == "on").then(|| text(&self.data["hub"], "address"))
    }

    /// Onde a pessoa está dentro da página.
    pub fn hub_place(&self) -> String {
        match &self.hub.open {
            Some(o) => format!("imagem {}", o.name),
            None => (self.hub.tab as u8).to_string(),
        }
    }

    pub fn hub_page(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let p = self.palette;
        if self.hub.open.is_some() {
            return self.hub_image(ui, ctx);
        }
        let account = text(&self.data, "account").to_string();
        // Com ou sem conta, o Docker Hub mostra coisas diferentes.
        if self.hub.owner != account {
            self.hub.owner = account.clone();
            (self.hub.official, self.hub.account) = Default::default();
        }
        self.title(ui, "Hub", |app, ui| {
            if account.is_empty() {
                if theme::secondary(ui, &p, ph::SIGN_IN, "Entrar").on_hover_text("Com a sua conta do Docker Hub").clicked() {
                    app.open(Dialog::login());
                }
                return;
            }
            let who = theme::secondary(ui, &p, ph::USER, &account);
            egui::Popup::menu(&who).show(|ui| {
                ui.set_min_width(180.0);
                if menu_item(ui, ph::SIGN_OUT, "Sair da conta") {
                    app.act(ctx, "conta", "Saindo", json!({"action": "logout", "server": "docker.io"}));
                }
            });
        });
        theme::tabs(ui, &p, &[(Tab::Explore, "Docker Hub"), (Tab::Account, "Minha conta"), (Tab::Mine, "Meu Hub")], &mut self.hub.tab);
        ui.add_space(10.0);
        match self.hub.tab {
            Tab::Explore => self.explore(ui, ctx),
            Tab::Account => self.account(ui, ctx, &account),
            Tab::Mine => self.own(ui, ctx),
        }
    }

    fn explore(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let p = self.palette;
        let areas: BTreeSet<String> = self.hub.official.list().iter().flat_map(|r| r["categories"].as_array().into_iter().flatten()).filter_map(|c| c.as_str().map(String::from)).collect();
        let mut areas: Vec<&String> = areas.iter().collect();
        areas.sort_by_key(|a| category(a));
        let mut go = false;
        ui.horizontal(|ui| {
            let field = theme::search(ui, &p, &mut self.hub.text, "Procurar imagens: postgres, node, n8n…", 380.0);
            if field.changed() {
                self.hub.typed = Some(Instant::now());
            }
            go = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if self.hub.asked.is_empty() && !areas.is_empty() {
                let now = if self.hub.category.is_empty() { "Todas as áreas" } else { category(&self.hub.category) }.to_string();
                egui::ComboBox::from_id_salt("area").width(190.0).height(420.0).selected_text(now).show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.hub.category, String::new(), "Todas as áreas");
                    for area in areas {
                        ui.selectable_value(&mut self.hub.category, area.clone(), category(area));
                    }
                });
            }
        });
        if paused(ctx, self.hub.typed) || go {
            self.hub.typed = None;
            if self.hub.text.trim() != self.hub.asked {
                self.search_hub(ctx, 1);
            }
        }
        ui.add_space(6.0);
        if self.hub.asked.is_empty() {
            if self.hub.official.serial == 0 {
                self.ask_official(ctx);
            }
            match self.hub_waiting(ui, Ask::Official) {
                Some(true) => return self.ask_official(ctx),
                Some(false) => return,
                None => {}
            }
            let area = &self.hub.category;
            let fits = |r: &&Value| area.is_empty() || r["categories"].as_array().is_some_and(|c| c.iter().any(|c| c == area.as_str()));
            let shown: Vec<Value> = self.hub.official.list().iter().filter(fits).cloned().collect();
            let total = self.hub.official.total();
            let mut note = format!("{} imagens oficiais, das mais baixadas para as menos.", shown.len());
            if total > self.hub.official.list().len() as u64 {
                note.push_str(&format!(" São {total}: sem conta, o Docker Hub só lista estas, mas a busca acha todas."));
            }
            ui.add(egui::Label::new(theme::muted(&p, note)).wrap());
            ui.add_space(4.0);
            return self.cards(ui, ctx, &shown);
        }
        match self.hub_waiting(ui, Ask::Found) {
            Some(true) => return self.search_hub(ctx, 1),
            Some(false) => return,
            None => {}
        }
        let (shown, total, waiting) = (self.hub.found.list().to_vec(), self.hub.found.total(), self.hub.found.waiting);
        if shown.is_empty() {
            return self.nothing_found(ui);
        }
        ui.label(theme::muted(&p, if total == 1 { "1 imagem encontrada.".into() } else { format!("{} imagens encontradas.", many(total)) }));
        ui.add_space(4.0);
        self.cards(ui, ctx, &shown);
        if total > shown.len() as u64 && more(ui, &p, waiting) {
            self.search_hub(ctx, self.hub.page + 1);
        }
    }

    /// Mostra a espera ou o erro. Nada quando a resposta está pronta; `true`
    /// quando a pessoa quer tentar de novo.
    fn hub_waiting(&mut self, ui: &mut egui::Ui, what: Ask) -> Option<bool> {
        let p = self.palette;
        let error = match &self.hub.load(what)?.value {
            Some(Ok(_)) => return None,
            Some(Err(e)) => e.as_str(),
            None => "",
        };
        ui.add_space(50.0);
        let again = ui.vertical_centered(|ui| {
            if error.is_empty() {
                ui.add(egui::Spinner::new().size(28.0).color(p.primary));
                return false;
            }
            ui.label(RichText::new(ph::CLOUD_SLASH).size(38.0).color(p.text3));
            ui.label(theme::muted(&p, error));
            ui.add_space(4.0);
            theme::secondary(ui, &p, ph::ARROW_CLOCKWISE, "Tentar de novo").clicked()
        });
        Some(again.inner)
    }

    fn cards(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, list: &[Value]) {
        const GAP: f32 = 12.0;
        let p = self.palette;
        let columns = ((ui.available_width() + GAP) / (270.0 + GAP)).floor().max(1.0) as usize;
        let side = Vec2::new((ui.available_width() - GAP * (columns - 1) as f32) / columns as f32, 122.0);
        let mut chosen = None;
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing = Vec2::splat(GAP);
            for row in list.chunks(columns) {
                ui.horizontal(|ui| {
                    for repo in row {
                        let name = text(repo, "name");
                        let (rect, response) = ui.allocate_exact_size(side, Sense::click());
                        if !ui.is_rect_visible(rect) {
                            continue;
                        }
                        theme::tile(ui, &p, rect, &response);
                        let mut inside = ui.new_child(egui::UiBuilder::new().id_salt(name).max_rect(rect.shrink2(Vec2::new(14.0, 12.0))).layout(Layout::top_down(Align::Min)));
                        card(&mut inside, &p, repo);
                        response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, name));
                        if response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                            chosen = Some(name.to_string());
                        }
                    }
                });
            }
        });
        if let Some(name) = chosen {
            self.open_in_hub(ctx, &name);
        }
    }

    /// Uma imagem do Docker Hub, com as versões e a página dela.
    fn hub_image(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let p = self.palette;
        let Some(o) = &self.hub.open else { return };
        let (name, about) = (o.name.clone(), o.about.ready().cloned().unwrap_or_default());
        let mut close = false;
        ui.horizontal(|ui| {
            ui.set_min_height(40.0);
            close = theme::icon(ui, &p, ph::ARROW_LEFT, "Voltar").clicked();
            theme::initial(ui, &name, 36.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                self.get(ui, ctx, &name, true);
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.add(egui::Label::new(theme::strong(&name, 22.0)).truncate());
                    badge(ui, &p, &about);
                });
            });
        });
        if close || self.dialog.is_none() && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.hub.open = None;
            return;
        }
        ui.add_space(4.0);
        if !about.is_null() {
            ui.add(egui::Label::new(theme::muted(&p, plain(text(&about, "description")))).wrap());
            ui.label(theme::note(&p, numbers(&about)));
        }
        ui.add_space(4.0);
        let Some(o) = &mut self.hub.open else { return };
        theme::tabs(ui, &p, &[(Part::Tags, "Versões"), (Part::About, "Sobre")], &mut o.part);
        ui.add_space(10.0);
        if o.part == Part::Tags {
            return self.hub_tags(ui, ctx, &name);
        }
        match self.hub_waiting(ui, Ask::About) {
            Some(true) => self.ask_about(ctx),
            Some(false) => {}
            None if text(&about, "about").trim().is_empty() => self.nothing_yet(ui, ph::FILE_TEXT, "Quem fez esta imagem não escreveu nada sobre ela."),
            None => markdown::show(ui, &p, text(&about, "about")),
        }
    }

    /// Os botões de baixar e de rodar.
    fn get(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, image: &str, wide: bool) {
        let p = self.palette;
        if self.busy(image) {
            ui.add(egui::Spinner::new().size(18.0).color(p.primary));
            return;
        }
        let run = if wide { theme::primary(ui, ph::PLAY, "Rodar") } else { theme::solid(ui, &p, ph::PLAY, "Criar um contêiner", p.primary_ink) };
        if run.clicked() {
            self.open(Dialog::New(Box::new(NewContainer::of(image))));
        }
        let pull = if wide { theme::secondary(ui, &p, ph::DOWNLOAD_SIMPLE, "Baixar") } else { theme::icon(ui, &p, ph::DOWNLOAD_SIMPLE, "Baixar") };
        if pull.clicked() {
            self.act(ctx, image, &format!("Baixando {image}"), json!({"action": "pull", "image": image}));
        }
    }

    /// Se esta versão já está aqui, e se é a mesma de lá.
    fn here(&self, image: &str, tag: &Value) -> Option<bool> {
        let mine = self.list("images").iter().find(|v| image_name(v) == image)?;
        let mine = text(mine, "manifest_digest");
        Some(mine == text(tag, "digest") || tag["versions"].as_array().is_some_and(|v| v.iter().any(|d| d == mine)))
    }

    fn hub_tags(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, name: &str) {
        let p = self.palette;
        let Some(o) = &mut self.hub.open else { return };
        if theme::search(ui, &p, &mut o.filter, "Filtrar versões: 17, alpine…", 260.0).changed() {
            o.typed = Some(Instant::now());
        }
        if paused(ctx, o.typed) {
            self.ask_tags(ctx, 1);
        }
        ui.add_space(4.0);
        match self.hub_waiting(ui, Ask::Tags) {
            Some(true) => return self.ask_tags(ctx, 1),
            Some(false) => return,
            None => {}
        }
        let Some(o) = &self.hub.open else { return };
        let (list, total, waiting, page) = (o.tags.list().to_vec(), o.tags.total(), o.tags.waiting, o.page);
        if list.is_empty() {
            return self.nothing_found(ui);
        }
        theme::Table::show(ui, &p, &TAGS, |ui, table| {
            for tag in &list {
                let image = format!("{name}:{}", text(tag, "name"));
                let bytes = tag["size"].as_u64().unwrap_or(0);
                table.row(ui, &p, &image, false, |ui, column| match column {
                    0 => {
                        ui.add(egui::Label::new(theme::strong(text(tag, "name"), 14.0)).truncate());
                    }
                    1 => match self.here(&image, tag) {
                        Some(true) => theme::badge(ui, "Baixada", p.success_subtle, p.success_ink),
                        Some(false) => theme::badge(ui, "Tem mais nova", p.primary_subtle, p.primary_ink),
                        None => {}
                    },
                    2 => theme::cell(ui, &p, if bytes > 0 { size(bytes) } else { "–".into() }),
                    3 => theme::cell(ui, &p, when::ago(when::seconds(text(tag, "updated")))),
                    4 => {
                        let short: Vec<&str> = tag["platforms"].as_array().into_iter().flatten().filter_map(Value::as_str).map(|p| p.trim_start_matches("linux/")).map(|p| if p == "arm64/v8" { "arm64" } else { p }).collect();
                        theme::cell(ui, &p, short.join(", "));
                    }
                    _ => self.get(ui, ctx, &image, false),
                });
            }
        });
        if total > list.len() as u64 && more(ui, &p, waiting) {
            self.ask_tags(ctx, page + 1);
        }
    }

    /// Os repositórios da conta do Docker Hub.
    fn account(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, account: &str) {
        let p = self.palette;
        if account.is_empty() {
            ui.add_space(50.0);
            ui.vertical_centered(|ui| {
                ui.label(RichText::new(ph::USER_CIRCLE).size(44.0).color(p.primary_ink));
                ui.label(theme::strong("Entre na sua conta do Docker Hub", 18.0));
                ui.label(theme::muted(&p, "Para ver os seus repositórios, enviar imagens e ter um limite maior de downloads. Para o resto não precisa de conta."));
                ui.add_space(8.0);
                if theme::primary(ui, ph::SIGN_IN, "Entrar").clicked() {
                    self.open(Dialog::login());
                }
            });
            return;
        }
        if self.hub.account.serial == 0 {
            self.ask_account(ctx);
        }
        ui.horizontal(|ui| {
            if theme::primary(ui, ph::UPLOAD_SIMPLE, "Enviar imagem").clicked() {
                self.open(self.sending("", Target::DockerHub));
            }
            if theme::icon(ui, &p, ph::ARROW_CLOCKWISE, "Atualizar").clicked() {
                self.ask_account(ctx);
            }
        });
        ui.add_space(4.0);
        match self.hub_waiting(ui, Ask::Account) {
            Some(true) => return self.ask_account(ctx),
            Some(false) => return,
            None => {}
        }
        let list = self.hub.account.list().to_vec();
        if list.is_empty() {
            return self.nothing_yet(ui, ph::PACKAGE, "Você ainda não tem repositórios no Docker Hub. O primeiro nasce quando você envia uma imagem.");
        }
        self.cards(ui, ctx, &list);
    }

    /// A janela de enviar uma imagem, já com um nome sugerido.
    pub fn sending(&self, image: &str, target: Target) -> Dialog {
        let images: Vec<String> = self.list("images").iter().filter(|v| !matches!(text(v, "name"), "" | "<none>") && text(v, "tag") != "<none>").map(image_name).collect();
        let image = if image.is_empty() { images.first().cloned().unwrap_or_default() } else { image.into() };
        Dialog::Send { name: dialogs::suggested(&image, target, text(&self.data, "account")), image, images, target }
    }

    /// O Hub que mora neste computador.
    fn own(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let p = self.palette;
        let hub = self.data["hub"].clone();
        if hub["state"] != "on" {
            return self.own_off(ui, ctx, &hub);
        }
        let address = text(&hub, "address").to_string();
        theme::card(&p).show(ui, |ui| {
            ui.horizontal(|ui| {
                theme::dot(ui, p.success, true, "Ligado");
                ui.add_space(2.0);
                ui.label(theme::strong("Ligado", 14.0));
                ui.label(theme::muted(&p, format!("{address}   ·   {} guardados", size(hub["size"].as_u64().unwrap_or(0)))));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let more = theme::icon(ui, &p, ph::DOTS_THREE_VERTICAL, "Mais");
                    egui::Popup::menu(&more).show(|ui| {
                        ui.set_min_width(220.0);
                        if menu_item(ui, ph::COPY, "Copiar o endereço") {
                            ui.ctx().copy_text(address.clone());
                            self.say("Endereço copiado", false);
                        }
                        let loose = hub["loose"].as_u64().unwrap_or(0);
                        if loose > 0 && menu_item(ui, ph::BROOM, &format!("Limpar versões antigas ({})", size(loose))) {
                            self.act(ctx, "hub", "Limpando", json!({"action": "hub_prune"}));
                        }
                        if menu_item(ui, ph::POWER, "Desligar") {
                            self.act(ctx, "hub", "Desligando o seu Hub", json!({"action": "hub_off"}));
                        }
                    });
                    if theme::primary(ui, ph::UPLOAD_SIMPLE, "Guardar imagem").clicked() {
                        self.open(self.sending("", Target::Mine));
                    }
                });
            });
            ui.add_space(2.0);
            self.own_door(ui, ctx, &hub);
        });
        ui.add_space(6.0);
        let all: Vec<(&str, &Value)> = hub["repos"].as_array().into_iter().flatten().flat_map(|r| r["tags"].as_array().into_iter().flatten().map(move |t| (text(r, "name"), t))).collect();
        if all.is_empty() {
            return self.nothing_yet(ui, ph::PACKAGE, "Guarde aqui as imagens que você faz. Sem conta, sem limite e sem sair do computador.");
        }
        theme::search(ui, &p, &mut self.search, "Buscar", 260.0);
        ui.add_space(4.0);
        let shown: Vec<_> = all.into_iter().filter(|(name, t)| self.matches(&[name, text(t, "name")])).collect();
        if shown.is_empty() {
            return self.nothing_found(ui);
        }
        theme::Table::show(ui, &p, &KEPT, |ui, table| {
            for (name, tag) in shown {
                let version = text(tag, "name");
                let image = format!("{address}/{name}:{version}");
                table.row(ui, &p, &image, false, |ui, column| match column {
                    0 => {
                        ui.add(egui::Label::new(theme::strong(name, 14.0)).truncate());
                    }
                    1 => {
                        // O selo só vale para uma chave que este computador conhece.
                        match text(tag, "signed") {
                            "yes" => {
                                ui.label(RichText::new(ph::SEAL_CHECK).size(16.0).color(p.success)).on_hover_text("Assinada por quem este computador confia");
                            }
                            "other" => {
                                ui.label(RichText::new(ph::SEAL_QUESTION).size(16.0).color(p.text3)).on_hover_text("Tem assinatura de uma chave que este computador não conhece");
                            }
                            _ => {}
                        }
                        theme::cell(ui, &p, version);
                    }
                    2 => theme::cell(ui, &p, when::ago(when::seconds(text(tag, "updated")))),
                    3 => theme::cell(ui, &p, size(tag["size"].as_u64().unwrap_or(0))),
                    _ => {
                        if theme::solid(ui, &p, ph::TRASH, "Apagar do Hub", p.danger_ink).clicked() {
                            self.open(Dialog::Confirm {
                                title: format!("Apagar {name}:{version} do seu Hub?"),
                                text: "Sai a cópia guardada no Hub. A da página Imagens, se houver, continua.".into(),
                                yes: "Apagar",
                                payloads: vec![json!({"action": "hub_remove", "name": name, "tag": version})],
                            });
                        }
                        if text(tag, "signed") != "yes" && theme::icon(ui, &p, ph::SEAL_CHECK, "Assinar com a chave deste computador").clicked() {
                            self.act(ctx, &image, "Assinando", json!({"action": "hub_sign", "image": image}));
                        }
                        if theme::icon(ui, &p, ph::COPY, "Copiar o nome completo").clicked() {
                            ui.ctx().copy_text(image.clone());
                            self.say("Nome copiado", false);
                        }
                        self.get(ui, ctx, &image, false);
                    }
                });
            }
        });
    }

    /// A entrada do time no Hub, pela rede.
    fn own_door(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, hub: &Value) {
        let p = self.palette;
        let (open, address) = (hub["net"] == true, text(hub, "net_address"));
        ui.horizontal(|ui| {
            theme::dot(ui, if open { p.success } else { p.text3 }, open, if open { "Aberto para o time" } else { "Fechado para o time" });
            ui.add_space(2.0);
            ui.label(theme::strong("Time", 14.0));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if self.busy("hub") {
                    ui.add(egui::Spinner::new().size(18.0).color(p.primary));
                } else if open {
                    if theme::secondary(ui, &p, ph::LOCK, "Fechar").clicked() {
                        self.act(ctx, "hub", "Fechando o Hub para o time", json!({"action": "hub_on", "net": false}));
                    }
                    if theme::icon(ui, &p, ph::COPY, "Copiar o endereço do time").clicked() {
                        ui.ctx().copy_text(address.into());
                        self.say("Endereço copiado", false);
                    }
                } else if theme::secondary(ui, &p, ph::GLOBE, "Abrir para o time").clicked() {
                    self.act(ctx, "hub", "Abrindo o Hub para o time", json!({"action": "hub_on", "net": true}));
                }
                let about = match open {
                    false => "Cada pessoa entra com a sua senha e vê só as imagens da equipe dela.".to_string(),
                    // No Windows, quem traz os outros computadores é o aplicativo.
                    true if cfg!(windows) && hub["bridge"] != true => format!("{address}   ·   no Windows, só com o motor do próprio aplicativo"),
                    true if cfg!(windows) => format!("{address}   ·   com o aplicativo aberto; as senhas ficam na página Time"),
                    true => format!("{address}   ·   as senhas ficam na página Time"),
                };
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.add(egui::Label::new(theme::muted(&p, about)).truncate());
                });
            });
        });
    }

    fn own_off(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, hub: &Value) {
        let p = self.palette;
        let busy = self.busy("hub");
        ui.add_space(50.0);
        ui.vertical_centered(|ui| {
            if busy {
                ui.add(egui::Spinner::new().size(34.0).color(p.primary));
            } else {
                ui.label(RichText::new(ph::WAREHOUSE).size(44.0).color(p.primary_ink));
            }
            ui.add_space(4.0);
            ui.label(theme::strong("Um Hub só seu, neste computador", 18.0));
            ui.label(theme::muted(&p, "Guarda as suas imagens sem conta, sem limite e sem internet. Só os programas deste computador chegam nele."));
            if hub["state"] == "waiting" {
                ui.label(theme::muted(&p, "Ele estava ligado, mas o motor não está atendendo."));
            }
            if hub["state"] == "error" {
                ui.label(RichText::new(text(hub, "error")).size(13.0).color(p.danger_ink));
            }
            ui.add_space(8.0);
            if !busy && theme::primary(ui, ph::POWER, "Ligar o meu Hub").clicked() {
                self.act(ctx, "hub", "Ligando o seu Hub", json!({"action": "hub_on"}));
            }
        });
    }

    /// Enche a página com respostas de mentira, para os testes desenharem.
    #[cfg(test)]
    pub fn pretend_hub(&mut self, open: bool, about: bool) {
        self.hub.open = open.then(|| Open { part: if about { Part::About } else { Part::Tags }, ..Open::new("x") });
        self.hub.text = if about { "x".into() } else { String::new() };
        (self.hub.asked, self.hub.owner) = (self.hub.text.clone(), text(&self.data, "account").into());
        let repo = json!({"name": "postgres", "official": true, "pulls": 9_999_999_999u64, "stars": 3, "description": "um banco", "updated": "2026-01-01T00:00:00Z", "categories": ["Networking"], "about": "# Oi\n- um\n```\ncódigo\n```"});
        for (what, answer) in [
            (Ask::Official, json!({"total": 181, "list": [repo]})),
            (Ask::Found, json!({"total": 100, "list": [repo, {"name": "a/b", "private": true}]})),
            (Ask::Account, json!([repo])),
            (Ask::About, repo.clone()),
            (Ask::Tags, json!({"total": 90, "list": [{"name": "1", "size": 5, "platforms": ["linux/amd64"], "digest": "x"}]})),
        ] {
            if let Some(load) = self.hub.load(what) {
                *load = Load { serial: 1, ..Load::default() };
                self.heard_hub(what, 1, Ok(answer));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_short() {
        assert_eq!([many(12), many(1_234), many(45_600_000), many(5_443_908_193)], ["12", "1,2 mil", "46 mi", "5,4 bi"]);
    }

    #[test]
    fn pages_join_and_late_answers_are_dropped() {
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx, Connection::default());
        let page = |n: &str| Ok(json!({"total": 3, "list": [{"name": n}]}));
        app.hub.found.serial = 7;
        app.heard_hub(Ask::Found, 6, page("velha"));
        assert!(app.hub.found.value.is_none());
        app.heard_hub(Ask::Found, 7, page("a"));
        app.hub.page = 2;
        app.heard_hub(Ask::Found, 7, page("b"));
        assert_eq!(app.hub.found.list().len(), 2);
        // Uma página que falha não apaga as outras.
        app.hub.page = 3;
        app.heard_hub(Ask::Found, 7, Err("caiu".into()));
        assert_eq!((app.hub.found.list().len(), app.hub.page), (2, 2));
        // Quem já voltou para a lista não recebe a imagem que tinha aberto.
        app.heard_hub(Ask::Tags, 7, page("c"));
    }
}
