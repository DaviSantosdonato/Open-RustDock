use thiserror::Error;

#[derive(Debug, Error)]
pub enum Error {
    #[error("referência de imagem inválida: {0}")]
    InvalidReference(String),
    #[error("resumo inválido: {0}")]
    InvalidDigest(String),
    #[error("algoritmo de resumo não suportado: {0} (o RustDock usa sha256)")]
    UnsupportedDigestAlgorithm(String),
    #[error("plataforma inválida: {0} (use algo como linux/amd64 ou linux/arm64/v8)")]
    InvalidPlatform(String),
    #[error("a imagem não existe localmente: {0}")]
    ImageNotFound(String),
    #[error("a tag não existe localmente: {0}")]
    TagNotFound(String),
    #[error("resumo não confere em {what}: esperado {expected}, obtido {actual}")]
    DigestMismatch { what: String, expected: String, actual: String },
    #[error("formato de imagem não suportado: {0}")]
    UnsupportedImageFormat(String),
    #[error("camada inválida: {0}")]
    Layer(String),
    #[error("erro de rede ao falar com {host}: {source}")]
    Network {
        host: String,
        #[source]
        source: reqwest::Error,
    },
    #[error("{0}")]
    Registry(String),
    #[error("registro negou o acesso ({status}) em {what}: {hint}")]
    RegistryAuth { status: u16, what: String, hint: String },
    #[error("arquivo do RustDock corrompido: {0}")]
    Corrupt(String),
    #[error("não deu para ler ou gravar {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    /// O programa do contêiner não começou. O código é o mesmo do shell.
    #[error("{reason}")]
    Program { code: i32, reason: String },
    #[error("{0}")]
    Other(String),
}

impl Error {
    pub fn io(path: impl AsRef<std::path::Path>, source: std::io::Error) -> Self {
        Error::Io { path: path.as_ref().display().to_string(), source }
    }

    /// Faltou espaço no disco.
    pub fn is_full(&self) -> bool {
        matches!(self, Error::Io { source, .. } if source.kind() == std::io::ErrorKind::StorageFull)
    }

    pub fn other(msg: impl Into<String>) -> Self {
        Error::Other(msg.into())
    }
}

impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Error::Corrupt(format!("JSON inválido: {e}"))
    }
}

pub type Result<T> = std::result::Result<T, Error>;
