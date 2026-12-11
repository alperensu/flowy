/// Akış URL'lerini yeniden yazan/yedekleyen katman (ses crate'i tüketir, YouTube crate'i uygular).
pub trait UrlRewriter: Send + Sync {
    fn rewrite(&self, url: &str) -> String;
    fn failover(&self, url: &str) -> Option<String>;
    fn remember(&self, from_host: &str, to_host: &str);
}

/// Hiçbir şey yapmayan varsayılan uygulama.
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
