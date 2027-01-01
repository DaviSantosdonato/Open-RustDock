//! O lado do computador na rede: a bridge, o cabo de cada contêiner, a saída
//! para a internet e as portas publicadas.

use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::os::fd::{AsFd, AsRawFd};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::sys::Doing;
use crate::container::PortSpec;
use crate::netlink::{index_of, Links};
use crate::network::{Network, Range};
use crate::nft;
use crate::runtime::BridgeNet;

/// Como a rede aparece dentro do contêiner.
fn inner_name(position: usize) -> String {
    format!("eth{position}")
}

fn unless_exists(done: io::Result<()>) -> io::Result<()> {
    match done {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        other => other,
    }
}

/// O cabo de um contêiner. Sai do computador junto com ele.
pub struct Cable(String);

impl Cable {
    pub fn plug(net: &Network, position: usize, id: &str, pid: i32, warnings: &mut Vec<String>) -> io::Result<Cable> {
        let links = Links::open()?;
        let bridge = ensure_bridge(&links, net, warnings)?;
        let name = crate::network::cable_name(&net.name, id);
        // Sobra de um desligamento forçado.
        let _ = links.delete(&name);
        links.create_cable(&name, bridge, &inner_name(position), pid).doing("ligar o contêiner na rede")?;
        Ok(Cable(name))
    }
}

/// Deixa a rede pronta antes do primeiro contêiner.
pub fn raise_bridge(net: &Network) -> io::Result<()> {
    ensure_bridge(&Links::open()?, net, &mut Vec::new()).map(drop)
}

/// Roda `act` dentro da rede do processo, sem mexer na deste programa.
pub fn in_net<T: Send>(pid: i32, act: impl FnOnce() -> io::Result<T> + Send) -> io::Result<T> {
    let space = std::fs::File::open(format!("/proc/{pid}/ns/net"))?;
    let run = || {
        super::sys::check(unsafe { libc::setns(space.as_raw_fd(), libc::CLONE_NEWNET) })?;
        act()
    };
    std::thread::scope(|scope| scope.spawn(run).join()).unwrap_or_else(|_| Err(super::sys::invalid("a rede parou no meio")))
}

/// Liga um contêiner que já roda em mais uma rede.
pub fn plug_live(net: &Network, id: &str, pid: i32, ends: &BridgeNet) -> io::Result<Vec<String>> {
    let mut warnings = Vec::new();
    let free = in_net(pid, || (0..1000).find(|n| index_of(&inner_name(*n)).is_err()).ok_or_else(|| super::sys::invalid("redes demais")))?;
    // Fica no lugar: quem tira é `unplug_live` ou o fim do contêiner.
    std::mem::forget(Cable::plug(net, free, id, pid, &mut warnings)?);
    in_net(pid, || {
        let (links, eth) = (Links::open()?, index_of(&inner_name(free))?);
        settle(&links, eth, ends)?;
        // Se ele já sai para a internet por outra rede, continua por lá.
        ends.ends.iter().filter_map(|e| e.gateway).try_for_each(|g| unless_exists(links.add_default_route(eth, g)))
    })?;
    Ok(warnings)
}

/// O endereço físico e os da rede.
fn settle(links: &Links, eth: u32, net: &BridgeNet) -> io::Result<()> {
    links.set_mac(eth, net.mac)?;
    for end in &net.ends {
        links.add_address(eth, end.ip, end.prefix).doing(format_args!("usar o endereço {}", end.ip))?;
    }
    links.set_up(eth)
}

/// Tira o contêiner de uma rede. A internet passa a sair pela primeira das
/// que ficaram que tiver saída.
pub fn unplug_live(net: &Network, id: &str, pid: i32, left: &[BridgeNet]) -> io::Result<()> {
    Links::open()?.delete(&crate::network::cable_name(&net.name, id))?;
    let gateways = || left.iter().flat_map(|n| &n.ends).filter_map(|e| e.gateway);
    let next: Vec<IpAddr> = [gateways().find(IpAddr::is_ipv4), gateways().find(IpAddr::is_ipv6)].into_iter().flatten().collect();
    if next.is_empty() {
        return Ok(());
    }
    in_net(pid, || {
        let links = Links::open()?;
        // Só uma das interfaces alcança esse endereço; as outras recusam.
        let route = |gateway: &IpAddr| (0..64).filter_map(|n| index_of(&inner_name(n)).ok()).any(|i| unless_exists(links.add_default_route(i, *gateway)).is_ok());
        if next.iter().all(route) { Ok(()) } else { Err(super::sys::invalid("o contêiner ficou sem internet")) }
    })
}

impl Drop for Cable {
    fn drop(&mut self) {
        // Quando a rede do contêiner acaba, o kernel já leva o cabo junto.
        let _ = Links::open().and_then(|l| l.delete(&self.0));
    }
}

fn ensure_bridge(links: &Links, net: &Network, warnings: &mut Vec<String>) -> io::Result<u32> {
    let missing = || io::Error::new(io::ErrorKind::InvalidData, format!("a rede {} está sem endereço", net.name));
    let lanes = net.lanes();
    if lanes.is_empty() {
        return Err(missing());
    }
    let name = net.bridge_name();
    unless_exists(links.create_bridge(&name)).doing(format_args!("criar a rede {}", net.name))?;
    let index = index_of(&name)?;
    // Sem IPv6 na rede, o Linux ainda daria um endereço automático à bridge, e os contêineres alcançariam o computador por ele.
    let v6 = lanes.iter().any(|l| l.gateway.is_ipv6()) && net.has_gateway(true);
    let _ = std::fs::write(format!("/proc/sys/net/ipv6/conf/{name}/disable_ipv6"), if v6 { "0" } else { "1" });
    for lane in lanes.iter().filter(|l| net.has_gateway(l.gateway.is_ipv6())) {
        unless_exists(links.add_address(index, lane.gateway, lane.range.prefix)).doing(format_args!("dar o endereço {} à rede {}", lane.gateway, net.name))?;
    }
    links.set_up(index)?;

    for lane in &lanes {
        let v6 = lane.gateway.is_ipv6();
        // A parede vem antes da passagem.
        if let Err(e) = nft::ensure_rules(&name, lane.range, net.internal, net.is_sealed(v6), net.span()) {
            if net.internal {
                return Err(io::Error::new(e.kind(), format!("fechar a rede interna {}: {e}", net.name)));
            }
            warnings.push(format!("os contêineres da rede {} ficam sem internet: o kernel recusou a regra de saída ({e})", net.name));
        }
        if !net.internal {
            if v6 { forward_v6() } else { drop(std::fs::write("/proc/sys/net/ipv4/ip_forward", "1")) }
            allow_forward(&name, if v6 { "ip6tables" } else { "iptables" });
        }
    }
    Ok(index)
}

/// Repassar IPv6 faz o Linux ignorar os avisos do roteador, e o computador
/// perderia o próprio IPv6: quem os ouvia continua ouvindo.
fn forward_v6() {
    const ALL: &str = "/proc/sys/net/ipv6/conf";
    if std::fs::read_to_string(format!("{ALL}/all/forwarding")).is_ok_and(|v| v.trim() == "1") {
        return;
    }
    for card in std::fs::read_dir(ALL).into_iter().flatten().flatten() {
        let file = card.path().join("accept_ra");
        if std::fs::read_to_string(&file).is_ok_and(|v| v.trim() == "1") {
            let _ = std::fs::write(file, "2");
        }
    }
    let _ = std::fs::write(format!("{ALL}/all/forwarding"), "1");
}

/// Quando há `iptables` no computador, a cadeia FORWARD pode bloquear por
/// padrão (o Docker faz isso): libera o tráfego da nossa bridge.
fn allow_forward(bridge: &str, program: &str) {
    let Some(iptables) = ["/usr/sbin", "/sbin"].map(|dir| format!("{dir}/{program}")).into_iter().find(|p| Path::new(p).exists()) else { return };
    let run = |args: &[&str]| Command::new(&iptables).args(args).output().is_ok_and(|o| o.status.success());
    let out: &[&str] = &["-i", bridge, "-j", "ACCEPT"];
    let back: &[&str] = &["-o", bridge, "-m", "conntrack", "--ctstate", "RELATED,ESTABLISHED", "-j", "ACCEPT"];
    for rule in [out, back] {
        if !run(&[&["-C", "FORWARD"], rule].concat()) {
            run(&[&["-I", "FORWARD", "1"], rule].concat());
        }
    }
}

pub fn remove_bridge(name: &str) {
    let _ = Links::open().and_then(|l| l.delete(name));
    nft::remove_rules(name);
}

/// Liga a rede por dentro do contêiner.
pub fn configure_inside(nets: &[BridgeNet]) -> io::Result<()> {
    let links = Links::open()?;
    links.set_up(index_of("lo")?)?;
    for (i, net) in nets.iter().enumerate() {
        let eth = index_of(&inner_name(i))?;
        settle(&links, eth, net)?;
        // Para a internet, só pela primeira que tem saída.
        for gateway in net.ends.iter().filter_map(|e| e.gateway) {
            unless_exists(links.add_default_route(eth, gateway))?;
        }
    }
    Ok(())
}

/// Abre as portas publicadas e repassa para o contêiner até o processo acabar.
/// Abertas uma vez só: um reinício não perde a porta para outro programa.
/// `address` diz onde o contêiner está agora: trocar de rede muda isso.
pub fn publish(ports: &[PortSpec], address: impl Fn() -> Option<Ipv4Addr> + Send + Sync + 'static) -> io::Result<()> {
    let address = Arc::new(address);
    enum Open {
        Tcp(TcpListener),
        Udp(UdpSocket),
    }
    let mut open = Vec::new();
    for p in ports {
        let host: IpAddr = p.host_ip.parse().map_err(|_| super::sys::invalid(format!("endereço inválido: {}", p.host_ip)))?;
        let from = SocketAddr::new(host, p.host_port);
        let bound = if p.protocol == "udp" { UdpSocket::bind(from).map(Open::Udp) } else { TcpListener::bind(from).map(Open::Tcp) };
        let bound = bound.map_err(|e| match e.kind() {
            io::ErrorKind::AddrInUse => io::Error::new(e.kind(), format!("a porta {} já está em uso no computador", p.host_port)),
            _ => io::Error::new(e.kind(), format!("abrir a porta {}: {e}", p.host_port)),
        })?;
        let (address, port) = (address.clone(), p.container_port);
        open.push((bound, move || address().map(|ip| SocketAddr::from((ip, port)))));
    }
    for (socket, to) in open {
        // Ficam abertas até o processo acabar.
        std::mem::forget(match socket {
            Open::Tcp(listener) => Relay::tcp(listener, move |_| to())?,
            Open::Udp(socket) => Relay::udp(socket, move |_| to())?,
        });
    }
    Ok(())
}

/// Uma porta que repassa tudo o que chega. Fecha quando sai de uso.
pub struct Relay {
    socket: std::os::fd::OwnedFd,
    stop: Arc<AtomicBool>,
}

impl Relay {
    /// `to` escolhe o destino, sabendo quem chamou.
    pub fn tcp(listener: TcpListener, to: impl Fn(SocketAddr) -> Option<SocketAddr> + Send + Sync + 'static) -> io::Result<Relay> {
        let relay = Relay { socket: listener.as_fd().try_clone_to_owned()?, stop: Arc::default() };
        let stop = relay.stop.clone();
        std::thread::spawn(move || relay_tcp(&listener, &stop, Arc::new(to)));
        Ok(relay)
    }

    pub fn udp(socket: UdpSocket, to: impl Fn(SocketAddr) -> Option<SocketAddr> + Send + Sync + 'static) -> io::Result<Relay> {
        let relay = Relay { socket: socket.as_fd().try_clone_to_owned()?, stop: Arc::default() };
        let stop = relay.stop.clone();
        std::thread::spawn(move || relay_udp(Arc::new(socket), &stop, &to));
        Ok(relay)
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Acorda quem espera nela.
        unsafe { libc::shutdown(self.socket.as_raw_fd(), libc::SHUT_RDWR) };
    }
}

/// O começo do nome dos túneis. Diferente do das redes: a parede entre elas
/// não vale para ele.
const TUNNEL: &str = "rdtun";

/// Uma interface em que quem lê e escreve os pacotes é este programa. Some
/// quando o arquivo fecha.
pub fn open_tunnel(net: &Network, address: Ipv4Addr, span: Range, mtu: u32) -> io::Result<std::fs::File> {
    let file = std::fs::File::options().read(true).write(true).open("/dev/net/tun").doing("abrir /dev/net/tun (o Linux precisa do módulo tun)")?;
    let name = net.bridge_name().replacen("rdbr", TUNNEL, 1);
    let mut ask: libc::ifreq = unsafe { std::mem::zeroed() };
    for (to, from) in ask.ifr_name.iter_mut().zip(name.bytes().take(libc::IFNAMSIZ - 1)) {
        *to = from as libc::c_char;
    }
    ask.ifr_ifru.ifru_flags = (libc::IFF_TUN | libc::IFF_NO_PI) as libc::c_short;
    super::sys::check(unsafe { libc::ioctl(file.as_raw_fd(), libc::TUNSETIFF as _, &ask) }).doing("criar o túnel entre os servidores")?;
    let (links, index) = (Links::open()?, index_of(&name)?);
    links.set_mtu(index, mtu)?;
    unless_exists(links.add_address(index, address.into(), 32))?;
    links.set_up(index)?;
    unless_exists(links.add_direct_route(index, (span.base, span.prefix), address.into())).doing("criar o caminho até os outros servidores")?;
    // O retorno pode vir por outra interface: as visitas não podem ser descartadas por isso.
    let _ = std::fs::write(format!("/proc/sys/net/ipv4/conf/{name}/rp_filter"), "0");
    let _ = std::fs::write("/proc/sys/net/ipv4/ip_forward", "1");
    allow_forward(&name, "iptables");
    Ok(file)
}

/// Põe as regras na rede do processo `pid`. Nunca na do computador.
pub fn guard(pid: i32, rules: &nft::Wall) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let space = |who: &str| std::fs::metadata(format!("/proc/{who}/ns/net")).map(|m| m.ino());
    if space(&pid.to_string())? == space("self")? {
        return Err(super::sys::invalid("este contêiner usa a rede do computador"));
    }
    in_net(pid, || nft::guard(rules))
}

/// Faz o processo responder também por este endereço.
pub fn answer_for(pid: i32, ip: Ipv4Addr) -> io::Result<()> {
    in_net(pid, move || unless_exists(Links::open()?.add_address(index_of("lo")?, ip.into(), 32)))
}

/// Do computador para `to`, passando por um contêiner desta rede.
pub fn route_through(net: &Network, to: (IpAddr, u8), via: Ipv4Addr) -> io::Result<()> {
    unless_exists(Links::open()?.add_route(index_of(&net.bridge_name())?, via.into(), Some(to)))
}

fn relay_tcp(listener: &TcpListener, stop: &AtomicBool, to: Arc<impl Fn(SocketAddr) -> Option<SocketAddr> + Send + Sync + 'static>) {
    while !stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((client, from)) => {
                let to = to.clone();
                std::thread::spawn(move || {
                    // Um destino que não atende dá a vez ao próximo.
                    let server = (0..3).find_map(|_| TcpStream::connect_timeout(&to(from)?, Duration::from_secs(5)).ok());
                    server.map(|server| join(client, server))
                });
            }
            // Sem arquivos livres, por exemplo: tenta de novo sem girar à toa.
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

fn join(client: TcpStream, server: TcpStream) -> io::Result<()> {
    client.set_nodelay(true)?;
    server.set_nodelay(true)?;
    let copy = |mut from: TcpStream, mut to: TcpStream| {
        let _ = io::copy(&mut from, &mut to);
        let _ = to.shutdown(std::net::Shutdown::Write);
    };
    let (back_from, back_to) = (server.try_clone()?, client.try_clone()?);
    let back = std::thread::spawn(move || copy(back_from, back_to));
    copy(client, server);
    let _ = back.join();
    Ok(())
}

/// UDP não tem conexão: cada cliente ganha um canal próprio, que fecha depois
/// de um tempo sem uso.
fn relay_udp(socket: Arc<UdpSocket>, stop: &AtomicBool, to: &impl Fn(SocketAddr) -> Option<SocketAddr>) {
    const IDLE: Duration = Duration::from_secs(90);
    let clients: Arc<Mutex<HashMap<SocketAddr, Arc<UdpSocket>>>> = Arc::default();
    let mut buf = vec![0u8; 65536];
    // Fechar a porta nem sempre acorda quem espera em UDP.
    let _ = socket.set_read_timeout(Some(Duration::from_secs(5)));
    while !stop.load(Ordering::SeqCst) {
        let Ok((n, client)) = socket.recv_from(&mut buf) else { continue };
        let known = clients.lock().unwrap().get(&client).cloned();
        let channel = known.or_else(|| {
            let channel = Arc::new(UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?);
            channel.connect(to(client)?).ok()?;
            channel.set_read_timeout(Some(IDLE)).ok()?;
            clients.lock().unwrap().insert(client, channel.clone());
            let (socket, clients, answers) = (socket.clone(), clients.clone(), channel.clone());
            std::thread::spawn(move || {
                let mut buf = vec![0u8; 65536];
                while let Ok(n) = answers.recv(&mut buf) {
                    let _ = socket.send_to(&buf[..n], client);
                }
                clients.lock().unwrap().remove(&client);
            });
            Some(channel)
        });
        if let Some(channel) = channel {
            let _ = channel.send(&buf[..n]);
        }
    }
}
