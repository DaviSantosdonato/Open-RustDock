//! Os ajustes e o que aparece enquanto não há motor.

use super::*;

impl App {
    pub fn set_theme(&mut self, ctx: &egui::Context, light: bool) {
        self.connection.light = light;
        self.draft.light = light;
        self.palette = if light { theme::LIGHT } else { theme::DARK };
        theme::apply(ctx, &self.palette);
        if let Err(e) = backend::save(&self.connection) {
            self.say(e, true);
        }
    }

    pub fn settings(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let p = self.palette;
        self.title(ui, "Ajustes", |_, _| {});
        theme::card(&p).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(theme::strong("Tema", 15.0));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    for (label, light) in [("Claro", true), ("Escuro", false)] {
                        if ui.selectable_label(self.connection.light == light, label).clicked() && self.connection.light != light {
                            self.set_theme(ctx, light);
                        }
                    }
                });
            });
        });
        theme::card(&p).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(theme::strong("Motor", 15.0));
            let info = &self.data["info"];
            if info.is_object() {
                ui.label(theme::muted(&p, format!("Versão {}  ·  Linux {}", text(info, "version"), text(info, "kernel"))));
            }
            if cfg!(windows) {
                ui.label(theme::muted(&p, "O aplicativo cuida do próprio Linux no WSL 2. Seus outros Linux não são alterados."));
                theme::check(ui, &p, &mut self.draft.wsl, "Usar um motor que eu instalei em outro Linux");
            }
            if self.draft.wsl || !cfg!(windows) {
                if cfg!(windows) {
                    theme::field(ui, &p, "Linux do WSL", &mut self.draft.distro, "Ubuntu");
                }
                theme::field(ui, &p, "Caminho do motor", &mut self.draft.executable, "/usr/local/bin/rustdock");
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if theme::secondary(ui, &p, ph::ARROW_CLOCKWISE, "Salvar e religar").clicked() {
                    match backend::save(&self.draft) {
                        Ok(()) => {
                            self.connection = self.draft.clone();
                            self.connect(ctx);
                        }
                        Err(e) => self.say(e, true),
                    }
                }
            });
        });
        #[cfg(windows)]
        theme::card(&p).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(theme::strong("No terminal", 15.0));
            ui.label(theme::muted(&p, "Abra um terminal novo e use o comando rustdock. Os comandos são os do Docker: rustdock ps, rustdock run, rustdock compose up."));
        });
        #[cfg(windows)]
        if !self.connection.wsl {
            theme::card(&p).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(theme::strong("Programas do Docker", 15.0));
                ui.label(theme::muted(&p, "O docker, o docker compose e outros programas podem usar este motor. Ponha este endereço na variável DOCKER_HOST:"));
                ui.horizontal(|ui| {
                    ui.add(egui::Label::new(RichText::new(docker::ADDRESS).monospace()).selectable(true));
                    if theme::icon(ui, &p, ph::COPY, "Copiar").clicked() {
                        ui.ctx().copy_text(docker::ADDRESS.into());
                        self.say("Endereço copiado", false);
                    }
                });
                if theme::check(ui, &p, &mut self.at_login, "Ligar o motor junto com o Windows").on_hover_text("Religa os contêineres com reinício automático, sem abrir a janela").changed() {
                    if let Err(e) = install::start_with_windows(self.at_login) {
                        self.at_login = !self.at_login;
                        self.say(e, true);
                    }
                }
            });
        }
        theme::card(&p).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(theme::strong("Atualizações", 15.0));
                    ui.label(theme::muted(&p, match &self.updated {
                        Some(version) => format!("A versão {version} está pronta e abre da próxima vez."),
                        None => "O aplicativo procura versões novas e se atualiza sozinho.".into(),
                    }));
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if self.updated.is_some() {
                        if theme::primary(ui, ph::ARROW_CLOCKWISE, "Reiniciar").clicked() {
                            self.restart(ctx);
                        }
                    } else if theme::secondary(ui, &p, ph::ARROW_CLOCKWISE, if self.updating { "Procurando" } else { "Procurar agora" }).clicked() {
                        self.look_for_update(ctx, true);
                    }
                });
            });
        });
        ui.label(theme::note(&p, format!("Open RustDock {}  ·  Open World", env!("CARGO_PKG_VERSION"))));
    }

    /// O que aparece no lugar da lista enquanto não há motor.
    pub fn engine_state(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let p = self.palette;
        ui.add_space((ui.available_height() * 0.28).max(20.0));
        ui.vertical_centered(|ui| match &self.status {
            Status::Failed(Problem::NoWsl) => {
                ui.label(RichText::new(ph::WINDOWS_LOGO).size(40.0).color(p.primary_ink));
                ui.label(theme::strong("Falta uma peça do Windows", 18.0));
                ui.label(theme::muted(&p, "Contêineres precisam do WSL 2, que é gratuito e da Microsoft. O Windows vai pedir sua permissão e reiniciar."));
                ui.add_space(8.0);
                #[cfg(windows)]
                if theme::primary(ui, ph::DOWNLOAD_SIMPLE, "Instalar o WSL 2").clicked() {
                    match engine::install_wsl() {
                        Ok(()) => self.say("Quando terminar, reinicie o computador e abra o RustDock de novo", false),
                        Err(e) => self.say(e, true),
                    }
                }
                if theme::secondary(ui, &p, "", "Já instalei").clicked() {
                    self.connect(ctx);
                }
            }
            Status::Failed(Problem::Other(e)) => {
                ui.label(RichText::new(ph::WARNING_CIRCLE).size(40.0).color(p.danger_ink));
                ui.label(theme::strong("O motor não ligou", 18.0));
                ui.label(theme::muted(&p, e));
                ui.add_space(8.0);
                if theme::primary(ui, ph::ARROW_CLOCKWISE, "Tentar de novo").clicked() {
                    self.connect(ctx);
                }
            }
            _ => {
                ui.add(egui::Spinner::new().size(34.0).color(p.primary));
                ui.add_space(6.0);
                ui.label(theme::strong("Ligando o motor", 18.0));
                ui.label(theme::muted(&p, "Na primeira vez leva alguns segundos."));
            }
        });
    }
}
