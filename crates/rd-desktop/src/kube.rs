//! A página do Kubernetes: ligar o cluster e ver o que roda nele.

use super::*;
use theme::Column;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum View {
    Pods,
    Loads,
    Services,
}

const PODS: [Column; 7] = [
    Column("Nome", 190.0, 2.0, 9),
    Column("Namespace", 96.0, 0.6, 5),
    Column("Estado", 120.0, 0.6, 9),
    Column("Prontos", 60.0, 0.0, 4),
    Column("Reinícios", 66.0, 0.0, 3),
    Column("Criado", 84.0, 0.0, 6),
    Column("Ações", 60.0, 0.0, 9),
];
const LOADS: [Column; 7] = [
    Column("Nome", 170.0, 2.0, 9),
    Column("Tipo", 92.0, 0.0, 8),
    Column("Namespace", 96.0, 0.6, 4),
    Column("Prontos", 60.0, 0.0, 9),
    Column("Imagem", 110.0, 1.2, 5),
    Column("Criado", 84.0, 0.0, 3),
    Column("Ações", 98.0, 0.0, 9),
];
const SERVICES: [Column; 7] = [
    Column("Nome", 170.0, 2.0, 9),
    Column("Namespace", 96.0, 0.6, 5),
    Column("Tipo", 100.0, 0.0, 6),
    Column("Endereço", 110.0, 0.0, 7),
    Column("Portas", 110.0, 1.0, 9),
    Column("Criado", 84.0, 0.0, 3),
    Column("Ações", 60.0, 0.0, 9),
];

/// O estado de um pod em português, e a cor dele.
fn pod_state(p: &Palette, v: &Value) -> (egui::Color32, String) {
    let status = text(v, "status");
    let ready = v["ready"].as_u64() >= v["wanted"].as_u64();
    match status {
        "Running" if ready => (p.success, "rodando".into()),
        "Running" => (p.warning, "rodando, verificando".into()),
        "Completed" | "Succeeded" => (p.text3, "terminou".into()),
        "Pending" => (p.warning, "esperando".into()),
        "ContainerCreating" | "PodInitializing" => (p.warning, "criando".into()),
        "Terminating" => (p.warning, "saindo".into()),
        "CrashLoopBackOff" => (p.danger, "caindo sempre".into()),
        "ErrImagePull" | "ImagePullBackOff" => (p.danger, "imagem não baixou".into()),
        s if s.starts_with("Init:") && !s.contains("Err") && !s.contains("Back") => (p.warning, "preparando".into()),
        s => (p.danger, s.into()),
    }
}

/// O que identifica um objeto nos pedidos e nos avisos.
fn key(v: &Value) -> String {
    format!("{}/{}", text(v, "ns"), text(v, "name"))
}

impl App {
    fn cluster(&self, list: &str) -> Vec<Value> {
        self.data["kube"][list].as_array().cloned().unwrap_or_default()
    }

    pub fn kubernetes(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let p = self.palette;
        let state = text(&self.data["kube"], "state").to_string();
        let on = state == "on";
        self.title(ui, "Kubernetes", |app, ui| {
            if !on {
                return;
            }
            if theme::primary(ui, ph::FILE_PLUS, "Aplicar arquivo").on_hover_text("Cria ou muda o que está em um arquivo YAML").clicked() {
                app.pick(ctx, Choice::Kube);
            }
            let more = theme::icon(ui, &p, ph::DOTS_THREE_VERTICAL, "Mais");
            egui::Popup::menu(&more).show(|ui| {
                ui.set_min_width(200.0);
                if menu_item(ui, ph::POWER, "Desligar") {
                    app.act(ctx, "kube", "Desligando o Kubernetes", json!({"action": "kube_off"}));
                }
                if menu_item(ui, ph::TRASH, "Começar do zero") {
                    app.open(Dialog::Confirm {
                        title: "Apagar tudo do cluster?".into(),
                        text: "Saem todos os pods, Services e configurações, e os dados guardados nos volumes deles. Não dá para desfazer.".into(),
                        yes: "Apagar tudo",
                        payloads: vec![json!({"action": "kube_reset"})],
                    });
                }
            });
        });
        if !on {
            return self.cluster_off(ui, ctx, &state);
        }
        self.address(ui);
        ui.add_space(6.0);
        let (pods, loads, services) = (self.cluster("pods"), self.cluster("loads"), self.cluster("services"));
        let titles = [format!("Pods  {}", pods.len()), format!("Cargas  {}", loads.len()), format!("Services  {}", services.len())];
        theme::tabs(ui, &p, &[(View::Pods, &titles[0]), (View::Loads, &titles[1]), (View::Services, &titles[2])], &mut self.view);
        ui.add_space(8.0);
        theme::search(ui, &p, &mut self.search, "Buscar", 260.0);
        ui.add_space(4.0);
        let all = match self.view {
            View::Pods => pods,
            View::Loads => loads,
            View::Services => services,
        };
        if all.is_empty() {
            return self.nothing_yet(ui, ph::SHIPPING_CONTAINER, "Nada por aqui ainda. Aplique um arquivo ou use o kubectl.");
        }
        let shown: Vec<&Value> = all.iter().filter(|v| self.matches(&[text(v, "name"), text(v, "ns"), text(v, "kind"), text(v, "images")])).collect();
        if shown.is_empty() {
            return self.nothing_found(ui);
        }
        match self.view {
            View::Pods => theme::Table::show(ui, &p, &PODS, |ui, table| shown.iter().for_each(|v| self.pod(ui, table, v))),
            View::Loads => theme::Table::show(ui, &p, &LOADS, |ui, table| shown.iter().for_each(|v| self.load(ui, ctx, table, v))),
            View::Services => theme::Table::show(ui, &p, &SERVICES, |ui, table| shown.iter().for_each(|v| self.service(ui, ctx, table, v))),
        }
    }

    /// Desligado, no meio do caminho ou com problema.
    fn cluster_off(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, state: &str) {
        let p = self.palette;
        let error = text(&self.data["kube"], "error").to_string();
        ui.add_space((ui.available_height() * 0.2).max(20.0));
        ui.vertical_centered(|ui| {
            let (title, about) = match state {
                "starting" => ("Ligando o Kubernetes", "Leva poucos segundos."),
                "stopping" => ("Desligando o Kubernetes", "Os pods têm um tempo para terminar o que faziam."),
                "waiting" => ("O motor não está atendendo", "O Kubernetes começa junto com ele. No Linux: rustdock service install."),
                "error" => ("O Kubernetes não ligou", error.as_str()),
                _ => ("Kubernetes neste computador", "Um cluster de um nó só, que o kubectl entende. Não baixa nada, e o que você criar continua guardado quando desligar."),
            };
            if matches!(state, "starting" | "stopping") || self.busy("kube") {
                ui.add(egui::Spinner::new().size(34.0).color(p.primary));
            } else {
                let ink = if state == "error" { p.danger_ink } else { p.primary_ink };
                ui.label(RichText::new(if state == "error" { ph::WARNING_CIRCLE } else { ph::STEERING_WHEEL }).size(44.0).color(ink));
            }
            ui.add_space(4.0);
            ui.label(theme::strong(title, 18.0));
            ui.label(theme::muted(&p, about));
            ui.add_space(8.0);
            if matches!(state, "off" | "error") && !self.busy("kube") {
                let (icon, label) = if state == "error" { (ph::ARROW_CLOCKWISE, "Tentar de novo") } else { (ph::POWER, "Ligar o Kubernetes") };
                if theme::primary(ui, icon, label).clicked() {
                    self.act(ctx, "kube", "Ligando o Kubernetes", json!({"action": "kube_on"}));
                }
            }
        });
    }

    /// Onde o cluster atende e como o kubectl chega nele.
    fn address(&mut self, ui: &mut egui::Ui) {
        let p = self.palette;
        let address = text(&self.data["kube"], "address").to_string();
        theme::card(&p).show(ui, |ui| {
            ui.horizontal(|ui| {
                theme::dot(ui, p.success, true, "Ligado");
                ui.add_space(2.0);
                ui.label(theme::strong("Ligado", 14.0));
                ui.label(theme::muted(&p, address));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let Some(file) = backend::kubeconfig() else { return };
                    let copy = theme::secondary(ui, &p, ph::COPY, "Usar com o kubectl");
                    if copy.on_hover_text("Copia o comando que aponta o kubectl deste terminal para cá").clicked() {
                        let file = file.display();
                        ui.ctx().copy_text(if cfg!(windows) { format!("$env:KUBECONFIG = '{file}'") } else { format!("export KUBECONFIG='{file}'") });
                        self.say("Comando copiado. Cole no terminal antes de usar o kubectl", false);
                    }
                });
            });
        });
    }

    fn discard(&mut self, ui: &mut egui::Ui, kind: &str, v: &Value, warning: &str) {
        let p = self.palette;
        let name = text(v, "name");
        if self.busy(name) {
            ui.add(egui::Spinner::new().size(16.0).color(p.primary));
        } else if theme::solid(ui, &p, ph::TRASH, "Remover", p.danger_ink).clicked() {
            let payloads = vec![json!({"action": "kube_delete", "kind": kind, "ns": text(v, "ns"), "name": name})];
            self.open(Dialog::Confirm { title: format!("Remover {name}?"), text: warning.into(), yes: "Remover", payloads });
        }
    }

    fn pod(&mut self, ui: &mut egui::Ui, table: &theme::Table, v: &Value) {
        let p = self.palette;
        let (color, about) = pod_state(&p, v);
        table.row(ui, &p, &key(v), false, |ui, column| match column {
            0 => {
                theme::dot(ui, color, text(v, "status") == "Running", &about);
                ui.add_space(2.0);
                let link = theme::link(ui, &p, text(v, "name"), theme::bold(14.0), p.text);
                match v["container"].as_str() {
                    Some(id) if link.clicked() => self.show_detail(id, Tab::Logs),
                    None if link.clicked() => self.say("Este pod ainda não tem contêiner", false),
                    _ => {}
                }
            }
            1 => theme::cell(ui, &p, text(v, "ns")),
            2 => theme::cell(ui, &p, about.as_str()),
            3 => theme::cell(ui, &p, format!("{}/{}", v["ready"], v["wanted"])),
            4 => theme::cell(ui, &p, v["restarts"].to_string()),
            5 => theme::cell(ui, &p, when::ago(when::seconds(text(v, "created")))),
            _ => self.discard(ui, "Pod", v, "Se ele for de um Deployment ou parecido, outro nasce no lugar."),
        });
    }

    fn load(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, table: &theme::Table, v: &Value) {
        let p = self.palette;
        let (kind, name) = (text(v, "kind"), text(v, "name"));
        let (ready, wanted) = (v["ready"].as_u64().unwrap_or(0), v["wanted"].as_u64().unwrap_or(0));
        let order = |action: &str| json!({"action": action, "kind": kind, "ns": text(v, "ns"), "name": name});
        table.row(ui, &p, &format!("{kind} {}", key(v)), false, |ui, column| match column {
            0 => {
                let (color, about) = match kind {
                    "CronJob" => (p.primary, format!("Roda em: {}", text(v, "schedule"))),
                    _ if ready >= wanted => (p.success, "Tudo pronto".into()),
                    _ => (p.warning, "Ainda não está tudo pronto".into()),
                };
                theme::dot(ui, color, ready > 0, &about);
                ui.add_space(2.0);
                ui.add(egui::Label::new(theme::strong(name, 14.0)).truncate());
            }
            1 => theme::cell(ui, &p, kind),
            2 => theme::cell(ui, &p, text(v, "ns")),
            3 if kind == "CronJob" => theme::cell(ui, &p, "–"),
            3 => theme::cell(ui, &p, format!("{ready}/{wanted}")),
            4 => theme::cell(ui, &p, text(v, "images")),
            5 => theme::cell(ui, &p, when::ago(when::seconds(text(v, "created")))),
            _ => {
                self.discard(ui, kind, v, "Os pods dele também saem. Os volumes com os dados ficam.");
                if self.busy(name) || matches!(kind, "Job" | "CronJob") {
                    return;
                }
                let more = theme::icon(ui, &p, ph::DOTS_THREE_VERTICAL, "Mais");
                egui::Popup::menu(&more).show(|ui| {
                    ui.set_min_width(200.0);
                    if menu_item(ui, ph::ARROW_CLOCKWISE, "Trocar os pods") {
                        self.act(ctx, name, "Reiniciando", order("kube_restart"));
                    }
                    if kind == "DaemonSet" {
                        return;
                    }
                    let mut scale = |replicas: u64| {
                        let mut order = order("kube_scale");
                        order["replicas"] = json!(replicas);
                        self.act(ctx, name, "Mudando as cópias", order);
                    };
                    if menu_item(ui, ph::PLUS, "Mais uma cópia") {
                        scale(wanted + 1);
                    }
                    if wanted > 0 && menu_item(ui, ph::MINUS, "Menos uma cópia") {
                        scale(wanted - 1);
                    }
                });
            }
        });
    }

    fn service(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, table: &theme::Table, v: &Value) {
        let p = self.palette;
        table.row(ui, &p, &key(v), false, |ui, column| match column {
            0 => {
                ui.add(egui::Label::new(theme::strong(text(v, "name"), 14.0)).truncate());
            }
            1 => theme::cell(ui, &p, text(v, "ns")),
            2 => theme::cell(ui, &p, text(v, "type")),
            3 => theme::cell(ui, &p, if matches!(text(v, "ip"), "" | "None") { "–" } else { text(v, "ip") }),
            4 => {
                let balanced = text(v, "type") == "LoadBalancer";
                for one in v["ports"].as_array().into_iter().flatten().take(2) {
                    let port = &one["port"];
                    let outside = if balanced { port.as_u64() } else { one["node"].as_u64() };
                    match outside.filter(|_| text(one, "protocol") != "UDP") {
                        Some(node) => {
                            let label = if balanced { node.to_string() } else { format!("{node}:{port}") };
                            let link = theme::link(ui, &p, &label, egui::FontId::proportional(13.0), p.primary_ink);
                            if link.on_hover_text(format!("Abrir http://localhost:{node}")).clicked() {
                                ctx.open_url(egui::OpenUrl::new_tab(format!("http://localhost:{node}")));
                            }
                        }
                        None => theme::cell(ui, &p, port.to_string()),
                    }
                }
            }
            5 => theme::cell(ui, &p, when::ago(when::seconds(text(v, "created")))),
            // Este é o próprio cluster.
            _ if key(v) == "default/kubernetes" => {}
            _ => self.discard(ui, "Service", v, "Os pods continuam, mas quem usa este nome deixa de achar eles."),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_how_each_pod_is() {
        let say = |status: &str, ready: u64| pod_state(&theme::DARK, &json!({"status": status, "ready": ready, "wanted": 1})).1;
        assert_eq!((say("Running", 1), say("Running", 0)), ("rodando".into(), "rodando, verificando".into()));
        assert_eq!((say("Init:0/1", 0), say("Init:CrashLoopBackOff", 0)), ("preparando".into(), "Init:CrashLoopBackOff".into()));
    }
}
