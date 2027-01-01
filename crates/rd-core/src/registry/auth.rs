//! Autorização: o registro recusa o primeiro pedido e diz onde conseguir a
//! permissão (Bearer), ou pede usuário e senha direto (Basic).

use std::collections::HashMap;
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use reqwest::header::{HeaderMap, AUTHORIZATION, WWW_AUTHENTICATE};
use serde::Deserialize;

use super::{network, RegistryClient};
use crate::error::{Error, Result};
use crate::reference::Reference;

pub struct Grant {
    pub header: String,
    pub until: Instant,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Challenge {
    Bearer { realm: String, service: Option<String> },
    Basic,
}

impl Challenge {
    pub fn read(headers: &HeaderMap) -> Option<Challenge> {
        let all = headers.get_all(WWW_AUTHENTICATE).iter().filter_map(|v| v.to_str().ok());
        let found: Vec<Challenge> = all.filter_map(Challenge::parse).collect();
        // Com os dois, o Bearer não manda a senha a cada pedido.
        let bearer = found.iter().position(|c| *c != Challenge::Basic).unwrap_or(0);
        found.into_iter().nth(bearer)
    }

    fn parse(text: &str) -> Option<Challenge> {
        let (scheme, rest) = text.trim().split_once(' ').unwrap_or((text.trim(), ""));
        if scheme.eq_ignore_ascii_case("basic") {
            return Some(Challenge::Basic);
        }
        if !scheme.eq_ignore_ascii_case("bearer") {
            return None;
        }
        let mut quoted = false;
        let fields = rest.split(|c| {
            quoted ^= c == '"';
            c == ',' && !quoted
        });
        let mut fields: HashMap<String, String> = fields
            .filter_map(|f| f.split_once('='))
            .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().trim_matches('"').to_string()))
            .collect();
        Some(Challenge::Bearer { realm: fields.remove("realm")?, service: fields.remove("service") })
    }
}

fn basic(user: &str, password: &str) -> String {
    format!("Basic {}", STANDARD.encode(format!("{user}:{password}")))
}

impl RegistryClient {
    pub(super) fn authorize(&self, r: &Reference, challenge: &Challenge, scope: &str) -> Result<Grant> {
        let creds = self.creds.get(&r.registry).map(|(user, password)| basic(&user, &password));
        let login = format!("entre com `rustdock login {}`", r.registry);
        let denied = |hint: String| Error::RegistryAuth { status: 401, what: r.registry.clone(), hint };
        let (realm, service) = match challenge {
            Challenge::Basic => {
                let header = creds.ok_or_else(|| denied(login))?;
                return Ok(Grant { header, until: Instant::now() + Duration::from_secs(3600) });
            }
            Challenge::Bearer { realm, service } => (realm, service),
        };
        if !realm.starts_with("https://") && !self.is_plain(r) {
            return Err(denied("o registro mandou enviar a senha por uma conexão sem proteção".into()));
        }
        self.check(realm)?;
        let mut query = Vec::new();
        query.extend(service.as_deref().map(|s| ("service", s)));
        query.extend((!scope.is_empty()).then_some(("scope", scope)));
        let mut request = self.http(&r.registry)?.get(realm).query(&query);
        let has_creds = creds.is_some();
        if let Some(header) = creds {
            request = request.header(AUTHORIZATION, header);
        }
        let response = request.send().map_err(|e| network(r, e))?;
        if matches!(response.status().as_u16(), 400 | 401 | 403) {
            return Err(denied(if has_creds { "usuário ou senha recusados".into() } else { login }));
        }
        let response = self.expect_ok(r, response, "autorização")?;

        #[derive(Deserialize)]
        struct Answer {
            token: Option<String>,
            access_token: Option<String>,
            expires_in: Option<u64>,
        }
        let answer: Answer = response.json().map_err(|e| network(r, e))?;
        let token = answer.token.or(answer.access_token).ok_or_else(|| Error::Registry("a autorização veio vazia".into()))?;
        // Um pouco antes do fim, para não vencer no meio de um pedido.
        let valid = answer.expires_in.unwrap_or(60).saturating_sub(10);
        Ok(Grant { header: format!("Bearer {token}"), until: Instant::now() + Duration::from_secs(valid) })
    }

    /// Confere se a conta guardada para o registro funciona.
    pub fn verify_login(&self, registry: &str) -> Result<()> {
        let r = Reference { registry: registry.into(), repository: String::new(), tag: None, digest: None };
        let ask = |grant: Option<String>| {
            self.check(&self.url(&r, ""))?;
            let request = self.http(registry)?.get(self.url(&r, ""));
            let request = if let Some(g) = grant { request.header(AUTHORIZATION, g) } else { request };
            request.send().map_err(|e| network(&r, e))
        };
        let response = ask(None)?;
        let Some(challenge) = Challenge::read(response.headers()) else {
            return self.expect_ok(&r, response, "entrada").map(drop);
        };
        let grant = self.authorize(&r, &challenge, "")?;
        if ask(Some(grant.header))?.status().is_success() {
            return Ok(());
        }
        Err(Error::RegistryAuth { status: 401, what: registry.into(), hint: "usuário ou senha recusados".into() })
    }
}
