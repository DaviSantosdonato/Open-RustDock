//! O login da empresa: a pessoa entra com a conta que já tem lá e recebe uma
//! chave que dura poucas horas. Os grupos dela dizem o papel e a equipe.

#[cfg(target_os = "linux")]
pub mod ldap;
#[cfg(target_os = "linux")]
pub mod oidc;

use anyhow::{bail, ensure, Context, Result};
use clap::ValueEnum;
use rd_core::vault::Vault;
use serde::{Deserialize, Serialize};

use super::{good_team, Role, Team};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    #[default]
    Oidc,
    Ldap,
}

/// O que um grupo da empresa vale aqui.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rule {
    /// `*` é qualquer pessoa da empresa.
    pub group: String,
    pub role: Role,
    pub team: String,
}

impl std::str::FromStr for Rule {
    type Err = anyhow::Error;

    /// `GRUPO=papel` ou `GRUPO=papel:equipe`. Um nome do LDAP também tem `=`.
    fn from_str(text: &str) -> Result<Rule> {
        let (group, given) = text.rsplit_once('=').context("escreva como GRUPO=operador ou GRUPO=operador:equipe")?;
        let (role, team) = given.split_once(':').unwrap_or((given, ""));
        ensure!(!group.trim().is_empty(), "falta o nome do grupo antes do =");
        let role = Role::from_str(role, true).map_err(|_| anyhow::anyhow!("não existe o papel {role}; use leitor, operador ou administrador"))?;
        good_team(team)?;
        Ok(Rule { group: group.trim().into(), role, team: team.into() })
    }
}

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Company {
    pub kind: Kind,
    pub address: String,
    /// O segredo do aplicativo (OIDC) ou a senha da conta de consulta (LDAP).
    pub secret: String,
    /// Uma autoridade de certificados que o sistema não conhece.
    pub ca: String,
    pub hours: u32,
    pub rules: Vec<Rule>,

    pub client: String,
    pub scopes: String,
    /// O campo que traz os grupos.
    pub claim: String,

    pub base: String,
    pub account: String,
    /// O campo com o nome que a pessoa digita.
    pub attribute: String,
}

/// Alguém que a empresa confirmou.
#[derive(Debug, PartialEq)]
pub struct Person {
    pub name: String,
    /// O que nunca muda, mesmo que troquem o nome da conta.
    pub id: String,
    pub groups: Vec<String>,
}

/// `cn=ti,ou=grupos,dc=x` também atende por `ti`.
fn short(group: &str) -> Option<&str> {
    let (field, value) = group.split(',').next()?.split_once('=')?;
    field.trim().eq_ignore_ascii_case("cn").then(|| value.trim())
}

impl Company {
    /// De onde são as pessoas. Trocar de empresa invalida as chaves da outra.
    pub fn mark(&self) -> String {
        format!("{} ", self.address)
    }

    /// Vale a primeira regra que servir. Sem nenhuma, não entra.
    pub fn place(&self, groups: &[String]) -> Option<&Rule> {
        self.rules.iter().find(|r| {
            r.group == "*" || groups.iter().any(|g| match self.kind {
                Kind::Oidc => *g == r.group,
                Kind::Ldap => g.eq_ignore_ascii_case(&r.group) || short(g).is_some_and(|s| s.eq_ignore_ascii_case(&r.group)),
            })
        })
    }

    pub fn check(&self) -> Result<()> {
        ensure!(!self.rules.is_empty(), "diga quem entra, com --grupo GRUPO=papel (ou --grupo '*=leitor' para qualquer pessoa da empresa)");
        ensure!((1..=720).contains(&self.hours), "a chave vale de 1 a 720 horas");
        match self.kind {
            Kind::Oidc => secure(&self.address),
            Kind::Ldap if self.address.starts_with("ldaps://") || self.address.starts_with("ldap://") => Ok(()),
            Kind::Ldap => bail!("escreva o endereço como ldaps://servidor ou ldap://servidor"),
        }
    }
}

/// Só por HTTPS, a não ser com um programa deste computador.
pub fn secure(url: &str) -> Result<()> {
    let url = reqwest::Url::parse(url).with_context(|| format!("endereço inválido: {url}"))?;
    let here = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    ensure!(url.scheme() == "https" || url.scheme() == "http" && here, "o endereço precisa começar com https://: {url}");
    Ok(())
}

/// O nome daqui: o começo do e-mail, em minúsculas.
#[cfg(any(target_os = "linux", test))]
fn local_name(name: &str) -> Result<String> {
    let name = name.split('@').next().unwrap_or_default().to_lowercase();
    ensure!(super::good_name(&name), "a conta {name} tem letras que não servem aqui; use só letras sem acento, números, ponto, traço ou _");
    Ok(name)
}

/// A chave pronta para entregar.
#[cfg(target_os = "linux")]
pub struct Entry {
    pub key: super::keys::Made,
    pub name: String,
    pub role: Role,
    pub team: String,
}

impl Team {
    pub fn company(&self) -> Option<Company> {
        self.read::<Option<Company>>("company.json").ok().flatten()
    }

    /// Com o segredo aberto, para falar com a empresa.
    pub fn open_company(&self) -> Result<Option<Company>> {
        let Some(mut company) = self.company() else { return Ok(None) };
        if !company.secret.is_empty() {
            company.secret = String::from_utf8(self.vault()?.unseal("login da empresa", &company.secret)?)?;
        }
        Ok(Some(company))
    }

    fn vault(&self) -> Result<Vault> {
        Ok(Vault::open(self.root.parent().context("pasta do time sem lugar")?)?)
    }

    pub fn set_company(&self, company: Option<&Company>) -> Result<()> {
        let mut company = company.cloned();
        if let Some(c) = company.as_mut().filter(|c| !c.secret.is_empty()) {
            c.secret = self.vault()?.seal("login da empresa", c.secret.as_bytes())?;
        }
        self.write("company.json", &company)
    }

    /// Dá entrada a quem a empresa confirmou.
    #[cfg(target_os = "linux")]
    pub fn enter(&self, company: &Company, person: &Person) -> Result<Entry> {
        let name = local_name(&person.name)?;
        let rule = company.place(&person.groups).with_context(|| format!("nenhum grupo de {name} dá acesso a este servidor; fale com quem cuida dele"))?;
        let id = company.mark() + &person.id;
        let key = super::keys::make(&self.root, &name, company.hours / 24 + 1)?;
        let now = chrono::Utc::now();
        self.change(|users| {
            let known = users.get(&name);
            // Alguém com o mesmo nome, criado aqui ou com outra conta, não é esta pessoa.
            ensure!(known.is_none_or(|u| u.company == id), "já existe outra pessoa chamada {name} neste servidor; fale com quem cuida dele");
            ensure!(!known.is_some_and(|u| u.blocked), "{name} está bloqueado neste servidor");
            let created = known.map_or_else(|| now.to_rfc3339_opts(chrono::SecondsFormat::Secs, true), |u| u.created.clone());
            // A senha do Hub continua a mesma de uma entrada para a outra.
            let hub = known.map_or_else(String::new, |u| u.hub.clone());
            let ends = now.timestamp() + i64::from(company.hours) * 3600;
            users.insert(name.clone(), super::User { role: rule.role, team: rule.team.clone(), blocked: false, created, key: key.print.clone(), until: key.until.clone(), ends, company: id, hub });
            Ok(())
        })?;
        Ok(Entry { key, name, role: rule.role, team: rule.team.clone() })
    }
}

/// As autoridades em que confiamos ao falar com a empresa: as do sistema, as
/// públicas e a que foi indicada.
#[cfg(target_os = "linux")]
pub fn authorities(company: &Company) -> Result<Vec<rustls::pki_types::CertificateDer<'static>>> {
    use rustls::pki_types::{pem::PemObject, CertificateDer};
    let mut all = Vec::new();
    for file in ["/etc/ssl/certs/ca-certificates.crt", "/etc/pki/tls/certs/ca-bundle.crt"] {
        if let Ok(text) = std::fs::read(file) {
            all.extend(CertificateDer::pem_slice_iter(&text).flatten());
            break;
        }
    }
    for one in CertificateDer::pem_slice_iter(company.ca.as_bytes()) {
        all.push(one.map_err(|e| anyhow::anyhow!("o certificado indicado está estragado: {e}"))?);
    }
    Ok(all)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn company(kind: Kind, rules: &[&str]) -> Company {
        Company { kind, rules: rules.iter().map(|r| r.parse().unwrap()).collect(), ..Default::default() }
    }

    #[test]
    fn groups_say_the_role() {
        let c = company(Kind::Ldap, &["cn=ti,ou=grupos,dc=x=administrador", "Vendas=operador:loja", "*=leitor"]);
        let place = |g: &str| c.place(&[g.to_string()]).map(|r| (r.role, r.team.as_str())).unwrap();
        assert_eq!(place("CN=TI,ou=grupos,dc=x"), (Role::Administrador, ""));
        // O mesmo nome em outro lugar não é o mesmo grupo.
        assert_eq!(place("cn=ti,ou=outros,dc=x"), (Role::Leitor, ""));
        assert_eq!(place("cn=vendas,ou=qualquer"), (Role::Operador, "loja"));
        let c = company(Kind::Oidc, &["ti=administrador"]);
        assert!(c.place(&["TI".into(), "cn=ti".into()]).is_none() && c.place(&["ti".into()]).is_some());
        for bad in ["ti", "=leitor", "ti=chefe", "ti=leitor:../x"] {
            assert!(bad.parse::<Rule>().is_err(), "{bad}");
        }
    }

    #[test]
    fn names_and_addresses() {
        assert_eq!(local_name("Ana.Maria@empresa.com").unwrap(), "ana.maria");
        assert!(local_name("@x").is_err() && local_name("../x").is_err());
        assert!(secure("https://login.x.com").is_ok() && secure("http://localhost:80").is_ok());
        assert!(secure("http://login.x.com").is_err() && secure("http://localhost.x.com").is_err());
    }
}
