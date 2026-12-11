use std::future::Future;
use std::time::Duration;

use crate::error::{ErrorKind, ProviderError, ProviderResult};

/// `f`'yi `d` süresiyle sınırlar; aşımda `ErrorKind::Timeout` döner.
pub async fn with_timeout<T>(
    d: Duration,
    f: impl Future<Output = ProviderResult<T>>,
) -> ProviderResult<T> {
    match tokio::time::timeout(d, f).await {
        Ok(r) => r,
        Err(_) => Err(ProviderError::new(
            ErrorKind::Timeout,
            format!("{} ms içinde yanıt gelmedi", d.as_millis()),
        )),
    }
}
