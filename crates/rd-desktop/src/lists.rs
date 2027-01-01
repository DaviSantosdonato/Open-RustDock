//! As páginas de imagens, volumes e redes.

use super::*;
use theme::Column;

/// O que é do cluster se mexe na página dele.
fn of_cluster(v: &Value) -> bool {
    ["openworld.rustdock.kube", "openworld.rustdock.kube.claim"].iter().any(|k| v["labels"][k].is_string())
}

const IMAGES: [Column; 7] = [
    Column("", 18.0, 0.0, 9),
    Column("Nome", 180.0, 2.0, 9),
    Column("Versão", 90.0, 0.8, 8),
    Column("ID", 112.0, 0.0, 2),
    Column("Criada", 84.0, 0.0, 3),
    Column("Tamanho", 76.0, 0.0, 5),
    Column("Ações", 168.0, 0.0, 9),
];
const VOLUMES: [Column; 6] = [
    Column("", 18.0, 0.0, 9),
    Column("Nome", 200.0, 2.0, 9),
    Column("Uso", 150.0, 0.5, 5),
    Column("Criado", 90.0, 0.0, 3),
    Column("Tamanho", 80.0, 0.0, 6),
    Column("Ações", 60.0, 0.0, 9),
];
const NETWORKS: [Column; 6] = [
    Column("", 18.0, 0.0, 9),
    Column("Nome", 180.0, 2.0, 9),
    Column("Tipo", 190.0, 0.5, 5),
    Column("Endereços", 130.0, 0.0, 6),
    Column("Criada", 90.0, 0.0, 3),
    Column("Ações", 60.0, 0.0, 9),
];

impl App {
    /// Quadradinho que marca a linha.
    pub fn tick(&mut self, ui: &mut egui::Ui, key: &str) {
        let (p, mut on) = (self.palette, self.selected.contains(key));
        if theme::check(ui, &p, &mut on, "").changed() {
            if on { self.selected.insert(key.into()) } else { self.selected.remove(key) };
        }
    }

    pub fn short_id(&mut self, ui: &mut egui::Ui, id: &str) {
        let p = self.palette;
        let short: String = id.trim_start_matches("sha256:").chars().take(10).collect();
        ui.label(RichText::new(short).monospace().size(12.0).color(p.text3));
        if theme::mini(ui, &p, ph::COPY, "Copiar ID").clicked() {
            ui.ctx().copy_text(id.into());
            self.say("ID copiado", false);
        }
    }

    /// O que fazer com as linhas marcadas, no canto direito.
    #[allow(clippy::too_many_arguments)]
    pub fn selection(&mut self, ui: &mut egui::Ui, shown: &[&Value], field: &str, one: &str, many: &str, warning: &str, order: impl Fn(&str) -> Value) {
        let p = self.palette;
        let key = |v: &Value| if field.is_empty() { image_name(v) } else { text(v, field).to_string() };
        // O que sumiu da tela não pode ser apagado sem a pessoa ver.
        self.selected.retain(|k| shown.iter().any(|v| key(v) == *k));
        if self.selected.is_empty() {
            return;
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let n = self.selected.len();
            if theme::danger(ui, &p, ph::TRASH, "Remover").clicked() {
                let title = if n == 1 { format!("Remover 1 {one}?") } else { format!("Remover {n} {many}?") };
                let payloads = self.selected.iter().map(|k| order(k)).collect();
                self.open(Dialog::Confirm { title, text: warning.into(), yes: "Remover", payloads });
            }
            ui.add_space(4.0);
            let all = shown.iter().filter(|v| !v["builtin"].as_bool().unwrap_or(false));
            if n < all.clone().count() && theme::link(ui, &p, "Marcar todos", egui::FontId::proportional(13.0), p.primary_ink).clicked() {
                self.selected.extend(all.map(|v| key(v)));
            }
            ui.label(theme::muted(&p, if n == 1 { "1 marcado".into() } else { format!("{n} marcados") }));
        });
    }

    pub fn nothing_found(&self, ui: &mut egui::Ui) {
        ui.add_space(40.0);
        ui.vertical_centered(|ui| ui.label(theme::muted(&self.palette, "Nada encontrado.")));
    }

    pub fn nothing_yet(&self, ui: &mut egui::Ui, icon: &str, about: &str) {
        ui.add_space(60.0);
        ui.vertical_centered(|ui| {
            ui.label(RichText::new(icon).size(40.0).color(self.palette.text3));
            ui.label(theme::muted(&self.palette, about));
        });
    }

    fn trash(&mut self, ui: &mut egui::Ui, name: &str, warning: &str, payload: Value) {
        let p = self.palette;
        if self.busy(name) {
            ui.add(egui::Spinner::new().size(16.0).color(p.primary));
        } else if theme::solid(ui, &p, ph::TRASH, "Remover", p.danger_ink).clicked() {
            self.open(Dialog::Confirm { title: format!("Remover {name}?"), text: warning.into(), yes: "Remover", payloads: vec![payload] });
        }
    }

    pub fn images(&mut self, ui: &mut egui::Ui) {
        const WARNING: &str = "Dá para baixar de novo quando precisar.";
        let p = self.palette;
        let items = self.list("images").to_vec();
        let used: BTreeSet<String> = self.list("containers").iter().map(|c| text(c, "image_id").to_string()).collect();
        let idle = items.iter().any(|v| !used.contains(text(v, "id")));
        self.title(ui, "Imagens", |app, ui| {
            if theme::primary(ui, ph::DOWNLOAD_SIMPLE, "Baixar").clicked() {
                app.open(Dialog::Name { title: "Baixar imagem", label: "Imagem", hint: "ubuntu:24.04", action: "pull", value: String::new() });
            }
            if idle && theme::secondary(ui, &p, ph::BROOM, "Limpar").on_hover_text("Apaga as imagens que nenhum contêiner usa").clicked() {
                app.open(Dialog::Confirm {
                    title: "Apagar as imagens sem uso?".into(),
                    text: "Saem todas as que nenhum contêiner usa. Dá para baixar de novo quando precisar.".into(),
                    yes: "Apagar",
                    payloads: vec![json!({"action": "prune_images"})],
                });
            }
        });
        if items.is_empty() {
            return self.nothing_yet(ui, ph::STACK, "As imagens que você baixar aparecem aqui.");
        }
        let shown: Vec<&Value> = items.iter().filter(|v| self.matches(&[&image_name(v), text(v, "id")])).collect();
        ui.horizontal(|ui| {
            theme::search(ui, &p, &mut self.search, "Buscar", 260.0);
            self.selection(ui, &shown, "", "imagem", "imagens", WARNING, |name| json!({"action": "remove_image", "image": name}));
        });
        ui.add_space(4.0);
        if shown.is_empty() {
            return self.nothing_found(ui);
        }
        theme::Table::show(ui, &p, &IMAGES, |ui, table| {
            for v in &shown {
                let name = image_name(v);
                table.row(ui, &p, &name, self.selected.contains(&name), |ui, column| match column {
                    0 => self.tick(ui, &name),
                    1 => {
                        let on = used.contains(text(v, "id"));
                        theme::dot(ui, if on { p.success } else { p.text3 }, on, if on { "Usada por um contêiner" } else { "Sem uso" });
                        ui.add_space(2.0);
                        ui.add(egui::Label::new(theme::strong(text(v, "name"), 14.0)).truncate());
                    }
                    2 => theme::cell(ui, &p, text(v, "tag")),
                    3 => self.short_id(ui, text(v, "id")),
                    4 => theme::cell(ui, &p, when::ago(when::seconds(text(v, "created")))),
                    5 => theme::cell(ui, &p, size(v["size"].as_u64().unwrap_or(0))),
                    _ => {
                        self.trash(ui, &name, WARNING, json!({"action": "remove_image", "image": name}));
                        if theme::solid(ui, &p, ph::PLAY, "Criar um contêiner", p.primary_ink).clicked() {
                            self.open(Dialog::New(Box::new(NewContainer::of(&name))));
                        }
                        if theme::icon(ui, &p, ph::SHIELD_CHECK, "Procurar falhas conhecidas").clicked() {
                            self.find_flaws(ui.ctx(), &name, false);
                        }
                        if text(v, "name") != "<none>" && theme::icon(ui, &p, ph::UPLOAD_SIMPLE, "Enviar para um Hub").clicked() {
                            let target = if self.own_hub().is_some() || text(&self.data, "account").is_empty() { dialogs::Target::Mine } else { dialogs::Target::DockerHub };
                            self.open(self.sending(&name, target));
                        }
                    }
                });
            }
        });
        let total: u64 = shown.iter().filter_map(|v| v["size"].as_u64()).sum();
        let count = if shown.len() == 1 { "1 imagem".into() } else { format!("{} imagens", shown.len()) };
        ui.with_layout(Layout::right_to_left(Align::Min), |ui| ui.label(theme::note(&p, format!("{count}  ·  {}", size(total)))));
    }

    pub fn volumes(&mut self, ui: &mut egui::Ui) {
        const WARNING: &str = "Os dados guardados são apagados de vez.";
        let p = self.palette;
        self.title(ui, "Volumes", |app, ui| {
            if theme::primary(ui, ph::PLUS, "Novo").clicked() {
                app.open(Dialog::Name { title: "Novo volume", label: "Nome", hint: "dados-do-banco", action: "create_volume", value: String::new() });
            }
        });
        let items = self.list("volumes").to_vec();
        if items.is_empty() {
            return self.nothing_yet(ui, ph::HARD_DRIVES, "Um volume guarda dados que continuam existindo quando o contêiner é removido.");
        }
        let shown: Vec<&Value> = items.iter().filter(|v| self.matches(&[text(v, "name")])).collect();
        let own: Vec<&Value> = shown.iter().filter(|v| !of_cluster(v)).copied().collect();
        ui.horizontal(|ui| {
            theme::search(ui, &p, &mut self.search, "Buscar", 260.0);
            self.selection(ui, &own, "name", "volume", "volumes", WARNING, |name| json!({"action": "remove_volume", "name": name}));
        });
        ui.add_space(4.0);
        if shown.is_empty() {
            return self.nothing_found(ui);
        }
        theme::Table::show(ui, &p, &VOLUMES, |ui, table| {
            for v in &shown {
                let (name, used) = (text(v, "name"), v["in_use"].as_u64().unwrap_or(0));
                let kube = of_cluster(v);
                table.row(ui, &p, name, self.selected.contains(name), |ui, column| match column {
                    0 | 5 if kube => {}
                    0 => self.tick(ui, name),
                    1 => {
                        theme::dot(ui, if used > 0 { p.success } else { p.text3 }, used > 0, if used > 0 { "Em uso" } else { "Sem uso" });
                        ui.add_space(2.0);
                        ui.add(egui::Label::new(theme::strong(name, 14.0)).truncate());
                    }
                    2 if kube => theme::cell(ui, &p, format!("Kubernetes: {}", text(&v["labels"], "openworld.rustdock.kube.claim"))),
                    2 => theme::cell(ui, &p, match used {
                        0 => "sem uso".to_string(),
                        1 => "1 contêiner".to_string(),
                        n => format!("{n} contêineres"),
                    }),
                    3 => theme::cell(ui, &p, when::ago(when::seconds(text(v, "created")))),
                    4 => theme::cell(ui, &p, size(v["size"].as_u64().unwrap_or(0))),
                    _ => self.trash(ui, name, WARNING, json!({"action": "remove_volume", "name": name})),
                });
            }
        });
    }

    pub fn networks(&mut self, ui: &mut egui::Ui) {
        const WARNING: &str = "Os contêineres não são removidos.";
        let p = self.palette;
        self.title(ui, "Redes", |app, ui| {
            if theme::primary(ui, ph::PLUS, "Nova").clicked() {
                app.open(Dialog::Name { title: "Nova rede", label: "Nome", hint: "minha-rede", action: "create_network", value: String::new() });
            }
        });
        let items = self.list("networks").to_vec();
        let shown: Vec<&Value> = items.iter().filter(|v| self.matches(&[text(v, "name")])).collect();
        ui.horizontal(|ui| {
            theme::search(ui, &p, &mut self.search, "Buscar", 260.0);
            self.selection(ui, &shown, "name", "rede", "redes", WARNING, |name| json!({"action": "remove_network", "name": name}));
        });
        ui.add_space(4.0);
        if shown.is_empty() {
            return self.nothing_found(ui);
        }
        theme::Table::show(ui, &p, &NETWORKS, |ui, table| {
            for v in &shown {
                let (name, builtin) = (text(v, "name"), v["builtin"].as_bool().unwrap_or(false) || of_cluster(v));
                table.row(ui, &p, name, self.selected.contains(name), |ui, column| match column {
                    0 if !builtin => self.tick(ui, name),
                    1 => {
                        ui.add(egui::Label::new(theme::strong(name, 14.0)).truncate());
                    }
                    2 => theme::cell(ui, &p, match name {
                        "host" => "usa a rede do computador",
                        "none" => "sem rede",
                        _ if of_cluster(v) => "do Kubernetes",
                        _ if builtin => "padrão",
                        _ => "criada por você",
                    }),
                    3 => theme::cell(ui, &p, v["subnet"].as_str().unwrap_or("–")),
                    4 => theme::cell(ui, &p, if builtin { "–".into() } else { when::ago(when::seconds(text(v, "created"))) }),
                    5 if !builtin => self.trash(ui, name, WARNING, json!({"action": "remove_network", "name": name})),
                    _ => {}
                });
            }
        });
    }
}

/// O nome completo, ou o ID de uma imagem que ficou sem nome.
pub fn image_name(v: &Value) -> String {
    if matches!(text(v, "name"), "" | "<none>") {
        return text(v, "id").into();
    }
    format!("{}:{}", text(v, "name"), text(v, "tag"))
}
