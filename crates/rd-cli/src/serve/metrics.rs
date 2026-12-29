//! As medidas no formato do Prometheus, em `/metrics`: no socket e, se pedirem,
//! em um endereço de rede só para isso.
//!
//! Os nomes `container_*` são os do cAdvisor, que os painéis prontos já usam.

use std::fmt::Write as _;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use rd_engine::container::{stats, ContainerRecord, Status};
use rd_engine::docker::status_word;
use rd_engine::util::parse_when;
use rd_engine::Engine;

pub const KIND: &str = "text/plain; version=0.0.4; charset=utf-8";
/// Quem mede costuma ser um só: mais do que isto é abuso.
const AT_ONCE: usize = 8;

fn escape(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n")
}

/// Uma medida e as linhas dela.
struct Metric {
    name: &'static str,
    head: String,
    lines: String,
}

#[derive(Default)]
struct Page(Vec<Metric>);

impl Page {
    fn put(&mut self, name: &'static str, kind: &str, help: &str, labels: &str, value: f64) {
        let at = self.0.iter().position(|m| m.name == name).unwrap_or_else(|| {
            self.0.push(Metric { name, head: format!("# HELP {name} {help}\n# TYPE {name} {kind}\n"), lines: String::new() });
            self.0.len() - 1
        });
        let _ = if labels.is_empty() { writeln!(self.0[at].lines, "{name} {value}") } else { writeln!(self.0[at].lines, "{name}{{{labels}}} {value}") };
    }

    fn text(self) -> String {
        self.0.into_iter().map(|m| m.head + &m.lines).collect()
    }
}

fn container(page: &mut Page, engine: &Engine, c: &ContainerRecord) {
    let of = format!("id=\"{}\",name=\"{}\",image=\"{}\"", c.config.id, escape(&c.config.name), escape(&c.config.image_ref));
    page.put("rustdock_container_restarts_total", "counter", "Quantas vezes o motor religou o contêiner.", &of, f64::from(c.state.restart_count));
    page.put("rustdock_container_up", "gauge", "1 se o contêiner está rodando.", &of, f64::from(u8::from(c.state.status == Status::Running)));
    if let Some(health) = c.state.health {
        page.put("rustdock_container_healthy", "gauge", "1 se a verificação de saúde passou.", &of, f64::from(u8::from(health == rd_engine::container::Health::Healthy)));
    }
    if let (Some(code), false) = (c.state.exit_code, c.state.status.is_active()) {
        page.put("rustdock_container_exit_code", "gauge", "O código com que o programa saiu.", &of, f64::from(code));
    }
    if !matches!(c.state.status, Status::Running | Status::Paused) {
        return;
    }
    if let Some(start) = c.state.started_at.as_deref().and_then(parse_when) {
        page.put("container_start_time_seconds", "gauge", "Quando o contêiner ligou.", &of, start.timestamp() as f64);
    }
    // Pode ter acabado neste instante: fica sem as medidas, e as dos outros seguem.
    let Ok(s) = engine.container_stats(&c.config.id) else { return };
    let mut put = |name, kind, help, value: u64| page.put(name, kind, help, &of, value as f64);
    put("container_memory_usage_bytes", "gauge", "Memória em uso, com a que guarda arquivos.", s.memory + s.memory_cache);
    put("container_memory_working_set_bytes", "gauge", "Memória em uso, sem a que o Linux pode tomar de volta.", s.memory);
    put("container_spec_memory_limit_bytes", "gauge", "O limite de memória.", s.memory_limit);
    put("container_processes", "gauge", "Quantos processos.", s.pids);
    put("container_fs_reads_bytes_total", "counter", "Lido do disco.", s.read_bytes);
    put("container_fs_writes_bytes_total", "counter", "Gravado no disco.", s.write_bytes);
    page.put("container_cpu_usage_seconds_total", "counter", "Tempo de CPU gasto.", &of, s.cpu_usec as f64 / 1e6);
    for (card, t) in &s.networks {
        let of = format!("{of},interface=\"{}\"", escape(card));
        let mut put = |name, help, value: u64| page.put(name, "counter", help, &of, value as f64);
        put("container_network_receive_bytes_total", "Recebido pela rede.", t.rx_bytes);
        put("container_network_transmit_bytes_total", "Enviado pela rede.", t.tx_bytes);
        put("container_network_receive_errors_total", "Erros ao receber.", t.rx_errors);
        put("container_network_transmit_errors_total", "Erros ao enviar.", t.tx_errors);
    }
}

pub fn page(engine: &Engine) -> Result<String> {
    let all = engine.list_containers(true)?;
    let mut page = Page::default();
    page.put("rustdock_info", "gauge", "A versão do motor.", &format!("version=\"{}\"", env!("CARGO_PKG_VERSION")), 1.0);
    for status in [Status::Created, Status::Running, Status::Paused, Status::Restarting, Status::Exited] {
        let count = all.iter().filter(|c| c.state.status == status).count();
        page.put("rustdock_containers", "gauge", "Contêineres em cada estado.", &format!("state=\"{}\"", status_word(status)), count as f64);
    }
    page.put("rustdock_containers_damaged", "gauge", "Contêineres com o cadastro estragado.", "", engine.damaged_containers().len() as f64);
    page.put("machine_memory_bytes", "gauge", "A memória do computador.", "", stats::total_memory() as f64);
    page.put("machine_cpu_cores", "gauge", "Os núcleos do computador.", "", std::thread::available_parallelism().map_or(0, usize::from) as f64);
    all.iter().for_each(|c| container(&mut page, engine, c));
    Ok(page.text())
}

/// Só o começo do pedido importa.
fn answer(engine: &Engine, mut stream: TcpStream) -> std::io::Result<()> {
    let limit = Some(Duration::from_secs(5));
    stream.set_read_timeout(limit)?;
    stream.set_write_timeout(limit)?;
    let (mut asked, mut buffer) = (Vec::new(), [0; 1024]);
    while !asked.windows(4).any(|w| w == b"\r\n\r\n") && asked.len() < 16 * 1024 {
        match stream.read(&mut buffer)? {
            0 => break,
            n => asked.extend_from_slice(&buffer[..n]),
        }
    }
    let first = String::from_utf8_lossy(&asked).lines().next().unwrap_or_default().to_string();
    let (status, body) = match first.split(['?', ' ']).take(2).collect::<Vec<_>>()[..] {
        ["GET", "/metrics"] => match page(engine) {
            Ok(text) => ("200 OK", text),
            Err(e) => ("500 Internal Server Error", format!("{e:#}\n")),
        },
        _ => ("404 Not Found", "as medidas ficam em /metrics\n".to_string()),
    };
    write!(stream, "HTTP/1.1 {status}\r\nContent-Type: {KIND}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
}

/// Atende em `address`. Aqui só dá para ler as medidas, nunca mandar no motor.
pub fn listen(root: std::path::PathBuf, address: SocketAddr) -> Result<()> {
    let engine = Arc::new(Engine::open_at(root)?);
    let listener = TcpListener::bind(address).with_context(|| format!("mostrar as medidas em {address}"))?;
    println!("medidas em http://{address}/metrics");
    if !address.ip().is_loopback() {
        eprintln!("aviso: as medidas em {address} não pedem senha; deixe a porta aberta só para quem mede");
    }
    std::thread::spawn(move || {
        let busy = Arc::new(AtomicUsize::new(0));
        for stream in listener.incoming().flatten() {
            if busy.load(Ordering::SeqCst) >= AT_ONCE {
                continue;
            }
            let (busy, engine) = (busy.clone(), engine.clone());
            busy.fetch_add(1, Ordering::SeqCst);
            std::thread::spawn(move || {
                let _ = answer(&engine, stream);
                busy.fetch_sub(1, Ordering::SeqCst);
            });
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_of_a_metric_stay_together() {
        let mut page = Page::default();
        page.put("a", "gauge", "Um.", &format!("name=\"{}\"", escape("x\"\\\n")), 1.0);
        page.put("b", "counter", "Dois.", "", 2.5);
        page.put("a", "gauge", "Um.", "name=\"y\"", 3.0);
        assert_eq!(page.text(), "# HELP a Um.\n# TYPE a gauge\na{name=\"x\\\"\\\\\\n\"} 1\na{name=\"y\"} 3\n# HELP b Dois.\n# TYPE b counter\nb 2.5\n");
    }
}
