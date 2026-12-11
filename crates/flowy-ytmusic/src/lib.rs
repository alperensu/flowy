//! YouTube Music bilgi sağlayıcısı (rustypipe, oturumsuz).

mod client;
pub mod mapping;
mod metadata;

pub use client::{YtMusic, normalize_query};

/// Bu sağlayıcının kimliği; modellerdeki `provider` alanına yazılır.
pub const PROVIDER_ID: &str = "ytmusic";
