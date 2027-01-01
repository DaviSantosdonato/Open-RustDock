//! OpenID Connect, pelo jeito feito para terminais (RFC 8628): a pessoa abre
//! um endereço da empresa no navegador e digita um código.

use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Context, Result};
use reqwest::blocking::{Client, RequestBuilder};
use serde::Deserialize;
use serde_json::{json, Value};

use super::{authorities, secure, Company, Person};

#[derive(Deserialize)]
struct Discovery {
    issuer: String,
    token_endpoint: String,
    #[serde(default)]
    device_authorization_endpoint: String,
    userinfo_endpoint: Option<String>,
    #[serde(default)]
    token_endpoint_auth_methods_supported: Vec<String>,
}

pub struct Provider {
    http: Client,
    company: Company,
    about: Discovery,
}

/// Uma entrada esperando a pessoa digitar o código.
pub struct Waiting {
    provider: Provider,
    device: String,
    every: Duration,
    next: Instant,
    pub until: Instant,
}

pub enum Step {
    Wait(u64),
    Done(Person),
}

fn answer(request: RequestBuilder, what: &str) -> Result<(bool, Value)> {
    let response = request.send().with_context(|| format!("falar com a empresa ({what})"))?;
    let good = response.status().is_success();
    let status = response.status();
    let mut text = String::new();
    std::io::Read::read_to_string(&mut std::io::Read::take(response, 1024 * 1024), &mut text).with_context(|| format!("ler a resposta da empresa ({what})"))?;
    Ok((good, serde_json::from_str(&text).with_context(|| format!("a empresa respondeu {status} sem JSON ({what})"))?))
}

fn complaint(v: &Value) -> String {
    let text = |name: &str| v[name].as_str().unwrap_or_default();
    format!("{} {}", text("error"), text("error_description")).trim().to_string()
}

impl Provider {
    pub fn open(company: &Company) -> Result<Provider> {
        let mut http = Client::builder().timeout(Duration::from_secs(15)).redirect(reqwest::redirect::Policy::none());
        for one in authorities(company)? {
            if let Ok(one) = reqwest::Certificate::from_der(&one) {
                http = http.add_root_certificate(one);
            }
        }
        let http = http.build()?;
        let address = company.address.trim_end_matches('/');
        let (good, found) = answer(http.get(format!("{address}/.well-known/openid-configuration")), "configuração")?;
        ensure!(good, "não há login OpenID em {address}");
        let about: Discovery = serde_json::from_value(found).with_context(|| format!("{address} não descreve um login OpenID"))?;
        ensure!(about.issuer.trim_end_matches('/') == address, "o endereço certo é {}", about.issuer);
        ensure!(!about.device_authorization_endpoint.is_empty(), "esse login não aceita a entrada por código (device authorization); ligue isso nele");
        [&about.device_authorization_endpoint, &about.token_endpoint].into_iter().chain(&about.userinfo_endpoint).try_for_each(|u| secure(u))?;
        Ok(Provider { http, company: company.clone(), about })
    }

    /// Um pedido em nome do nosso aplicativo.
    fn ask(&self, url: &str, fields: &[(&str, &str)], what: &str) -> Result<(bool, Value)> {
        let (client, secret) = (self.company.client.as_str(), self.company.secret.as_str());
        let mut fields = fields.to_vec();
        fields.push(("client_id", client));
        let mut request = self.http.post(url);
        if !secret.is_empty() {
            if self.about.token_endpoint_auth_methods_supported.iter().any(|m| m == "client_secret_post") {
                fields.push(("client_secret", secret));
            } else {
                request = request.basic_auth(client, Some(secret));
            }
        }
        answer(request.form(&fields), what)
    }

    /// Começa. Devolve o que mostrar para a pessoa.
    pub fn start(self) -> Result<(Waiting, Value)> {
        let (good, v) = self.ask(&self.about.device_authorization_endpoint, &[("scope", &self.company.scopes)], "código")?;
        ensure!(good, "a empresa recusou o pedido de código: {}", complaint(&v));
        let text = |name: &str| v[name].as_str().filter(|t| !t.is_empty()).with_context(|| format!("a resposta da empresa veio sem {name}"));
        let (device, code, url) = (text("device_code")?.to_string(), text("user_code")?, text("verification_uri").or_else(|_| text("verification_url"))?);
        secure(url)?;
        let whole = v["verification_uri_complete"].as_str().filter(|u| secure(u).is_ok());
        let every = v["interval"].as_u64().unwrap_or(5).clamp(1, 60);
        let lasts = v["expires_in"].as_u64().unwrap_or(600).clamp(30, 1800);
        let shown = json!({"code": code, "url": url, "whole": whole, "every": every, "lasts": lasts});
        let now = Instant::now();
        Ok((Waiting { provider: self, device, every: Duration::from_secs(every), next: now, until: now + Duration::from_secs(lasts) }, shown))
    }

    /// O `id_token` veio direto da empresa, por HTTPS, em resposta ao nosso
    /// pedido: o padrão aceita isso no lugar da assinatura (Core, 3.1.3.7).
    fn read(&self, tokens: &Value) -> Result<Person> {
        let token = tokens["id_token"].as_str().context("a empresa não mandou o id_token; o pedido precisa do escopo openid")?;
        let mut claims = claims(token)?;
        check(&claims, &self.about.issuer, &self.company.client, chrono::Utc::now().timestamp())?;
        let wanted = self.company.claim.as_str();
        if let (true, Some(url), Some(access)) = (claims.get(wanted).is_none() || name(&claims).is_none(), &self.about.userinfo_endpoint, tokens["access_token"].as_str()) {
            let (good, more) = answer(self.http.get(url).bearer_auth(access), "dados da pessoa")?;
            // De outra pessoa não serve.
            if good && more["sub"] == claims["sub"] {
                for (k, v) in more.as_object().into_iter().flatten() {
                    claims.as_object_mut().context("dados inválidos")?.entry(k.clone()).or_insert(v.clone());
                }
            }
        }
        let groups = match &claims[wanted] {
            Value::String(one) => vec![one.clone()],
            Value::Array(many) => many.iter().filter_map(|g| g.as_str().map(String::from)).collect(),
            _ => Vec::new(),
        };
        let name = name(&claims).context("a empresa não disse o nome da conta; peça o escopo profile ou email")?;
        Ok(Person { name, id: claims["sub"].as_str().unwrap_or_default().into(), groups })
    }
}

fn name(claims: &Value) -> Option<String> {
    ["preferred_username", "email", "nickname"].iter().find_map(|n| claims[*n].as_str()).filter(|n| !n.is_empty()).map(String::from)
}

fn claims(token: &str) -> Result<Value> {
    let middle = token.split('.').nth(1).context("id_token inválido")?;
    let bytes = rd_core::auth::decode_url(middle).context("id_token inválido")?;
    serde_json::from_slice(&bytes).context("id_token inválido")
}

fn check(claims: &Value, issuer: &str, client: &str, now: i64) -> Result<()> {
    ensure!(claims["iss"] == issuer, "a resposta não é da empresa configurada");
    let for_us = match &claims["aud"] {
        Value::Array(many) => many.iter().any(|a| a == client) && (many.len() == 1 || claims["azp"] == client),
        one => one == client,
    };
    ensure!(for_us, "a resposta da empresa é para outro aplicativo");
    ensure!(claims["exp"].as_f64().is_some_and(|e| e as i64 > now - 60), "a resposta da empresa já venceu; confira o relógio do servidor");
    ensure!(claims["sub"].as_str().is_some_and(|s| !s.is_empty()), "a resposta da empresa não diz quem é a pessoa");
    Ok(())
}

impl Waiting {
    /// Pergunta se a pessoa já entrou, sem passar do ritmo que a empresa pede.
    pub fn poll(&mut self) -> Result<Step> {
        let now = Instant::now();
        ensure!(now < self.until, "o código venceu; comece de novo");
        if now < self.next {
            return Ok(Step::Wait((self.next - now).as_secs() + 1));
        }
        self.next = now + self.every;
        let fields = [("grant_type", "urn:ietf:params:oauth:grant-type:device_code"), ("device_code", self.device.as_str())];
        let (good, v) = self.provider.ask(&self.provider.about.token_endpoint, &fields, "entrada")?;
        if good {
            return Ok(Step::Done(self.provider.read(&v)?));
        }
        match v["error"].as_str().unwrap_or_default() {
            "authorization_pending" => {}
            "slow_down" => self.every += Duration::from_secs(5),
            "access_denied" => bail!("a entrada foi recusada na página da empresa"),
            "expired_token" => bail!("o código venceu; comece de novo"),
            _ => bail!("a empresa recusou a entrada: {}", complaint(&v)),
        }
        self.next = now + self.every;
        Ok(Step::Wait(self.every.as_secs()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_answer_for_us() {
        let good = json!({"iss": "https://e", "aud": "nos", "exp": 1000, "sub": "7"});
        assert!(check(&good, "https://e", "nos", 900).is_ok());
        for (name, value) in [("iss", json!("https://outra")), ("aud", json!("outro")), ("aud", json!(["nos", "outro"])), ("aud", json!([])), ("exp", json!(800)), ("exp", Value::Null), ("sub", json!(""))] {
            let mut bad = good.clone();
            bad[name] = value;
            assert!(check(&bad, "https://e", "nos", 900).is_err(), "{bad}");
        }
        assert_eq!(claims("x.eyJzdWIiOiI3In0.y").unwrap()["sub"], "7");
        assert!(claims("x").is_err() && claims("a.!!.b").is_err());
    }
}
