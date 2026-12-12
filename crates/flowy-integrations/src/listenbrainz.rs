//! ListenBrainz API istemcisi (https://api.listenbrainz.org/1/). Belirteç yalnızca
//! `Authorization` başlığında gider; günlüğe/hataya girmez.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::http::{Body, HttpClient, HttpRequest, Method};
use crate::model::{Outcome, Scrobble, ScrobbleTrack};

const BASE: &str = "https://api.listenbrainz.org/1";
/// Tek istekte gönderilecek en çok dinleme.
pub const BATCH: usize = 50;

/// İstekler arası en az bekleme (ListenBrainz: saniyede en çok bir çağrı).
const MIN_GAP: Duration = Duration::from_secs(1);
/// Bu süreden uzun beklemek gerekiyorsa uyumak yerine ertelenir.
const MAX_SLEEP: Duration = Duration::from_secs(10);

pub struct ListenBrainz {
    http: Arc<dyn HttpClient>,
    min_gap: Duration,
    /// Bir sonraki isteğin izin verildiği an.
    next_ok: Mutex<Option<Instant>>,
}

fn track_metadata(t: &ScrobbleTrack) -> Value {
    let mut info = json!({
        "media_player": "Flowy",
        "submission_client": "Flowy",
        "submission_client_version": env!("CARGO_PKG_VERSION"),
    });
    if let Some(d) = t.duration_ms {
        info["duration_ms"] = json!(d);
    }
    let mut md = json!({
        "artist_name": t.artist_joined(),
        "track_name": t.title,
        "additional_info": info,
    });
    if let Some(a) = &t.album {
        md["release_name"] = json!(a);
    }
    md
}

pub fn playing_now_body(t: &ScrobbleTrack) -> String {
    json!({
        "listen_type": "playing_now",
        "payload": [{ "track_metadata": track_metadata(t) }],
    })
    .to_string()
}

/// Tek dinleme `single`, birden çoğu `import` olarak gider.
pub fn listens_body(items: &[Scrobble]) -> String {
    let kind = if items.len() == 1 { "single" } else { "import" };
    let payload: Vec<Value> = items
        .iter()
        .map(
            |s| json!({ "listened_at": s.listened_at, "track_metadata": track_metadata(&s.track) }),
        )
        .collect();
    json!({ "listen_type": kind, "payload": payload }).to_string()
}

impl ListenBrainz {
    pub fn new(http: Arc<dyn HttpClient>) -> Self {
        Self {
            http,
            min_gap: MIN_GAP,
            next_ok: Mutex::new(None),
        }
    }

    #[cfg(test)]
    pub(crate) fn without_pacing(self) -> Self {
        self.with_min_gap(Duration::ZERO)
    }

    /// İstekler arası en az bekleme (gönderici kendi aralığını buna eşitler).
    pub(crate) fn with_min_gap(mut self, gap: Duration) -> Self {
        self.min_gap = gap;
        self
    }

    /// Hız sınırı başlıklarına göre bir sonraki isteğe kalan süre. Gönderici bunu uyumadan
    /// (mesaj beklerken) bekler; böylece `wait_turn` neredeyse hiç uyumaz.
    pub(crate) fn ready_in(&self) -> Duration {
        self.next_ok
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .map_or(Duration::ZERO, |t| {
                t.saturating_duration_since(Instant::now())
            })
    }

    fn auth(token: &str) -> Vec<(String, String)> {
        vec![("Authorization".into(), format!("Token {token}"))]
    }

    /// Hız sınırına uyar: gerekirse kısa uyur; çok uzunsa `Err(bekleme)` döner.
    fn wait_turn(&self) -> Result<(), u64> {
        let g = self.next_ok.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(t) = *g {
            let wait = t.saturating_duration_since(Instant::now());
            if wait > MAX_SLEEP {
                return Err(wait.as_secs().max(1));
            }
            std::thread::sleep(wait);
        }
        Ok(())
    }

    fn submit_body(&self, token: &str, body: String) -> Outcome {
        if let Err(after) = self.wait_turn() {
            return Outcome::Retry {
                after_secs: Some(after),
            };
        }
        let req = HttpRequest {
            method: Method::Post,
            url: format!("{BASE}/submit-listens"),
            headers: Self::auth(token),
            body: Body::Json(body),
        };
        let res = self.http.send(&req);
        let mut gap = self.min_gap;
        if let Ok(r) = &res
            && (r.status == 429 || r.rate_remaining == Some(0))
            && let Some(reset) = r.rate_reset_in_secs
        {
            gap = gap.max(Duration::from_secs(reset));
        }
        *self.next_ok.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now() + gap);
        match res {
            Err(_) => Outcome::Retry { after_secs: None },
            Ok(r) => match r.status {
                200..=299 => Outcome::Ok,
                401 | 403 => Outcome::AuthFailed,
                429 => Outcome::Retry {
                    after_secs: r.retry_after_secs.or(r.rate_reset_in_secs),
                },
                400..=499 => Outcome::Rejected,
                _ => Outcome::Retry {
                    after_secs: r.retry_after_secs,
                },
            },
        }
    }

    pub fn playing_now(&self, token: &str, t: &ScrobbleTrack) -> Outcome {
        self.submit_body(token, playing_now_body(t))
    }

    pub fn submit(&self, token: &str, items: &[Scrobble]) -> Outcome {
        self.submit_body(token, listens_body(items))
    }

    /// Belirteci doğrular; kullanıcı adını döndürür.
    pub fn validate(&self, token: &str) -> Result<String, String> {
        let req = HttpRequest {
            method: Method::Get,
            url: format!("{BASE}/validate-token"),
            headers: Self::auth(token),
            body: Body::None,
        };
        let r = self
            .http
            .send(&req)
            .map_err(|_| "ListenBrainz'e ulaşılamadı".to_string())?;
        if r.status != 200 {
            return Err("Belirteç doğrulanamadı".into());
        }
        let v: Value =
            serde_json::from_str(&r.body).map_err(|_| "Beklenmeyen yanıt".to_string())?;
        if v["valid"].as_bool() == Some(true) {
            Ok(v["user_name"].as_str().unwrap_or("").to_string())
        } else {
            Err("Belirteç geçersiz".into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::mock::MockHttp;

    fn sc(at: i64) -> Scrobble {
        Scrobble {
            track: ScrobbleTrack {
                title: "T".into(),
                artists: vec!["A".into(), "B".into()],
                album: Some("Alb".into()),
                duration_ms: Some(1234),
            },
            listened_at: at,
        }
    }

    #[test]
    fn single_vs_import_payloads() {
        let v: Value = serde_json::from_str(&listens_body(&[sc(5)])).unwrap();
        assert_eq!(v["listen_type"], "single");
        assert_eq!(v["payload"][0]["listened_at"], 5);
        assert_eq!(v["payload"][0]["track_metadata"]["artist_name"], "A, B");
        assert_eq!(v["payload"][0]["track_metadata"]["release_name"], "Alb");
        let v: Value = serde_json::from_str(&listens_body(&[sc(5), sc(6)])).unwrap();
        assert_eq!(v["listen_type"], "import");
        let v: Value = serde_json::from_str(&playing_now_body(&sc(1).track)).unwrap();
        assert_eq!(v["listen_type"], "playing_now");
        assert!(v["payload"][0].get("listened_at").is_none());
    }

    #[test]
    fn status_mapping_and_token_header() {
        let http = Arc::new(MockHttp::default());
        let lb = ListenBrainz::new(http.clone()).without_pacing();
        for (st, want) in [
            (200, Outcome::Ok),
            (401, Outcome::AuthFailed),
            (400, Outcome::Rejected),
            (429, Outcome::Retry { after_secs: None }),
            (503, Outcome::Retry { after_secs: None }),
        ] {
            http.push(st, "{}");
            assert_eq!(lb.submit("tok", &[sc(1)]), want, "{st}");
        }
        http.push_err();
        assert_eq!(
            lb.submit("tok", &[sc(1)]),
            Outcome::Retry { after_secs: None }
        );
        let r = http.req(0);
        assert_eq!(r.headers[0], ("Authorization".into(), "Token tok".into()));
    }

    #[test]
    fn pacing_and_rate_limit_headers() {
        let http = Arc::new(MockHttp::default());
        let lb = ListenBrainz::new(http.clone());
        let t0 = Instant::now();
        http.push(200, "{}");
        http.push_rate(200, 0, 30);
        http.push(200, "{}");
        assert_eq!(lb.submit("t", &[sc(1)]), Outcome::Ok);
        assert_eq!(lb.submit("t", &[sc(2)]), Outcome::Ok);
        // At least 1 s between the two requests.
        assert!(t0.elapsed() >= Duration::from_secs(1));
        // Remaining == 0 with a 30 s reset: further calls are deferred, not slept on.
        let o = lb.submit("t", &[sc(3)]);
        assert!(matches!(o, Outcome::Retry { after_secs: Some(n) } if (28..=30).contains(&n)));
        assert_eq!(http.count(), 2);
    }

    #[test]
    fn rate_429_uses_reset_in() {
        let http = Arc::new(MockHttp::default());
        let lb = ListenBrainz::new(http.clone()).without_pacing();
        http.push_rate(429, 0, 7);
        assert_eq!(
            lb.submit("t", &[sc(1)]),
            Outcome::Retry {
                after_secs: Some(7)
            }
        );
    }

    #[test]
    fn validate_token() {
        let http = Arc::new(MockHttp::default());
        let lb = ListenBrainz::new(http.clone()).without_pacing();
        http.push(200, r#"{"valid":true,"user_name":"ali"}"#);
        assert_eq!(lb.validate("t").unwrap(), "ali");
        http.push(200, r#"{"valid":false}"#);
        assert!(lb.validate("t").is_err());
    }
}
