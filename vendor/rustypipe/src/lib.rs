#![doc = include_str!("../README.md")]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::todo, clippy::dbg_macro)]

//! ## Go to
//!
//! - Client ([`rustypipe::client::Rustypipe`](crate::client::RustyPipe))
//! - Query ([`rustypipe::client::RustypipeQuery`](crate::client::RustyPipeQuery))

mod deobfuscate;
mod serializer;
mod util;

pub mod cache;
pub mod client;
pub mod error;
pub mod model;
pub mod param;
pub mod report;
pub mod validate;

/// Version of the RustyPipe crate
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Flowy: sınır açılmış gövdeye uygulanır. Content-Length sıkıştırılmış
/// yanıtlarda ya da parçalı aktarımda bulunmayabilir.
#[doc(hidden)]
pub async fn read_text(mut response: reqwest::Response) -> Result<String, error::Error> {
    const LIMIT: usize = 8 * 1024 * 1024;
    let too_large = || error::Error::Http("response exceeds 8 MiB".into());
    if response.content_length().is_some_and(|n| n > LIMIT as u64) {
        return Err(too_large());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if chunk.len() > LIMIT - bytes.len() {
            return Err(too_large());
        }
        bytes.extend_from_slice(&chunk);
    }
    let text = String::from_utf8(bytes)
        .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned());
    Ok(match text.strip_prefix('\u{feff}') {
        Some(rest) => rest.to_string(),
        None => text,
    })
}

#[doc(hidden)]
/// Flowy: aynı sınırla okunan JSON. Ayrıştırma hatası gövdeden değer (belirteç)
/// taşımasın diye sabit metin döner.
pub async fn read_json<T: serde::de::DeserializeOwned>(
    response: reqwest::Response,
) -> Result<T, error::Error> {
    serde_json::from_str(&read_text(response).await?)
        .map_err(|_| error::Error::Http("error decoding response body".into()))
}
