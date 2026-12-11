//! Oynatma adresi çözümü: VISIONOS player yanıtı, yedek olarak `yt-dlp`.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use flowy_plugin_api::{
    AudioCodec, AudioProvider, AudioStream, ErrorKind, ProviderError, ProviderResult, Track,
    UrlRewriter, with_timeout,
};
use serde_json::Value;

use crate::client::YtMusic;
use crate::clients::{self, UA};

const RESOLVE_TIMEOUT: Duration = Duration::from_secs(20);
/// rustypipe'ın TV istemcisi için kullandığı kullanıcı aracısı (akış adresleriyle uyumlu).
const TV_UA: &str = "Mozilla/5.0 (SMART-TV; Linux; Tizen 5.0) AppleWebKit/538.1 (KHTML, like Gecko) Version/5.0 NativeTVAds Safari/538.1";
const YTDLP_TIMEOUT: Duration = Duration::from_secs(25);

fn expire_of(url: &str) -> Option<i64> {
    url.split_once('?')?
        .1
        .split('&')
        .find_map(|kv| kv.strip_prefix("expire="))?
        .parse()
        .ok()
}

/// Akış adresi: https ve `*.googlevideo.com`.
pub fn is_stream_url(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|u| {
        u.scheme() == "https"
            && u.host_str()
                .is_some_and(|h| h.ends_with(".googlevideo.com"))
    })
}

/// YouTube video kimliği: 11 karakter `[A-Za-z0-9_-]`.
pub fn is_valid_video_id(id: &str) -> bool {
    id.len() == 11
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

static YTDLP_SLOT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

fn headers() -> Vec<(String, String)> {
    vec![("User-Agent".into(), UA.into())]
}

fn num(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| v.as_str()?.parse().ok())
}

/// Oynatıcı yanıtından ses akışlarını çıkarır: AAC önce, her grupta bitrate azalan.
/// `playabilityStatus` OK değilse `Unavailable` (LOGIN_REQUIRED için `Auth`).
pub fn parse_player_response(json: &Value) -> ProviderResult<Vec<AudioStream>> {
    let ps = &json["playabilityStatus"];
    match ps["status"].as_str() {
        Some("OK") => {}
        Some("LOGIN_REQUIRED") => {
            return Err(ProviderError::new(
                ErrorKind::Auth,
                ps["reason"].as_str().unwrap_or("giriş gerekli"),
            ));
        }
        other => {
            return Err(ProviderError::new(
                ErrorKind::Unavailable,
                format!(
                    "{}: {}",
                    other.unwrap_or("durum yok"),
                    ps["reason"].as_str().unwrap_or("oynatılamıyor")
                ),
            ));
        }
    }
    let fallback_loudness = json["playerConfig"]["audioConfig"]["loudnessDb"].as_f64();
    let mut out: Vec<AudioStream> = json["streamingData"]["adaptiveFormats"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| {
            let mime = f["mimeType"].as_str()?;
            if !mime.starts_with("audio/") {
                return None;
            }
            let url = f["url"].as_str()?.to_string();
            if !is_stream_url(&url) {
                return None;
            }
            let codec = if mime.contains("mp4a") {
                AudioCodec::Aac
            } else if mime.contains("opus") {
                AudioCodec::Opus
            } else {
                AudioCodec::Other(mime.to_string())
            };
            Some(AudioStream {
                codec,
                bitrate: num(&f["bitrate"])? as u32,
                content_length: num(&f["contentLength"]),
                expires_at: expire_of(&url),
                loudness_db: f["loudnessDb"]
                    .as_f64()
                    .or(fallback_loudness)
                    .map(|v| v as f32),
                headers: headers(),
                url,
            })
        })
        .collect();
    if out.is_empty() {
        return Err(ProviderError::new(
            ErrorKind::Unavailable,
            "ses akışı bulunamadı",
        ));
    }
    out.sort_by_key(|s| (s.codec != AudioCodec::Aac, std::cmp::Reverse(s.bitrate)));
    Ok(out)
}

/// `yt-dlp -f 140 -g`; yalnızca PATH'te varsa çalışır. Kabuk yok, URL argüman olarak geçer.
async fn ytdlp_fallback(video_id: &str) -> ProviderResult<Vec<AudioStream>> {
    if !is_valid_video_id(video_id) {
        return Err(ProviderError::new(
            ErrorKind::NotFound,
            "geçersiz video kimliği",
        ));
    }
    let _slot = YTDLP_SLOT
        .acquire()
        .await
        .map_err(|_| ProviderError::new(ErrorKind::Other, "yt-dlp kuyruğu kapalı"))?;
    let page = format!("https://www.youtube.com/watch?v={video_id}");
    let mut cmd = tokio::process::Command::new("yt-dlp");
    cmd.args([
        "--ignore-config",
        "--no-cache-dir",
        "--no-cookies",
        "--no-cookies-from-browser",
        "-f",
        "140",
        "-g",
        "--no-playlist",
        "--",
    ])
    .arg(page)
    .kill_on_drop(true)
    .stdin(std::process::Stdio::null());
    let out = tokio::time::timeout(YTDLP_TIMEOUT, cmd.output())
        .await
        .map_err(|_| ProviderError::new(ErrorKind::Timeout, "yt-dlp zaman aşımı"))?
        .map_err(|e| ProviderError::new(ErrorKind::Unavailable, format!("yt-dlp yok: {e}")))?;
    let url = String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .to_string();
    if !out.status.success() || !is_stream_url(&url) {
        return Err(ProviderError::new(
            ErrorKind::Unavailable,
            "yt-dlp adres döndürmedi",
        ));
    }
    Ok(vec![AudioStream {
        codec: AudioCodec::Aac,
        bitrate: 129_000,
        content_length: None,
        expires_at: expire_of(&url),
        loudness_db: None,
        headers: vec![],
        url,
    }])
}

/// Yaş/içerik doğrulaması isteyen `playabilityStatus` kodları (tam eşleşme).
const AGE_STATUSES: [&str; 3] = [
    "AGE_VERIFICATION_REQUIRED",
    "AGE_CHECK_REQUIRED",
    "CONTENT_CHECK_REQUIRED",
];

/// Anonim yol oturum/yaş doğrulaması istedi mi (TV istemcisiyle kimlikli yeniden deneme)?
/// `LOGIN_REQUIRED` (`ErrorKind::Auth`) veya durum kodu tam olarak yaş doğrulaması.
pub fn needs_login(e: &ProviderError) -> bool {
    e.kind == ErrorKind::Auth
        || e.message
            .split_once(':')
            .is_some_and(|(status, _)| AGE_STATUSES.contains(&status.trim()))
}

/// rustypipe TV oynatıcı seslerini akış modeline çevirir: yalnızca googlevideo https
/// adresleri; DRM'li ve özgün olmayan (dublaj/betimleme) kanallar atlanır; sıra itag 140
/// (AAC), diğer AAC, sonra bitrate azalan.
fn tv_audio(streams: &[rustypipe::model::AudioStream]) -> ProviderResult<Vec<AudioStream>> {
    use rustypipe::model::{AudioCodec as C, AudioTrackType as T};
    let mut v: Vec<(u32, AudioStream)> = streams
        .iter()
        .filter(|a| is_stream_url(&a.url) && a.drm_track_type.is_none())
        .filter(|a| match &a.track {
            None => true,
            Some(t) => match t.track_type {
                Some(T::Original) => true,
                Some(_) => false,
                None => t.is_default,
            },
        })
        .map(|a| {
            let codec = match a.codec {
                C::Mp4a => AudioCodec::Aac,
                C::Opus => AudioCodec::Opus,
                _ => AudioCodec::Other(a.mime.clone()),
            };
            (
                a.itag,
                AudioStream {
                    codec,
                    bitrate: a.bitrate,
                    content_length: Some(a.size).filter(|s| *s > 0),
                    expires_at: expire_of(&a.url),
                    loudness_db: a.loudness_db,
                    headers: vec![("User-Agent".into(), TV_UA.into())],
                    url: a.url.clone(),
                },
            )
        })
        .collect();
    if v.is_empty() {
        return Err(ProviderError::new(
            ErrorKind::Unavailable,
            "ses akışı bulunamadı",
        ));
    }
    v.sort_by_key(|(itag, s)| {
        (
            *itag != 140,
            s.codec != AudioCodec::Aac,
            std::cmp::Reverse(s.bitrate),
        )
    });
    Ok(v.into_iter().map(|(_, s)| s).collect())
}

impl YtMusic {
    /// Aygıt kodu oturumuyla TV istemcisinden kimlikli akış (yaş kısıtlı içerik).
    async fn resolve_tv(&self, video_id: &str) -> ProviderResult<Vec<AudioStream>> {
        let q = self.query().authenticated();
        let p = self
            .guard(async {
                q.player_from_client(video_id, rustypipe::client::ClientType::Tv)
                    .await
                    .map_err(|e| {
                        let mut pe = crate::mapping::map_error(&e);
                        pe.message = "kimlikli oynatma başarısız".into();
                        pe
                    })
            })
            .await?;
        tv_audio(&p.audio_streams)
    }

    async fn resolve_visionos(&self, video_id: &str) -> ProviderResult<Vec<AudioStream>> {
        let http = clients::http_client()
            .map_err(|e| ProviderError::new(ErrorKind::Other, e.to_string()))?;
        if self.visitor_data().is_none() {
            self.remember_visitor().await;
        }
        let mut vd = self.visitor_data();
        let mut last = ProviderError::new(ErrorKind::Unavailable, "çözülemedi");
        for attempt in 0..2 {
            let visitor = match vd.take() {
                Some(v) if attempt == 0 => v,
                _ => clients::scrape_visitor_data(&http).await?,
            };
            let json = clients::fetch_player(&http, video_id, &visitor).await?;
            match parse_player_response(&json) {
                Ok(s) => return Ok(s),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    /// Paylaşılan düğüm hafızası; ses katmanı URL'leri bununla yeniden yazar.
    pub fn url_rewriter(&self) -> Arc<dyn UrlRewriter> {
        self.nodes.clone()
    }
}

#[async_trait]
impl AudioProvider for YtMusic {
    fn id(&self) -> &str {
        crate::PROVIDER_ID
    }

    async fn resolve_streams(&self, track: &Track) -> ProviderResult<Vec<AudioStream>> {
        if track.id.trim().is_empty() {
            return Err(ProviderError::new(ErrorKind::NotFound, "şarkı kimliği boş"));
        }
        let first = with_timeout(RESOLVE_TIMEOUT, self.resolve_visionos(&track.id)).await;
        let err = match first {
            Ok(s) => return Ok(s),
            Err(e) => e,
        };
        if err.kind == ErrorKind::RateLimited {
            return Err(err);
        }
        if needs_login(&err)
            && self.capabilities().authenticated_playback
            && let Ok(s) = with_timeout(RESOLVE_TIMEOUT, self.resolve_tv(&track.id)).await
        {
            return Ok(s);
        }
        match ytdlp_fallback(&track.id).await {
            Ok(s) => Ok(s),
            Err(_) => Err(err),
        }
    }
}

#[cfg(test)]
mod tv_tests {
    use super::*;
    use serde_json::json;

    fn rp_stream(
        url: &str,
        itag: u32,
        bitrate: u32,
        codec: &str,
        drm: Option<&str>,
        track: Option<(bool, Option<&str>)>,
    ) -> rustypipe::model::AudioStream {
        serde_json::from_value(json!({
            "url": url, "itag": itag, "bitrate": bitrate, "average_bitrate": bitrate,
            "size": 1000, "index_range": null, "init_range": null, "duration_ms": 1000,
            "mime": "audio/mp4", "format": "m4a", "codec": codec, "channels": 2,
            "loudness_db": null, "drm_track_type": drm, "drm_systems": [],
            "track": track.map(|(d, t)| json!({
                "id": "x.0", "lang": "en", "lang_name": "English", "is_default": d, "track_type": t,
            })),
        }))
        .unwrap()
    }

    const U: &str = "https://rr1.googlevideo.com/videoplayback?expire=1&x=1";

    #[test]
    fn needs_login_matches_exact_statuses_only() {
        let e = |k, m: &str| ProviderError::new(k, m);
        assert!(needs_login(&e(ErrorKind::Auth, "giriş gerekli")));
        assert!(needs_login(&e(
            ErrorKind::Unavailable,
            "AGE_VERIFICATION_REQUIRED: confirm your age"
        )));
        assert!(needs_login(&e(
            ErrorKind::Unavailable,
            "CONTENT_CHECK_REQUIRED: x"
        )));
        for m in [
            "UNPLAYABLE: bad MESSAGE on PAGE",
            "ERROR: image usage manage",
            "ses akışı bulunamadı",
            "LOGIN_REQUIREDX: y",
        ] {
            assert!(!needs_login(&e(ErrorKind::Unavailable, m)), "{m}");
        }
    }

    #[test]
    fn tv_audio_orders_filters_and_validates() {
        let s = vec![
            rp_stream(U, 251, 160_000, "opus", None, None),
            rp_stream(U, 139, 48_000, "mp4a", None, None),
            rp_stream(
                U,
                140,
                130_000,
                "mp4a",
                None,
                Some((true, Some("original"))),
            ),
            rp_stream(U, 140, 130_001, "mp4a", Some("audio"), None), // DRM: atlanır
            rp_stream(U, 140, 130_002, "mp4a", None, Some((false, Some("dubbed")))), // dublaj
            rp_stream("https://evil.example.com/a", 140, 999, "mp4a", None, None),
            rp_stream("http://rr1.googlevideo.com/a", 140, 999, "mp4a", None, None),
        ];
        let out = tv_audio(&s).unwrap();
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].bitrate, 130_000); // itag 140 önce
        assert_eq!(out[1].bitrate, 48_000); // sonra diğer AAC
        assert_eq!(out[2].codec, AudioCodec::Opus);
        assert_eq!(out[0].expires_at, Some(1));
        assert!(out.iter().all(|a| is_stream_url(&a.url)));
        assert!(tv_audio(&s[3..]).is_err());
    }
}
