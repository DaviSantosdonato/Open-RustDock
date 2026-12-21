//! `rustdock update [--check]`: procura a release publicada no GitHub, confere
//! o SHA-256 do binário contra o `build.json` da release e troca o executável.

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use serde::Deserialize;
use sha2::{Digest, Sha256};

pub const REPO: &str = "OpenWorld-lab/Open-RustDock";
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const CURRENT_COMMIT: &str = match option_env!("RD_COMMIT") {
    Some(c) => c,
    None => "dev",
};

#[derive(Debug, Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Debug, Clone, Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
}

impl Release {
    fn asset(&self, name: &str) -> Option<&Asset> {
        self.assets.iter().find(|a| a.name == name)
    }
}

#[derive(Debug, Default, Deserialize)]
struct BuildInfo {
    #[serde(default)]
    version: String,
    #[serde(default)]
    commit: String,
    #[serde(default)]
    artifacts: BTreeMap<String, ArtifactInfo>,
}

#[derive(Debug, Deserialize)]
struct ArtifactInfo {
    sha256: String,
    #[serde(default)]
    size: Option<u64>,
}

fn client() -> Result<reqwest::blocking::Client> {
    reqwest::blocking::Client::builder()
        .user_agent(format!("rustdock-updater/{CURRENT_VERSION}"))
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(180))
        .build()
        .map_err(|e| anyhow!("não deu para preparar o cliente HTTP: {e}"))
}

fn short_commit(c: &str) -> &str {
    &c[..c.len().min(10)]
}

fn fetch_release(c: &reqwest::blocking::Client) -> Result<Release> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let resp = c
        .get(&url)
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .send()
        .map_err(|e| anyhow!("não deu para consultar as versões no GitHub: {e}"))?;
    let status = resp.status();
    if status.as_u16() == 404 {
        bail!("ainda não há release publicada em github.com/{REPO}");
    }
    if !status.is_success() {
        let hint = if status.as_u16() == 403 || status.as_u16() == 429 {
            " (o GitHub limita consultas sem login; tente de novo em alguns minutos)"
        } else {
            ""
        };
        bail!("o GitHub respondeu HTTP {} ao procurar a release{hint}", status.as_u16());
    }
    resp.json::<Release>()
        .map_err(|e| anyhow!("resposta inválida do GitHub ao procurar a release: {e}"))
}

fn fetch_bytes(c: &reqwest::blocking::Client, url: &str, what: &str) -> Result<Vec<u8>> {
    let resp = c
        .get(url)
        .send()
        .map_err(|e| anyhow!("não deu para baixar {what}: {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        bail!("o GitHub respondeu HTTP {} ao baixar {what}", status.as_u16());
    }
    let bytes = resp.bytes().map_err(|e| anyhow!("não deu para baixar {what}: {e}"))?;
    Ok(bytes.to_vec())
}

fn fetch_build_info(c: &reqwest::blocking::Client, rel: &Release) -> Result<BuildInfo> {
    let Some(asset) = rel.asset("build.json") else {
        bail!(
            "a release {} não tem o build.json; não dá para conferir o SHA-256 do binário, então não atualizo",
            rel.tag_name
        );
    };
    let bytes = fetch_bytes(c, &asset.browser_download_url, "build.json")?;
    serde_json::from_slice::<BuildInfo>(&bytes)
        .map_err(|e| anyhow!("build.json da release inválido: {e}"))
}

/// Nome do binário publicado para esta plataforma.
pub fn asset_name_for_this_platform() -> Result<&'static str> {
    let os = std::env::consts::OS;
    let arch = std::env::consts::ARCH;
    match (os, arch) {
        ("windows", "x86_64") => Ok("rustdock.exe"),
        ("linux", "x86_64") => Ok("rustdock-linux-x86_64"),
        ("linux", "aarch64") => Ok("rustdock-linux-aarch64"),
        _ => bail!(
            "não há binário publicado para {os}/{arch}; baixe o código e compile com `cargo build --release`"
        ),
    }
}

/// Decide se a release publicada é diferente desta cópia.
/// Com commit conhecido, compara commits (funciona com release rolante);
/// sem commit, compara a versão.
fn has_newer(current_version: &str, current_commit: &str, info: &BuildInfo) -> bool {
    if !info.commit.is_empty() && current_commit != "dev" {
        return !commit_matches(current_commit, &info.commit);
    }
    if !info.commit.is_empty() && current_commit == "dev" && !info.version.is_empty() {
        // compilação local: só avisa se a versão publicada for diferente da local
        return info.version != current_version;
    }
    !info.version.is_empty() && info.version != current_version
}

fn commit_matches(current: &str, published: &str) -> bool {
    // o workflow grava o SHA completo; aceita prefixo de 7+ hex dos dois lados
    if current == published {
        return true;
    }
    let (a, b) = (short_commit(current), short_commit(published));
    a.len() >= 7 && b.len() >= 7 && (a.starts_with(b) || b.starts_with(a))
}

pub fn run(check: bool) -> Result<i32> {
    let c = client()?;
    let rel = fetch_release(&c)?;
    let info = fetch_build_info(&c, &rel)?;

    let published_version = if info.version.is_empty() { "?".to_string() } else { info.version.clone() };
    let published_commit = if info.commit.is_empty() { "?".to_string() } else { short_commit(&info.commit).to_string() };

    println!("versão atual:     {CURRENT_VERSION} (commit {})", short_commit(CURRENT_COMMIT));
    println!("versão publicada: {published_version} (commit {published_commit}) — release {}", rel.tag_name);

    if !has_newer(CURRENT_VERSION, CURRENT_COMMIT, &info) {
        println!("você já está na versão publicada mais recente");
        return Ok(0);
    }
    if check {
        println!("há uma versão nova disponível: rode `rustdock update` para instalar");
        return Ok(0);
    }

    let asset_name = asset_name_for_this_platform()?;
    let Some(asset) = rel.asset(asset_name) else {
        bail!(
            "a release {} não tem o binário {asset_name}{}",
            rel.tag_name,
            rel.html_url.as_deref().map(|u| format!(" ({u})")).unwrap_or_default()
        );
    };
    let Some(expected) = info.artifacts.get(asset_name) else {
        bail!(
            "o build.json da release não traz o SHA-256 de {asset_name}; não instalo sem conferir"
        );
    };
    if expected.sha256.len() != 64 || !expected.sha256.chars().all(|c| c.is_ascii_hexdigit()) {
        bail!("o SHA-256 de {asset_name} no build.json é inválido");
    }

    let exe = std::env::current_exe()
        .map_err(|e| anyhow!("não deu para descobrir onde está o executável atual: {e}"))?;
    // Remove sobras de atualizações anteriores (no Windows o .exe antigo fica para trás).
    cleanup_old_updates(&exe);
    let parent = exe
        .parent()
        .ok_or_else(|| anyhow!("caminho do executável sem pasta: {}", exe.display()))?;
    let tmp_name = format!(
        "{}.novo-{}",
        exe.file_name().and_then(|n| n.to_str()).unwrap_or("rustdock"),
        std::process::id()
    );
    let tmp_path = parent.join(tmp_name);

    println!("baixando {asset_name} ({})...", release_size_hint(asset_name, expected));
    if let Err(e) = download_and_verify(&c, &asset.browser_download_url, &tmp_path, &expected.sha256) {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }

    // No Unix o rename troca o executável em uso sem drama; no Windows o
    // executável em uso não pode ser sobrescrito, mas pode ser renomeado.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o755))
            .with_context(|| format!("marcar {} como executável", tmp_path.display()))?;
        fs::rename(&tmp_path, &exe).map_err(|e| {
            let _ = fs::remove_file(&tmp_path);
            anyhow!("não deu para trocar {}: {e}", exe.display())
        })?;
    }
    #[cfg(windows)]
    {
        let old_path = parent.join(format!(
            "{}.antigo-{}",
            exe.file_name().and_then(|n| n.to_str()).unwrap_or("rustdock.exe"),
            std::process::id()
        ));
        fs::rename(&exe, &old_path).map_err(|e| {
            let _ = fs::remove_file(&tmp_path);
            anyhow!(
                "não deu para guardar o executável antigo ({}): {e}. Feche outras janelas do rustdock e tente de novo",
                exe.display()
            )
        })?;
        if let Err(e) = fs::rename(&tmp_path, &exe) {
            // tenta voltar o antigo para o lugar
            let _ = fs::rename(&old_path, &exe);
            let _ = fs::remove_file(&tmp_path);
            bail!("não deu para colocar o executável novo no lugar ({}): {e}", exe.display());
        }
    }

    println!(
        "atualizado para {published_version} (commit {published_commit}); abra o rustdock de novo para usar a versão nova"
    );
    if let Some(u) = &rel.html_url {
        println!("notas da versão: {u}");
    }
    Ok(0)
}

fn release_size_hint(asset_name: &str, expected: &ArtifactInfo) -> String {
    let size = expected
        .size
        .map(rd_engine::util::human_size)
        .unwrap_or_else(|| "tamanho não informado".to_string());
    format!("{asset_name}, {size}")
}

fn cleanup_old_updates(exe: &Path) {
    let Some(parent) = exe.parent() else { return };
    let Some(base) = exe.file_name().and_then(|n| n.to_str()) else { return };
    let prefix_old = format!("{base}.antigo-");
    let prefix_new = format!("{base}.novo-");
    let Ok(rd) = fs::read_dir(parent) else { return };
    for entry in rd.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.starts_with(&prefix_old) || name.starts_with(&prefix_new) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn download_and_verify(
    c: &reqwest::blocking::Client,
    url: &str,
    dest: &Path,
    expected_sha256: &str,
) -> Result<()> {
    let mut resp = c
        .get(url)
        .send()
        .map_err(|e| anyhow!("não deu para baixar o binário novo: {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        bail!("o GitHub respondeu HTTP {} ao baixar o binário novo", status.as_u16());
    }
    let mut file = fs::File::create(dest).with_context(|| format!("criar {}", dest.display()))?;
    let mut hasher = Sha256::new();
    let mut total = 0u64;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = resp
            .read(&mut buf)
            .map_err(|e| anyhow!("a conexão caiu durante o download: {e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        file.write_all(&buf[..n])
            .with_context(|| format!("gravar {}", dest.display()))?;
        total += n as u64;
    }
    file.flush().ok();
    drop(file);
    let actual = hex::encode(hasher.finalize());
    if !actual.eq_ignore_ascii_case(expected_sha256) {
        let _ = fs::remove_file(dest);
        bail!(
            "o SHA-256 do binário baixado não confere com o build.json (esperado {expected_sha256}, obtido {actual}); download descartado"
        );
    }
    let _ = total;
    Ok(())
}

/// Usado pelos testes: o mesmo cálculo do `sha256sum`.
#[allow(dead_code)]
pub fn sha256_file(path: &Path) -> Result<String> {
    let mut f = fs::File::open(path).with_context(|| format!("abrir {}", path.display()))?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut f, &mut hasher).map_err(|e| anyhow!("ler {}: {e}", path.display()))?;
    Ok(hex::encode(hasher.finalize()))
}

/// Caminho do arquivo de "última verificação" (não usado para decidir nada,
/// só para quem quiser inspecionar; fica dentro do armazenamento).
#[allow(dead_code)]
fn update_marker() -> PathBuf {
    rd_core::auth::default_home().join("update.json")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_commits_and_versions() {
        let full = "1234567890abcdef1234567890abcdef12345678";
        let info = BuildInfo {
            version: "0.1.0".into(),
            commit: full.into(),
            artifacts: BTreeMap::new(),
        };
        assert!(!has_newer("0.1.0", full, &info));
        assert!(!has_newer("0.1.0", &full[..10], &info));
        assert!(has_newer("0.1.0", "ffffffffffffffffffffffffffffffffffffffff", &info));
        // compilação local (dev) com a mesma versão: não incomoda
        assert!(!has_newer("0.1.0", "dev", &info));
        assert!(has_newer("0.0.9", "dev", &info));
        // build.json sem commit: cai na comparação de versão
        let sem_commit = BuildInfo { version: "0.2.0".into(), ..Default::default() };
        assert!(has_newer("0.1.0", full, &sem_commit));
        assert!(!has_newer("0.2.0", full, &sem_commit));
    }

    #[test]
    fn sha256_matches_known_vector() {
        let p = std::env::temp_dir().join(format!("rustdock-upd-{}.bin", std::process::id()));
        fs::write(&p, b"abc").unwrap();
        assert_eq!(sha256_file(&p).unwrap(), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        let _ = fs::remove_file(&p);
    }
}
