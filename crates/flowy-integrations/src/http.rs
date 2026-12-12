//! Küçük HTTP soyutlaması. Yalnızca iki konağa HTTPS ile gidilir; zaman aşımı ve gövde
//! sınırı vardır; yönlendirme izlenmez. Testler ağa çıkmadan sahte istemci kullanır.

use std::io::Read;
use std::time::Duration;

/// İzin verilen tek konaklar.
pub const ALLOWED_HOSTS: [&str; 2] = ["api.listenbrainz.org", "ws.audioscrobbler.com"];
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// Yanıt gövdesi üst sınırı.
pub const MAX_BODY_BYTES: u64 = 256 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Body {
    None,
    Json(String),
    Form(Vec<(String, String)>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpRequest {
    pub method: Method,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Body,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub body: String,
    pub retry_after_secs: Option<u64>,
    /// ListenBrainz `X-RateLimit-Reset-In` (saniye).
    pub rate_reset_in_secs: Option<u64>,
    /// ListenBrainz `X-RateLimit-Remaining`.
    pub rate_remaining: Option<u64>,
}

/// Ağ hatası; ayrıntı (URL, başlık) taşımaz.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpError(pub String);

pub trait HttpClient: Send + Sync {
    fn send(&self, req: &HttpRequest) -> Result<HttpResponse, HttpError>;
}

/// `https` + izin listesindeki konak mı?
pub fn url_allowed(url: &str) -> bool {
    match url::Url::parse(url) {
        Ok(u) => {
            u.scheme() == "https"
                && u.username().is_empty()
                && u.password().is_none()
                && u.host_str().is_some_and(|h| ALLOWED_HOSTS.contains(&h))
        }
        Err(_) => false,
    }
}

pub struct ReqwestClient {
    client: reqwest::blocking::Client,
}

impl ReqwestClient {
    pub fn new() -> Result<Self, HttpError> {
        let client = reqwest::blocking::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .connect_timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .https_only(true)
            .user_agent(concat!("Flowy/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|_| HttpError("HTTP istemcisi kurulamadı".into()))?;
        Ok(Self { client })
    }
}

impl HttpClient for ReqwestClient {
    fn send(&self, req: &HttpRequest) -> Result<HttpResponse, HttpError> {
        if !url_allowed(&req.url) {
            return Err(HttpError("izin verilmeyen adres".into()));
        }
        let mut b = match req.method {
            Method::Get => self.client.get(&req.url),
            Method::Post => self.client.post(&req.url),
        };
        for (k, v) in &req.headers {
            b = b.header(k, v);
        }
        b = match &req.body {
            Body::None => b,
            Body::Json(s) => b.header("Content-Type", "application/json").body(s.clone()),
            Body::Form(f) => {
                let enc = url::form_urlencoded::Serializer::new(String::new())
                    .extend_pairs(f.iter().map(|(k, v)| (k.as_str(), v.as_str())))
                    .finish();
                b.header("Content-Type", "application/x-www-form-urlencoded")
                    .body(enc)
            }
        };
        let resp = b
            .send()
            .map_err(|e| HttpError(format!("ağ hatası ({})", classify(&e))))?;
        let status = resp.status().as_u16();
        let retry_after_secs = resp
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok());
        let num = |h: &str| {
            resp.headers()
                .get(h)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse::<u64>().ok())
        };
        let rate_reset_in_secs = num("x-ratelimit-reset-in");
        let rate_remaining = num("x-ratelimit-remaining");
        let mut buf = Vec::new();
        resp.take(MAX_BODY_BYTES)
            .read_to_end(&mut buf)
            .map_err(|_| HttpError("yanıt okunamadı".into()))?;
        Ok(HttpResponse {
            status,
            body: String::from_utf8_lossy(&buf).into_owned(),
            retry_after_secs,
            rate_reset_in_secs,
            rate_remaining,
        })
    }
}

fn classify(e: &reqwest::Error) -> &'static str {
    if e.is_timeout() {
        "zaman aşımı"
    } else if e.is_connect() {
        "bağlantı kurulamadı"
    } else {
        "istek başarısız"
    }
}

#[cfg(test)]
pub(crate) mod mock {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::Mutex;

    /// Sıradaki yanıtları verir (bitince 200 `{}`), istekleri kaydeder.
    #[derive(Default)]
    pub struct MockHttp {
        pub requests: Mutex<Vec<HttpRequest>>,
        pub responses: Mutex<VecDeque<Result<HttpResponse, HttpError>>>,
    }

    impl MockHttp {
        pub fn push(&self, status: u16, body: &str) {
            self.responses.lock().unwrap().push_back(Ok(HttpResponse {
                status,
                body: body.into(),
                retry_after_secs: None,
                rate_reset_in_secs: None,
                rate_remaining: None,
            }));
        }
        pub fn push_rate(&self, status: u16, remaining: u64, reset_in: u64) {
            self.responses.lock().unwrap().push_back(Ok(HttpResponse {
                status,
                body: "{}".into(),
                retry_after_secs: None,
                rate_reset_in_secs: Some(reset_in),
                rate_remaining: Some(remaining),
            }));
        }
        pub fn push_err(&self) {
            self.responses
                .lock()
                .unwrap()
                .push_back(Err(HttpError("ağ hatası".into())));
        }
        pub fn count(&self) -> usize {
            self.requests.lock().unwrap().len()
        }
        pub fn req(&self, i: usize) -> HttpRequest {
            self.requests.lock().unwrap()[i].clone()
        }
    }

    impl HttpClient for MockHttp {
        fn send(&self, req: &HttpRequest) -> Result<HttpResponse, HttpError> {
            assert!(url_allowed(&req.url), "izinsiz adres: {}", req.url);
            self.requests.lock().unwrap().push(req.clone());
            self.responses
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(Ok(HttpResponse {
                    status: 200,
                    body: "{}".into(),
                    retry_after_secs: None,
                    rate_reset_in_secs: None,
                    rate_remaining: None,
                }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_https_allowlisted_hosts() {
        assert!(url_allowed("https://api.listenbrainz.org/1/submit-listens"));
        assert!(url_allowed("https://ws.audioscrobbler.com/2.0/"));
        assert!(!url_allowed("http://api.listenbrainz.org/1/submit-listens"));
        assert!(!url_allowed("https://evil.example/ws.audioscrobbler.com"));
        assert!(!url_allowed("https://ws.audioscrobbler.com.evil.example/"));
        assert!(!url_allowed("https://user:pw@ws.audioscrobbler.com/2.0/"));
        assert!(!url_allowed("not a url"));
    }
}
