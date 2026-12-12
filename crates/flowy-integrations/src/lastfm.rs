//! Last.fm API 2.0 istemcisi (masaüstü kimlik doğrulama akışı). API anahtarı ve gizli
//! anahtarı KULLANICI sağlar; uygulamaya gömülü hiçbir sır yoktur.
//!
//! İmza: `api_sig` = md5( ad+değer çiftleri ad sırasına göre bitiştirilmiş + gizli ).
//! `format` ve `callback` imzaya girmez. Gizli anahtar, imza ve oturum anahtarı
//! günlüğe/hataya girmez.

use std::sync::Arc;

use md5::{Digest, Md5};
use serde_json::Value;

use crate::http::{Body, HttpClient, HttpRequest, Method};
use crate::model::{Outcome, Scrobble, ScrobbleTrack};

const API: &str = "https://ws.audioscrobbler.com/2.0/";
/// Tarayıcıda açılacak izin sayfası (HTTP isteği DEĞİL; kullanıcının tarayıcısı açar).
const AUTH_PAGE: &str = "https://www.last.fm/api/auth/";
pub const BATCH: usize = 50;

/// Last.fm imzası (küçük harf onaltılık md5).
pub fn api_sig(params: &[(String, String)], secret: &str) -> String {
    let mut sorted: Vec<&(String, String)> = params
        .iter()
        .filter(|(k, _)| k != "format" && k != "callback")
        .collect();
    sorted.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    let mut h = Md5::new();
    for (k, v) in sorted {
        h.update(k.as_bytes());
        h.update(v.as_bytes());
    }
    h.update(secret.as_bytes());
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn signed_form(mut params: Vec<(String, String)>, secret: &str) -> Vec<(String, String)> {
    let sig = api_sig(&params, secret);
    params.push(("api_sig".into(), sig));
    params.push(("format".into(), "json".into()));
    params
}

fn p(k: &str, v: &str) -> (String, String) {
    (k.to_string(), v.to_string())
}

pub struct Credentials<'a> {
    pub api_key: &'a str,
    pub secret: &'a str,
}

pub struct LastFm {
    http: Arc<dyn HttpClient>,
}

/// Kullanıcının tarayıcıda onaylaması gereken istek.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthRequest {
    pub token: String,
    pub url: String,
}

fn error_code(v: &Value) -> Option<i64> {
    v.get("error").and_then(Value::as_i64)
}

impl LastFm {
    pub fn new(http: Arc<dyn HttpClient>) -> Self {
        Self { http }
    }

    fn call(&self, form: Vec<(String, String)>) -> Result<(u16, Value, Option<u64>), String> {
        let req = HttpRequest {
            method: Method::Post,
            url: API.into(),
            headers: vec![],
            body: Body::Form(form),
        };
        let r = self
            .http
            .send(&req)
            .map_err(|_| "Last.fm'e ulaşılamadı".to_string())?;
        let v: Value = serde_json::from_str(&r.body).unwrap_or(Value::Null);
        Ok((r.status, v, r.retry_after_secs))
    }

    /// 1. adım: auth.getToken, ardından kullanıcıyı `url`'ye gönder.
    pub fn begin_auth(&self, c: &Credentials) -> Result<AuthRequest, String> {
        let form = signed_form(
            vec![p("method", "auth.getToken"), p("api_key", c.api_key)],
            c.secret,
        );
        let (st, v, _) = self.call(form)?;
        let token =
            v["token"]
                .as_str()
                .filter(|_| st == 200)
                .ok_or_else(|| match error_code(&v) {
                    Some(10) | Some(26) => "API anahtarı geçersiz".to_string(),
                    _ => "Last.fm izin isteği başarısız".to_string(),
                })?;
        let url =
            url::Url::parse_with_params(AUTH_PAGE, [("api_key", c.api_key), ("token", token)])
                .map_err(|_| "Adres oluşturulamadı".to_string())?
                .to_string();
        Ok(AuthRequest {
            token: token.to_string(),
            url,
        })
    }

    /// 2. adım: kullanıcı onayladıktan sonra auth.getSession; (oturum anahtarı, kullanıcı adı).
    pub fn finish_auth(&self, c: &Credentials, token: &str) -> Result<(String, String), String> {
        let form = signed_form(
            vec![
                p("method", "auth.getSession"),
                p("api_key", c.api_key),
                p("token", token),
            ],
            c.secret,
        );
        let (st, v, _) = self.call(form)?;
        match (v["session"]["key"].as_str(), st) {
            (Some(k), 200) => Ok((
                k.to_string(),
                v["session"]["name"].as_str().unwrap_or("").to_string(),
            )),
            _ => Err(match error_code(&v) {
                Some(14) => "Henüz izin verilmedi; tarayıcıda onaylayıp tekrar deneyin".into(),
                Some(15) => "İzin isteğinin süresi doldu; yeniden başlatın".into(),
                _ => "Last.fm oturumu açılamadı".to_string(),
            }),
        }
    }

    fn outcome(st: u16, v: &Value, retry_after: Option<u64>) -> Outcome {
        if let Some(code) = error_code(v) {
            return match code {
                4 | 9 | 10 | 13 | 26 => Outcome::AuthFailed,
                8 | 11 | 16 | 29 => Outcome::Retry {
                    after_secs: retry_after,
                },
                _ => Outcome::Rejected,
            };
        }
        match st {
            200..=299 => Outcome::Ok,
            401 | 403 => Outcome::AuthFailed,
            400..=499 if st != 429 => Outcome::Rejected,
            _ => Outcome::Retry {
                after_secs: retry_after,
            },
        }
    }

    fn track_params(params: &mut Vec<(String, String)>, t: &ScrobbleTrack, idx: Option<usize>) {
        let name = |k: &str| match idx {
            Some(i) => format!("{k}[{i}]"),
            None => k.to_string(),
        };
        params.push((name("artist"), t.artist_primary().to_string()));
        params.push((name("track"), t.title.clone()));
        if let Some(a) = &t.album {
            params.push((name("album"), a.clone()));
        }
        if let Some(d) = t.duration_ms {
            params.push((name("duration"), (d / 1000).to_string()));
        }
    }

    pub fn playing_now(&self, c: &Credentials, sk: &str, t: &ScrobbleTrack) -> Outcome {
        let mut params = vec![
            p("method", "track.updateNowPlaying"),
            p("api_key", c.api_key),
            p("sk", sk),
        ];
        Self::track_params(&mut params, t, None);
        match self.call(signed_form(params, c.secret)) {
            Err(_) => Outcome::Retry { after_secs: None },
            Ok((st, v, ra)) => Self::outcome(st, &v, ra),
        }
    }

    pub fn scrobble(&self, c: &Credentials, sk: &str, items: &[Scrobble]) -> Outcome {
        let mut params = vec![
            p("method", "track.scrobble"),
            p("api_key", c.api_key),
            p("sk", sk),
        ];
        for (i, s) in items.iter().enumerate() {
            Self::track_params(&mut params, &s.track, Some(i));
            params.push((format!("timestamp[{i}]"), s.listened_at.to_string()));
        }
        match self.call(signed_form(params, c.secret)) {
            Err(_) => Outcome::Retry { after_secs: None },
            Ok((st, v, ra)) => Self::outcome(st, &v, ra),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::mock::MockHttp;

    fn params(v: &[(&str, &str)]) -> Vec<(String, String)> {
        v.iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect()
    }

    /// Test vektörü (bağımsız hesap: Python `hashlib.md5`):
    /// girdi = "api_keyxxxxxxxxxxxxxxxxmethodauth.getSessiontokenyyyyyyyy" + "mysecret"
    #[test]
    fn api_sig_vector_documented() {
        let p = params(&[
            ("token", "yyyyyyyy"),
            ("method", "auth.getSession"),
            ("api_key", "xxxxxxxxxxxxxxxx"),
        ]);
        assert_eq!(api_sig(&p, "mysecret"), "04d99a46ed99a0217e7c90e4f5f0ed30");
    }

    /// `format` imzaya girmez; UTF-8 değerler baytlarıyla imzalanır.
    /// girdi = "api_keyk" + "artistSezen Aksu" + "methodtrack.scrobble" + "trackİstanbul" + "s3"
    #[test]
    fn api_sig_excludes_format_and_handles_utf8() {
        let p = params(&[
            ("track", "İstanbul"),
            ("artist", "Sezen Aksu"),
            ("method", "track.scrobble"),
            ("api_key", "k"),
            ("format", "json"),
        ]);
        assert_eq!(api_sig(&p, "s3"), "53bf3de2f32390e50fb326ce9675c5e7");
    }

    #[test]
    fn auth_flow_and_scrobble_form() {
        let http = Arc::new(MockHttp::default());
        let lf = LastFm::new(http.clone());
        let c = Credentials {
            api_key: "key",
            secret: "sec",
        };
        http.push(200, r#"{"token":"tok123"}"#);
        let a = lf.begin_auth(&c).unwrap();
        assert_eq!(
            a.url,
            "https://www.last.fm/api/auth/?api_key=key&token=tok123"
        );
        http.push(200, r#"{"session":{"name":"ali","key":"SK"}}"#);
        assert_eq!(
            lf.finish_auth(&c, "tok123").unwrap(),
            ("SK".into(), "ali".into())
        );
        http.push(200, r#"{"scrobbles":{}}"#);
        let s = Scrobble {
            track: ScrobbleTrack {
                title: "T".into(),
                artists: vec!["A".into()],
                album: None,
                duration_ms: Some(61_000),
            },
            listened_at: 77,
        };
        assert_eq!(lf.scrobble(&c, "SK", &[s]), Outcome::Ok);
        let Body::Form(f) = http.req(2).body else {
            panic!()
        };
        assert!(f.contains(&("artist[0]".into(), "A".into())));
        assert!(f.contains(&("timestamp[0]".into(), "77".into())));
        assert!(f.contains(&("duration[0]".into(), "61".into())));
        let sig = f.iter().find(|(k, _)| k == "api_sig").unwrap().1.clone();
        let without: Vec<_> = f.iter().filter(|(k, _)| k != "api_sig").cloned().collect();
        assert_eq!(sig, api_sig(&without, "sec"));
    }

    #[test]
    fn error_codes_map_to_outcomes() {
        let http = Arc::new(MockHttp::default());
        let lf = LastFm::new(http.clone());
        let c = Credentials {
            api_key: "k",
            secret: "s",
        };
        let t = ScrobbleTrack {
            title: "T".into(),
            artists: vec!["A".into()],
            album: None,
            duration_ms: None,
        };
        for (code, want) in [
            (9, Outcome::AuthFailed),
            (13, Outcome::AuthFailed),
            (11, Outcome::Retry { after_secs: None }),
            (29, Outcome::Retry { after_secs: None }),
            (6, Outcome::Rejected),
        ] {
            http.push(200, &format!(r#"{{"error":{code},"message":"x"}}"#));
            assert_eq!(lf.playing_now(&c, "sk", &t), want, "{code}");
        }
    }
}
