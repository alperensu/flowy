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
        .timeout(Duration::from_secs(15))
        .build()
}

const MAX_BODY: usize = 4 * 1024 * 1024;

pub(crate) fn net_err(e: reqwest::Error) -> ProviderError {
    // URL'ler (ip= içerir) hata metnine girmesin.
    let e = e.without_url();
    let kind = if e.is_timeout() {
        ErrorKind::Timeout
    } else {
        ErrorKind::Network
    };
    ProviderError::new(kind, e.to_string())
}

/// `visitorData` değerini youtube.com ana sayfasından kazır.
pub async fn scrape_visitor_data(http: &reqwest::Client) -> ProviderResult<String> {
    let resp = http
        .get(HOME_URL)
        .header("Accept-Language", "en")
        .send()
        .await
        .map_err(net_err)?;
    let html = String::from_utf8_lossy(&read_capped(resp).await?).into_owned();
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
    let body = read_capped(resp).await?;
    serde_json::from_slice(&body)
        .map_err(|e| ProviderError::new(ErrorKind::Other, format!("player yanıtı bozuk: {e}")))
}

/// Yanıt gövdesini en fazla `MAX_BODY` bayt okur; aşarsa hata.
async fn read_capped(mut resp: reqwest::Response) -> ProviderResult<Vec<u8>> {
    if resp.content_length().is_some_and(|l| l > MAX_BODY as u64) {
        return Err(ProviderError::new(ErrorKind::Other, "yanıt çok büyük"));
    }
    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(net_err)? {
        if buf.len() + chunk.len() > MAX_BODY {
            return Err(ProviderError::new(ErrorKind::Other, "yanıt çok büyük"));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn rustypipe_limits_chunked_responses_while_reading() {
        use std::io::Read;

        const LIMIT: u64 = 8 * 1024 * 1024;
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}", server.server_addr());
        let worker = std::thread::spawn(move || {
            for (size, declared) in [(LIMIT, false), (LIMIT + 1, false), (LIMIT + 1, true)] {
                let request = server.recv().unwrap();
                let body = std::io::repeat(b'a').take(size);
                let length = declared.then_some(size as usize);
                let threshold = if declared { usize::MAX } else { 0 };
                let response = tiny_http::Response::new(200.into(), vec![], body, length, None)
                    .with_chunked_threshold(threshold);
                let _ = request.respond(response);
            }
        });
        let client = super::http_client().unwrap();
        let response = client.get(&url).send().await.unwrap();
        assert_eq!(response.content_length(), None);
        assert_eq!(
            rustypipe::read_text(response).await.unwrap().len() as u64,
            LIMIT
        );
        let response = client.get(&url).send().await.unwrap();
        let error = rustypipe::read_text(response).await.unwrap_err();
        assert!(error.to_string().contains("8 MiB"));
        let response = client.get(&url).send().await.unwrap();
        assert_eq!(response.content_length(), Some(LIMIT + 1));
        let error = rustypipe::read_text(response).await.unwrap_err();
        assert!(error.to_string().contains("8 MiB"));
        // Reddedilen gövdenin bağlantısı, çalışma zamanı dönmeye devam ederse kapanır.
        tokio::task::spawn_blocking(move || worker.join())
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn rustypipe_json_is_capped_and_accepts_a_bom() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}", server.server_addr());
        let worker = std::thread::spawn(move || {
            let huge = " ".repeat(8 * 1024 * 1024) + "1";
            for body in ["\u{feff}{\"a\":1}".to_string(), huge] {
                let request = server.recv().unwrap();
                let _ = request.respond(tiny_http::Response::from_string(body));
            }
        });
        let client = super::http_client().unwrap();
        let response = client.get(&url).send().await.unwrap();
        let value: serde_json::Value = rustypipe::read_json(response).await.unwrap();
        assert_eq!(value["a"], 1);
        let response = client.get(&url).send().await.unwrap();
        let error = rustypipe::read_json::<serde_json::Value>(response)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("8 MiB"));
        tokio::task::spawn_blocking(move || worker.join())
            .await
            .unwrap()
            .unwrap();
    }

    /// Paketin okuma noktalarından biri sınırsız okumaya dönerse (ör. sürüm
    /// yükseltirken) burada yakalanır.
    #[test]
    fn vendored_rustypipe_has_no_uncapped_body_reads() {
        fn walk(dir: &std::path::Path, found: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(&path, found);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    let text: String = std::fs::read_to_string(&path)
                        .unwrap()
                        .split_whitespace()
                        .collect();
                    for read in [
                        ".text().await",
                        ".bytes().await",
                        ".json().await",
                        ".json::<",
                    ] {
                        if text.contains(read) {
                            found.push(format!("{}: {read}", path.display()));
                        }
                    }
                }
            }
        }
        let mut found = Vec::new();
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        walk(&root.join("../../vendor/rustypipe/src"), &mut found);
        assert!(found.is_empty(), "{found:?}");
    }
}
