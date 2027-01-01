//! A página Time: quem pode usar este motor, e o que cada um fez.

use super::*;
use theme::Column;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    People,
    Past,
}

#[derive(Default)]
pub struct Model {
    pub tab: Tab,
    denied: bool,
    /// O histórico e o tamanho que ele tinha quando veio.
    past: Option<Result<Vec<Value>, String>>,
    mark: Value,
    asking: bool,
}

/// Os papéis: como o motor chama, como a pessoa lê e o que cada um faz.
pub const ROLES: [(&str, &str, &str); 3] = [
    ("leitor", "Leitor", "Vê tudo, sem as senhas, e não muda nada."),
    ("operador", "Operador", "Cria e cuida de contêineres, sem alcançar as pastas e os programas do computador."),
    ("administrador", "Administrador", "Faz tudo. É como entregar o computador inteiro."),
];

const PEOPLE: [Column; 6] = [
    Column("Nome", 130.0, 2.0, 9),
    Column("Papel", 130.0, 0.6, 9),
    Column("Equipe", 100.0, 0.6, 6),
    Column("Chave até", 92.0, 0.4, 4),
    Column("Visto", 84.0, 0.4, 5),
    Column("Ações", 132.0, 0.0, 9),
];

const PAST: [Column; 5] = [
    Column("Quando", 84.0, 0.0, 9),
    Column("Quem", 120.0, 0.8, 8),
    Column("O que fez", 170.0, 1.0, 9),
    Column("Em quê", 130.0, 1.4, 6),
    Column("Resultado", 90.0, 0.0, 9),
];

fn shown_role(role: &str) -> &str {
    ROLES.iter().find(|r| r.0 == role).map_or(role, |r| r.1)
}

/// `2026-12-31` como a gente escreve.
fn day(text: &str) -> String {
    match text.split('-').collect::<Vec<_>>()[..] {
        [year, month, day] => format!("{day}/{month}/{year}"),
        _ => "–".into(),
    }
}

/// Onde a chave vai, se a pessoa não escolher outro lugar.
pub fn first_folder() -> String {
    let home = std::path::PathBuf::from(std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).unwrap_or_default());
    Some(home.join("Downloads")).filter(|f| f.is_dir()).unwrap_or(home).display().to_string()
}

impl App {
    pub fn heard_team(&mut self, result: Result<Value, String>) {
        self.team.asking = false;
        self.team.past = Some(result.map(|v| v.as_array().cloned().unwrap_or_default()));
    }

    /// A senha que o motor acabou de fazer. Só aparece nesta janela.
    pub fn heard_password(&mut self, result: Result<Value, String>) {
        match result {
            Ok(given) => self.open(Dialog::HubPassword { name: text(&given, "name").into(), had: true, given }),
            Err(e) => self.say(e, true),
        }
    }

    fn new_person(&mut self) {
        self.open(Dialog::Person { name: String::new(), role: "operador", team: String::new(), folder: first_folder(), renew: false });
    }

    pub fn team_page(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let p = self.palette;
        let team = self.data["team"].clone();
        let people = team["users"].as_array().cloned().unwrap_or_default();
        self.title(ui, "Time", |app, ui| {
            if app.team.tab == Tab::People && !people.is_empty() && theme::primary(ui, ph::USER_PLUS, "Nova pessoa").clicked() {
                app.new_person();
            }
        });
        theme::tabs(ui, &p, &[(Tab::People, "Pessoas"), (Tab::Past, "Histórico")], &mut self.team.tab);
        ui.add_space(10.0);
        match self.team.tab {
            Tab::People => self.people(ui, ctx, &team, &people),
            Tab::Past => self.past(ui, ctx, &team),
        }
    }

    fn people(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, team: &Value, people: &[Value]) {
        let p = self.palette;
        if people.is_empty() {
            self.nothing_yet(ui, ph::USERS_THREE, "Deixe outras pessoas ou programas usarem este motor, cada um com a sua chave e só com o que pode fazer.");
            ui.add_space(8.0);
            ui.vertical_centered(|ui| {
                if theme::primary(ui, ph::USER_PLUS, "Nova pessoa").clicked() {
                    self.new_person();
                }
            });
            return;
        }
        self.door(ui, ctx, team);
        ui.add_space(6.0);
        theme::search(ui, &p, &mut self.search, "Buscar", 260.0);
        ui.add_space(4.0);
        let shown: Vec<_> = people.iter().filter(|u| self.matches(&[text(u, "name"), text(u, "role"), text(u, "team")])).collect();
        if shown.is_empty() {
            return self.nothing_found(ui);
        }
        theme::Table::show(ui, &p, &PEOPLE, |ui, table| {
            for user in shown {
                let (name, role, blocked) = (text(user, "name"), text(user, "role"), user["blocked"] == true);
                table.row(ui, &p, name, false, |ui, column| match column {
                    0 => {
                        ui.add(egui::Label::new(theme::strong(name, 14.0)).truncate());
                        if user["company"] == true {
                            theme::badge(ui, "Empresa", p.primary_subtle, p.primary_ink);
                        }
                        if blocked {
                            theme::badge(ui, "Bloqueado", p.danger_subtle, p.danger_ink);
                        }
                    }
                    1 => theme::cell(ui, &p, shown_role(role)),
                    2 => theme::cell(ui, &p, match text(user, "team") {
                        _ if role == "administrador" => "Todas",
                        "" => "–",
                        team => team,
                    }),
                    3 => theme::cell(ui, &p, day(text(user, "until"))),
                    4 => theme::cell(ui, &p, when::ago(when::seconds(text(user, "seen")))),
                    _ => self.person_actions(ui, ctx, user),
                });
            }
        });
    }

    fn person_actions(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, user: &Value) {
        let p = self.palette;
        let (name, role, blocked) = (text(user, "name"), text(user, "role"), user["blocked"] == true);
        if self.busy(name) {
            ui.add(egui::Spinner::new().size(18.0).color(p.primary));
            return;
        }
        if theme::solid(ui, &p, ph::TRASH, "Remover", p.danger_ink).clicked() {
            self.open(Dialog::Confirm {
                title: format!("Remover {name}?"),
                text: "A chave para de valer na hora. O que a pessoa criou continua.".into(),
                yes: "Remover",
                payloads: vec![json!({"action": "team_remove", "name": name})],
            });
        }
        let (icon, about) = if blocked { (ph::LOCK_OPEN, "Desbloquear") } else { (ph::PROHIBIT, "Bloquear") };
        if theme::icon(ui, &p, icon, about).clicked() {
            self.act(ctx, name, about, json!({"action": "team_block", "name": name, "blocked": !blocked}));
        }
        // O papel, a equipe e a chave de quem entra pela empresa vêm de lá.
        let (company, hub) = (user["company"] == true, self.data["hub"]["net"] == true && self.data["hub"]["state"] == "on");
        if company && !hub {
            return;
        }
        let more = theme::icon(ui, &p, ph::DOTS_THREE_VERTICAL, "Mais");
        egui::Popup::menu(&more).show(|ui| {
            ui.set_min_width(220.0);
            if hub && menu_item(ui, ph::PASSWORD, if user["hub"] == true { "Trocar a senha do Hub" } else { "Dar senha do Hub" }) {
                self.open(Dialog::HubPassword { name: name.into(), had: user["hub"] == true, given: Value::Null });
            }
            if company {
                return;
            }
            for (id, label, about) in ROLES.iter().filter(|r| r.0 != role) {
                let button = egui::Button::new(format!("{}   Mudar para {}", ph::USER_SWITCH, label.to_lowercase())).frame_when_inactive(false).min_size(Vec2::new(220.0, 32.0));
                if ui.add(button).on_hover_text(*about).clicked() {
                    let change = json!({"action": "team_role", "name": name, "role": id});
                    if *id == "administrador" {
                        self.open(Dialog::Confirm { title: format!("Tornar {name} administrador?"), text: (*about).into(), yes: "Tornar administrador", payloads: vec![change] });
                    } else {
                        self.act(ctx, name, "Mudando o papel", change);
                    }
                }
            }
            if role != "administrador" && menu_item(ui, ph::USERS, "Mudar a equipe") {
                self.open(Dialog::Group { name: name.into(), team: text(user, "team").into() });
            }
            if menu_item(ui, ph::KEY, "Trocar a chave") {
                self.open(Dialog::Person { name: name.into(), role: "", team: String::new(), folder: first_folder(), renew: true });
            }
        });
    }

    /// A porta por onde o time entra.
    fn door(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, team: &Value) {
        let p = self.palette;
        let (state, open, port) = (text(team, "state"), team["open"] == true, team["port"].as_u64().unwrap_or(0));
        let on = state == "on";
        theme::card(&p).show(ui, |ui| {
            ui.horizontal(|ui| {
                let label = match state {
                    "on" => "Entrada ligada",
                    "starting" => "Ligando",
                    "waiting" => "O motor não está atendendo",
                    "error" => "Não deu para ligar",
                    _ => "Entrada desligada",
                };
                theme::dot(ui, if on { p.success } else { p.text3 }, on, label);
                ui.add_space(2.0);
                ui.label(theme::strong(label, 14.0));
                let about = match (state, open) {
                    ("on", false) => format!("localhost:{port}   ·   só neste computador"),
                    // No Windows, quem traz os outros computadores é o aplicativo.
                    ("on", true) if cfg!(windows) && team["bridge"] != true => format!("porta {port}   ·   no Windows, só com o motor do próprio aplicativo"),
                    ("on", true) if cfg!(windows) => format!("{}   ·   de outros computadores, com o aplicativo aberto", text(team, "address")),
                    ("on", true) => format!("{}   ·   também de outros computadores", text(team, "address")),
                    ("error", _) => text(team, "error").into(),
                    _ => "Ninguém do time usa este motor enquanto ela estiver assim.".into(),
                };
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if self.busy("time") {
                        ui.add(egui::Spinner::new().size(18.0).color(p.primary));
                    } else if on {
                        if theme::secondary(ui, &p, ph::POWER, "Desligar").clicked() {
                            self.act(ctx, "time", "Desligando a entrada", json!({"action": "team_off"}));
                        }
                        let (icon, label) = if open { (ph::HOUSE, "Só aqui") } else { (ph::GLOBE, "Abrir na rede") };
                        if theme::secondary(ui, &p, icon, label).clicked() {
                            self.act(ctx, "time", "Mudando a entrada", json!({"action": "team_on", "open": !open}));
                        }
                    } else if theme::primary(ui, ph::POWER, "Ligar").clicked() {
                        self.act(ctx, "time", "Ligando a entrada", json!({"action": "team_on"}));
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        ui.add(egui::Label::new(theme::muted(&p, about)).truncate());
                    });
                });
            });
        });
    }

    fn past(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, team: &Value) {
        let p = self.palette;
        if !self.team.asking && (self.team.past.is_none() || self.team.mark != team["history"]) {
            self.team.mark = team["history"].clone();
            self.team.asking = true;
            let (connection, tx, ctx) = (self.connection.clone(), self.tx.clone(), ctx.clone());
            std::thread::spawn(move || {
                let _ = tx.send(Message::Team(backend::request(&connection, &json!({"action": "team_history"}), |_| {})));
                ctx.request_repaint();
            });
        }
        let list = match &self.team.past {
            None => {
                ui.add_space(50.0);
                ui.vertical_centered(|ui| ui.add(egui::Spinner::new().size(34.0).color(p.primary)));
                return;
            }
            Some(Err(why)) => {
                ui.label(RichText::new(why).color(p.danger_ink));
                return;
            }
            Some(Ok(list)) => list.clone(),
        };
        if list.is_empty() {
            return self.nothing_yet(ui, ph::CLOCK_COUNTER_CLOCKWISE, "Aqui aparece quem mudou o quê, pelo aplicativo, pelo terminal ou pela rede.");
        }
        ui.horizontal(|ui| {
            theme::search(ui, &p, &mut self.search, "Buscar", 260.0);
            theme::toggle(ui, &p, &mut self.team.denied, "Só o que foi negado");
        });
        ui.add_space(4.0);
        let who = |e: &Value| if text(e, "who").is_empty() { "Este computador".to_string() } else { text(e, "who").to_string() };
        let shown: Vec<_> = list.iter().filter(|e| (!self.team.denied || e["result"] == "negado") && self.matches(&[&who(e), text(e, "what"), text(e, "on")])).collect();
        if shown.is_empty() {
            return self.nothing_found(ui);
        }
        theme::Table::show(ui, &p, &PAST, |ui, table| {
            for (i, e) in shown.into_iter().enumerate() {
                table.row(ui, &p, &format!("{i}"), false, |ui, column| match column {
                    0 => theme::cell(ui, &p, when::ago(when::seconds(text(e, "at")))),
                    1 => {
                        ui.add(egui::Label::new(theme::strong(who(e), 13.0)).truncate()).on_hover_text(text(e, "from"));
                    }
                    2 => theme::cell(ui, &p, text(e, "what")),
                    3 => theme::cell(ui, &p, text(e, "on")),
                    _ => {
                        let (label, fill, ink) = match text(e, "result") {
                            "ok" => ("Feito", p.success_subtle, p.success_ink),
                            "negado" => ("Negado", p.danger_subtle, p.danger_ink),
                            "erro" => ("Erro", p.danger_subtle, p.danger_ink),
                            _ => ("Começou", p.primary_subtle, p.primary_ink),
                        };
                        let pill = ui.scope(|ui| theme::badge(ui, label, fill, ink)).response;
                        if !text(e, "why").is_empty() {
                            pill.on_hover_text(text(e, "why"));
                        }
                    }
                });
            }
        });
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn writes_days_our_way() {
        assert_eq!((super::day("2026-12-31"), super::day("")), ("31/12/2026".into(), "–".into()));
    }
}
