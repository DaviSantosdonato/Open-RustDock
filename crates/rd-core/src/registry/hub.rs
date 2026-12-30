//! O que o Docker Hub conta sobre as imagens, além de entregá-las: busca,
//! descrição, versões e os repositórios de quem entrou.

use reqwest::StatusCode;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};

use super::RegistryClient;
use crate::error::{Error, Result};
use crate::platform::Platform;
use crate::reference::{Reference, DOCKER_HUB};

pub const SITE: &str = "https://hub.docker.com/v2";
/// O mais que o Docker Hub manda de uma vez.
const MOST: usize = 100;

const FENCE: &str = "o Docker Hub não mostra mais que isso sem conta; entre para ver o resto";

/// Um repositório, como aparece numa lista.
#[derive(Clone, Debug, Default, Serialize)]
pub struct SearchResult {
    /// `postgres` ou `grafana/grafana`.
    pub name: String,
    pub description: String,
    pub stars: u64,
    pub pulls: u64,
    pub official: bool,
    pub private: bool,
    /// Vazia na busca, que não diz.
    pub updated: String,
    pub categories: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Found {
    pub total: u64,
    pub list: Vec<SearchResult>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Details {
    #[serde(flatten)]
    pub summary: SearchResult,
    /// A página da imagem, em markdown.
    pub about: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct TagInfo {
    pub name: String,
    pub digest: String,
    pub updated: String,
    /// Os computadores em que ela roda.
    pub platforms: Vec<String>,
    /// O download para este computador. Zero se não há versão para ele.
    pub size: u64,
    /// O manifesto de cada um deles.
    pub versions: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Tags {
    pub total: u64,
    pub list: Vec<TagInfo>,
}

/// O Docker Hub manda `null` no lugar de vazio em qualquer campo.
fn or_empty<'de, D: Deserializer<'de>, T: Deserialize<'de> + Default>(d: D) -> std::result::Result<T, D::Error> {
    Ok(Option::deserialize(d)?.unwrap_or_default())
}

#[derive(Deserialize)]
#[serde(bound = "T: Deserialize<'de>")]
struct Page<T> {
    #[serde(default, deserialize_with = "or_empty")]
    count: u64,
    #[serde(default, deserialize_with = "or_empty")]
    results: Vec<T>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Hit {
    #[serde(deserialize_with = "or_empty")]
    repo_name: String,
    #[serde(deserialize_with = "or_empty")]
    short_description: String,
    #[serde(deserialize_with = "or_empty")]
    star_count: u64,
    #[serde(deserialize_with = "or_empty")]
    pull_count: u64,
    #[serde(deserialize_with = "or_empty")]
    is_official: bool,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Category {
    #[serde(deserialize_with = "or_empty")]
    name: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Repo {
    #[serde(deserialize_with = "or_empty")]
    name: String,
    #[serde(deserialize_with = "or_empty")]
    namespace: String,
    #[serde(deserialize_with = "or_empty")]
    description: String,
    #[serde(deserialize_with = "or_empty")]
    full_description: String,
    #[serde(deserialize_with = "or_empty")]
    star_count: u64,
    #[serde(deserialize_with = "or_empty")]
    pull_count: u64,
    #[serde(deserialize_with = "or_empty")]
    is_private: bool,
    #[serde(deserialize_with = "or_empty")]
    last_updated: String,
    #[serde(deserialize_with = "or_empty")]
    categories: Vec<Category>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Tag {
    #[serde(deserialize_with = "or_empty")]
    name: String,
    #[serde(deserialize_with = "or_empty")]
    digest: String,
    #[serde(deserialize_with = "or_empty")]
    last_updated: String,
    #[serde(deserialize_with = "or_empty")]
    images: Vec<Version>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Version {
    #[serde(deserialize_with = "or_empty")]
    architecture: String,
    #[serde(deserialize_with = "or_empty")]
    os: String,
    variant: Option<String>,
    #[serde(deserialize_with = "or_empty")]
    digest: String,
    #[serde(deserialize_with = "or_empty")]
    size: u64,
}

impl From<Hit> for SearchResult {
    fn from(h: Hit) -> Self {
        SearchResult { name: h.repo_name, description: h.short_description, stars: h.star_count, pulls: h.pull_count, official: h.is_official, ..Default::default() }
    }
}

impl From<Repo> for SearchResult {
    fn from(r: Repo) -> Self {
        let official = r.namespace == "library";
        SearchResult {
            name: if official { r.name } else { format!("{}/{}", r.namespace, r.name) },
            description: r.description,
            stars: r.star_count,
            pulls: r.pull_count,
            official,
            private: r.is_private,
            updated: r.last_updated,
            categories: r.categories.into_iter().map(|c| c.name).collect(),
        }
    }
}

impl Tag {
    fn info(self, here: &Platform) -> TagInfo {
        // O que não é para nenhum computador são provas de quem montou.
        let real = || self.images.iter().filter(|v| !v.os.is_empty() && v.os != "unknown");
        let fits = |v: &&Version| v.os == here.os && v.architecture == here.architecture;
        let mut platforms: Vec<String> = real()
            .map(|v| match v.variant.as_deref().filter(|x| !x.is_empty()) {
                Some(variant) => format!("{}/{}/{variant}", v.os, v.architecture),
                None => format!("{}/{}", v.os, v.architecture),
            })
            .collect();
        // Os mais comuns primeiro.
        platforms.sort_by_key(|p| ["linux/amd64", "linux/arm64/v8", "linux/arm64"].iter().position(|c| c == p).unwrap_or(9));
        platforms.dedup();
        TagInfo {
            size: real().find(fits).map_or(0, |v| v.size),
            versions: real().map(|v| v.digest.clone()).collect(),
            platforms,
            name: self.name,
            digest: self.digest,
            updated: self.last_updated,
        }
    }
}

/// `postgres` vira `library/postgres`. Só nomes do Docker Hub.
fn repository(name: &str) -> Result<String> {
    let r = Reference::parse(name)?;
    if r.registry != DOCKER_HUB || r.repository.split('/').count() != 2 || !r.repository.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_./".contains(&b)) {
        return Err(Error::InvalidReference(name.into()));
    }
    Ok(r.repository)
}

impl RegistryClient {
    fn hub<T: DeserializeOwned>(&self, path: &str, query: &[(&str, &str)]) -> Result<T> {
        let failed = |source| Error::Network { host: "hub.docker.com".into(), source };
        let url = format!("{}/{path}", self.site);
        let ask = |token: Option<&str>| {
            let request = self.http.get(&url).query(query);
            let request = if let Some(t) = token { request.bearer_auth(t) } else { request };
            request.send().map_err(failed)
        };
        let mut response = ask(None)?;
        // O que é privado diz que não existe até a pessoa se apresentar.
        if matches!(response.status().as_u16(), 401 | 403 | 404 | 429) {
            if let Some(token) = self.hub_token()? {
                response = ask(Some(&token))?;
            }
        }
        match response.status() {
            // Sem conta, ele não deixa ir além das primeiras páginas.
            StatusCode::FORBIDDEN => Err(Error::Registry(FENCE.into())),
            StatusCode::NOT_FOUND => Err(Error::Registry("isso não existe no Docker Hub".into())),
            StatusCode::TOO_MANY_REQUESTS => Err(Error::Registry("o Docker Hub limitou as buscas por enquanto; espere um minuto".into())),
            _ => response.error_for_status().and_then(|r| r.json()).map_err(failed),
        }
    }

    /// A autorização para a parte do site, com o login guardado.
    fn hub_token(&self) -> Result<Option<String>> {
        #[derive(Deserialize)]
        struct Answer {
            access_token: String,
        }
        let Some((user, secret)) = self.creds.get(DOCKER_HUB) else { return Ok(None) };
        let failed = |source| Error::Network { host: "hub.docker.com".into(), source };
        let body = serde_json::json!({"identifier": user, "secret": secret});
        let response = self.http.post(format!("{}/auth/token", self.site)).json(&body).send().map_err(failed)?;
        if response.status().is_client_error() {
            return Err(Error::RegistryAuth { status: response.status().as_u16(), what: "Docker Hub".into(), hint: "o login guardado não vale mais; entre de novo".into() });
        }
        let answer: Answer = response.error_for_status().and_then(|r| r.json()).map_err(failed)?;
        Ok(Some(answer.access_token))
    }

    /// Procura no Docker Hub. As páginas começam em 1.
    pub fn search(&self, text: &str, limit: usize, page: usize) -> Result<Found> {
        let (limit, page) = (limit.clamp(1, MOST).to_string(), page.max(1).to_string());
        let found: Page<Hit> = self.hub("search/repositories/", &[("query", text), ("page_size", &limit), ("page", &page)])?;
        Ok(Found { total: found.count, list: found.results.into_iter().map(Into::into).collect() })
    }

    /// As imagens oficiais, das mais baixadas para as menos. Sem conta vêm só
    /// as primeiras, e `total` diz quantas são.
    pub fn official(&self) -> Result<Found> {
        let mut all = Found { total: 0, list: Vec::new() };
        for page in 1..=5 {
            let (size, number) = (MOST.to_string(), page.to_string());
            let found: Page<Repo> = match self.hub("repositories/library/", &[("page_size", &size), ("page", &number), ("ordering", "pull_count")]) {
                Err(Error::Registry(why)) if page > 1 && why == FENCE => break,
                other => other?,
            };
            let last = found.results.len() < MOST;
            all.total = found.count;
            all.list.extend(found.results.into_iter().map(SearchResult::from));
            if last || all.list.len() as u64 >= found.count {
                break;
            }
        }
        all.list.sort_by_key(|r| std::cmp::Reverse(r.pulls));
        Ok(all)
    }

    /// Quem entrou no Docker Hub e o que essa conta tem lá.
    pub fn mine(&self) -> Result<Option<(String, Vec<SearchResult>)>> {
        let Some((user, _)) = self.creds.get(DOCKER_HUB) else { return Ok(None) };
        let owner = user.to_ascii_lowercase();
        // Quem entra com o e-mail não diz o nome da conta.
        if !owner.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)) {
            return Ok(Some((user, Vec::new())));
        }
        let failed = |source| Error::Network { host: "hub.docker.com".into(), source };
        // Sem se apresentar, os privados nem aparecem.
        let token = self.hub_token()?.unwrap_or_default();
        let url = format!("{}/repositories/{owner}/", self.site);
        let response = self.http.get(url).query(&[("page_size", MOST)]).bearer_auth(token).send().map_err(failed)?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(Some((user, Vec::new())));
        }
        let found: Page<Repo> = response.error_for_status().and_then(|r| r.json()).map_err(failed)?;
        let mut list: Vec<SearchResult> = found.results.into_iter().map(Into::into).collect();
        list.sort_by(|a, b| b.updated.cmp(&a.updated));
        Ok(Some((user, list)))
    }

    pub fn details(&self, name: &str) -> Result<Details> {
        let mut repo: Repo = self.hub(&format!("repositories/{}/", repository(name)?), &[])?;
        let about = std::mem::take(&mut repo.full_description);
        Ok(Details { summary: repo.into(), about })
    }

    /// As versões, da mais nova para a mais antiga. `text` filtra pelo nome.
    pub fn tags(&self, name: &str, text: &str, limit: usize, page: usize) -> Result<Tags> {
        let (limit, page) = (limit.clamp(1, MOST).to_string(), page.max(1).to_string());
        let mut query = vec![("page_size", limit.as_str()), ("page", page.as_str())];
        if !text.is_empty() {
            query.push(("name", text));
        }
        let found: Page<Tag> = self.hub(&format!("repositories/{}/tags", repository(name)?), &query)?;
        let here = Platform::host();
        Ok(Tags { total: found.count, list: found.results.into_iter().map(|t| t.info(&here)).collect() })
    }

    /// Os nomes das versões em qualquer registro. Ele escolhe a ordem.
    pub fn tag_names(&self, r: &Reference) -> Result<Vec<String>> {
        #[derive(Deserialize)]
        struct Answer {
            #[serde(default, deserialize_with = "or_empty")]
            tags: Vec<String>,
        }
        let (bytes, _) = self.document(r, "tags/list", "lista de versões")?;
        Ok(serde_json::from_slice::<Answer>(&bytes)?.tags)
    }
}
