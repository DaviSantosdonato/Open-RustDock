//! A porta com criptografia: o `kubectl` só manda a chave por HTTPS. O
//! certificado é nosso, feito na primeira vez, e vai junto no arquivo que o
//! `kubectl` lê.

use std::net::{IpAddr, SocketAddr, TcpListener};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use rcgen::{date_time_ymd, BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair, KeyUsagePurpose, SanType};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::sign::CertifiedKey;
use rustls::ServerConfig;
use tokio::io::{copy, split, AsyncWriteExt};

/// É o `ring` que já vem no programa; a conversa não sai deste computador.
#[allow(deprecated)]
pub fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    rustls::crypto::ring::default_provider().into()
}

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

/// O certificado e a chave de um Secret. Recusa um par que não combina.
pub fn loaded(cert: &str, key: &str) -> Result<CertifiedKey> {
    let chain = CertificateDer::pem_slice_iter(cert.as_bytes()).collect::<std::result::Result<Vec<_>, _>>().context("ler o certificado")?;
    anyhow::ensure!(!chain.is_empty(), "não há certificado em tls.crt");
    let key = PrivateKeyDer::from_pem_slice(key.as_bytes()).context("ler a chave")?;
    Ok(CertifiedKey::from_der(chain, key, &provider())?)
}

/// Um certificado novo, assinado por este cluster, para estes endereços.
pub fn minted(authority_key: &str, addresses: &[IpAddr], names: &[&str]) -> Result<CertifiedKey> {
    let (cert, key) = signed(authority_key, addresses, names)?;
    Ok(CertifiedKey::from_der(vec![cert], key, &provider())?)
}

fn signed(authority_key: &str, addresses: &[IpAddr], names: &[&str]) -> Result<(CertificateDer<'static>, PrivateKeyDer<'static>)> {
    let issuer = Issuer::new(authority(), KeyPair::from_pem(authority_key)?);
    let mut p = CertificateParams::new(names.iter().map(|n| n.to_string()).collect::<Vec<_>>())?;
    p.subject_alt_names.extend(addresses.iter().map(|ip| SanType::IpAddress(*ip)));
    p.distinguished_name.push(DnType::CommonName, "open-rustdock");
    p.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    // O Python de hoje recusa um certificado que não diz quem o assinou.
    p.use_authority_key_identifier_extension = true;
    p.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    (p.not_before, p.not_after) = (date_time_ymd(2024, 1, 1), date_time_ymd(2124, 1, 1));
    let pair = KeyPair::generate()?;
    let cert = p.signed_by(&pair, &issuer)?;
    Ok((cert.der().clone(), PrivateKeyDer::from(PrivatePkcs8KeyDer::from(pair.serialize_der()))))
}

/// A identidade da API, nova a cada vez.
pub fn identity(authority_key: &str, addresses: &[IpAddr], names: &[&str]) -> Result<Arc<ServerConfig>> {
    let (cert, key) = signed(authority_key, addresses, names)?;
    let mut config = ServerConfig::builder_with_provider(provider()).with_safe_default_protocol_versions()?.with_no_client_auth().with_single_cert(vec![cert], key)?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

pub fn serve(listeners: Vec<TcpListener>, config: Arc<ServerConfig>, stop: Arc<AtomicBool>, found: impl Fn(UnixStream, SocketAddr) + Send + Sync + 'static) -> Result<()> {
    serve_from(listeners, config, stop, None, found)
}

/// Atende até `stop`. Quem chega vira um socket comum, já sem criptografia.
/// Com a pasta do time, aceita também as conexões que o aplicativo traz.
pub fn serve_from(listeners: Vec<TcpListener>, config: Arc<ServerConfig>, stop: Arc<AtomicBool>, team: Option<PathBuf>, found: impl Fn(UnixStream, SocketAddr) + Send + Sync + 'static) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().context("abrir a porta com criptografia")?;
    let (acceptor, found) = (tokio_rustls::TlsAcceptor::from(config), Arc::new(found));
    for listener in listeners {
        listener.set_nonblocking(true)?;
        let _inside = runtime.enter();
        let listener = tokio::net::TcpListener::from_std(listener)?;
        let (acceptor, found, team) = (acceptor.clone(), found.clone(), team.clone());
        runtime.spawn(async move {
            loop {
                let Ok((mut client, mut from)) = listener.accept().await else {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                };
                let (acceptor, found, team) = (acceptor.clone(), found.clone(), team.clone());
                tokio::spawn(async move {
                    let _ = client.set_nodelay(true);
                    if let Some(team) = team {
                        let Ok(Some(ip)) = tokio::time::timeout(Duration::from_secs(10), crate::team::bridge::origin(&team, &mut client, from)).await else { return };
                        from.set_ip(ip);
                    }
                    let Ok(Ok(client)) = tokio::time::timeout(Duration::from_secs(10), acceptor.accept(client)).await else { return };
                    let Ok((ours, theirs)) = UnixStream::pair() else { return };
                    let Ok(ours) = ours.set_nonblocking(true).and_then(|()| tokio::net::UnixStream::from_std(ours)) else { return };
                    found(theirs, from);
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
        assert!(minted(&pair.serialize_pem(), &[], &["*.loja.com"]).is_ok());
        // Certificado de um, chave de outro.
        let cert = authority().self_signed(&pair).unwrap().pem();
        assert!(loaded(&cert, &pair.serialize_pem()).is_ok());
        assert!(loaded(&cert, &KeyPair::generate().unwrap().serialize_pem()).is_err() && loaded("", "").is_err());
    }
}
