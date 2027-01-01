//! A porta do time: a mesma API, com criptografia, para quem tem uma chave.

use std::collections::HashMap;
use std::io::Write;
use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use anyhow::Result;
use rustls::ServerConfig;
use tokio::io::{copy, split, AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::Semaphore;

use super::entrance::{self, Entrance};
use super::http::Conn;
use super::{attend, Api};
use crate::hub::State;
use crate::team::{bridge, keys, record, Config, Role, Team, Who};

const EVERY: Duration = Duration::from_millis(300);

struct Door {
    api: Arc<Api>,
    team: Team,
    tls: RwLock<Arc<ServerConfig>>,
    /// Quantos podem estar se apresentando ao mesmo tempo.
    hello: Semaphore,
    /// Quando cada chave recusada foi anotada, para não encher o histórico.
    refused: Mutex<HashMap<String, Instant>>,
    entrance: Entrance,
    /// Quantos sem chave podem estar aqui ao mesmo tempo.
    strangers: Semaphore,
}

/// Liga e desliga conforme o que está pedido no arquivo.
pub fn watch(api: &Arc<Api>) {
    let team = Team::of(&api.engine);
    let say = |state: &str, error: String, asked: &str| team.save_state(&State { state: state.into(), error, asked: asked.into(), engine: std::process::id() });
    let mut failed: Option<Config> = None;
    loop {
        let config = team.config();
        if !config.on {
            failed = None;
            say("off", String::new(), &config.asked);
        } else if failed.as_ref() != Some(&config) {
            let ip = if config.open { Ipv4Addr::UNSPECIFIED } else { Ipv4Addr::LOCALHOST };
            let ready = TcpListener::bind((ip, config.port)).map_err(|e| match e.kind() {
                std::io::ErrorKind::AddrInUse => format!("a porta {} do computador já está em uso; escolha outra com `rustdock team on --porta 2377`", config.port),
                _ => format!("não deu para atender na porta {}: {e}", config.port),
            });
            let done = ready.and_then(|listener| open(api, &team, listener, &config, || say("on", String::new(), &config.asked)).map_err(|e| format!("{e:#}")));
            if let Err(why) = done {
                say("error", why, &config.asked);
                failed = Some(config);
            } else {
                continue;
            }
        }
        std::thread::sleep(EVERY);
    }
}

/// Atende até o pedido mudar. Aí todas as conexões caem.
fn open(api: &Arc<Api>, team: &Team, listener: TcpListener, config: &Config, ready: impl FnOnce()) -> Result<()> {
    listener.set_nonblocking(true)?;
    let mut addresses = keys::addresses(&team.root, config);
    let mut login = team.company().is_some();
    let door = Arc::new(Door {
        api: api.clone(),
        team: Team { root: team.root.clone() },
        tls: RwLock::new(keys::server(&team.root, config, login)?),
        hello: Semaphore::new(128),
        refused: Mutex::default(),
        entrance: Entrance::default(),
        strangers: Semaphore::new(32),
    });
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
    let listener = {
        let _inside = runtime.enter();
        tokio::net::TcpListener::from_std(listener)?
    };
    let its = door.clone();
    runtime.spawn(async move {
        loop {
            match listener.accept().await {
                Ok((client, from)) => drop(tokio::spawn(welcome(its.clone(), client, from))),
                Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
            }
        }
    });
    ready();
    let mut turns = 0;
    while team.config() == *config {
        std::thread::sleep(EVERY);
        turns += 1;
        // O computador pode ganhar outro endereço: o certificado acompanha.
        let wanted = team.company().is_some();
        if wanted != login || turns % 20 == 0 && keys::addresses(&team.root, config) != addresses {
            if let Ok(new) = keys::server(&team.root, config, wanted) {
                (addresses, login) = (keys::addresses(&team.root, config), wanted);
                *door.tls.write().unwrap() = new;
            }
        }
    }
    runtime.shutdown_timeout(Duration::from_secs(1));
    Ok(())
}

async fn welcome(door: Arc<Door>, mut client: TcpStream, from: SocketAddr) {
    let _ = client.set_nodelay(true);
    let Ok(Some(from)) = tokio::time::timeout(Duration::from_secs(10), bridge::origin(&door.team.root, &mut client, from)).await else { return };
    let from = from.to_string();
    // Outro nome para a conexão, para notar quando ela acaba de vez.
    let Ok(client) = client.into_std() else { return };
    let Ok(Ok(line)) = client.try_clone().map(TcpStream::from_std) else { return };
    let Ok(client) = TcpStream::from_std(client) else { return };
    let acceptor = tokio_rustls::TlsAcceptor::from(door.tls.read().unwrap().clone());
    let Ok(turn) = door.hello.acquire().await else { return };
    let Ok(Ok(client)) = tokio::time::timeout(Duration::from_secs(10), acceptor.accept(client)).await else { return };
    drop(turn);
    let Some(key) = client.get_ref().1.peer_certificates().and_then(|c| c.first()).map(|c| crate::team::print(c)) else {
        // A empresa pode demorar a responder, mas ninguém fica aqui para sempre.
        let Ok(_turn) = door.strangers.try_acquire() else { return };
        let _ = tokio::time::timeout(Duration::from_secs(60), stranger(&door, client, from)).await;
        return;
    };
    let who = door.team.who(&key, &from);

    let Ok((ours, theirs)) = UnixStream::pair() else { return };
    let Ok(Ok(ours)) = ours.set_nonblocking(true).map(|()| tokio::net::UnixStream::from_std(ours)) else { return };
    let (its, its_key, its_who) = (door.clone(), key.clone(), who.clone());
    std::thread::spawn(move || match its_who {
        Some(who) => {
            its.team.note_seen(&who.name);
            if let Ok(conn) = Conn::of(theirs, who.clone()) {
                attend(&its.api, conn, || its.team.who(&its_key, &who.from));
            }
        }
        None => refuse(&its, theirs, &its_key, &from),
    });

    let ((mut from_client, mut to_client), (mut from_engine, mut to_engine)) = (split(client), ours.into_split());
    let up = async {
        // Um fim sem despedida é alguém que caiu.
        if copy(&mut from_client, &mut to_engine).await.is_err() {
            return;
        }
        // Despediu-se, mas pode estar esperando a resposta. O `docker run -i`
        // fecha assim a entrada do programa.
        let _ = to_engine.shutdown().await;
        let _ = line.peek(&mut [0]).await;
    };
    let down = async {
        let _ = copy(&mut from_engine, &mut to_client).await;
        let _ = to_client.shutdown().await;
    };
    // Quem foi bloqueado, apagado ou mudou de papel sai na hora, até de um
    // terminal aberto.
    let changed = async {
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            if who.as_ref().is_some_and(|w| door.team.who(&key, &w.from).as_ref() != Some(w)) {
                return;
            }
        }
    };
    tokio::select! {
        () = up => {}
        () = down => {}
        () = changed => {}
    }
}

/// Sem chave: só dá para pedir uma, pelo login da empresa.
async fn stranger(door: &Arc<Door>, client: tokio_rustls::server::TlsStream<TcpStream>, from: String) {
    if door.team.company().is_none() {
        return;
    }
    let Ok((ours, theirs)) = UnixStream::pair() else { return };
    let Ok(Ok(ours)) = ours.set_nonblocking(true).map(|()| tokio::net::UnixStream::from_std(ours)) else { return };
    let its = door.clone();
    std::thread::spawn(move || its.entrance.attend(its.api.engine.store.root(), &its.team, theirs, &from));
    let ((from_client, mut to_client), (mut from_engine, mut to_engine)) = (split(client), ours.into_split());
    let up = async {
        let _ = copy(&mut from_client.take(entrance::MOST_BYTES), &mut to_engine).await;
        let _ = to_engine.shutdown().await;
        std::future::pending::<()>().await;
    };
    let down = async {
        let _ = copy(&mut from_engine, &mut to_client).await;
        let _ = to_client.shutdown().await;
    };
    tokio::select! {
        () = up => {}
        () = down => {}
    }
}

/// A chave é nossa, mas não vale mais.
fn refuse(door: &Door, mut stream: UnixStream, key: &str, from: &str) {
    let name = door.team.users().ok().and_then(|users| users.into_iter().find(|(_, u)| u.key == key)).map_or("chave antiga".to_string(), |(name, _)| name);
    let hired = door.team.users().ok().and_then(|users| users.get(&name).map(|u| !u.company.is_empty())).unwrap_or_default();
    let fresh = {
        let mut refused = door.refused.lock().unwrap();
        refused.retain(|_, when| when.elapsed() < Duration::from_secs(60));
        refused.insert(key.into(), Instant::now()).is_none()
    };
    if fresh {
        let who = Who { name, role: Role::Leitor, team: String::new(), from: from.into() };
        record::write(door.api.engine.store.root(), &who, "entrar", "", "negado", "a chave não vale mais");
    }
    // Responder antes de ler derrubaria a conexão no meio do pedido.
    if let Ok(mut conn) = stream.try_clone().and_then(Conn::new) {
        let _ = conn.next_request();
        let _ = conn.json(403, &serde_json::json!({"message": if hired { "a sua chave não vale mais aqui; entre de novo com rustdock team login" } else { "a sua chave não vale mais aqui; peça outra a quem cuida do servidor" }}));
    }
    let _ = stream.flush();
}
