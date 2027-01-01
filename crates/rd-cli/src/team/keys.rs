//! As chaves do time: um certificado nosso para cada pessoa e um para o motor.
//! É o mesmo jeito do Docker (`DOCKER_TLS_VERIFY`), então os programas dele
//! funcionam sem nada a mais.

use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result};
use chrono::Datelike;
use rcgen::{date_time_ymd, BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair, KeyUsagePurpose, SanType};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::server::WebPkiClientVerifier;
use rustls::{RootCertStore, ServerConfig};

use super::{keep_secret, print, Config};

fn authority() -> CertificateParams {
    let mut p = CertificateParams::default();
    p.distinguished_name.push(DnType::CommonName, "open-rustdock-time");
    p.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    p.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    // Datas fixas: a mesma chave refaz sempre o mesmo emissor.
    (p.not_before, p.not_after) = (date_time_ymd(2024, 1, 1), date_time_ymd(2124, 1, 1));
    p
}

/// O certificado e a chave que assina, feitos na primeira vez.
fn own_authority(root: &Path) -> Result<(String, KeyPair)> {
    let (cert, key) = (root.join("ca.pem"), root.join("ca-key.pem"));
    std::fs::create_dir_all(root)?;
    let mut made = None;
    rd_core::store::locked(&root.join("ca.lock"), || {
        made = Some((|| {
            if !(cert.is_file() && key.is_file()) {
                let pair = KeyPair::generate()?;
                let text = authority().self_signed(&pair)?.pem();
                keep_secret(&key, pair.serialize_pem().as_bytes())?;
                keep_secret(&cert, text.as_bytes())?;
            }
            Ok((std::fs::read_to_string(&cert)?, KeyPair::from_pem(&std::fs::read_to_string(&key)?)?))
        })());
        Ok(())
    })?;
    made.context("nada foi feito")?
}

fn day(p: &mut CertificateParams, days: u32) -> chrono::NaiveDate {
    // Um dia de folga, para relógios atrasados.
    let today = chrono::Utc::now().date_naive();
    let (from, to) = (today - chrono::Days::new(1), today + chrono::Days::new(days.into()));
    let ymd = |d: chrono::NaiveDate| date_time_ymd(d.year(), d.month() as u8, d.day() as u8);
    (p.not_before, p.not_after) = (ymd(from), ymd(to + chrono::Days::new(1)));
    to
}

/// Os endereços por onde dá para chegar neste computador.
pub fn addresses(root: &Path, config: &Config) -> Vec<String> {
    let mut all = vec!["localhost".to_string(), "127.0.0.1".into()];
    if config.open {
        all.extend(std::fs::read_to_string("/proc/sys/kernel/hostname").ok().map(|h| h.trim().to_string()).filter(|h| !h.is_empty()));
        all.extend(own_ips().iter().chain(&super::bridge::ips(root)).map(ToString::to_string));
    }
    all.extend(config.names.iter().cloned());
    let mut seen = std::collections::BTreeSet::new();
    all.retain(|a| seen.insert(a.clone()));
    all
}

/// O endereço para dizer a quem está em outro computador.
pub fn usual_address(root: &Path, config: &Config) -> Option<String> {
    addresses(root, config).into_iter().skip(2).last()
}

fn own_ips() -> Vec<Ipv4Addr> {
    let mut found = Vec::new();
    unsafe {
        let mut first = std::ptr::null_mut();
        if libc::getifaddrs(&mut first) != 0 {
            return found;
        }
        let mut at = first;
        while let Some(one) = at.as_ref() {
            if one.ifa_addr.as_ref().is_some_and(|a| i32::from(a.sa_family) == libc::AF_INET) {
                let ip = Ipv4Addr::from(u32::from_be((*one.ifa_addr.cast::<libc::sockaddr_in>()).sin_addr.s_addr));
                // As redes dos contêineres não servem para chegar aqui.
                let name = std::ffi::CStr::from_ptr(one.ifa_name).to_string_lossy();
                if !ip.is_loopback() && !Path::new("/sys/class/net").join(&*name).join("bridge").exists() {
                    found.push(ip);
                }
            }
            at = one.ifa_next;
        }
        libc::freeifaddrs(first);
    }
    found
}

/// Uma chave de pessoa. Aqui só fica o resumo dela.
pub struct Made {
    pub ca: String,
    pub cert: String,
    pub key: String,
    pub print: String,
    pub until: String,
}

/// O certificado da nossa autoridade, para conferir com quem se fala.
pub fn own_print(root: &Path) -> Result<String> {
    Ok(print(own_authority(root)?.0.trim().as_bytes()))
}

pub fn make(root: &Path, name: &str, days: u32) -> Result<Made> {
    let (ca, ca_key) = own_authority(root)?;
    let mut p = CertificateParams::default();
    p.distinguished_name.push(DnType::CommonName, name);
    p.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    // O Python de hoje recusa um certificado que não diz quem o assinou.
    p.use_authority_key_identifier_extension = true;
    p.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
    let until = day(&mut p, days);
    let pair = KeyPair::generate()?;
    let cert = p.signed_by(&pair, &Issuer::new(authority(), ca_key))?;
    Ok(Made { ca, cert: cert.pem(), key: pair.serialize_pem(), print: print(cert.der()), until: until.format("%Y-%m-%d").to_string() })
}

/// Faz a chave e a deixa em `folder`.
pub fn for_user(root: &Path, name: &str, days: u32, folder: &Path, config: &Config) -> Result<(String, String)> {
    let made = make(root, name, days)?;
    let until = chrono::NaiveDate::parse_from_str(&made.until, "%Y-%m-%d")?;
    let address = usual_address(root, config).unwrap_or_else(|| "localhost".into());
    let port = config.port;
    let help = format!(
        "Chave de {name} para o Open RustDock\n\nEsta pasta vale como uma senha: não mande por grupo nem guarde em lugar público.\nVale até {}.\n\nCom o programa docker, no Linux ou no macOS:\n\n  export DOCKER_HOST=tcp://{address}:{port} DOCKER_TLS_VERIFY=1 DOCKER_CERT_PATH=\"$PWD\"\n  docker ps\n\nNo PowerShell do Windows:\n\n  $env:DOCKER_HOST=\"tcp://{address}:{port}\"; $env:DOCKER_TLS_VERIFY=\"1\"; $env:DOCKER_CERT_PATH=\"$PWD\"\n  docker ps\n\nSe {address} não for o endereço certo, pergunte a quem cuida do servidor.\n",
        until.format("%d/%m/%Y")
    );
    let saved = (|| {
        keep_secret(&folder.join("ca.pem"), made.ca.as_bytes())?;
        keep_secret(&folder.join("cert.pem"), made.cert.as_bytes())?;
        keep_secret(&folder.join("key.pem"), made.key.as_bytes())?;
        keep_secret(&folder.join("LEIA-ME.txt"), help.as_bytes())
    })();
    if saved.is_err() {
        let _ = std::fs::remove_dir_all(folder);
    }
    saved.with_context(|| format!("guardar a chave em {}", folder.display()))?;
    Ok((made.print, made.until))
}

/// O certificado que assina os outros. Não é segredo.
pub fn own_ca(root: &Path) -> Result<String> {
    Ok(own_authority(root)?.0)
}

/// Um certificado novo para este servidor, com todos os endereços dele.
pub fn identity(root: &Path, config: &Config) -> Result<(CertificateDer<'static>, PrivateKeyDer<'static>)> {
    let (_, ca_key) = own_authority(root)?;
    let mut p = CertificateParams::default();
    p.distinguished_name.push(DnType::CommonName, "open-rustdock");
    p.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    p.use_authority_key_identifier_extension = true;
    p.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    for address in addresses(root, config) {
        p.subject_alt_names.push(match address.parse::<IpAddr>() {
            Ok(ip) => SanType::IpAddress(ip),
            Err(_) => SanType::DnsName(address.as_str().try_into()?),
        });
    }
    day(&mut p, 3650);
    let pair = KeyPair::generate()?;
    let cert = p.signed_by(&pair, &Issuer::new(authority(), ca_key))?;
    Ok((cert.der().clone(), PrivateKeyDer::from(PrivatePkcs8KeyDer::from(pair.serialize_der()))))
}

/// O lado do motor. Só passa daqui quem tem uma chave assinada por nós ou,
/// com o login da empresa, quem não tem nenhuma e vai pedir uma.
pub fn server(root: &Path, config: &Config, login: bool) -> Result<Arc<ServerConfig>> {
    let (cert, key) = identity(root, config)?;
    let ca = own_ca(root)?;
    let mut roots = RootCertStore::empty();
    for one in <rustls::pki_types::CertificateDer as rustls::pki_types::pem::PemObject>::pem_slice_iter(ca.as_bytes()) {
        roots.add(one.map_err(|e| anyhow::anyhow!("ca.pem estragado: {e}"))?)?;
    }
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let verifier = WebPkiClientVerifier::builder_with_provider(roots.into(), provider.clone());
    let verifier = if login { verifier.allow_unauthenticated() } else { verifier }.build()?;
    let mut config = ServerConfig::builder_with_provider(provider).with_safe_default_protocol_versions()?.with_client_cert_verifier(verifier).with_single_cert(vec![cert], key)?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}
