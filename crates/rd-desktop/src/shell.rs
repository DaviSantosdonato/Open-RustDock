//! O que fica em volta de toda página: topo, menu e a barra de baixo.

use super::*;

/// Um resultado da busca do topo.
struct Hit {
    icon: &'static str,
    kind: &'static str,
    name: String,
    page: Page,
    /// O contêiner que abre direto.
    id: String,
}

impl App {
    pub fn draw(&mut self, ctx: &egui::Context) {
        let p = self.palette;
        let bar = |x, y| Frame::new().fill(p.sidebar).inner_margin(Margin::symmetric(x, y));
        egui::TopBottomPanel::top("topo").exact_height(54.0).frame(bar(16, 8)).show(ctx, |ui| self.top(ui, ctx));
        egui::TopBottomPanel::bottom("estado").exact_height(28.0).frame(bar(0, 0)).show(ctx, |ui| self.bottom(ui));
        let narrow = ctx.content_rect().width() < 940.0;
        egui::SidePanel::left("menu")
            .exact_width(if narrow { 64.0 } else { 196.0 })
            .resizable(false)
            .show_separator_line(false)
            .frame(bar(10, 10))
            .show(ctx, |ui| self.sidebar(ui, narrow));
        egui::CentralPanel::default().frame(Frame::new().fill(p.bg).inner_margin(Margin { left: 24, right: 24, top: 18, bottom: 16 })).show(ctx, |ui| {
            if self.page != Page::Settings && !matches!(self.status, Status::Ready) {
                return self.engine_state(ui, ctx);
            }
            if self.detail.is_some() {
                return self.detail(ui, ctx);
            }
            // Cada lugar guarda a sua rolagem.
            let place = (self.page as u8, if self.page == Page::Hub { self.hub_place() } else { String::new() });
            ScrollArea::vertical().id_salt(place).auto_shrink(false).show(ui, |ui| match self.page {
                Page::Containers => self.containers(ui, ctx),
                Page::Images => self.images(ui),
                Page::Hub => self.hub_page(ui, ctx),
                Page::Volumes => self.volumes(ui),
                Page::Networks => self.networks(ui),
                Page::Kubernetes => self.kubernetes(ui, ctx),
                Page::Team => self.team_page(ui, ctx),
                Page::Settings => self.settings(ui, ctx),
            });
        });
        self.dialogs(ctx);
        self.notices(ctx);
    }

    fn top(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let p = self.palette;
        let all = ui.max_rect();
        ui.horizontal_centered(|ui| {
            if let Some(logo) = &self.logo {
                ui.image((logo.id(), Vec2::splat(30.0)));
            }
            ui.label(theme::strong("Open RustDock", 15.0));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if theme::icon(ui, &p, ph::GEAR_SIX, "Ajustes").clicked() {
                    self.go(Page::Settings);
                }
                let (icon, about) = if p.light { (ph::MOON, "Tema escuro") } else { (ph::SUN, "Tema claro") };
                if theme::icon(ui, &p, icon, about).clicked() {
                    self.set_theme(ctx, !p.light);
                }
            });
        });
        let width = (all.width() - 400.0).clamp(180.0, 440.0);
        let place = egui::Rect::from_center_size(all.center(), Vec2::new(width, 34.0));
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(place).layout(Layout::left_to_right(Align::Center)));
        let field = theme::search(&mut child, &p, &mut self.find, "Buscar em tudo (Ctrl+K)", width);
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, egui::Key::K)) {
            field.request_focus();
        }
        if field.gained_focus() || field.changed() {
            self.finding = true;
        }
        self.found(ctx, &field);
    }

    /// A lista que abre embaixo da busca.
    fn found(&mut self, ctx: &egui::Context, field: &egui::Response) {
        let wanted = self.find.trim().to_lowercase();
        if !self.finding || wanted.is_empty() {
            return;
        }
        let mut hits = Vec::new();
        for (page, key, kind, icon) in [
            (Page::Containers, "containers", "contêiner", ph::CUBE),
            (Page::Images, "images", "imagem", ph::STACK),
            (Page::Volumes, "volumes", "volume", ph::HARD_DRIVES),
            (Page::Networks, "networks", "rede", ph::SHARE_NETWORK),
        ] {
            for v in self.list(key).iter().filter(|v| v["kube"] != true) {
                let name = if page == Page::Images { image_name(v) } else { text(v, "name").to_string() };
                if name.to_lowercase().contains(&wanted) {
                    let id = if page == Page::Containers { text(v, "id").to_string() } else { String::new() };
                    hits.push(Hit { icon, kind, name, page, id });
                }
            }
        }
        for v in self.data["kube"]["pods"].as_array().into_iter().flatten().filter(|v| text(v, "name").contains(&wanted)) {
            hits.push(Hit { icon: ph::STEERING_WHEEL, kind: "pod", name: text(v, "name").into(), page: Page::Kubernetes, id: text(v, "container").into() });
        }
        hits.truncate(8);
        // O que não está aqui pode estar lá.
        let elsewhere = format!("Procurar “{}” no Docker Hub", self.find.trim());
        hits.push(Hit { icon: ph::WAREHOUSE, kind: "", name: elsewhere, page: Page::Hub, id: String::new() });
        let p = self.palette;
        let mut chosen = None;
        let area = egui::Area::new("achados".into()).order(egui::Order::Foreground).fixed_pos(field.rect.left_bottom() + Vec2::new(0.0, 6.0)).show(ctx, |ui| {
            Frame::popup(ui.style()).fill(p.surface).show(ui, |ui| {
                ui.set_width(field.rect.width() - 14.0);
                ui.spacing_mut().item_spacing.y = 2.0;
                for (i, hit) in hits.iter().enumerate() {
                    let button = egui::Button::new(format!("{}   {}", hit.icon, hit.name)).shortcut_text(RichText::new(hit.kind).color(p.text3)).truncate();
                    if ui.add(button.frame_when_inactive(false).min_size(Vec2::new(ui.available_width(), 32.0))).clicked() {
                        chosen = Some(i);
                    }
                }
            });
        });
        let (enter, escape) = ctx.input(|i| (i.key_pressed(egui::Key::Enter), i.key_pressed(egui::Key::Escape)));
        if enter && field.lost_focus() {
            chosen = Some(0);
        }
        if let Some(hit) = chosen.map(|i| hits.swap_remove(i)) {
            let wanted = std::mem::take(&mut self.find);
            self.finding = false;
            if hit.page == Page::Hub {
                self.look_in_hub(ctx, wanted.trim());
            } else if hit.id.is_empty() {
                self.go(hit.page);
                self.search = hit.name;
            } else {
                self.show_detail(&hit.id, Tab::Logs);
            }
        } else if escape || area.response.clicked_elsewhere() && field.clicked_elsewhere() {
            self.finding = false;
        }
    }

    fn sidebar(&mut self, ui: &mut egui::Ui, narrow: bool) {
        let p = self.palette;
        ui.spacing_mut().item_spacing.y = 4.0;
        for (page, icon, name) in [
            (Page::Containers, ph::CUBE, "Contêineres"),
            (Page::Images, ph::STACK, "Imagens"),
            (Page::Hub, ph::WAREHOUSE, "Hub"),
            (Page::Volumes, ph::HARD_DRIVES, "Volumes"),
            (Page::Networks, ph::SHARE_NETWORK, "Redes"),
            (Page::Kubernetes, ph::STEERING_WHEEL, "Kubernetes"),
            (Page::Team, ph::USERS_THREE, "Time"),
        ] {
            if theme::nav(ui, &p, icon, name, self.page == page, narrow).clicked() {
                self.go(page);
            }
        }
    }

    fn bottom(&mut self, ui: &mut egui::Ui) {
        let p = self.palette;
        let (fill, ink, label) = match self.status {
            Status::Ready => (p.success_subtle, p.success_ink, "Motor ligado"),
            Status::Starting => (p.primary_subtle, p.primary_ink, "Ligando o motor"),
            Status::Failed(_) => (p.danger_subtle, p.danger_ink, "Motor desligado"),
        };
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 18.0;
            let galley = ui.painter().layout_no_wrap(label.into(), theme::bold(12.0), ink);
            let (rect, _) = ui.allocate_exact_size(Vec2::new(galley.size().x + 38.0, ui.available_height()), Sense::hover());
            ui.painter().rect_filled(rect, 0.0, fill);
            ui.painter().circle_filled(rect.left_center() + Vec2::new(17.0, 0.0), 3.5, ink);
            ui.painter().galley(rect.left_center() + Vec2::new(27.0, -galley.size().y / 2.0), galley, ink);
            if matches!(self.status, Status::Ready) {
                let sum = |key: &str| self.usage["containers"].as_object().into_iter().flatten().filter_map(|(_, u)| u[key].as_f64()).sum::<f64>();
                let disk: u64 = ["images", "volumes"].iter().flat_map(|k| self.list(k)).filter_map(|v| v["size"].as_u64()).sum();
                ui.label(theme::note(&p, format!("Memória {}", size(sum("memory") as u64))));
                ui.label(theme::note(&p, format!("CPU {}", percent(sum("cpu")))));
                ui.label(theme::note(&p, format!("Disco {}", size(disk)))).on_hover_text("Imagens e volumes");
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(16.0);
                let font = egui::FontId::proportional(12.0);
                match self.updated.clone() {
                    Some(version) => {
                        let link = theme::link(ui, &p, &format!("Atualizar para a {version}"), font, p.primary_ink);
                        if link.on_hover_text("Fecha e abre de novo na versão nova. Os contêineres continuam.").clicked() {
                            self.restart(&ui.ctx().clone());
                        }
                    }
                    None => drop(ui.label(theme::note(&p, format!("Versão {}", env!("CARGO_PKG_VERSION"))))),
                }
            });
        });
    }
}
