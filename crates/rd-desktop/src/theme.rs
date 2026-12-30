//! O padrão visual do Open Build (`brand/tokens.json`) em egui.
use eframe::egui::{
    self, Align2, Color32, CornerRadius, CursorIcon, FontData, FontDefinitions, FontFamily, FontId, Frame, Margin, Rect, Response,
    RichText, Sense, Shadow, Stroke, Ui, Vec2,
};
use std::sync::Arc;

#[derive(Clone, Copy)]
pub struct Palette {
    pub light: bool,
    pub bg: Color32,
    /// Fundo secundário: topo de tabela e blocos internos.
    pub bg2: Color32,
    pub sidebar: Color32,
    pub surface: Color32,
    pub hover: Color32,
    pub active: Color32,
    pub input: Color32,
    pub border: Color32,
    pub border_strong: Color32,
    pub text: Color32,
    pub text2: Color32,
    pub text3: Color32,
    pub primary: Color32,
    pub primary_ink: Color32,
    pub primary_subtle: Color32,
    pub success: Color32,
    pub success_subtle: Color32,
    pub success_ink: Color32,
    pub warning: Color32,
    pub danger: Color32,
    pub danger_subtle: Color32,
    pub danger_ink: Color32,
}

pub const ACTION: Color32 = rgb(0x1864dc);
const ACTION_HOVER: Color32 = rgb(0x2b74e6);

const fn rgb(v: u32) -> Color32 {
    Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

pub const DARK: Palette = Palette {
    light: false,
    bg: rgb(0x101214),
    bg2: rgb(0x16181d),
    sidebar: rgb(0x191b1f),
    surface: rgb(0x22252a),
    hover: rgb(0x282c33),
    active: rgb(0x31363f),
    input: rgb(0x1b1e23),
    border: rgb(0x2d3239),
    border_strong: rgb(0x454a54),
    text: rgb(0xf2f4f7),
    text2: rgb(0xb3b8c2),
    text3: rgb(0x868c98),
    primary: rgb(0x4287f5),
    primary_ink: rgb(0x6ea2f7),
    primary_subtle: rgb(0x1d3658),
    success: rgb(0x36c976),
    success_subtle: rgb(0x173b2a),
    success_ink: rgb(0x36c976),
    warning: rgb(0xf2b74a),
    danger: rgb(0xf05c66),
    danger_subtle: rgb(0x46252b),
    danger_ink: rgb(0xf37c84),
};

pub const LIGHT: Palette = Palette {
    light: true,
    bg: rgb(0xf5f7fa),
    bg2: rgb(0xeceff3),
    sidebar: rgb(0xffffff),
    surface: rgb(0xffffff),
    hover: rgb(0xf8f9fc),
    active: rgb(0xeef3fc),
    input: rgb(0xffffff),
    border: rgb(0xe3e7ed),
    border_strong: rgb(0xc7cfdb),
    text: rgb(0x161a22),
    text2: rgb(0x596273),
    text3: rgb(0x7b8493),
    primary: rgb(0x4287f5),
    primary_ink: rgb(0x0c61e9),
    primary_subtle: rgb(0xe6efff),
    success: rgb(0x36c976),
    success_subtle: rgb(0xe7f9ed),
    success_ink: rgb(0x207947),
    warning: rgb(0xf2b74a),
    danger: rgb(0xf05c66),
    danger_subtle: rgb(0xfde8ea),
    danger_ink: rgb(0xc9131f),
};

pub fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("bold".into()))
}

/// Segoe UI, que já vem no Windows. Em outros sistemas fica a fonte do egui.
pub fn install_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
    let mut bold = fonts.families[&FontFamily::Proportional].clone();
    let folder = std::env::var_os("WINDIR").map(|w| std::path::PathBuf::from(w).join("Fonts"));
    for (name, file) in [("segoe", "segoeui.ttf"), ("segoe-bold", "seguisb.ttf")] {
        let Some(bytes) = folder.as_ref().and_then(|f| std::fs::read(f.join(file)).ok()) else { continue };
        fonts.font_data.insert(name.into(), Arc::new(FontData::from_owned(bytes)));
        if name == "segoe" {
            fonts.families.entry(FontFamily::Proportional).or_default().insert(0, name.into());
        } else {
            bold.insert(0, name.into());
        }
    }
    fonts.families.insert(FontFamily::Name("bold".into()), bold);
    fonts.font_data.insert("fill".into(), Arc::new(egui_phosphor::Variant::Fill.font_data()));
    fonts.families.insert(FontFamily::Name("fill".into()), vec!["fill".into()]);
    ctx.set_fonts(fonts);
}

pub fn apply(ctx: &egui::Context, p: &Palette) {
    ctx.set_theme(if p.light { egui::Theme::Light } else { egui::Theme::Dark });
    let mut v = if p.light { egui::Visuals::light() } else { egui::Visuals::dark() };
    v.panel_fill = p.bg;
    v.window_fill = p.surface;
    v.window_stroke = Stroke::new(1.0_f32, p.border);
    v.window_corner_radius = CornerRadius::same(16);
    v.menu_corner_radius = CornerRadius::same(14);
    v.window_shadow = Shadow { offset: [0, 14], blur: 36, spread: 0, color: Color32::from_black_alpha(if p.light { 40 } else { 150 }) };
    v.popup_shadow = Shadow { offset: [0, 8], blur: 18, spread: 0, color: Color32::from_black_alpha(if p.light { 24 } else { 70 }) };
    v.extreme_bg_color = p.input;
    v.text_edit_bg_color = Some(p.input);
    v.override_text_color = Some(p.text);
    v.selection.bg_fill = p.primary.gamma_multiply(0.45);
    v.selection.stroke = Stroke::new(1.0_f32, p.primary);
    v.hyperlink_color = p.primary_ink;
    for (w, fill, line) in [
        (&mut v.widgets.noninteractive, p.surface, p.border),
        (&mut v.widgets.inactive, p.input, p.border),
        (&mut v.widgets.hovered, p.hover, p.border_strong),
        (&mut v.widgets.active, p.active, p.primary),
        (&mut v.widgets.open, p.active, p.border_strong),
    ] {
        w.bg_fill = fill;
        w.weak_bg_fill = fill;
        w.bg_stroke = Stroke::new(1.0_f32, line);
        w.fg_stroke = Stroke::new(1.0_f32, p.text);
        w.corner_radius = CornerRadius::same(8);
        w.expansion = 0.0;
    }
    ctx.all_styles_mut(|s| {
        s.visuals = v.clone();
        s.spacing.item_spacing = Vec2::new(8.0, 8.0);
        s.spacing.button_padding = Vec2::new(12.0, 7.0);
        s.spacing.interact_size.y = 32.0;
        s.spacing.menu_margin = Margin::same(6);
        s.animation_time = 0.15;
        // Texto selecionável engole o clique do cartão em que está.
        s.interaction.selectable_labels = false;
        s.text_styles = [
            (egui::TextStyle::Heading, bold(24.0)),
            (egui::TextStyle::Body, FontId::proportional(14.0)),
            (egui::TextStyle::Button, FontId::proportional(14.0)),
            (egui::TextStyle::Small, FontId::proportional(12.0)),
            (egui::TextStyle::Monospace, FontId::monospace(12.5)),
        ]
        .into();
    });
}

/// Botão desenhado: sempre no centro, com a mesma altura e a mão do mouse.
fn paint_button(ui: &mut Ui, icon: &str, text: &str, fill: [Color32; 2], ink: Color32, line: Color32) -> Response {
    let enabled = ui.is_enabled();
    let galley = (!text.is_empty()).then(|| ui.painter().layout_no_wrap(text.into(), bold(13.5), ink));
    let icon_w = if icon.is_empty() { 0.0 } else { 16.0 };
    let gap = if icon.is_empty() || text.is_empty() { 0.0 } else { 7.0 };
    let content = icon_w + gap + galley.as_ref().map_or(0.0, |g| g.size().x);
    let pad = if text.is_empty() { 8.0 } else { 13.0 };
    let (rect, response) = ui.allocate_exact_size(Vec2::new(content + pad * 2.0, 32.0), Sense::click());
    let t = ui.ctx().animate_bool(response.id, response.hovered() && enabled);
    let fill = egui::lerp(egui::Rgba::from(fill[0])..=egui::Rgba::from(fill[1]), t);
    let rect = if response.is_pointer_button_down_on() { rect.shrink(1.0) } else { rect };
    let stroke = if response.has_focus() { Stroke::new(1.5_f32, Color32::from_rgb(0x42, 0x87, 0xf5)) } else { Stroke::new(1.0_f32, line) };
    ui.painter().rect(rect, 8.0, fill, stroke, egui::StrokeKind::Inside);
    let mut x = rect.center().x - content / 2.0;
    if !icon.is_empty() {
        ui.painter().text(egui::pos2(x + icon_w / 2.0, rect.center().y), Align2::CENTER_CENTER, icon, FontId::proportional(16.0), ink);
        x += icon_w + gap;
    }
    if let Some(g) = galley {
        ui.painter().galley(egui::pos2(x, rect.center().y - g.size().y / 2.0), g, ink);
    }
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, text));
    response.on_hover_cursor(CursorIcon::PointingHand)
}

pub fn primary(ui: &mut Ui, icon: &str, text: &str) -> Response {
    paint_button(ui, icon, text, [ACTION, ACTION_HOVER], Color32::WHITE, Color32::TRANSPARENT)
}

pub fn secondary(ui: &mut Ui, p: &Palette, icon: &str, text: &str) -> Response {
    paint_button(ui, icon, text, [p.input, p.active], p.text, p.border)
}

pub fn danger(ui: &mut Ui, p: &Palette, icon: &str, text: &str) -> Response {
    paint_button(ui, icon, text, [p.danger_subtle, p.danger_subtle.gamma_multiply(1.25)], p.danger_ink, Color32::TRANSPARENT)
}

/// Ícone cheio, para o que liga, para e apaga.
pub fn filled(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("fill".into()))
}

fn paint_icon(ui: &mut Ui, p: &Palette, glyph: &str, font: FontId, name: &str, side: f32, ink: Color32) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(side), Sense::click());
    let t = ui.ctx().animate_bool(response.id, response.hovered() && ui.is_enabled());
    ui.painter().rect_filled(rect, 8.0, p.active.gamma_multiply(t));
    if response.has_focus() {
        ui.painter().rect_stroke(rect, 8.0, Stroke::new(1.5_f32, p.primary), egui::StrokeKind::Inside);
    }
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, glyph, font, if ui.is_enabled() { ink } else { p.text3.gamma_multiply(0.5) });
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, name));
    response.on_hover_text(name).on_hover_cursor(CursorIcon::PointingHand)
}

/// Só o ícone. O nome aparece com o mouse em cima.
pub fn icon(ui: &mut Ui, p: &Palette, icon: &str, name: &str) -> Response {
    paint_icon(ui, p, icon, FontId::proportional(17.0), name, 30.0, p.text2)
}

/// Os botões das linhas: iniciar, parar e apagar.
pub fn solid(ui: &mut Ui, p: &Palette, icon: &str, name: &str, ink: Color32) -> Response {
    paint_icon(ui, p, icon, filled(16.0), name, 30.0, ink)
}

pub fn mini(ui: &mut Ui, p: &Palette, icon: &str, name: &str) -> Response {
    paint_icon(ui, p, icon, FontId::proportional(13.5), name, 22.0, p.text3)
}

pub fn nav(ui: &mut Ui, p: &Palette, icon: &str, text: &str, selected: bool, narrow: bool) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 38.0), Sense::click());
    let t = ui.ctx().animate_bool(response.id, selected || response.hovered());
    ui.painter().rect_filled(rect, 8.0, if selected { p.primary_subtle } else { p.hover }.gamma_multiply(t));
    let ink = if selected { p.primary_ink } else { p.text2 };
    let at = if narrow { rect.center() } else { rect.left_center() + Vec2::new(22.0, 0.0) };
    ui.painter().text(at, Align2::CENTER_CENTER, icon, if selected { filled(19.0) } else { FontId::proportional(19.0) }, ink);
    if !narrow {
        let font = if selected { bold(14.0) } else { FontId::proportional(14.0) };
        ui.painter().text(rect.left_center() + Vec2::new(42.0, 0.0), Align2::LEFT_CENTER, text, font, if selected { p.text } else { p.text2 });
    }
    response.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, true, selected, text));
    let response = if narrow { response.on_hover_text(text) } else { response };
    response.on_hover_cursor(CursorIcon::PointingHand)
}

/// Texto azul que leva a algum lugar.
pub fn link(ui: &mut Ui, p: &Palette, text: &str, font: FontId, ink: Color32) -> Response {
    let label = egui::Label::new(RichText::new(text).font(font).color(ink)).truncate().sense(Sense::click());
    let response = ui.add(label).on_hover_cursor(CursorIcon::PointingHand);
    if response.hovered() {
        let line = response.rect;
        ui.painter().hline(line.x_range(), line.bottom() - 1.0, Stroke::new(1.0_f32, p.primary_ink));
    }
    response
}

/// Abas com o risco azul embaixo da escolhida.
pub fn tabs<T: Copy + PartialEq>(ui: &mut Ui, p: &Palette, all: &[(T, &str)], now: &mut T) {
    let row = ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 22.0;
        for (tab, name) in all {
            let on = now == tab;
            let galley = ui.painter().layout_no_wrap((*name).into(), if on { bold(14.0) } else { FontId::proportional(14.0) }, Color32::PLACEHOLDER);
            let (rect, response) = ui.allocate_exact_size(Vec2::new(galley.size().x, 34.0), Sense::click());
            let ink = if on { p.primary_ink } else if response.hovered() { p.text } else { p.text2 };
            ui.painter().galley(egui::pos2(rect.left(), rect.center().y - galley.size().y / 2.0), galley, ink);
            if on {
                let line = Rect::from_min_max(egui::pos2(rect.left(), rect.bottom() - 2.5), rect.right_bottom());
                ui.painter().rect_filled(line, 1.5, p.primary);
            }
            response.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, true, on, *name));
            if response.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                *now = *tab;
            }
        }
    });
    let y = row.response.rect.bottom();
    ui.painter().hline(ui.max_rect().x_range(), y, Stroke::new(1.0_f32, p.border));
}

/// Chave de liga e desliga.
pub fn toggle(ui: &mut Ui, p: &Palette, on: &mut bool, text: &str) -> Response {
    let galley = ui.painter().layout_no_wrap(text.into(), FontId::proportional(13.5), p.text2);
    let (rect, mut response) = ui.allocate_exact_size(Vec2::new(42.0 + galley.size().x, 32.0), Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    let t = ui.ctx().animate_bool(response.id, *on);
    let track = Rect::from_min_size(egui::pos2(rect.left(), rect.center().y - 9.0), Vec2::new(34.0, 18.0));
    ui.painter().rect_filled(track, 9.0, egui::lerp(egui::Rgba::from(p.border_strong)..=egui::Rgba::from(ACTION), t));
    ui.painter().circle_filled(egui::pos2(egui::lerp(track.left() + 9.0..=track.right() - 9.0, t), track.center().y), 6.5, Color32::WHITE);
    ui.painter().galley(egui::pos2(rect.left() + 42.0, rect.center().y - galley.size().y / 2.0), galley, p.text2);
    let state = *on;
    response.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Checkbox, true, state, text));
    response.on_hover_cursor(CursorIcon::PointingHand)
}

/// Quadradinho de marcar, sozinho ou com um texto do lado.
pub fn check(ui: &mut Ui, p: &Palette, on: &mut bool, text: &str) -> Response {
    let galley = ui.painter().layout_no_wrap(text.into(), FontId::proportional(14.0), p.text);
    let gap = if text.is_empty() { 0.0 } else { 9.0 };
    let (rect, mut response) = ui.allocate_exact_size(Vec2::new(17.0 + gap + galley.size().x, 26.0), Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    let square = Rect::from_center_size(egui::pos2(rect.left() + 8.5, rect.center().y), Vec2::splat(16.0));
    let line = if response.has_focus() || response.hovered() { p.primary } else { p.border_strong };
    ui.painter().rect(square, 4.0, if *on { ACTION } else { p.input }, Stroke::new(1.5_f32, if *on { ACTION } else { line }), egui::StrokeKind::Inside);
    if *on {
        ui.painter().text(square.center(), Align2::CENTER_CENTER, egui_phosphor::regular::CHECK, bold(12.0), Color32::WHITE);
    }
    ui.painter().galley(egui::pos2(rect.left() + 17.0 + gap, rect.center().y - galley.size().y / 2.0), galley, p.text);
    let state = *on;
    response.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Checkbox, true, state, text));
    response.on_hover_cursor(CursorIcon::PointingHand)
}

pub fn search(ui: &mut Ui, p: &Palette, text: &mut String, hint: &str, width: f32) -> Response {
    let edit = egui::TextEdit::singleline(text).hint_text(RichText::new(hint).color(p.text3)).margin(Margin { left: 32, right: 10, top: 7, bottom: 7 }).desired_width(width - 42.0);
    let response = ui.add(edit);
    ui.painter().text(response.rect.left_center() + Vec2::new(17.0, 0.0), Align2::CENTER_CENTER, egui_phosphor::regular::MAGNIFYING_GLASS, FontId::proportional(15.0), p.text3);
    response
}

/// Uma coluna: título, largura mínima, quanto cresce e o quanto importa. Em
/// janela estreita somem primeiro as que importam menos.
pub struct Column(pub &'static str, pub f32, pub f32, pub u8);

/// Uma tabela com o topo fixo e linhas que acendem com o mouse em cima.
pub struct Table {
    cells: Vec<Option<egui::Rangef>>,
    /// A última coluna é de botões, encostados na direita.
    buttons: bool,
}

const EDGE: f32 = 14.0;
const GAP: f32 = 12.0;

impl Table {
    pub fn show(ui: &mut Ui, p: &Palette, columns: &[Column], rows: impl FnOnce(&mut Ui, &Table)) {
        let mut shown: Vec<bool> = vec![true; columns.len()];
        let room = ui.available_width() - EDGE * 2.0;
        let need = |shown: &[bool]| columns.iter().zip(shown).filter(|(_, on)| **on).map(|(c, _)| c.1 + GAP).sum::<f32>() - GAP;
        while need(&shown) > room {
            let Some(worst) = (0..columns.len()).filter(|i| shown[*i] && columns[*i].3 < 9).min_by_key(|i| columns[*i].3) else { break };
            shown[worst] = false;
        }
        let grow: f32 = columns.iter().zip(&shown).filter(|(_, on)| **on).map(|(c, _)| c.2).sum();
        let spare = (room - need(&shown)).max(0.0);
        let mut x = EDGE;
        let cells = columns.iter().zip(&shown).map(|(c, on)| {
            on.then(|| {
                let width = c.1 + if grow > 0.0 { spare * c.2 / grow } else { 0.0 };
                let cell = egui::Rangef::new(x, x + width);
                x += width + GAP;
                cell
            })
        });
        let table = Table { cells: cells.collect(), buttons: columns.last().is_some_and(|c| c.0 == "Ações") };
        Frame::new().fill(p.surface.gamma_multiply(0.55)).stroke(Stroke::new(1.0_f32, p.border)).corner_radius(12).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 36.0), Sense::hover());
            ui.painter().rect_filled(rect, CornerRadius { nw: 12, ne: 12, sw: 0, se: 0 }, p.bg2);
            for (cell, column) in table.cells.iter().zip(columns) {
                let Some(cell) = cell else { continue };
                let (x, align) = if column.0 == "Ações" { (cell.max - 7.0, Align2::RIGHT_CENTER) } else { (cell.min, Align2::LEFT_CENTER) };
                ui.painter().text(egui::pos2(rect.left() + x, rect.center().y), align, column.0, bold(12.0), p.text3);
            }
            rows(ui, &table);
        });
    }

    /// Chama `fill` com o número de cada coluna que coube.
    pub fn row(&self, ui: &mut Ui, p: &Palette, name: &str, chosen: bool, mut fill: impl FnMut(&mut Ui, usize)) {
        let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 48.0), Sense::hover());
        ui.painter().hline(rect.x_range(), rect.top(), Stroke::new(1.0_f32, p.border));
        if !ui.is_rect_visible(rect) {
            return;
        }
        let hovered = ui.rect_contains_pointer(rect);
        if chosen || hovered {
            let color = if chosen { p.primary_subtle.gamma_multiply(0.6) } else { p.hover };
            ui.painter().rect_filled(rect.shrink2(Vec2::new(1.0, 1.0)), 0.0, color);
        }
        let last = self.cells.len() - 1;
        for (i, cell) in self.cells.iter().enumerate() {
            let Some(cell) = cell else { continue };
            let at = Rect::from_x_y_ranges((rect.left() + cell.min)..=(rect.left() + cell.max), rect.y_range());
            let layout = if i == last && self.buttons { egui::Layout::right_to_left(egui::Align::Center) } else { egui::Layout::left_to_right(egui::Align::Center) };
            let mut child = ui.new_child(egui::UiBuilder::new().id_salt((name, i)).max_rect(at).layout(layout));
            child.spacing_mut().item_spacing.x = 4.0;
            fill(&mut child, i);
        }
    }
}

pub fn cell(ui: &mut Ui, p: &Palette, text: impl Into<String>) {
    ui.add(egui::Label::new(muted(p, text)).truncate());
}

/// Uma linha no tempo, com a sombra azul embaixo. Cada ponto vai de 0 a 1.
pub fn chart(ui: &mut Ui, p: &Palette, height: f32, lines: &[(&[(f32, f32)], Color32)]) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::hover());
    for i in 0..=2 {
        let y = egui::lerp(rect.top()..=rect.bottom(), i as f32 / 2.0);
        ui.painter().hline(rect.x_range(), y, Stroke::new(1.0_f32, p.border.gamma_multiply(0.7)));
    }
    for (points, color) in lines {
        let points: Vec<egui::Pos2> =
            points.iter().map(|(x, y)| egui::pos2(egui::lerp(rect.x_range(), *x), egui::lerp(rect.bottom()..=rect.top() + 2.0, y.clamp(0.0, 1.0)))).collect();
        let mut shade = egui::Mesh::default();
        for (i, at) in points.iter().enumerate() {
            shade.colored_vertex(*at, color.gamma_multiply(0.28));
            shade.colored_vertex(egui::pos2(at.x, rect.bottom()), color.gamma_multiply(0.02));
            if i > 0 {
                let n = i as u32 * 2;
                shade.add_triangle(n - 2, n - 1, n);
                shade.add_triangle(n - 1, n, n + 1);
            }
        }
        ui.painter().add(shade);
        ui.painter().add(egui::Shape::line(points, Stroke::new(2.0_f32, *color)));
    }
}

/// O fundo dos registros, do terminal e dos arquivos abertos.
pub fn well(p: &Palette) -> Frame {
    Frame::new().fill(p.input).stroke(Stroke::new(1.0_f32, p.border)).corner_radius(12).inner_margin(12)
}

pub fn card(p: &Palette) -> Frame {
    Frame::new().fill(p.surface).stroke(Stroke::new(1.0_f32, p.border)).corner_radius(12).inner_margin(Margin::symmetric(16, 12))
}

/// O fundo de um cartão que se clica.
pub fn tile(ui: &Ui, p: &Palette, rect: Rect, response: &Response) {
    let t = ui.ctx().animate_bool(response.id, response.hovered());
    let fill = egui::lerp(egui::Rgba::from(p.surface)..=egui::Rgba::from(p.hover), t);
    let line = if response.has_focus() || response.hovered() { p.primary } else { p.border };
    ui.painter().rect(rect, 12.0, fill, Stroke::new(1.0_f32, line), egui::StrokeKind::Inside);
}

/// A primeira letra num quadrado, sempre da mesma cor para o mesmo nome.
pub fn initial(ui: &mut Ui, name: &str, side: f32) {
    const COLORS: [u32; 6] = [0x1864dc, 0x0f8a7e, 0x7a4bd8, 0xb8571b, 0xb03a6b, 0x3f7d2c];
    let short = name.rsplit('/').next().unwrap_or(name);
    let sum = name.bytes().fold(0usize, |n, b| n.wrapping_mul(31).wrapping_add(b.into()));
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(side), Sense::hover());
    ui.painter().rect_filled(rect, side * 0.25, rgb(COLORS[sum % COLORS.len()]));
    let letter: String = short.chars().take(1).flat_map(char::to_uppercase).collect();
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, letter, bold(side * 0.5), Color32::WHITE);
}

/// Uma palavra numa pílula colorida.
pub fn badge(ui: &mut Ui, text: &str, fill: Color32, ink: Color32) {
    let galley = ui.painter().layout_no_wrap(text.into(), bold(11.0), ink);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(galley.size().x + 14.0, 19.0), Sense::hover());
    ui.painter().rect_filled(rect, 9.5, fill);
    ui.painter().galley(rect.center() - galley.size() / 2.0, galley, ink);
}

/// O estado: cheio quando está ligado, só o contorno quando está parado.
pub fn dot(ui: &mut Ui, color: Color32, on: bool, about: &str) {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
    if on {
        ui.painter().circle_filled(rect.center(), 5.0, color);
    } else {
        ui.painter().circle_stroke(rect.center(), 4.5, Stroke::new(1.5_f32, color));
    }
    response.on_hover_text(about);
}

pub fn muted(p: &Palette, text: impl Into<String>) -> RichText {
    RichText::new(text).size(13.0).color(p.text2)
}

pub fn note(p: &Palette, text: impl Into<String>) -> RichText {
    RichText::new(text).size(12.0).color(p.text3)
}

pub fn strong(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text).font(bold(size))
}

/// Barra fina com o degradê azul da marca.
pub fn progress(ui: &mut Ui, p: &Palette, done: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 6.0), Sense::hover());
    ui.painter().rect_filled(rect, 3.0, p.active);
    let filled = Rect::from_min_size(rect.min, Vec2::new((rect.width() * done.clamp(0.0, 1.0)).max(6.0), 6.0));
    let (from, to) = (egui::Rgba::from(rgb(0x38c8ff)), egui::Rgba::from(rgb(0x1d4ed8)));
    // Pontas redondas nas cores das extremidades, e o degradê no meio.
    ui.painter().circle_filled(filled.left_center() + Vec2::new(3.0, 0.0), 3.0, from);
    ui.painter().circle_filled(filled.right_center() - Vec2::new(3.0, 0.0), 3.0, to);
    let inner = filled.shrink2(Vec2::new(3.0, 0.0));
    let mut mesh = egui::Mesh::default();
    for (pos, color) in [
        (inner.left_top(), from),
        (inner.right_top(), to),
        (inner.right_bottom(), to),
        (inner.left_bottom(), from),
    ] {
        mesh.colored_vertex(pos, color.into());
    }
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    ui.painter().add(mesh);
}

pub fn field(ui: &mut Ui, p: &Palette, label: &str, value: &mut String, hint: &str) -> Response {
    any_field(ui, p, label, value, hint, false)
}

/// O que se digita não aparece.
pub fn secret(ui: &mut Ui, p: &Palette, label: &str, value: &mut String) -> Response {
    any_field(ui, p, label, value, "", true)
}

fn any_field(ui: &mut Ui, p: &Palette, label: &str, value: &mut String, hint: &str, hidden: bool) -> Response {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 5.0;
        ui.label(muted(p, label));
        ui.add(
            egui::TextEdit::singleline(value)
                .password(hidden)
                .hint_text(RichText::new(hint).color(p.text3))
                .margin(Margin::symmetric(10, 7))
                .desired_width(f32::INFINITY),
        )
    })
    .inner
}
