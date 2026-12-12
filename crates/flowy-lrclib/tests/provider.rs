use std::sync::mpsc;
use std::thread;

use flowy_lrclib::{LrcLib, parse_response};
use flowy_plugin_api::{AlbumRef, ArtistRef, ErrorKind, Lyrics, LyricsProvider, Track};

fn track() -> Track {
    Track {
        provider: "yt".into(),
        id: "1".into(),
        title: "Song & Co".into(),
        artists: vec![ArtistRef {
            id: None,
            name: "An Artist".into(),
        }],
        album: Some(AlbumRef {
            id: "a".into(),
            name: "Album".into(),
        }),
        duration_ms: Some(200_400),
        thumbnails: vec![],
        explicit: false,
        view_count: None,
    }
}

/// Serves one request with the given status/body; returns (base_url, receiver of "url|user-agent").
fn serve(status: u16, body: Vec<u8>) -> (String, mpsc::Receiver<String>) {
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr().to_ip().unwrap());
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        if let Ok(req) = server.recv() {
            let ua = req
                .headers()
                .iter()
                .find(|h| h.field.equiv("User-Agent"))
                .map(|h| h.value.to_string())
                .unwrap_or_default();
            let _ = tx.send(format!("{}|{}", req.url(), ua));
            let _ = req.respond(tiny_http::Response::from_data(body).with_status_code(status));
        }
    });
    (base, rx)
}

#[tokio::test]
async fn prefers_synced_and_sends_ua_and_query() {
    let body = br#"{"syncedLyrics":"[00:01.00]hi","plainLyrics":"hi"}"#.to_vec();
    let (base, rx) = serve(200, body);
    let r = LrcLib::with_base_url(&base).lyrics(&track()).await.unwrap();
    match r {
        Some(Lyrics::Synced(l)) => assert_eq!(l[0].start_ms, 1000),
        other => panic!("{other:?}"),
    }
    let seen = rx.recv().unwrap();
    assert!(seen.contains("/api/get?"), "{seen}");
    assert!(seen.contains("artist_name=An+Artist") || seen.contains("artist_name=An%20Artist"));
    assert!(seen.contains("duration=200"), "{seen}");
    assert!(
        seen.ends_with(&format!("|Flowy/{}", env!("CARGO_PKG_VERSION"))),
        "{seen}"
    );
}

#[tokio::test]
async fn falls_back_to_plain() {
    let (base, _rx) = serve(
        200,
        br#"{"syncedLyrics":null,"plainLyrics":"la la"}"#.to_vec(),
    );
    let r = LrcLib::with_base_url(&base).lyrics(&track()).await.unwrap();
    assert_eq!(r, Some(Lyrics::Plain("la la".into())));
}

#[tokio::test]
async fn not_found_is_none() {
    let (base, _rx) = serve(404, b"{}".to_vec());
    assert_eq!(
        LrcLib::with_base_url(&base).lyrics(&track()).await.unwrap(),
        None
    );
}

#[tokio::test]
async fn rate_limit_and_server_errors_are_errors() {
    let (base, _rx) = serve(429, b"x".to_vec());
    let e = LrcLib::with_base_url(&base)
        .lyrics(&track())
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::RateLimited);
    let (base, _rx) = serve(500, b"x".to_vec());
    assert!(LrcLib::with_base_url(&base).lyrics(&track()).await.is_err());
}

#[tokio::test]
async fn oversize_body_is_rejected() {
    let big = vec![b' '; 1024 * 1024 + 10];
    let (base, _rx) = serve(200, big);
    assert!(LrcLib::with_base_url(&base).lyrics(&track()).await.is_err());
}

#[test]
fn empty_lyrics_are_none() {
    assert_eq!(
        parse_response(br#"{"syncedLyrics":"","plainLyrics":"  "}"#).unwrap(),
        None
    );
}
