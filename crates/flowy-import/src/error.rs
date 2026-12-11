use flowy_plugin_api::ProviderError;
use thiserror::Error;

/// Import failure. `Display` is a Turkish, user-facing message.
#[derive(Debug, Clone, PartialEq, Error)]
pub enum ImportError {
    /// The pasted text is not a supported playlist/album link.
    #[error("{0}")]
    InvalidUrl(String),
    /// The link is recognised but cannot be imported (mix, private list, ...).
    #[error("{0}")]
    Unsupported(String),
    /// The playlist/album does not exist or is not public.
    #[error("liste bulunamadı ya da herkese açık değil")]
    NotFound,
    #[error("bağlantı hatası: {0}")]
    Network(String),
    /// The remote page changed shape and could not be read.
    #[error("liste okunamadı: {0}")]
    Parse(String),
    #[error("YouTube Music hatası: {0}")]
    Provider(String),
    #[error("aktarma iptal edildi")]
    Cancelled,
}

impl From<ProviderError> for ImportError {
    fn from(e: ProviderError) -> Self {
        match e.kind {
            flowy_plugin_api::ErrorKind::NotFound => ImportError::NotFound,
            _ => ImportError::Provider(e.message),
        }
    }
}
