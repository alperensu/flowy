//! Flowy eklenti sözleşmesi: ortak modeller, sağlayıcı trait'leri ve hata türleri.

mod error;
mod models;
mod timeout;
mod traits;
mod url;

pub use error::{ErrorKind, ProviderError, ProviderResult};
pub use models::*;
pub use timeout::with_timeout;
pub use traits::{AudioProvider, LyricsProvider, MetadataProvider};
pub use url::{NoRewrite, UrlRewriter};

/// Eklenti API sürümü; uyumsuz değişiklikte artar.
pub const API_VERSION: u32 = 1;
