//! Flowy plugin contract: shared models, provider traits and error types.

mod error;
mod fallback_lyrics;
mod models;
mod timeout;
mod traits;
mod url;

pub use error::{ErrorKind, ProviderError, ProviderResult};
pub use fallback_lyrics::FallbackLyrics;
pub use models::*;
pub use timeout::with_timeout;
pub use traits::{AudioProvider, LyricsProvider, MetadataProvider};
pub use url::{NoRewrite, UrlRewriter};

/// Plugin API version; bumped on incompatible changes.
pub const API_VERSION: u32 = 1;
