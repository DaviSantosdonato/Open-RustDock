//! A porta com criptografia: o `kubectl` só manda a chave por HTTPS. O
//! certificado é nosso, feito na primeira vez, e vai junto no arquivo que o
//! `kubectl` lê.

use std::net::{IpAddr, TcpListener};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use rcgen::{date_time_ymd, BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair, KeyUsagePurpose, SanType};
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::ServerConfig;
use tokio::io::{copy, split, AsyncWriteExt};

fn authority() -> CertificateParams {
    let mut p = CertificateParams::default();
    p.distinguished_name.push(DnType::CommonName, "open-rustdock-kubernetes");
    p.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    p.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    // Datas fixas: a mesma chave refaz sempre o mesmo emissor.
    (p.not_before, p.not_after) = (date_time_ymd(2024, 1, 1), date_time_ymd(2124, 1, 1));
    p
}

/// A chave que assina, sempre a mesma, e o certificado dela.
pub fn own_authority(dir: &Path) -> Result<(String, String)> {
    let (cert, key) = (dir.join("ca.crt"), dir.join("ca.key"));
    if let (Ok(cert), Ok(key)) = (std::fs::read_to_string(&cert), std::fs::read_to_string(&key)) {
        return Ok((cert, key));
    }
    let pair = KeyPair::generate()?;
    let text = authority().self_signed(&pair)?.pem();
    super::keep_secret(&key, pair.serialize_pem().as_bytes())?;
    super::keep_secret(&cert, text.as_bytes())?;
    Ok((text, pair.serialize_pem()))
}

/// Um certificado novo a cada vez, para estes endereços.
pub fn identity(authority_key: &str, addresses: &[IpAddr], names: &[&str]) -> Result<Arc<ServerConfig>> {
    let issuer = Issuer::new(authority(), KeyPair::from_pem(authority_key)?);
    let mut p = CertificateParams::new(names.iter().map(|n| n.to_string()).collect::<Vec<_>>())?;
    p.subject_alt_names.extend(addresses.iter().map(|ip| SanType::IpAddress(*ip)));
    p.distinguished_name.push(DnType::CommonName, "kube-apiserver");
    p.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    p.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    (p.not_before, p.not_after) = (date_time_ymd(2024, 1, 1), date_time_ymd(2124, 1, 1));
    let pair = KeyPair::generate()?;
    let cert = p.signed_by(&pair, &issuer)?;
    let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(pair.serialize_der()));
    // É o `ring` que já vem no programa; a conversa não sai deste computador.
    #[allow(deprecated)]
    let mut config = ServerConfig::builder_with_provider(rustls::crypto::ring::default_provider().into()).with_safe_default_protocol_versions()?.with_no_client_auth().with_single_cert(vec![cert.der().clone()], key)?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

/// Atende até `stop`. Quem chega vira um socket comum, já sem criptografia.
pub fn serve(listeners: Vec<TcpListener>, config: Arc<ServerConfig>, stop: Arc<AtomicBool>, found: impl Fn(UnixStream) + Send + Sync + 'static) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().context("abrir a API do cluster")?;
    let (acceptor, found) = (tokio_rustls::TlsAcceptor::from(config), Arc::new(found));
    for listener in listeners {
        listener.set_nonblocking(true)?;
        let _inside = runtime.enter();
        let listener = tokio::net::TcpListener::from_std(listener)?;
        let (acceptor, found) = (acceptor.clone(), found.clone());
        runtime.spawn(async move {
            loop {
                let Ok((client, _)) = listener.accept().await else {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                };
                let (acceptor, found) = (acceptor.clone(), found.clone());
                tokio::spawn(async move {
                    let _ = client.set_nodelay(true);
                    let Ok(Ok(client)) = tokio::time::timeout(Duration::from_secs(10), acceptor.accept(client)).await else { return };
                    let Ok((ours, theirs)) = UnixStream::pair() else { return };
                    let Ok(ours) = ours.set_nonblocking(true).and_then(|()| tokio::net::UnixStream::from_std(ours)) else { return };
                    found(theirs);
                    let ((mut from, mut to), (mut read, mut write)) = (split(client), ours.into_split());
                    // Quando um dos lados sai, acabou: quem espera do outro lado precisa saber.
                    tokio::select! {
                        _ = copy(&mut from, &mut write) => {}
                        _ = copy(&mut read, &mut to) => drop(to.shutdown().await),
                    }
                });
            }
        });
    }
    std::thread::spawn(move || {
        while !stop.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(200));
        }
        // Um instante para as últimas respostas saírem.
        runtime.shutdown_timeout(Duration::from_secs(1));
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn makes_valid_certificates() {
        let pair = KeyPair::generate().unwrap();
        assert!(authority().self_signed(&pair).unwrap().pem().starts_with("-----BEGIN CERTIFICATE"));
        assert!(identity(&pair.serialize_pem(), &["127.0.0.1".parse().unwrap()], &["localhost"]).is_ok());
    }
}
