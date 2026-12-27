//! O terminal do contêiner desenhado na tela, e as cores dos registros.

use crate::backend::{Connection, Stream};
use crate::theme::Palette;
use eframe::egui::{self, text::LayoutJob, Color32, Event, FontId, Key, Pos2, Rect, Sense, Stroke, TextFormat, Vec2};
use serde_json::json;
use std::num::NonZeroU16;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

const FONT: f32 = 13.0;
const HISTORY: usize = 5000;

/// Respostas que alguns programas esperam do terminal.
#[derive(Default)]
struct Replies(String);

impl vt100::Callbacks for Replies {
    fn unhandled_csi(&mut self, screen: &mut vt100::Screen, i1: Option<u8>, _: Option<u8>, params: &[&[u16]], c: char) {
        match (c, i1, params.first().and_then(|p| p.first())) {
            ('n', None, Some(6)) => {
                let (row, col) = screen.cursor_position();
                self.0 += &format!("\x1b[{};{}R", row + 1, col + 1);
            }
            ('c', None, _) => self.0 += "\x1b[?1;2c",
            _ => {}
        }
    }
}

pub struct Terminal {
    stream: Stream,
    parser: Arc<Mutex<vt100::Parser<Replies>>>,
    ended: Arc<AtomicBool>,
    size: (u16, u16),
    /// Onde a seleção começou e onde está: linha e coluna.
    marked: Option<[(u16, u16); 2]>,
    /// Sobra da roda do mouse, menor que uma linha.
    wheel: f32,
    /// A última vez que apareceu, para já dar para digitar ao voltar.
    seen: u64,
    eager: bool,
}

fn nonzero(n: u16) -> NonZeroU16 {
    NonZeroU16::new(n).unwrap_or(NonZeroU16::MIN)
}

/// O que o teclado manda para o programa.
fn typed(event: &Event, arrows: bool, bracketed: bool) -> Option<String> {
    let (key, modifiers) = match event {
        Event::Text(text) => return Some(text.clone()),
        Event::Paste(text) => {
            let text = text.replace("\r\n", "\r").replace('\n', "\r");
            // Sem isto, um texto colado poderia fingir que a colagem acabou.
            return Some(if bracketed { format!("\x1b[200~{}\x1b[201~", text.replace('\x1b', "")) } else { text });
        }
        // O egui troca Ctrl+C e Ctrl+X por estes avisos.
        Event::Copy => return Some("\x03".into()),
        Event::Cut => return Some("\x18".into()),
        Event::Key { key, pressed: true, modifiers, .. } => (key, modifiers),
        _ => return None,
    };
    let lead = if arrows { "\x1bO" } else { "\x1b[" };
    Some(match key {
        Key::Enter => "\r".into(),
        Key::Backspace => "\x7f".into(),
        Key::Tab if modifiers.shift => "\x1b[Z".into(),
        Key::Tab => "\t".into(),
        Key::Escape => "\x1b".into(),
        Key::ArrowUp => format!("{lead}A"),
        Key::ArrowDown => format!("{lead}B"),
        Key::ArrowRight if modifiers.ctrl => "\x1b[1;5C".into(),
        Key::ArrowLeft if modifiers.ctrl => "\x1b[1;5D".into(),
        Key::ArrowRight => format!("{lead}C"),
        Key::ArrowLeft => format!("{lead}D"),
        Key::Home => format!("{lead}H"),
        Key::End => format!("{lead}F"),
        Key::Insert => "\x1b[2~".into(),
        Key::Delete => "\x1b[3~".into(),
        Key::PageUp => "\x1b[5~".into(),
        Key::PageDown => "\x1b[6~".into(),
        // AltGr chega como Ctrl+Alt e já vem no texto.
        _ if modifiers.ctrl && !modifiers.alt => {
            let name = key.name();
            let letter = name.bytes().next().filter(|b| name.len() == 1 && b.is_ascii_uppercase())?;
            char::from(letter - b'A' + 1).to_string()
        }
        _ => return None,
    })
}

/// As 16 cores básicas, a escala de 6x6x6 e os cinzas.
fn indexed(p: &Palette, n: u8) -> Color32 {
    let hex = |n: u32| Color32::from_rgb((n >> 16) as u8, (n >> 8) as u8, n as u8);
    match n {
        0 => p.text3,
        1 | 9 => p.danger_ink,
        2 | 10 => p.success_ink,
        3 | 11 => hex(if p.light { 0x8f600a } else { 0xf2b74a }),
        4 | 12 => p.primary_ink,
        5 | 13 => hex(if p.light { 0x7d4ed0 } else { 0xb394f5 }),
        6 | 14 => hex(if p.light { 0x1274a3 } else { 0x2bbdee }),
        7 => p.text2,
        8 => p.text3,
        15 => p.text,
        16..=231 => {
            let step = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
            let n = n - 16;
            Color32::from_rgb(step(n / 36), step(n / 6 % 6), step(n % 6))
        }
        _ => Color32::from_gray(8 + (n - 232) * 10),
    }
}

fn color(p: &Palette, color: vt100::Color) -> Option<Color32> {
    match color {
        vt100::Color::Default => None,
        vt100::Color::Idx(n) => Some(indexed(p, n)),
        vt100::Color::Rgb(r, g, b) => Some(Color32::from_rgb(r, g, b)),
    }
}

impl Terminal {
    pub fn open(c: &Connection, id: &str, ctx: &egui::Context) -> Result<Terminal, String> {
        let size = (24, 80);
        let parser = Arc::new(Mutex::new(vt100::Parser::new_with_callbacks(nonzero(size.0), nonzero(size.1), HISTORY, Replies::default())));
        let ended = Arc::new(AtomicBool::new(false));
        let (screen, over, ctx) = (parser.clone(), ended.clone(), ctx.clone());
        let stream = Stream::open(c, &json!({"action": "terminal", "id": id, "rows": size.0, "cols": size.1}), move |bytes| {
            match bytes {
                Some(bytes) => screen.lock().unwrap_or_else(|e| e.into_inner()).process(bytes),
                None => over.store(true, Ordering::Relaxed),
            }
            ctx.request_repaint();
        })?;
        Ok(Terminal { stream, parser, ended, size, marked: None, wheel: 0.0, seen: 0, eager: true })
    }

    pub fn ended(&self) -> bool {
        self.ended.load(Ordering::Relaxed)
    }

    pub fn show(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let font = FontId::monospace(FONT);
        // Dez letras: a largura de uma só vem arredondada.
        let sample = ui.painter().layout_no_wrap("MMMMMMMMMM".into(), font.clone(), p.text).size();
        let cell = Vec2::new(sample.x / 10.0, sample.y.ceil());
        let (rect, response) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
        let size = (((rect.height() / cell.y) as u16).max(2), ((rect.width() / cell.x) as u16).max(10));
        let parser = self.parser.clone();
        let mut parser = parser.lock().unwrap_or_else(|e| e.into_inner());
        if size != self.size {
            self.size = size;
            parser.set_size(nonzero(size.0), nonzero(size.1));
            self.stream.send(&json!({"rows": size.0, "cols": size.1}));
        }
        let now = ui.ctx().cumulative_pass_nr();
        self.eager |= now > self.seen + 1;
        self.seen = now;
        // O clique que abriu a aba ainda pode levar o foco embora.
        let resting = !ui.input(|i| i.pointer.any_down() || i.pointer.any_released());
        if self.eager {
            response.request_focus();
            self.eager = !(resting && response.has_focus());
        }
        if response.clicked() || response.drag_started() {
            response.request_focus();
        }
        let at = |pos: Pos2| {
            let v = (pos - rect.min) / cell;
            ((v.y.max(0.0) as u16).min(size.0 - 1), (v.x.max(0.0).round() as u16).min(size.1))
        };
        if response.clicked() {
            self.marked = None;
        }
        if let Some(pos) = response.interact_pointer_pos().filter(|_| response.dragged()) {
            let from = ui.input(|i| i.pointer.press_origin()).unwrap_or(pos);
            self.marked = Some([at(from), at(pos)]);
        }
        let screen = parser.screen_mut();
        if response.hovered() {
            self.wheel += ui.input(|i| i.smooth_scroll_delta.y) / cell.y;
            let lines = self.wheel.trunc();
            self.wheel -= lines;
            if lines != 0.0 {
                screen.set_scrollback((screen.scrollback() as f32 + lines).max(0.0) as usize);
            }
        }
        if response.has_focus() {
            let filter = egui::EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true };
            ui.memory_mut(|m| m.set_focus_lock_filter(response.id, filter));
            let mut keys = String::new();
            for event in ui.input(|i| i.events.clone()) {
                if let (Event::Copy, Some(marked)) = (&event, self.marked.take_if(|_| event == Event::Copy)) {
                    let [a, b] = ordered(marked);
                    ui.ctx().copy_text(screen.contents_between(a.0, a.1, b.0, b.1));
                    continue;
                }
                keys += &typed(&event, screen.application_cursor(), screen.bracketed_paste()).unwrap_or_default();
            }
            if !keys.is_empty() {
                self.marked = None;
                screen.set_scrollback(0);
                self.stream.send(&json!({"keys": keys}));
            }
        }
        let replies = std::mem::take(&mut parser.callbacks_mut().0);
        if !replies.is_empty() {
            self.stream.send(&json!({"keys": replies}));
        }
        self.paint(ui, p, parser.screen(), rect, cell, &font, response.has_focus());
        response.on_hover_cursor(egui::CursorIcon::Text);
    }

    fn paint(&self, ui: &egui::Ui, p: &Palette, screen: &vt100::Screen, rect: Rect, cell: Vec2, font: &FontId, focus: bool) {
        let painter = ui.painter().with_clip_rect(rect);
        let place = |row: u16, col: u16| rect.min + Vec2::new(f32::from(col) * cell.x, f32::from(row) * cell.y);
        if let Some([a, b]) = self.marked.map(ordered) {
            for row in a.0..=b.0 {
                let (from, to) = (if row == a.0 { a.1 } else { 0 }, if row == b.0 { b.1 } else { self.size.1 });
                painter.rect_filled(Rect::from_min_max(place(row, from), place(row + 1, to)), 0.0, p.primary.gamma_multiply(0.35));
            }
        }
        for row in 0..self.size.0 {
            // Junta o que tem o mesmo jeito; o que não é ASCII vai sozinho,
            // porque pode sair com outra largura.
            let mut run: Option<(u16, String, TextFormat)> = None;
            let flush = |run: &mut Option<(u16, String, TextFormat)>| {
                if let Some((col, text, format)) = run.take().filter(|(_, t, f)| !t.trim().is_empty() || f.underline != Stroke::NONE) {
                    let ink = format.color;
                    painter.galley(place(row, col), painter.layout_job(LayoutJob::single_section(text, format)), ink);
                }
            };
            for col in 0..self.size.1 {
                let Some(c) = screen.cell(row, col).filter(|c| !c.is_wide_continuation()) else { continue };
                let (mut ink, mut back) = (color(p, c.fgcolor()).unwrap_or(p.text), color(p, c.bgcolor()));
                if c.inverse() {
                    (ink, back) = (back.unwrap_or(p.input), Some(ink));
                }
                if c.dim() {
                    ink = ink.gamma_multiply(0.6);
                }
                if let Some(back) = back {
                    let wide = if c.is_wide() { 2 } else { 1 };
                    painter.rect_filled(Rect::from_min_max(place(row, col), place(row + 1, col + wide)), 0.0, back);
                }
                let line = if c.underline() { Stroke::new(1.0_f32, ink) } else { Stroke::NONE };
                let format = TextFormat { font_id: font.clone(), color: ink, underline: line, italics: c.italic(), ..Default::default() };
                let text = if c.has_contents() { c.contents() } else { " " };
                match &mut run {
                    Some((_, before, f)) if text.is_ascii() && *f == format => before.push_str(text),
                    _ => {
                        flush(&mut run);
                        run = Some((col, text.into(), format));
                        if !text.is_ascii() {
                            flush(&mut run);
                        }
                    }
                }
            }
            flush(&mut run);
        }
        if screen.scrollback() == 0 && !screen.hide_cursor() && !self.ended() {
            let (row, col) = screen.cursor_position();
            let cursor = Rect::from_min_size(place(row, col), cell);
            if focus {
                painter.rect_filled(cursor, 1.0, p.primary.gamma_multiply(0.75));
            } else {
                painter.rect_stroke(cursor, 1.0, Stroke::new(1.0_f32, p.text3), egui::StrokeKind::Inside);
            }
        }
    }
}

fn ordered([a, b]: [(u16, u16); 2]) -> [(u16, u16); 2] {
    if a <= b { [a, b] } else { [b, a] }
}

/// Uma linha dos registros com as cores que o programa pediu.
pub fn colored(p: &Palette, line: &str) -> LayoutJob {
    let format = |ink| TextFormat { font_id: FontId::monospace(12.5), color: ink, ..Default::default() };
    let mut job = LayoutJob::default();
    job.wrap.max_width = f32::INFINITY;
    let (mut ink, mut rest) = (p.text2, line);
    while let Some((before, after)) = rest.split_once("\x1b[") {
        if !before.is_empty() {
            job.append(before, 0.0, format(ink));
        }
        let end = after.find(|c: char| ('@'..='~').contains(&c));
        let Some(end) = end else { return job };
        if after[end..].starts_with('m') {
            let mut codes = after[..end].split(';').map(|n| n.parse::<u8>().unwrap_or(0));
            while let Some(code) = codes.next() {
                match code {
                    0 | 39 => ink = p.text2,
                    30..=37 => ink = indexed(p, code - 30),
                    90..=97 => ink = indexed(p, code - 82),
                    38 => match codes.next() {
                        Some(5) => ink = indexed(p, codes.next().unwrap_or(7)),
                        Some(2) => ink = Color32::from_rgb(codes.next().unwrap_or(0), codes.next().unwrap_or(0), codes.next().unwrap_or(0)),
                        _ => {}
                    },
                    _ => {}
                }
            }
        }
        rest = &after[end + 1..];
    }
    // Sem nenhum pedaço a linha ficaria sem altura.
    job.append(if rest.is_empty() && job.text.is_empty() { " " } else { rest }, 0.0, format(ink));
    job
}

/// A linha sem as cores, para copiar e buscar.
pub fn plain(line: &str) -> String {
    if line.contains('\x1b') { colored(&crate::theme::DARK, line).text } else { line.into() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_become_what_programs_expect() {
        let key = |key, modifiers| Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers };
        let none = egui::Modifiers::NONE;
        let send = |event: &Event| typed(event, false, false);
        assert_eq!(send(&Event::Text("ç".into())).unwrap(), "ç");
        assert_eq!(send(&key(Key::Enter, none)).unwrap(), "\r");
        assert_eq!(send(&key(Key::D, egui::Modifiers::CTRL)).unwrap(), "\x04");
        assert_eq!(send(&Event::Copy).unwrap(), "\x03");
        // As letras já vêm como texto; mandar as duas dobraria.
        assert_eq!(send(&key(Key::A, none)), None);
        assert_eq!(send(&key(Key::Q, egui::Modifiers::CTRL | egui::Modifiers::ALT)), None);
        assert_eq!(typed(&key(Key::ArrowUp, none), true, false).unwrap(), "\x1bOA");
        assert_eq!(typed(&Event::Paste("a\r\nb\x1b[201~".into()), false, true).unwrap(), "\x1b[200~a\rb[201~\x1b[201~");
    }

    #[test]
    fn log_colors_leave_only_the_text() {
        assert_eq!(plain("\x1b[32mok\x1b[0m fim\x1b[K"), "ok fim");
        assert_eq!(plain("sem cor"), "sem cor");
        let job = colored(&crate::theme::DARK, "\x1b[31mruim\x1b[0m");
        assert_eq!(job.sections[0].format.color, crate::theme::DARK.danger_ink);
        assert_eq!(colored(&crate::theme::DARK, "").text, " ");
    }

    #[test]
    fn answers_where_the_cursor_is() {
        let mut parser = vt100::Parser::new_with_callbacks(nonzero(5), nonzero(20), 0, Replies::default());
        parser.process(b"oi\x1b[6n");
        assert_eq!(parser.callbacks().0, "\x1b[1;3R");
    }
}
