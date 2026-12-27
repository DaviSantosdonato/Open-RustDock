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
    pub success: Color32,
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
    success: rgb(0x36c976),
    warning: rgb(0xf2b74a),
    danger: rgb(0xf05c66),
    danger_subtle: rgb(0x46252b),
    danger_ink: rgb(0xf37c84),
};

pub const LIGHT: Palette = Palette {
    light: true,
    bg: rgb(0xf5f7fa),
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
    success: rgb(0x36c976),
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

/// Só o ícone. O nome aparece com o mouse em cima.
pub fn icon(ui: &mut Ui, p: &Palette, icon: &str, name: &str) -> Response {
    paint_button(ui, icon, "", [Color32::TRANSPARENT, p.active], p.text2, Color32::TRANSPARENT).on_hover_text(name)
}

pub fn nav(ui: &mut Ui, p: &Palette, icon: &str, text: &str, count: usize, selected: bool) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 38.0), Sense::click());
    let t = ui.ctx().animate_bool(response.id, selected || response.hovered());
    let fill = if selected { p.active } else { p.hover };
    ui.painter().rect_filled(rect, 10.0, fill.gamma_multiply(t));
    let (ink, glyph) = if selected { (p.text, p.primary_ink) } else { (p.text2, p.text3) };
    ui.painter().text(rect.left_center() + Vec2::new(20.0, 0.0), Align2::CENTER_CENTER, icon, FontId::proportional(18.0), glyph);
    let font = if selected { bold(14.0) } else { FontId::proportional(14.0) };
    ui.painter().text(rect.left_center() + Vec2::new(38.0, 0.0), Align2::LEFT_CENTER, text, font, ink);
    if count > 0 {
        ui.painter().text(rect.right_center() - Vec2::new(12.0, 0.0), Align2::RIGHT_CENTER, count, FontId::proportional(12.0), p.text3);
    }
    response.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, true, selected, text));
    response.on_hover_cursor(CursorIcon::PointingHand)
}

pub fn card(p: &Palette) -> Frame {
    Frame::new().fill(p.surface).stroke(Stroke::new(1.0_f32, p.border)).corner_radius(12).inner_margin(Margin::symmetric(16, 12))
}

pub fn dot(ui: &mut Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
    ui.painter().circle_filled(rect.center(), 4.0, color);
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
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 5.0;
        ui.label(muted(p, label));
        ui.add(
            egui::TextEdit::singleline(value)
                .hint_text(RichText::new(hint).color(p.text3))
                .margin(Margin::symmetric(10, 7))
                .desired_width(f32::INFINITY),
        )
    })
    .inner
}
