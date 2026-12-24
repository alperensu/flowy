/// Rewrites and fails over stream URLs (consumed by the audio crate, implemented by the YouTube crate).
pub trait UrlRewriter: Send + Sync {
    fn rewrite(&self, url: &str) -> String;
    fn failover(&self, url: &str) -> Option<String>;
    fn remember(&self, from_host: &str, to_host: &str);
    /// The server refused `url` (HTTP 403/410). Returns another address of the very same file
    /// to go on with, or `None` when there is none. Called off the async runtime; may block on
    /// the network, and does nothing once `cancelled` says nobody waits for the answer.
    fn renew(&self, _url: &str, _cancelled: &dyn Fn() -> bool) -> Option<String> {
        None
    }
}

/// Default no-op implementation.
pub struct NoRewrite;

impl UrlRewriter for NoRewrite {
    fn rewrite(&self, url: &str) -> String {
        url.to_string()
    }
    fn failover(&self, _url: &str) -> Option<String> {
        None
    }
    fn remember(&self, _from_host: &str, _to_host: &str) {}
}
