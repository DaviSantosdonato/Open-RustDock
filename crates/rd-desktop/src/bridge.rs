//! Os outros computadores chegam ao endereço do Windows, mas o motor mora em um
//! Linux que eles não veem. Enquanto o Time ou o Hub estiver aberto na rede, o
//! aplicativo atende aqui e leva cada conexão até lá, sem ler o que passa.

use std::collections::{BTreeMap, HashMap};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::os::windows::io::AsRawSocket;
use std::process::{ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Deserialize;
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GetAdaptersAddresses, GAA_FLAG_INCLUDE_GATEWAYS, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST, IP_ADAPTER_ADDRESSES_LH,
};
use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows_sys::Win32::Networking::WinSock::{WSAPoll, AF_INET, POLLRDNORM, SOCKADDR_IN, SOCKET, WSAPOLLFD};

use crate::docker::engine;

/// Quantas conexões ao mesmo tempo: ao todo e do mesmo computador.
const MOST: usize = 512;
const FROM_ONE: usize = 128;
/// O tamanho do endereço no aviso que o motor espera.
const PLACE: usize = 45;

/// O que o motor diz: o segredo desta vez e as portas abertas na rede.
#[derive(Clone, Deserialize)]
struct Told {
    secret: String,
    ports: Vec<u16>,
}

type Count = Arc<Mutex<HashMap<IpAddr, usize>>>;

/// Uma porta atendida; some quando é largada.
struct Open {
    stop: Arc<AtomicBool>,
    at: SocketAddr,
}

impl Drop for Open {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Acorda quem está esperando a próxima conexão.
        let _ = TcpStream::connect_timeout(&self.at, Duration::from_millis(300));
    }
}

/// Fica de pé enquanto o aplicativo existir.
pub fn keep() {
    loop {
        let _ = follow(|| engine(&["__bridge"]), addresses);
        std::thread::sleep(Duration::from_secs(5));
    }
}

fn follow(engine: impl Fn() -> Command, addresses: impl Fn() -> Vec<Ipv4Addr>) -> io::Result<()> {
    let mut child = engine().stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
    let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else { return Ok(()) };
    let (told, gone) = (Arc::new(Mutex::new(None::<Told>)), Arc::new(AtomicBool::new(false)));
    let (its, its_gone) = (told.clone(), gone.clone());
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Ok(new) = serde_json::from_str(&line) {
                *its.lock().unwrap() = Some(new);
            }
        }
        its_gone.store(true, Ordering::SeqCst);
    });
    let (count, mut open, mut said, mut turn) = (Count::default(), BTreeMap::new(), None, 0u32);
    while !gone.load(Ordering::SeqCst) {
        // Mudar de rede é raro: olhar de cinco em cinco segundos basta.
        if turn.is_multiple_of(5) {
            let ips = addresses();
            if said.as_ref() != Some(&ips) {
                say(&mut stdin, &ips)?;
                said = Some(ips);
            }
        }
        turn = turn.wrapping_add(1);
        if let (Some(told), Some(ips)) = (told.lock().unwrap().clone(), &said) {
            let wanted: Vec<SocketAddr> = ips.iter().flat_map(|ip| told.ports.iter().map(|port| SocketAddr::from((*ip, *port)))).collect();
            open.retain(|at, _| wanted.contains(at));
            for at in wanted {
                if let std::collections::btree_map::Entry::Vacant(place) = open.entry(at) {
                    // Porta ocupada ou endereço que acabou de sair: tenta na próxima.
                    if let Ok(one) = attend(at, SocketAddr::from((Ipv4Addr::LOCALHOST, at.port())), &told.secret, &count) {
                        place.insert(one);
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    drop(stdin);
    let _ = child.wait();
    Ok(())
}

fn say(stdin: &mut ChildStdin, ips: &[Ipv4Addr]) -> io::Result<()> {
    writeln!(stdin, "{}", serde_json::json!(ips))?;
    stdin.flush()
}

fn attend(at: SocketAddr, engine: SocketAddr, secret: &str, count: &Count) -> io::Result<Open> {
    let listener = TcpListener::bind(at)?;
    let open = Open { stop: Arc::default(), at: listener.local_addr()? };
    let (stop, secret, count) = (open.stop.clone(), secret.to_string(), count.clone());
    std::thread::spawn(move || {
        for client in listener.incoming() {
            if stop.load(Ordering::SeqCst) {
                return;
            }
            let Some((client, from)) = client.ok().and_then(|c| c.peer_addr().ok().map(|from| (c, from.ip()))) else {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            };
            let Some(place) = Place::take(&count, from) else { continue };
            let (secret, stop) = (secret.clone(), stop.clone());
            let _ = std::thread::Builder::new().stack_size(128 * 1024).spawn(move || {
                let _place = place;
                let _ = carry(client, from, engine, &secret, &stop);
            });
        }
    });
    Ok(open)
}

/// O lugar de uma conexão na conta.
struct Place(Count, IpAddr);

impl Place {
    fn take(count: &Count, from: IpAddr) -> Option<Place> {
        let mut all = count.lock().unwrap();
        if all.values().sum::<usize>() >= MOST || all.get(&from).is_some_and(|n| *n >= FROM_ONE) {
            return None;
        }
        *all.entry(from).or_default() += 1;
        Some(Place(count.clone(), from))
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut all = self.0.lock().unwrap();
        if let Some(n) = all.get_mut(&self.1) {
            *n -= 1;
            if *n == 0 {
                all.remove(&self.1);
            }
        }
    }
}

/// Leva os bytes de um lado para o outro. Quem termina de falar ainda escuta.
fn carry(client: TcpStream, from: IpAddr, engine: SocketAddr, secret: &str, stop: &AtomicBool) -> io::Result<()> {
    let mut engine = TcpStream::connect_timeout(&engine, Duration::from_secs(5))?;
    let _ = client.set_nodelay(true).and_then(|()| engine.set_nodelay(true));
    engine.write_all(format!("RDNET1{secret}{:<PLACE$}", from.to_string()).as_bytes())?;
    let (mut from_client, mut to_engine) = (client.try_clone()?, engine.try_clone()?);
    let ended = Arc::new(AtomicBool::new(false));
    let its_ended = ended.clone();
    let up = std::thread::Builder::new().stack_size(128 * 1024).spawn(move || {
        match pass(&mut from_client, &mut to_engine, &its_ended) {
            Ok(()) => drop(to_engine.shutdown(Shutdown::Write)),
            Err(_) => drop((from_client.shutdown(Shutdown::Both), to_engine.shutdown(Shutdown::Both))),
        }
    })?;
    // O motor também fecha quando alguém é bloqueado, e aí os dois lados caem.
    let mut client = client;
    let _ = pass(&mut engine, &mut client, stop);
    ended.store(true, Ordering::SeqCst);
    let _ = (client.shutdown(Shutdown::Both), engine.shutdown(Shutdown::Both));
    let _ = up.join();
    Ok(())
}

/// Até `from` acabar, ou até `stop`: a porta fechou ou o outro lado já foi.
fn pass(from: &mut TcpStream, to: &mut TcpStream, stop: &AtomicBool) -> io::Result<()> {
    let mut buffer = vec![0; 64 * 1024];
    loop {
        if stop.load(Ordering::SeqCst) {
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        // No Windows, fechar não acorda quem está lendo: espera aos poucos.
        let mut wait = WSAPOLLFD { fd: from.as_raw_socket() as SOCKET, events: POLLRDNORM, revents: 0 };
        while unsafe { WSAPoll(&mut wait, 1, 500) } == 0 {
            if stop.load(Ordering::SeqCst) {
                return Err(io::ErrorKind::ConnectionAborted.into());
            }
        }
        match from.read(&mut buffer)? {
            0 => return Ok(()),
            n => to.write_all(&buffer[..n])?,
        }
    }
}

/// Os endereços deste Windows nas redes que têm saída, o preferido por último.
/// As redes de dentro, como a do WSL, não têm saída e ficam de fora.
fn addresses() -> Vec<Ipv4Addr> {
    let flags = GAA_FLAG_INCLUDE_GATEWAYS | GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut size = 16 * 1024u32;
    let mut found = Vec::new();
    // A lista pode crescer entre uma pergunta e outra.
    for _ in 0..4 {
        let mut space = vec![0u64; size.div_ceil(8) as usize];
        let first = space.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        match unsafe { GetAdaptersAddresses(AF_INET.into(), flags, std::ptr::null(), first, &mut size) } {
            0 => {}
            111 => continue, // ERROR_BUFFER_OVERFLOW
            _ => break,
        }
        let mut at = first.cast_const();
        while let Some(card) = unsafe { at.as_ref() } {
            at = card.Next;
            if card.OperStatus != IfOperStatusUp || card.FirstGatewayAddress.is_null() {
                continue;
            }
            let mut one = card.FirstUnicastAddress.cast_const();
            while let Some(address) = unsafe { one.as_ref() } {
                one = address.Next;
                let place = address.Address.lpSockaddr.cast::<SOCKADDR_IN>();
                if !place.is_null() && unsafe { (*place).sin_family } == AF_INET {
                    let ip = Ipv4Addr::from(u32::from_be(unsafe { (*place).sin_addr.S_un.S_addr }));
                    found.push((std::cmp::Reverse(card.Ipv4Metric), ip));
                }
            }
        }
        break;
    }
    found.retain(|(_, ip)| !ip.is_loopback() && !ip.is_link_local() && !ip.is_unspecified());
    found.sort();
    found.into_iter().map(|(_, ip)| ip).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn carries_and_says_where_from() {
        let engine = TcpListener::bind("127.0.0.1:0").unwrap();
        let (secret, count) = ("s".repeat(64), Count::default());
        let open = attend("127.0.0.1:0".parse().unwrap(), engine.local_addr().unwrap(), &secret, &count).unwrap();
        let mut client = TcpStream::connect(open.at).unwrap();
        client.write_all(b"oi").unwrap();
        client.shutdown(Shutdown::Write).unwrap();
        let (mut served, _) = engine.accept().unwrap();
        let mut got = String::new();
        served.read_to_string(&mut got).unwrap();
        assert_eq!(got, format!("RDNET1{secret}{:<45}oi", "127.0.0.1"));
        // A entrada acabou, e a resposta ainda chega.
        served.write_all(b"ola").unwrap();
        drop(served);
        let mut answer = String::new();
        client.read_to_string(&mut answer).unwrap();
        assert_eq!(answer, "ola");

        // Fechar a porta derruba quem está por ela.
        let mut client = TcpStream::connect(open.at).unwrap();
        let _served = engine.accept().unwrap();
        let at = open.at;
        drop(open);
        client.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        assert!(!matches!(client.read(&mut [0]), Ok(1..)));
        std::thread::sleep(Duration::from_millis(300));
        assert!(TcpStream::connect_timeout(&at, Duration::from_secs(3)).is_err());
        assert!(count.lock().unwrap().is_empty(), "todos os lugares voltaram");
    }

    /// Com um motor de verdade: `RUSTDOCK_PONTE="-d Ubuntu --exec env ... rustdock __bridge"`.
    /// Atende em 127.0.0.2, que o firewall ignora, até alguém parar.
    #[test]
    #[ignore = "precisa de um motor no WSL"]
    fn with_a_real_engine() {
        let words = std::env::var("RUSTDOCK_PONTE").unwrap();
        let engine = || {
            let mut cmd = Command::new("wsl.exe");
            cmd.args(words.split(' '));
            cmd
        };
        follow(engine, || vec![Ipv4Addr::new(127, 0, 0, 2)]).unwrap();
    }

    #[test]
    fn nobody_takes_every_place() {
        let count = Count::default();
        let ip = |n: u8| IpAddr::from([10, 0, 0, n]);
        let mut all: Vec<Place> = (0..FROM_ONE).map(|_| Place::take(&count, ip(1)).unwrap()).collect();
        assert!(Place::take(&count, ip(1)).is_none());
        for n in 2..5 {
            all.extend((0..FROM_ONE).map(|_| Place::take(&count, ip(n)).unwrap()));
        }
        assert!(Place::take(&count, ip(9)).is_none());
        all.clear();
        assert!(Place::take(&count, ip(9)).is_some());
    }

    #[test]
    fn finds_only_useful_addresses() {
        assert!(addresses().iter().all(|ip| !ip.is_loopback() && !ip.is_link_local()));
    }
}
