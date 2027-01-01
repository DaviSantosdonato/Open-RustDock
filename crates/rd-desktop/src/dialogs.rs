//! As janelinhas e os avisos no canto.

use super::*;

/// Imagens prontas para quem está começando: imagem, porta, para que serve.
pub const STARTERS: [(&str, &str, &str, &str); 3] = [
    ("nginx:alpine", "8080:80", "Site", "Servidor web nginx"),
    ("postgres:17-alpine", "5432:5432", "Banco de dados", "PostgreSQL"),
    ("redis:alpine", "6379:6379", "Memória rápida", "Redis"),
];

#[derive(Clone, Default)]
pub struct NewContainer {
    pub image: String,
    pub name: String,
    pub host_port: String,
    pub port: String,
    pub env: String,
    pub folder: String,
    pub target: String,
    pub network: String,
    pub command: String,
    pub always_on: bool,
}

/// Para onde vai uma imagem enviada.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Mine,
    DockerHub,
}

pub enum Dialog {
    New(Box<NewContainer>),
    Name { title: &'static str, label: &'static str, hint: &'static str, action: &'static str, value: String },
    Login { user: String, password: String },
    Send { image: String, images: Vec<String>, target: Target, name: String },
    /// Alguém do time: uma pessoa nova, ou só a chave dela de novo.
    Person { name: String, role: &'static str, team: String, folder: String, renew: bool },
    /// A equipe de alguém; vazia tira a pessoa da que ela está.
    Group { name: String, team: String },
    /// A senha de alguém no Hub: primeiro a pergunta, depois a resposta.
    HubPassword { name: String, had: bool, given: Value },
    /// As falhas de uma imagem; sem nada em `found`, ainda está procurando.
    Flaws { image: String, found: Option<Result<Value, String>> },
    Confirm { title: String, text: String, yes: &'static str, payloads: Vec<Value> },
}

impl Dialog {
    pub fn login() -> Dialog {
        Dialog::Login { user: String::new(), password: String::new() }
    }
}

/// O nome que a imagem ganha lá: o mesmo, sem o registro de onde veio.
pub fn suggested(image: &str, target: Target, account: &str) -> String {
    let (first, rest) = image.split_once('/').unwrap_or(("", image));
    let name = if first.contains(['.', ':']) || first == "localhost" { rest } else { image };
    match target {
        Target::Mine => name.into(),
        Target::DockerHub => format!("{}/{}", account.to_ascii_lowercase(), name.rsplit('/').next().unwrap_or(name)),
    }
}

/// O meio da janela de falhas. Devolve o que o botão faz, se houver.
fn flaws(ui: &mut egui::Ui, p: &Palette, found: Option<&Result<Value, String>>) -> &'static str {
    /// Mais do que isto ninguém lê em uma janela.
    const MOST: usize = 300;
    let found = match found {
        None => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(theme::muted(p, "Procurando…"));
            });
            return "";
        }
        Some(Err(e)) => {
            ui.add(egui::Label::new(theme::muted(p, e.as_str())).wrap());
            return "";
        }
        Some(Ok(found)) => found,
    };
    if let Some(distro) = found["missing"].as_str() {
        let about = format!("Falta a lista pública de falhas do {distro}, do projeto OSV. São uns {} MB, e a busca acontece neste computador: o que há nas suas imagens não sai daqui.", found["megabytes"]);
        ui.add(egui::Label::new(theme::muted(p, about)).wrap());
        return "Baixar e procurar";
    }
    let report = &found["report"];
    let release = text(report, "release").trim_start_matches('v');
    ui.label(theme::muted(p, format!("{} {release}   ·   {} pacotes   ·   lista de {}", text(found, "name"), report["packages"], when::ago(when::seconds(text(report, "date"))))));
    // As que a distribuição não considera problema só aparecem no terminal.
    let all: Vec<&Value> = report["flaws"].as_array().into_iter().flatten().filter(|f| f["level"] != "minimal").collect();
    if all.is_empty() {
        ui.horizontal(|ui| {
            ui.label(RichText::new(ph::SEAL_CHECK).size(20.0).color(p.success));
            ui.label(theme::strong("Nenhuma falha conhecida nos pacotes", 14.0));
        });
    } else {
        ui.label(theme::strong(text(found, "summary"), 14.0));
        egui::ScrollArea::vertical().max_height(360.0).auto_shrink([false, true]).show(ui, |ui| {
            for f in all.iter().take(MOST) {
                let (name, fill, ink) = match text(f, "level") {
                    "critical" => ("Crítica", p.danger_subtle, p.danger_ink),
                    "high" => ("Alta", p.danger_subtle, p.danger_ink),
                    "medium" => ("Média", p.active, p.text),
                    "low" => ("Baixa", p.active, p.text2),
                    _ => ("Sem nota", p.active, p.text2),
                };
                ui.horizontal(|ui| {
                    theme::badge(ui, name, fill, ink);
                    ui.label(theme::strong(text(f, "id"), 13.0));
                    ui.add(egui::Label::new(theme::muted(p, format!("{} {}", text(f, "package"), text(f, "version")))).truncate());
                });
                let about = match text(f, "fixed") {
                    "" => "Ainda sem conserto".to_string(),
                    fixed => format!("Consertada na {fixed}"),
                };
                let about = if text(f, "about").is_empty() { about } else { format!("{about}. {}", text(f, "about")) };
                ui.add(egui::Label::new(theme::note(p, about)).wrap());
                ui.add_space(4.0);
            }
            if all.len() > MOST {
                ui.label(theme::muted(p, format!("E mais {}. Veja todas com rustdock flaws check.", all.len() - MOST)));
            }
        });
        ui.add(egui::Label::new(theme::note(p, "Para consertar, baixe a imagem de novo ou refaça a sua em cima de uma base mais nova.")).wrap());
    }
    if found["old"].is_number() { "Atualizar a lista" } else { "" }
}

impl NewContainer {
    /// Para esta imagem, já com a porta das que a gente conhece.
    pub fn of(image: &str) -> NewContainer {
        let family = image.split(':').next();
        let known = STARTERS.iter().find(|s| s.0.split(':').next() == family).and_then(|s| s.1.split_once(':'));
        let (host_port, port) = known.map_or(Default::default(), |(h, p)| (h.to_string(), p.to_string()));
        NewContainer { image: image.into(), host_port, port, ..Default::default() }
    }

    pub fn payload(&self, windows: bool) -> Result<Value, String> {
        if self.image.trim().is_empty() {
            return Err("Diga qual imagem usar".into());
        }
        let (host, port) = (self.host_port.trim(), self.port.trim());
        let mut ports = Vec::new();
        match (host.is_empty(), port.is_empty()) {
            (true, true) => {}
            (false, false) => {
                for n in [host, port] {
                    if n.parse::<u16>().ok().filter(|n| *n > 0).is_none() {
                        return Err(format!("{n} não é uma porta. Use um número de 1 a 65535"));
                    }
                }
                ports.push(format!("127.0.0.1:{host}:{port}"));
            }
            _ => return Err("Preencha as duas portas ou nenhuma".into()),
        }
        let (folder, target) = (self.folder.trim(), self.target.trim());
        let volumes: Vec<String> = match (folder.is_empty(), target.is_empty()) {
            (true, true) => Vec::new(),
            (false, false) => {
                let folder = if windows { backend::linux_path(folder) } else { folder.to_string() };
                vec![format!("{folder}:{target}")]
            }
            _ => return Err("Preencha a pasta do computador e a do contêiner, ou nenhuma".into()),
        };
        let env: Vec<&str> = self.env.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        if let Some(bad) = env.iter().find(|l| !l.contains('=')) {
            return Err(format!("Escreva a variável assim: NOME=valor (está {bad})"));
        }
        Ok(json!({
            "action": "run", "image": self.image.trim(), "name": self.name.trim(), "ports": ports, "env": env,
            "volumes": volumes, "network": self.network, "always_on": self.always_on, "command": self.command,
        }))
    }
}

impl App {
    pub fn dialogs(&mut self, ctx: &egui::Context) {
        let p = self.palette;
        let Some(mut dialog) = self.dialog.take() else { return };
        let focus = std::mem::take(&mut self.focus);
        let (mut close, mut go) = (false, false);
        let networks: Vec<String> =
            self.list("networks").iter().filter(|n| text(n, "name") != "bridge").map(|n| text(n, "name").to_string()).collect();
        let (account, own_on) = (text(&self.data, "account").to_string(), self.own_hub().is_some());
        let frame = Frame::window(&ctx.style()).inner_margin(20);
        // Cada tipo de janela com o seu tamanho.
        let modal = egui::Modal::new(egui::Id::new(("dialog", std::mem::discriminant(&dialog)))).frame(frame).show(ctx, |ui| {
            ui.set_width(if matches!(dialog, Dialog::Flaws { .. }) { 620.0 } else { 440.0 });
            ui.spacing_mut().item_spacing.y = 10.0;
            let confirm = match &mut dialog {
                Dialog::Confirm { title, text, yes, .. } => {
                    ui.label(theme::strong(title.as_str(), 18.0));
                    ui.label(theme::muted(&p, text.as_str()));
                    *yes
                }
                Dialog::Name { title, label, hint, action, value } => {
                    ui.label(theme::strong(*title, 18.0));
                    let field = theme::field(ui, &p, label, value, hint);
                    if focus {
                        field.request_focus();
                    }
                    match *action {
                        "pull" => "Baixar",
                        "compose_up" => "Subir",
                        "kube_apply" => "Aplicar",
                        _ => "Criar",
                    }
                }
                Dialog::Login { user, password } => {
                    ui.label(theme::strong("Entrar no Docker Hub", 18.0));
                    let field = theme::field(ui, &p, "Usuário", user, "o nome da conta, não o e-mail");
                    if focus {
                        field.request_focus();
                    }
                    theme::secret(ui, &p, "Senha ou chave de acesso", password);
                    ui.add(egui::Label::new(theme::note(&p, "Fica guardada só neste computador. Se a conta usa verificação em duas etapas, crie uma chave de acesso no site do Docker Hub.")).wrap());
                    "Entrar"
                }
                Dialog::Send { image, images, target, name } => {
                    ui.label(theme::strong("Enviar imagem", 18.0));
                    let before = (image.clone(), *target);
                    ui.label(theme::muted(&p, "Imagem"));
                    egui::ComboBox::from_id_salt("imagem").width(440.0).selected_text(image.as_str()).show_ui(ui, |ui| {
                        for one in images.iter() {
                            ui.selectable_value(image, one.clone(), one);
                        }
                    });
                    ui.label(theme::muted(&p, "Para onde"));
                    ui.radio_value(target, Target::Mine, "Meu Hub, neste computador");
                    ui.radio_value(target, Target::DockerHub, "Docker Hub, na internet");
                    if before != (image.clone(), *target) {
                        *name = suggested(image, *target, &account);
                    }
                    let field = theme::field(ui, &p, "Nome e versão", name, "loja:1.0");
                    if focus {
                        field.request_focus();
                    }
                    let warning = match target {
                        Target::DockerHub if account.is_empty() => "Entre primeiro na sua conta do Docker Hub, em Hub, Minha conta.",
                        Target::DockerHub => "Se o repositório for público, qualquer pessoa pode baixar esta imagem.",
                        Target::Mine if !own_on => "O seu Hub está desligado. Ele liga junto com o envio.",
                        Target::Mine => "",
                    };
                    if !warning.is_empty() {
                        ui.add(egui::Label::new(theme::note(&p, warning)).wrap());
                    }
                    "Enviar"
                }
                Dialog::Group { name, team } => {
                    ui.label(theme::strong(format!("Equipe de {name}"), 18.0));
                    let field = theme::field(ui, &p, "Equipe", team, "loja");
                    if focus {
                        field.request_focus();
                    }
                    ui.add(egui::Label::new(theme::note(&p, "A pessoa só vê o que é da equipe dela. Vazio, só o que não é de nenhuma. O que ela já criou continua onde está.")).wrap());
                    "Salvar"
                }
                Dialog::Flaws { image, found } => {
                    ui.label(theme::strong(format!("Falhas em {image}"), 18.0));
                    flaws(ui, &p, found.as_ref())
                }
                Dialog::HubPassword { name, had, given } => {
                    ui.label(theme::strong(format!("Senha de {name} no Hub"), 18.0));
                    if given.is_null() {
                        let about = if *had { "Sai uma senha nova, e a atual para de valer na hora." } else { "Com ela, a pessoa baixa as imagens da equipe e, se for operador, também envia." };
                        ui.add(egui::Label::new(theme::muted(&p, about)).wrap());
                        if *had { "Trocar" } else { "Dar senha" }
                    } else {
                        ui.add(egui::Label::new(theme::muted(&p, "Ela só aparece agora. Entregue só para a pessoa.")).wrap());
                        let enter = format!("rustdock login {} -u {name} --confere {}", text(given, "address"), text(given, "print"));
                        for (label, value) in [("Senha", text(given, "password")), ("Para entrar, em outro computador", enter.as_str())] {
                            ui.horizontal(|ui| {
                                ui.label(theme::muted(&p, label));
                                if theme::mini(ui, &p, ph::COPY, &format!("Copiar: {label}")).clicked() {
                                    ui.ctx().copy_text(value.into());
                                }
                            });
                            theme::well(&p).show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.add(egui::Label::new(RichText::new(value).monospace()).wrap());
                            });
                        }
                        "Copiar a senha e fechar"
                    }
                }
                Dialog::Person { name, role, team, folder, renew } => {
                    if *renew {
                        ui.label(theme::strong(format!("Trocar a chave de {name}"), 18.0));
                        ui.label(theme::muted(&p, "A chave antiga para de valer na hora."));
                    } else {
                        ui.label(theme::strong("Nova pessoa", 18.0));
                        let field = theme::field(ui, &p, "Nome", name, "ana");
                        if focus {
                            field.request_focus();
                        }
                        ui.label(theme::muted(&p, "Papel"));
                        for (id, label, about) in crate::team::ROLES {
                            ui.scope(|ui| {
                                ui.spacing_mut().item_spacing.y = 0.0;
                                ui.radio_value(role, id, label);
                                ui.horizontal_top(|ui| {
                                    ui.add_space(18.0);
                                    ui.add(egui::Label::new(theme::note(&p, about)).wrap());
                                });
                            });
                        }
                        // O administrador vê todas.
                        if *role != "administrador" {
                            theme::field(ui, &p, "Equipe, se houver: só vê o que é dela", team, "loja");
                        }
                    }
                    theme::field(ui, &p, "Onde guardar a pasta com a chave", folder, "");
                    #[cfg(windows)]
                    if theme::secondary(ui, &p, ph::FOLDER_OPEN, "Escolher pasta").clicked() {
                        let (tx, ctx) = (self.tx.clone(), ui.ctx().clone());
                        std::thread::spawn(move || {
                            if let Some(folder) = rfd::FileDialog::new().set_title("Escolha onde guardar a chave").pick_folder() {
                                let _ = tx.send(Message::Folder(folder));
                                ctx.request_repaint();
                            }
                        });
                    }
                    ui.add(egui::Label::new(theme::note(&p, "A chave vale como uma senha por um ano. Entregue só para a pessoa.")).wrap());
                    if *renew { "Trocar a chave" } else { "Criar" }
                }
                Dialog::New(n) => {
                    ui.label(theme::strong("Novo contêiner", 18.0));
                    let field = theme::field(ui, &p, "Imagem", &mut n.image, "nginx:alpine");
                    if focus {
                        field.request_focus();
                    }
                    theme::field(ui, &p, "Nome (opcional)", &mut n.name, "meu-site");
                    ui.columns(2, |cols| {
                        theme::field(&mut cols[0], &p, "Porta no computador", &mut n.host_port, "8080");
                        theme::field(&mut cols[1], &p, "Porta no contêiner", &mut n.port, "80");
                    });
                    let needs = !n.env.is_empty();
                    egui::CollapsingHeader::new("Mais opções").default_open(needs).show_unindented(ui, |ui| {
                        ui.label(theme::muted(&p, "Variáveis, uma por linha"));
                        ui.add(
                            egui::TextEdit::multiline(&mut n.env)
                                .hint_text(RichText::new("NOME=valor").color(p.text3))
                                .margin(Margin::symmetric(10, 7))
                                .desired_rows(2)
                                .desired_width(f32::INFINITY),
                        );
                        ui.columns(2, |cols| {
                            theme::field(&mut cols[0], &p, "Pasta ou volume", &mut n.folder, if cfg!(windows) { r"C:\meu-site" } else { "/home/eu/site" });
                            theme::field(&mut cols[1], &p, "Pasta no contêiner", &mut n.target, "/usr/share/nginx/html");
                        });
                        theme::field(ui, &p, "Comando (opcional)", &mut n.command, "o padrão da imagem");
                        ui.horizontal(|ui| {
                            ui.label(theme::muted(&p, "Rede"));
                            egui::ComboBox::from_id_salt("rede")
                                .selected_text(if n.network.is_empty() { "padrão" } else { n.network.as_str() })
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(&mut n.network, String::new(), "padrão");
                                    for name in &networks {
                                        ui.selectable_value(&mut n.network, name.clone(), name);
                                    }
                                });
                        });
                        theme::check(ui, &p, &mut n.always_on, "Religar sozinho se ele cair");
                    });
                    "Criar"
                }
            };
            ui.add_space(6.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                go = match dialog {
                    Dialog::Confirm { .. } => theme::danger(ui, &p, ph::TRASH, confirm).clicked(),
                    // Enter confirma, menos dentro do campo de várias linhas.
                    _ => {
                        let typing = ui.memory(|m| m.focused().is_some());
                        let enter = ui.input(|i| i.key_pressed(egui::Key::Enter) && !i.modifiers.any());
                        !confirm.is_empty() && (theme::primary(ui, "", confirm).clicked() || (enter && !typing))
                    }
                };
                // Com a senha já feita, não há o que cancelar.
                let made = matches!(dialog, Dialog::HubPassword { ref given, .. } if !given.is_null()) || matches!(dialog, Dialog::Flaws { .. });
                close = theme::secondary(ui, &p, "", if made { "Fechar" } else { "Cancelar" }).clicked();
            });
        });
        if go {
            match self.submit(ctx, &dialog) {
                Ok(()) => return,
                Err(e) => self.say(e, true),
            }
        }
        // Clicar fora não joga no lixo o que a pessoa digitou.
        let leave = match dialog {
            Dialog::Confirm { .. } | Dialog::Flaws { .. } => modal.should_close(),
            _ => ctx.input(|i| i.key_pressed(egui::Key::Escape)),
        };
        if !close && !leave {
            self.dialog = Some(dialog);
        }
    }

    /// Abre a janela e procura. `update` baixa antes a lista mais nova.
    pub fn find_flaws(&mut self, ctx: &egui::Context, image: &str, update: bool) {
        self.open(Dialog::Flaws { image: image.into(), found: None });
        let about = image.to_string();
        self.ask(ctx, json!({"action": "flaws", "image": image, "update": update}), move |r| Message::Flaws(about, r));
    }

    fn submit(&mut self, ctx: &egui::Context, dialog: &Dialog) -> Result<(), String> {
        match dialog {
            Dialog::New(n) => {
                let payload = n.payload(cfg!(windows))?;
                self.go(Page::Containers);
                self.act(ctx, "", &format!("Criando {}", n.image.trim()), payload);
            }
            Dialog::Name { action, value, .. } => {
                let value = value.trim();
                if value.is_empty() {
                    return Err("Preencha o campo".into());
                }
                let (field, doing) = match *action {
                    "pull" => ("image", format!("Baixando {value}")),
                    "compose_up" => ("file", "Lendo o projeto".to_string()),
                    "kube_apply" => ("file", "Aplicando o arquivo".to_string()),
                    _ => ("name", format!("Criando {value}")),
                };
                self.act(ctx, value, &doing, json!({"action": action, field: value}));
            }
            Dialog::Login { user, password } => {
                if user.trim().is_empty() || password.is_empty() {
                    return Err("Preencha o usuário e a senha".into());
                }
                self.act(ctx, "conta", "Entrando", json!({"action": "login", "server": "docker.io", "user": user.trim(), "password": password}));
            }
            Dialog::Send { image, target, name, .. } => {
                let name = name.trim();
                if image.is_empty() {
                    return Err("Baixe ou construa uma imagem primeiro".into());
                }
                if name.starts_with('/') || !name.rsplit('/').next().unwrap_or("").contains(':') {
                    return Err("Diga o nome e a versão, como loja:1.0".into());
                }
                let payload = match target {
                    Target::Mine => json!({"action": "hub_keep", "image": image, "name": name}),
                    Target::DockerHub if text(&self.data, "account").is_empty() => return Err("Entre primeiro na sua conta do Docker Hub".into()),
                    Target::DockerHub => json!({"action": "hub_send", "image": image, "to": name}),
                };
                self.act(ctx, image, &format!("Enviando {name}"), payload);
            }
            Dialog::HubPassword { name, given, .. } if given.is_null() => {
                self.ask(ctx, json!({"action": "team_password", "name": name}), Message::Password);
            }
            Dialog::Flaws { image, .. } => self.find_flaws(ctx, image, true),
            Dialog::HubPassword { given, .. } => {
                ctx.copy_text(text(given, "password").into());
                self.say("Senha copiada", false);
            }
            Dialog::Group { name, team } => {
                self.act(ctx, name, "Mudando a equipe", json!({"action": "team_group", "name": name, "team": team.trim()}));
            }
            Dialog::Person { name, role, team, folder, renew } => {
                let (name, folder) = (name.trim(), folder.trim());
                let team = if *role == "administrador" { "" } else { team.trim() };
                if name.is_empty() || folder.is_empty() {
                    return Err("Preencha o nome e a pasta".into());
                }
                let folder = if cfg!(windows) { backend::linux_path(folder) } else { folder.to_string() };
                let payload = match renew {
                    true => json!({"action": "team_renew", "name": name, "folder": folder}),
                    false => json!({"action": "team_add", "name": name, "role": role, "team": team, "folder": folder}),
                };
                self.act(ctx, name, "Fazendo a chave", payload);
            }
            Dialog::Confirm { payloads, .. } => {
                self.selected.clear();
                for payload in payloads {
                    let target = ["id", "image", "name", "project"].iter().find_map(|k| payload[k].as_str()).unwrap_or(if payload["action"] == "kube_reset" { "kube" } else { "" }).to_string();
                    let doing = if payload["action"] == "team_role" { "Mudando o papel" } else { "Removendo" };
                    self.act(ctx, &target, doing, payload.clone());
                }
            }
        }
        Ok(())
    }

    /// Downloads em andamento e o último aviso, sempre no mesmo lugar.
    pub fn notices(&mut self, ctx: &egui::Context) {
        let p = self.palette;
        if let Some((message, error, since)) = &self.toast {
            // Erro fica até a pessoa fechar.
            if !error {
                // Texto maior, mais tempo para ler.
                let stay = Duration::from_millis(3000 + 60 * message.chars().count() as u64);
                match stay.checked_sub(since.elapsed()) {
                    Some(left) => ctx.request_repaint_after(left),
                    None => self.toast = None,
                }
            }
        }
        let jobs: Vec<_> = self.jobs.iter().filter(|j| j.told || j.target.is_empty()).collect();
        if jobs.is_empty() && self.toast.is_none() {
            return;
        }
        let mut dismiss = false;
        egui::Area::new("avisos".into())
            .order(egui::Order::Tooltip)
            .anchor(egui::Align2::RIGHT_BOTTOM, Vec2::new(-20.0, -44.0))
            .show(ctx, |ui| {
                ui.set_width(340.0);
                for job in jobs {
                    Frame::popup(ui.style()).fill(p.surface).inner_margin(14).show(ui, |ui| {
                        ui.set_width(310.0);
                        ui.horizontal(|ui| {
                            ui.add(egui::Spinner::new().size(16.0).color(p.primary));
                            ui.label(&job.text);
                        });
                        if let Some(done) = job.progress {
                            theme::progress(ui, &p, done);
                        }
                    });
                }
                if let Some((message, error, _)) = &self.toast {
                    Frame::popup(ui.style()).fill(p.surface).inner_margin(14).show(ui, |ui| {
                        ui.set_width(310.0);
                        ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                            dismiss = theme::icon(ui, &p, ph::X, "Fechar").clicked();
                            ui.with_layout(Layout::left_to_right(Align::Min), |ui| {
                                ui.add_space(2.0);
                                let (icon, color) = if *error { (ph::WARNING_CIRCLE, p.danger_ink) } else { (ph::CHECK_CIRCLE, p.success) };
                                ui.vertical(|ui| {
                                    ui.add_space(6.0);
                                    ui.horizontal_top(|ui| {
                                        ui.label(RichText::new(icon).size(18.0).color(color));
                                        ui.add(egui::Label::new(message.as_str()).wrap());
                                    });
                                });
                            });
                        });
                    });
                }
            });
        if dismiss {
            self.toast = None;
        }
    }
}
