//! VISIONOS istemci bağlamıyla `youtubei/v1/player` isteği (rustypipe'ın iOS adresleri
//! PO token olmadan 1 MiB ile sınırlı; bu yol sınırsız adres verir).

use std::time::Duration;

use flowy_plugin_api::{ErrorKind, ProviderError, ProviderResult};
use serde_json::{Value, json};

pub const UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 15_7_3) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15";
const PLAYER_URL: &str = "https://www.youtube.com/youtubei/v1/player?prettyPrint=false";
const HOME_URL: &str = "https://www.youtube.com/";

pub fn http_client() -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(UA)
        .connect_timeout(Duration::from_millis(1500))
        .build()
}

pub(crate) fn net_err(e: reqwest::Error) -> ProviderError {
    let kind = if e.is_timeout() {
        ErrorKind::Timeout
    } else {
        ErrorKind::Network
    };
    ProviderError::new(kind, e.to_string())
}

/// `visitorData` değerini youtube.com ana sayfasından kazır.
pub async fn scrape_visitor_data(http: &reqwest::Client) -> ProviderResult<String> {
    let html = http
        .get(HOME_URL)
        .header("Accept-Language", "en")
        .send()
        .await
        .map_err(net_err)?
        .text()
        .await
        .map_err(net_err)?;
    html.split("\"visitorData\":\"")
        .nth(1)
        .and_then(|r| r.split('"').next())
        .filter(|v| !v.is_empty())
        .map(str::to_string)
        .ok_or_else(|| ProviderError::new(ErrorKind::Other, "visitorData bulunamadı"))
}

pub fn player_body(video_id: &str, visitor_data: &str) -> Value {
    json!({
        "context": {"client": {
            "clientName": "VISIONOS", "clientVersion": "1.02",
            "deviceMake": "Apple", "deviceModel": "RealityDevice17,1",
            "userAgent": UA, "osName": "visionOS", "osVersion": "26.5.23O471",
            "hl": "en", "gl": "US", "visitorData": visitor_data,
        }},
        "videoId": video_id, "contentCheckOk": true, "racyCheckOk": true,
    })
}

/// Ham oynatıcı yanıtını getirir.
pub async fn fetch_player(
    http: &reqwest::Client,
    video_id: &str,
    visitor_data: &str,
) -> ProviderResult<Value> {
    let resp = http
        .post(PLAYER_URL)
        .header("X-YouTube-Client-Name", "101")
        .header("X-YouTube-Client-Version", "1.02")
        .header("X-Goog-Visitor-Id", visitor_data)
        .json(&player_body(video_id, visitor_data))
        .send()
        .await
        .map_err(net_err)?;
    let status = resp.status();
    if status.as_u16() == 429 {
        return Err(ProviderError::new(ErrorKind::RateLimited, "HTTP 429"));
    }
    if !status.is_success() {
        return Err(ProviderError::new(
            ErrorKind::Network,
            format!("player HTTP {status}"),
        ));
    }
    resp.json().await.map_err(net_err)
}
