//! Tipos do formato de imagem OCI (compatíveis com Docker schema 2).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::digest::Digest;
use crate::platform::Platform;

pub const MEDIA_TYPE_OCI_INDEX: &str = "application/vnd.oci.image.index.v1+json";
pub const MEDIA_TYPE_OCI_MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";
pub const MEDIA_TYPE_OCI_CONFIG: &str = "application/vnd.oci.image.config.v1+json";
pub const MEDIA_TYPE_OCI_LAYER_TAR: &str = "application/vnd.oci.image.layer.v1.tar";
pub const MEDIA_TYPE_OCI_LAYER_GZIP: &str = "application/vnd.oci.image.layer.v1.tar+gzip";
pub const MEDIA_TYPE_OCI_LAYER_ZSTD: &str = "application/vnd.oci.image.layer.v1.tar+zstd";
pub const MEDIA_TYPE_OCI_LAYER_NONDIST_GZIP: &str =
    "application/vnd.oci.image.layer.nondistributable.v1.tar+gzip";

pub const MEDIA_TYPE_DOCKER_LIST: &str = "application/vnd.docker.distribution.manifest.list.v2+json";
pub const MEDIA_TYPE_DOCKER_MANIFEST: &str = "application/vnd.docker.distribution.manifest.v2+json";
pub const MEDIA_TYPE_DOCKER_CONFIG: &str = "application/vnd.docker.container.image.v1+json";
pub const MEDIA_TYPE_DOCKER_LAYER_GZIP: &str = "application/vnd.docker.image.rootfs.diff.tar.gzip";
pub const MEDIA_TYPE_DOCKER_LAYER_NONDIST_GZIP: &str =
    "application/vnd.docker.image.rootfs.foreign.diff.tar.gzip";
pub const MEDIA_TYPE_DOCKER_MANIFEST_V1: &str =
    "application/vnd.docker.distribution.manifest.v1+json";

/// Lista de tipos aceitos ao pedir um manifesto (todos os formatos modernos).
pub const ACCEPT_MANIFESTS: &str = "application/vnd.oci.image.index.v1+json, \
application/vnd.docker.distribution.manifest.list.v2+json, \
application/vnd.oci.image.manifest.v1+json, \
application/vnd.docker.distribution.manifest.v2+json";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Descriptor {
    pub media_type: String,
    pub digest: Digest,
    pub size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<Platform>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotations: Option<BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_type: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageIndex {
    #[serde(default = "default_schema")]
    pub schema_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
    #[serde(default)]
    pub manifests: Vec<Descriptor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotations: Option<BTreeMap<String, String>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageManifest {
    #[serde(default = "default_schema")]
    pub schema_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
    pub config: Descriptor,
    pub layers: Vec<Descriptor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotations: Option<BTreeMap<String, String>>,
}

fn default_schema() -> u32 {
    2
}

/// Configuração da imagem (`config` do manifesto). Só o que usamos.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub architecture: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
    #[serde(default)]
    pub config: ContainerConfig,
    #[serde(default)]
    pub rootfs: RootFs,
    #[serde(default)]
    pub history: Vec<HistoryEntry>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RootFs {
    #[serde(rename = "type", default = "default_rootfs_type")]
    pub fs_type: String,
    #[serde(rename = "diff_ids", default)]
    pub diff_ids: Vec<Digest>,
}

fn default_rootfs_type() -> String {
    "layers".to_string()
}

/// Campos de `config` que definem como o contêiner roda.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ContainerConfig {
    #[serde(rename = "User", default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(rename = "ExposedPorts", default, skip_serializing_if = "Option::is_none")]
    pub exposed_ports: Option<BTreeMap<String, serde_json::Value>>,
    #[serde(rename = "Env", default, skip_serializing_if = "Option::is_none")]
    pub env: Option<Vec<String>>,
    #[serde(rename = "Entrypoint", default, skip_serializing_if = "Option::is_none")]
    pub entrypoint: Option<Vec<String>>,
    #[serde(rename = "Cmd", default, skip_serializing_if = "Option::is_none")]
    pub cmd: Option<Vec<String>>,
    #[serde(rename = "Healthcheck", default, skip_serializing_if = "Option::is_none")]
    pub healthcheck: Option<serde_json::Value>,
    #[serde(rename = "Volumes", default, skip_serializing_if = "Option::is_none")]
    pub volumes: Option<BTreeMap<String, serde_json::Value>>,
    #[serde(rename = "WorkingDir", default, skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<String>,
    #[serde(rename = "Labels", default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<BTreeMap<String, String>>,
    #[serde(rename = "StopSignal", default, skip_serializing_if = "Option::is_none")]
    pub stop_signal: Option<String>,
    #[serde(rename = "Shell", default, skip_serializing_if = "Option::is_none")]
    pub shell: Option<Vec<String>>,
    /// Instruções para quem usar esta imagem de base.
    #[serde(rename = "OnBuild", default, skip_serializing_if = "Option::is_none")]
    pub on_build: Option<Vec<String>>,
}

/// Um passo da imagem. As feitas até a 0.1.0 têm os nomes com maiúscula no meio.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct HistoryEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created: Option<String>,
    #[serde(default, alias = "createdBy", skip_serializing_if = "Option::is_none")]
    pub created_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    #[serde(default, alias = "emptyLayer", skip_serializing_if = "std::ops::Not::not")]
    pub empty_layer: bool,
}

impl ImageConfig {
    pub fn env(&self) -> Vec<String> {
        self.config.env.clone().unwrap_or_default()
    }

    pub fn entrypoint(&self) -> Vec<String> {
        self.config.entrypoint.clone().unwrap_or_default()
    }

    pub fn cmd(&self) -> Vec<String> {
        self.config.cmd.clone().unwrap_or_default()
    }

    pub fn working_dir(&self) -> String {
        self.config
            .working_dir
            .clone()
            .filter(|w| !w.is_empty())
            .unwrap_or_else(|| "/".to_string())
    }

    pub fn user(&self) -> Option<String> {
        self.config.user.clone().filter(|u| !u.is_empty())
    }

    pub fn platform(&self) -> Platform {
        let text = |t: &Option<String>| t.clone().unwrap_or_default();
        Platform::new(&text(&self.os), &text(&self.architecture), self.variant.as_deref().filter(|v| !v.is_empty()))
    }
}

impl ImageManifest {
    pub fn media_type_or_default(&self) -> &str {
        self.media_type.as_deref().unwrap_or(MEDIA_TYPE_OCI_MANIFEST)
    }
}

/// Descobre se um JSON de manifesto é um índice (multi-arquitetura) ou um manifesto.
pub fn parse_manifest_or_index(bytes: &[u8], content_type: Option<&str>) -> crate::Result<ManifestOrIndex> {
    let value: serde_json::Value = serde_json::from_slice(bytes)?;
    let media_type = value
        .get("mediaType")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .or_else(|| content_type.map(|s| s.split(';').next().unwrap_or(s).trim().to_string()));
    let mt = media_type.as_deref().unwrap_or("");
    if mt == MEDIA_TYPE_DOCKER_MANIFEST_V1
        || (value.get("fsLayers").is_some() && value.get("layers").is_none())
    {
        return Err(crate::Error::UnsupportedImageFormat(
            "manifesto schema 1 (imagem muito antiga); publique a imagem de novo em OCI".into(),
        ));
    }
    if value.get("manifests").is_some()
        && (mt.contains("index") || mt.contains("manifest.list") || mt.is_empty() || mt == "application/json")
    {
        let index: ImageIndex = serde_json::from_value(value)?;
        return Ok(ManifestOrIndex::Index(index));
    }
    if value.get("config").is_some() && value.get("layers").is_some() {
        let manifest: ImageManifest = serde_json::from_value(value)?;
        return Ok(ManifestOrIndex::Manifest(manifest));
    }
    Err(crate::Error::UnsupportedImageFormat(format!(
        "o registro devolveu um documento que não é manifesto nem índice (mediaType: {mt})"
    )))
}

#[derive(Clone, Debug)]
pub enum ManifestOrIndex {
    Index(ImageIndex),
    Manifest(ImageManifest),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_uses_the_standard_names() {
        let old: HistoryEntry = serde_json::from_str(r#"{"createdBy":"RUN a","author":null,"emptyLayer":true}"#).unwrap();
        assert_eq!(serde_json::to_string(&old).unwrap(), r#"{"created_by":"RUN a","empty_layer":true}"#);
        let new: HistoryEntry = serde_json::from_str(r#"{"created_by":"CMD","empty_layer":true}"#).unwrap();
        assert_eq!((new.created_by.as_deref(), new.empty_layer), (Some("CMD"), true));
    }

    #[test]
    fn parses_docker_v2_manifest() {
        let json = br#"{
            "schemaVersion": 2,
            "mediaType": "application/vnd.docker.distribution.manifest.v2+json",
            "config": {"mediaType":"application/vnd.docker.container.image.v1+json","size":7,"digest":"sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"},
            "layers": []
        }"#;
        match parse_manifest_or_index(json, None).unwrap() {
            ManifestOrIndex::Manifest(m) => assert!(m.layers.is_empty()),
            _ => panic!("deveria ser manifesto"),
        }
    }

    #[test]
    fn parses_index() {
        let json = br#"{
            "schemaVersion": 2,
            "mediaType": "application/vnd.oci.image.index.v1+json",
            "manifests": [
                {"mediaType":"application/vnd.oci.image.manifest.v1+json","size":100,"digest":"sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad","platform":{"os":"linux","architecture":"amd64"}}
            ]
        }"#;
        match parse_manifest_or_index(json, None).unwrap() {
            ManifestOrIndex::Index(i) => {
                assert_eq!(i.manifests.len(), 1);
                assert_eq!(i.manifests[0].platform.as_ref().unwrap().architecture, "amd64");
            }
            _ => panic!("deveria ser índice"),
        }
    }

    #[test]
    fn rejects_schema1_with_clear_error() {
        let json = br#"{"schemaVersion":1,"fsLayers":[]}"#;
        let err = parse_manifest_or_index(json, None).unwrap_err();
        assert!(err.to_string().contains("schema 1"));
    }
}
