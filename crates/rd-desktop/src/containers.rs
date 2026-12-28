//! A página dos contêineres.

use super::*;
use theme::Column;

const COLUMNS: [Column; 9] = [
    Column("", 18.0, 0.0, 9),
    Column("Nome", 170.0, 2.0, 9),
    Column("ID", 112.0, 0.0, 2),
    Column("Imagem", 120.0, 1.4, 4),
    Column("Portas", 92.0, 0.4, 5),
    Column("CPU", 56.0, 0.0, 6),
    Column("Memória", 66.0, 0.0, 3),
    Column("Iniciado", 76.0, 0.0, 1),
    Column("Ações", 98.0, 0.0, 9),
];

impl App {
    pub fn containers(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let p = self.palette;
        self.title(ui, "Contêineres", |app, ui| {
            if theme::primary(ui, ph::PLUS, "Novo").clicked() {
                app.open(Dialog::New(Box::default()));
            }
            if theme::secondary(ui, &p, ph::FOLDER_OPEN, "Abrir projeto").on_hover_text("Sobe os contêineres de um compose.yaml").clicked() {
                app.pick(ctx, Choice::Compose);
            }
        });
        let items: Vec<Value> = self.list("containers").iter().filter(|c| c["kube"] != true).cloned().collect();
        if items.is_empty() {
            return self.welcome(ui);
        }
        self.totals(ui, &items);
        ui.add_space(8.0);
        let shown: Vec<&Value> = items
            .iter()
            .filter(|c| (!self.only_running || is_on(c)) && self.matches(&[text(c, "name"), text(c, "image"), text(c, "project"), text(c, "id")]))
            .collect();
        ui.horizontal(|ui| {
            theme::search(ui, &p, &mut self.search, "Buscar", 260.0);
            ui.add_space(8.0);
            theme::toggle(ui, &p, &mut self.only_running, "Só os que estão rodando");
            self.selection(ui, &shown, "id", "contêiner", "contêineres", "O que estiver só dentro deles é apagado. Os volumes e as pastas ligadas ficam.", |id| {
                json!({"action": "remove", "id": id})
            });
        });
        ui.add_space(4.0);
        if shown.is_empty() {
            return self.nothing_found(ui);
        }
        theme::Table::show(ui, &p, &COLUMNS, |ui, table| {
            let mut done: Vec<&str> = Vec::new();
            for c in &shown {
                let project = text(c, "project");
                if project.is_empty() {
                    self.container(ui, ctx, table, c);
                } else if !done.contains(&project) {
                    done.push(project);
                    let all: Vec<&Value> = items.iter().filter(|c| text(c, "project") == project).collect();
                    self.project(ui, ctx, table, project, &all);
                    if !self.closed.contains(project) {
                        for c in shown.iter().filter(|c| text(c, "project") == project) {
                            self.container(ui, ctx, table, c);
                        }
                    }
                }
            }
        });
        let count = if shown.len() == 1 { "1 contêiner".into() } else { format!("{} contêineres", shown.len()) };
        ui.with_layout(Layout::right_to_left(Align::Min), |ui| ui.label(theme::note(&p, count)));
    }

    /// Quanto todos juntos gastam do computador.
    fn totals(&self, ui: &mut egui::Ui, items: &[Value]) {
        let p = self.palette;
        let on: Vec<&Value> = items.iter().filter(|c| is_on(c)).map(|c| &self.usage["containers"][text(c, "id")]).collect();
        let cpu: f64 = on.iter().filter_map(|u| u["cpu"].as_f64()).sum();
        let memory: u64 = on.iter().filter_map(|u| u["memory"].as_u64()).sum();
        let (cpus, total) = (self.usage["cpus"].as_u64().unwrap_or(1), self.usage["memory"].as_u64().unwrap_or(0));
        let all = cpus as f64 * 100.0;
        theme::card(&p).show(ui, |ui| {
            ui.columns(2, |cols| {
                let meters = [
                    ("Uso de CPU dos contêineres", percent(cpu), format!("de {all:.0}%  ·  {cpus} CPUs"), cpu / all),
                    ("Uso de memória dos contêineres", size(memory), format!("de {}", size(total)), memory as f64 / total.max(1) as f64),
                ];
                for (ui, (name, value, of, part)) in cols.iter_mut().zip(meters) {
                    ui.spacing_mut().item_spacing.y = 4.0;
                    ui.label(theme::note(&p, name));
                    ui.horizontal(|ui| {
                        ui.label(theme::strong(value, 17.0));
                        ui.label(theme::muted(&p, of));
                    });
                    theme::progress(ui, &p, part.clamp(0.0, 1.0) as f32);
                }
            });
        });
    }

    /// A linha de um projeto do Compose, que mexe em todos os contêineres dele.
    fn project(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, table: &theme::Table, name: &str, all: &[&Value]) {
        let p = self.palette;
        let on = all.iter().filter(|c| is_on(c)).count();
        let busy = self.busy(name);
        let order = |action: &str| json!({"action": action, "project": name});
        let usage: Vec<&Value> = all.iter().map(|c| &self.usage["containers"][text(c, "id")]).collect();
        let cpu: f64 = usage.iter().filter_map(|u| u["cpu"].as_f64()).sum();
        let memory: u64 = usage.iter().filter_map(|u| u["memory"].as_u64()).sum();
        let mut ids: BTreeSet<String> = all.iter().map(|c| text(c, "id").to_string()).collect();
        table.row(ui, &p, &format!("projeto {name}"), false, |ui, column| match column {
            0 => {
                let mut every = ids.is_subset(&self.selected);
                if theme::check(ui, &p, &mut every, "").changed() {
                    if every {
                        self.selected.append(&mut ids);
                    } else {
                        self.selected.retain(|id| !ids.contains(id));
                    }
                }
            }
            1 => {
                let closed = self.closed.contains(name);
                let (arrow, about) = if closed { (ph::CARET_RIGHT, "Mostrar") } else { (ph::CARET_DOWN, "Esconder") };
                let mut flip = theme::mini(ui, &p, arrow, about).clicked();
                ui.label(RichText::new(ph::STACK).size(17.0).color(if on > 0 { p.success_ink } else { p.text3 }));
                ui.add_space(3.0);
                flip |= theme::link(ui, &p, name, theme::bold(14.0), p.text).clicked();
                if flip {
                    if closed { self.closed.remove(name) } else { self.closed.insert(name.into()) };
                }
            }
            3 => theme::cell(ui, &p, format!("{on} de {} rodando", all.len())),
            5 if on > 0 => theme::cell(ui, &p, percent(cpu)),
            6 if on > 0 => theme::cell(ui, &p, size(memory)),
            8 => {
                if busy {
                    ui.add(egui::Spinner::new().size(16.0).color(p.primary));
                    return;
                }
                if theme::solid(ui, &p, ph::TRASH, "Remover projeto", p.danger_ink).clicked() {
                    self.open(Dialog::Confirm {
                        title: format!("Remover o projeto {name}?"),
                        text: "Os contêineres e as redes dele são apagados. O arquivo, as imagens e os volumes com os dados ficam.".into(),
                        yes: "Remover",
                        payloads: vec![order("compose_down")],
                    });
                }
                let more = theme::icon(ui, &p, ph::DOTS_THREE_VERTICAL, "Mais");
                egui::Popup::menu(&more).show(|ui| {
                    ui.set_min_width(220.0);
                    if menu_item(ui, ph::ARROWS_CLOCKWISE, "Aplicar mudanças do arquivo") {
                        self.act(ctx, name, "Atualizando", order("compose_up"));
                    }
                    if on > 0 && menu_item(ui, ph::ARROW_CLOCKWISE, "Reiniciar tudo") {
                        self.act(ctx, name, "Reiniciando", order("compose_restart"));
                    }
                    if on > 0 && on < all.len() && menu_item(ui, ph::PLAY, "Iniciar os parados") {
                        self.act(ctx, name, "Iniciando", order("compose_start"));
                    }
                });
                if on > 0 {
                    if theme::solid(ui, &p, ph::STOP, "Parar tudo", p.primary_ink).clicked() {
                        self.act(ctx, name, "Parando", order("compose_stop"));
                    }
                } else if theme::solid(ui, &p, ph::PLAY, "Iniciar tudo", p.primary_ink).clicked() {
                    self.act(ctx, name, "Iniciando", order("compose_start"));
                }
            }
            _ => {}
        });
    }

    fn container(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, table: &theme::Table, c: &Value) {
        let p = self.palette;
        let (id, name, project) = (text(c, "id"), text(c, "name"), text(c, "project"));
        let on = is_on(c);
        let usage = self.usage["containers"][id].clone();
        table.row(ui, &p, id, self.selected.contains(id), |ui, column| match column {
            0 => self.tick(ui, id),
            1 => {
                if !project.is_empty() {
                    ui.add_space(22.0);
                }
                let (color, about) = condition(&p, c);
                theme::dot(ui, color, on, &about);
                ui.add_space(2.0);
                // Dentro do projeto o nome dele já está em cima.
                let short = name.strip_prefix(project).map(|n| n.trim_start_matches(['-', '_'])).filter(|n| !n.is_empty() && !project.is_empty());
                if theme::link(ui, &p, short.unwrap_or(name), theme::bold(14.0), p.text).on_hover_text(format!("{name}: {about}")).clicked() {
                    self.show_detail(id, Tab::Logs);
                }
            }
            2 => self.short_id(ui, id),
            3 => theme::cell(ui, &p, text(c, "image")),
            4 => self.ports(ui, ctx, c),
            5 if on => theme::cell(ui, &p, usage["cpu"].as_f64().map_or("–".into(), percent)),
            6 if on => theme::cell(ui, &p, usage["memory"].as_u64().map_or("–".into(), size)),
            5 | 6 => theme::cell(ui, &p, "–"),
            7 => theme::cell(ui, &p, when::ago(when::seconds(text(c, "started_at")))),
            _ => self.container_buttons(ui, ctx, c),
        });
    }

    /// A porta que abre no navegador; as outras ficam na dica.
    pub fn ports(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, c: &Value) {
        let p = self.palette;
        let all: Vec<&str> = c["ports"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        let Some(first) = all.first() else { return };
        let more = if all.len() > 1 { format!(" +{}", all.len() - 1) } else { String::new() };
        match host_port(first).filter(|_| is_on(c)) {
            Some(port) => {
                let inside = first.split_once("->").map_or("", |(_, to)| to.trim_end_matches("/tcp"));
                let link = theme::link(ui, &p, &format!("{port}:{inside}{more}"), egui::FontId::proportional(13.0), p.primary_ink);
                if link.on_hover_text(format!("Abrir http://localhost:{port}\n{}", all.join("\n"))).clicked() {
                    ctx.open_url(egui::OpenUrl::new_tab(format!("http://localhost:{port}")));
                }
            }
            None => {
                ui.add(egui::Label::new(theme::muted(&p, format!("{first}{more}"))).truncate()).on_hover_text(all.join("\n"));
            }
        }
    }

    /// Da direita para a esquerda, na ordem em que aparecem.
    pub fn container_buttons(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, c: &Value) {
        let p = self.palette;
        let (id, name) = (text(c, "id"), text(c, "name"));
        if self.busy(id) || !text(c, "project").is_empty() && self.busy(text(c, "project")) {
            ui.add(egui::Spinner::new().size(16.0).color(p.primary));
            return;
        }
        let (on, paused) = (is_on(c), text(c, "status") == "paused");
        let order = |action: &str| json!({"action": action, "id": id});
        if theme::solid(ui, &p, ph::TRASH, "Remover", p.danger_ink).clicked() {
            self.open(Dialog::Confirm {
                title: format!("Remover {name}?"),
                text: "O que estiver só dentro do contêiner é apagado. Os volumes e as pastas ligadas ficam.".into(),
                yes: "Remover",
                payloads: vec![order("remove")],
            });
        }
        let more = theme::icon(ui, &p, ph::DOTS_THREE_VERTICAL, "Mais");
        egui::Popup::menu(&more).show(|ui| {
            ui.set_min_width(180.0);
            for (tab, icon, label) in [
                (Tab::Logs, ph::ARTICLE, "Registros"),
                (Tab::Terminal, ph::TERMINAL_WINDOW, "Terminal"),
                (Tab::Files, ph::FOLDER, "Arquivos"),
                (Tab::Usage, ph::CHART_LINE, "Uso"),
            ] {
                if (on || tab != Tab::Terminal) && menu_item(ui, icon, label) {
                    self.show_detail(id, tab);
                }
            }
            ui.separator();
            if on && !paused && menu_item(ui, ph::PAUSE, "Pausar") {
                self.act(ctx, id, "Pausando", order("pause"));
            }
            if on && menu_item(ui, ph::ARROW_CLOCKWISE, "Reiniciar") {
                self.act(ctx, id, "Reiniciando", order("restart"));
            }
            if menu_item(ui, ph::COPY, "Copiar ID") {
                ui.ctx().copy_text(id.into());
                self.say("ID copiado", false);
            }
        });
        if paused {
            if theme::solid(ui, &p, ph::PLAY, "Continuar", p.primary_ink).clicked() {
                self.act(ctx, id, "Continuando", order("unpause"));
            }
        } else if on {
            if theme::solid(ui, &p, ph::STOP, "Parar", p.primary_ink).clicked() {
                self.act(ctx, id, "Parando", order("stop"));
            }
        } else if theme::solid(ui, &p, ph::PLAY, "Iniciar", p.primary_ink).clicked() {
            self.act(ctx, id, "Iniciando", order("start"));
        }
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
}
