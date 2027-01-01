//! O que alguém de fora pede para baixar não pode chegar nos programas deste
//! computador: eles confiam em quem está nele.

use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::sync::Arc;

use reqwest::blocking::ClientBuilder;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::redirect::Policy;
use reqwest::Url;

use crate::error::{Error, Result};

const WHY: &str = "só um administrador pode usar um endereço deste computador";

fn is_ours(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => ip.is_loopback() || ip.is_unspecified() || ip.is_link_local(),
        IpAddr::V6(ip) => ip.is_loopback() || ip.is_unspecified() || ip.segments()[0] & 0xffc0 == 0xfe80,
    }
}

/// Um endereço escrito em números não passa pela busca de nomes.
fn fits(url: &Url) -> bool {
    let host = url.host_str().unwrap_or_default().trim_matches(['[', ']']);
    host.parse().map_or(true, |ip| !is_ours(ip))
}

pub fn check(url: &str) -> Result<()> {
    match Url::parse(url) {
        Ok(url) if !fits(&url) => Err(Error::other(format!("{WHY}: {url}"))),
        _ => Ok(()),
    }
}

struct Names;

impl Resolve for Names {
    fn resolve(&self, name: Name) -> Resolving {
        let found = (name.as_str(), 0).to_socket_addrs().map(|all| all.filter(|a| !is_ours(a.ip())).collect::<Vec<SocketAddr>>());
        Box::pin(std::future::ready(match found {
            Ok(all) if all.is_empty() => Err(WHY.into()),
            Ok(all) => Ok(Box::new(all.into_iter()) as Addrs),
            Err(e) => Err(e.into()),
        }))
    }
}

/// Vale também para onde o outro lado mandar ir.
pub fn only(client: ClientBuilder) -> ClientBuilder {
    client.dns_resolver(Arc::new(Names)).redirect(Policy::custom(|step| {
        if !fits(step.url()) {
            step.error(WHY)
        } else if step.previous().len() > 10 {
            step.error("redirecionamentos demais")
        } else {
            step.follow()
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_of_this_computer() {
        for bad in ["http://127.0.0.1:5000/v2/", "http://127.9.9.9/", "http://2130706433/", "http://0x7f.1/", "http://0/", "http://[::1]/", "http://[::ffff:127.0.0.1]/", "http://169.254.169.254/latest", "http://[fe80::1]/"] {
            assert!(check(bad).is_err(), "{bad}");
        }
        for good in ["https://registry-1.docker.io/v2/", "http://10.0.0.5:5000/", "http://192.168.0.9/"] {
            assert!(check(good).is_ok(), "{good}");
        }
        assert!(only(reqwest::blocking::Client::builder()).build().unwrap().get("http://localhost:9/").send().is_err());
    }
}
