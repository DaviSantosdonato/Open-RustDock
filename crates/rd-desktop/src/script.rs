//! Só na compilação de teste (`--features roteiro`): usa o aplicativo sozinho,
//! quase todo fora da tela (o Windows não desenha janela escondida), seguindo `RUSTDOCK_ROTEIRO`. Exemplo:
//! `espera 5; clique 300 200; texto oi; foto lista.png; fim`.
use eframe::egui::{self, Event, PointerButton, ViewportCommand};
use std::time::{Duration, Instant};

pub struct Script {
    steps: std::vec::IntoIter<String>,
    next: Instant,
    release: Option<egui::Pos2>,
    photo: Option<String>,
}

impl Script {
    pub fn load() -> Self {
        let text = std::env::var("RUSTDOCK_ROTEIRO").unwrap_or_default();
        let steps: Vec<_> = text.split(';').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
        Self { steps: steps.into_iter(), next: Instant::now(), release: None, photo: None }
    }

    pub fn play(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        // O mouse de verdade não atrapalha o roteiro.
        input.focused = true;
        input.events.retain(|e| !matches!(e, Event::PointerGone | Event::PointerMoved(_)));
        for event in &input.events {
            let Event::Screenshot { image, .. } = event else { continue };
            if let Some(path) = self.photo.take() {
                let [w, h] = image.size;
                let bytes = image.pixels.iter().flat_map(|c| c.to_array()).collect();
                if let Some(img) = image::RgbaImage::from_raw(w as u32, h as u32, bytes) {
                    let _ = img.save(path);
                }
            }
        }
        if Instant::now() < self.next || self.photo.is_some() {
            return;
        }
        self.next = Instant::now() + Duration::from_millis(250);
        let button = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Default::default() };
        if let Some(pos) = self.release.take() {
            input.events.push(button(pos, false));
            return;
        }
        let Some(step) = self.steps.next() else { return };
        println!("{step}");
        let (what, rest) = step.split_once(' ').unwrap_or((&step, ""));
        match what {
            "espera" => self.next += Duration::from_secs_f32(rest.parse().unwrap_or(1.0)),
            "clique" => {
                let mut n = rest.split(' ').map(|v| v.parse().unwrap_or(0.0));
                let pos = egui::pos2(n.next().unwrap_or(0.0), n.next().unwrap_or(0.0));
                input.events.extend([Event::PointerMoved(pos), button(pos, true)]);
                self.release = Some(pos);
            }
            "janela" => {
                let mut n = rest.split(' ').map(|v| v.parse().unwrap_or(800.0));
                let size = egui::vec2(n.next().unwrap_or(800.0), n.next().unwrap_or(600.0));
                ctx.send_viewport_cmd(ViewportCommand::InnerSize(size));
            }
            "texto" => input.events.push(Event::Text(rest.into())),
            "enter" => {
                let key = |pressed| Event::Key { key: egui::Key::Enter, physical_key: None, pressed, repeat: false, modifiers: Default::default() };
                input.events.extend([key(true), key(false)]);
            }
            "foto" => {
                self.photo = Some(rest.into());
                ctx.send_viewport_cmd(ViewportCommand::Screenshot(Default::default()));
            }
            _ => ctx.send_viewport_cmd(ViewportCommand::Close),
        }
    }
}

/// Onde a janela fica: `RUSTDOCK_JANELA="x y"`.
pub fn place() -> [f32; 2] {
    let text = std::env::var("RUSTDOCK_JANELA").unwrap_or_default();
    let mut n = text.split(' ').map(|v| v.parse().unwrap_or(200.0));
    [n.next().unwrap_or(200.0), n.next().unwrap_or(-690.0)]
}
