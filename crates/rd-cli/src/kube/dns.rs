//! O DNS do cluster: os nomes dos Services e dos pods, e o resto para quem o
//! computador já usa.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::ZONE;

const A: u16 = 1;
const CNAME: u16 = 5;
const AAAA: u16 = 28;
const SRV: u16 = 33;
const ANY: u16 = 255;
const NOT_FOUND: u8 = 3;
const FAILED: u8 = 2;

#[derive(Default)]
pub struct Names {
    pub hosts: HashMap<String, Vec<Ipv4Addr>>,
    /// `ExternalName`: outro nome, às vezes de fora.
    pub aliases: HashMap<String, String>,
    /// `_porta._tcp.servico...`: a porta e o nome de quem atende.
    pub ports: HashMap<String, (u16, String)>,
}

pub fn serve(udp: UdpSocket, tcp: TcpListener, names: Arc<Mutex<Names>>, stop: &Arc<AtomicBool>) {
    let (also, quit) = (names.clone(), stop.clone());
    let _ = udp.set_read_timeout(Some(Duration::from_secs(1)));
    std::thread::spawn(move || {
        let udp = Arc::new(udp);
        let mut buffer = [0; 4096];
        while !quit.load(Ordering::SeqCst) {
            let Ok((n, from)) = udp.recv_from(&mut buffer) else { continue };
            let (udp, names, query) = (udp.clone(), names.clone(), buffer[..n].to_vec());
            std::thread::spawn(move || {
                if let Some(reply) = answer(&names, &query, false) {
                    let _ = udp.send_to(&reply, from);
                }
            });
        }
    });
    let quit = stop.clone();
    let _ = tcp.set_nonblocking(true);
    std::thread::spawn(move || {
        while !quit.load(Ordering::SeqCst) {
            let Ok((mut client, _)) = tcp.accept() else {
                std::thread::sleep(Duration::from_millis(200));
                continue;
            };
            let names = also.clone();
            std::thread::spawn(move || {
                let _ = client.set_nonblocking(false).and_then(|()| client.set_read_timeout(Some(Duration::from_secs(10))));
                while let Some(query) = read_long(&mut client) {
                    let Some(reply) = answer(&names, &query, true) else { break };
                    if write_long(&mut client, &reply).is_err() {
                        break;
                    }
                }
            });
        }
    });
}

fn read_long(from: &mut TcpStream) -> Option<Vec<u8>> {
    let mut size = [0; 2];
    from.read_exact(&mut size).ok()?;
    let mut bytes = vec![0; u16::from_be_bytes(size) as usize];
    from.read_exact(&mut bytes).ok()?;
    Some(bytes)
}

fn write_long(to: &mut TcpStream, bytes: &[u8]) -> std::io::Result<()> {
    to.write_all(&[&(bytes.len() as u16).to_be_bytes()[..], bytes].concat())
}

/// O nome perguntado, o tipo e onde a pergunta acaba.
fn question(query: &[u8]) -> Option<(String, u16, usize)> {
    if query.len() < 12 || u16::from_be_bytes([query[4], query[5]]) != 1 || query[2] & 0x80 != 0 {
        return None;
    }
    let (mut name, mut at) = (Vec::new(), 12);
    loop {
        let size = *query.get(at)? as usize;
        at += 1;
        if size == 0 {
            break;
        }
        if size > 63 {
            return None;
        }
        name.push(String::from_utf8_lossy(query.get(at..at + size)?).to_ascii_lowercase());
        at += size;
    }
    let kind = u16::from_be_bytes([*query.get(at)?, *query.get(at + 1)?]);
    (query.len() >= at + 4).then(|| (name.join("."), kind, at + 4))
}

fn written(name: &str) -> Vec<u8> {
    let mut out: Vec<u8> = name.split('.').filter(|p| !p.is_empty()).flat_map(|p| std::iter::once(p.len().min(63) as u8).chain(p.bytes().take(63))).collect();
    out.push(0);
    out
}

fn record(name: &str, kind: u16, data: &[u8]) -> Vec<u8> {
    // Vale por poucos segundos: pods vêm e vão.
    let head = [&kind.to_be_bytes()[..], &[0, 1], &5u32.to_be_bytes(), &(data.len() as u16).to_be_bytes()].concat();
    [written(name), head, data.to_vec()].concat()
}

fn reply(query: &[u8], end: usize, code: u8, records: &[Vec<u8>]) -> Vec<u8> {
    let mut out = query[..end].to_vec();
    // Resposta nossa, com recursão, mantendo o que o cliente pediu.
    out[2] = 0x84 | query[2] & 1;
    out[3] = 0x80 | code;
    out[6..8].copy_from_slice(&(records.len() as u16).to_be_bytes());
    out[8..12].fill(0);
    records.iter().for_each(|r| out.extend(r));
    out
}

/// `10-244-0-5.loja.pod.cluster.local`.
fn pod_address(name: &str) -> Option<Ipv4Addr> {
    let (ip, rest) = name.strip_suffix(&format!(".pod.{ZONE}"))?.split_once('.')?;
    (!rest.contains('.')).then(|| ip.replace('-', ".").parse().ok())?
}

fn answer(names: &Mutex<Names>, query: &[u8], long: bool) -> Option<Vec<u8>> {
    let (name, kind, end) = question(query)?;
    if name != ZONE && !name.ends_with(&format!(".{ZONE}")) {
        return Some(outside(query, long).unwrap_or_else(|| reply(query, end, FAILED, &[])));
    }
    let known = names.lock().unwrap();
    let addresses = |of: &str| known.hosts.get(of).cloned().or_else(|| pod_address(of).map(|ip| vec![ip]));
    let listed = |of: &str, ips: Vec<Ipv4Addr>| ips.into_iter().map(|ip| record(of, A, &ip.octets())).collect::<Vec<_>>();
    if let Some(ips) = addresses(&name) {
        let mut found = if matches!(kind, A | ANY) { listed(&name, ips) } else { Vec::new() };
        // Cada um começa por outro, para dividir as visitas.
        let turn = usize::from(query[1]) % found.len().max(1);
        found.rotate_left(turn);
        // Em UDP o tamanho é curto; quem precisa de todos volta por TCP.
        if !long && found.len() > 16 {
            found.truncate(16);
        }
        return Some(reply(query, end, 0, &found));
    }
    if let Some((port, target)) = known.ports.get(&name) {
        let data = [&[0, 0, 0, 100][..], &port.to_be_bytes(), &written(target)].concat();
        let found = if matches!(kind, SRV | ANY) { vec![record(&name, SRV, &data)] } else { Vec::new() };
        return Some(reply(query, end, 0, &found));
    }
    if let Some(target) = known.aliases.get(&name).cloned() {
        let mut found = vec![record(&name, CNAME, &written(&target))];
        if matches!(kind, A | AAAA) {
            let inside = addresses(&target);
            drop(known);
            let ips = inside.map(|ips| ips.into_iter().map(IpAddr::V4).collect()).unwrap_or_else(|| (target.as_str(), 0).to_socket_addrs().map(|a| a.map(|a| a.ip()).collect::<Vec<_>>()).unwrap_or_default());
            for ip in ips {
                match ip {
                    IpAddr::V4(ip) if kind == A => found.push(record(&target, A, &ip.octets())),
                    IpAddr::V6(ip) if kind == AAAA => found.push(record(&target, AAAA, &ip.octets())),
                    _ => {}
                }
            }
        }
        return Some(reply(query, end, 0, &found));
    }
    Some(reply(query, end, NOT_FOUND, &[]))
}

/// Pergunta a quem o computador usa.
fn outside(query: &[u8], long: bool) -> Option<Vec<u8>> {
    let file = rd_engine::util::read_system_file("/etc/resolv.conf").unwrap_or_default();
    let servers = file.lines().filter_map(|l| l.strip_prefix("nameserver")?.trim().parse::<IpAddr>().ok());
    const LIMIT: Option<Duration> = Some(Duration::from_secs(3));
    let ask = |server: IpAddr| -> std::io::Result<Vec<u8>> {
        let place = SocketAddr::new(server, 53);
        if long {
            let mut stream = TcpStream::connect_timeout(&place, Duration::from_secs(3))?;
            stream.set_read_timeout(LIMIT)?;
            write_long(&mut stream, query)?;
            return read_long(&mut stream).ok_or_else(|| std::io::ErrorKind::UnexpectedEof.into());
        }
        let socket = UdpSocket::bind(if server.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" })?;
        socket.connect(place)?;
        socket.set_read_timeout(LIMIT)?;
        socket.send(query)?;
        let mut buffer = [0; 4096];
        loop {
            let n = socket.recv(&mut buffer)?;
            if n >= 12 && buffer[..2] == query[..2] {
                return Ok(buffer[..n].to_vec());
            }
        }
    };
    servers.take(3).find_map(|s| ask(s).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(names: &Mutex<Names>, name: &str, kind: u16) -> (u8, u8, Vec<u8>) {
        let query = [&[7, 7, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0][..], &written(name), &kind.to_be_bytes(), &[0, 1]].concat();
        let r = answer(names, &query, false).unwrap();
        (r[3] & 15, r[7], r)
    }

    #[test]
    fn names_inside_the_cluster() {
        let mut n = Names::default();
        n.hosts.insert("web.loja.svc.cluster.local".into(), vec![Ipv4Addr::new(10, 96, 0, 20)]);
        n.hosts.insert("vazio.loja.svc.cluster.local".into(), vec![]);
        n.ports.insert("_http._tcp.web.loja.svc.cluster.local".into(), (80, "web.loja.svc.cluster.local".into()));
        n.aliases.insert("fora.loja.svc.cluster.local".into(), "web.loja.svc.cluster.local".into());
        let n = Mutex::new(n);
        let (code, count, bytes) = ask(&n, "WEB.loja.svc.cluster.local", A);
        assert_eq!((code, count, bytes.ends_with(&[10, 96, 0, 20])), (0, 1, true));
        assert_eq!(ask(&n, "web.loja.svc.cluster.local", AAAA).1, 0);
        let (code, count, _) = ask(&n, "vazio.loja.svc.cluster.local", A);
        assert_eq!((code, count), (0, 0));
        assert_eq!(ask(&n, "nada.loja.svc.cluster.local", A).0, NOT_FOUND);
        assert_eq!(ask(&n, "_http._tcp.web.loja.svc.cluster.local", SRV).1, 1);
        assert_eq!(ask(&n, "fora.loja.svc.cluster.local", A).1, 2);
        assert!(ask(&n, "10-244-0-5.loja.pod.cluster.local", A).2.ends_with(&[10, 244, 0, 5]));
    }

    #[test]
    fn broken_questions_get_no_answer() {
        assert!(question(&[0; 5]).is_none() && question(&[0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 9, b'a']).is_none());
    }
}
