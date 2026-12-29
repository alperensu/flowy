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
    serve_many(vec![(status, body)])
}

fn serve_many(responses: Vec<(u16, Vec<u8>)>) -> (String, mpsc::Receiver<String>) {
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr().to_ip().unwrap());
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for (status, body) in responses {
            let Ok(Some(req)) = server.recv_timeout(std::time::Duration::from_secs(2)) else {
                break;
            };
            let ua = req
                .headers()
                .iter()
                .find(|h| h.field.equiv("User-Agent"))
                .map(|h| h.value.to_string())
                .unwrap_or_default();
            let _ = tx.send(format!("{}|{}", req.url(), ua));
            if status == 408 {
                thread::sleep(std::time::Duration::from_secs(1));
            }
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
        seen.ends_with(&format!(
            "|Flowy/{} (https://github.com/alperensu/flowy)",
            env!("CARGO_PKG_VERSION")
        )),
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

const FIRST: &[u8] = br#"{"hasWordSync":false,"syncedLyrics":"[00:01]A B"}"#;
const SEARCH: &[u8] = br#"[
    {"id":1,"trackName":"Song & Co","artistName":"An Artist","duration":202.401,"hasWordSync":true},
    {"id":2,"trackName":"Song & Co","artistName":"Another","duration":200,"hasWordSync":true},
    {"id":3,"trackName":"Song & Co","artistName":"An Artist","duration":200,"hasWordSync":false},
    {"id":4,"trackName":"Song & Co","artistName":"An Artist","duration":200,"instrumental":true,"hasWordSync":true},
    {"id":5,"trackName":"Other","artistName":"An Artist","duration":200,"hasWordSync":true},
    {"id":6,"trackName":" song   & co ","artistName":"AN ARTIST","duration":202.4,"hasWordSync":true},
    {"id":7,"trackName":"Song & Co","artistName":"An Artist","duration":200,"hasWordSync":true}
]"#;

fn sibling(text: &str, start: u64) -> Vec<u8> {
    let yaml = format!(
        r#"lines: [{{text: "{text}", start_ms: {start}, words: [{{text: "{text}", start_ms: {start}}}]}}]"#
    );
    serde_json::json!({"hasWordSync": true, "lyricsfile": yaml})
        .to_string()
        .into_bytes()
}

#[tokio::test]
async fn fetches_one_matching_sibling_with_same_ua_and_accepts_500_ms() {
    let (base, rx) = serve_many(vec![
        (200, FIRST.to_vec()),
        (200, SEARCH.to_vec()),
        (200, sibling("A  B", 1500)),
    ]);
    let Some(Lyrics::Synced(lines)) = LrcLib::with_base_url(&base).lyrics(&track()).await.unwrap()
    else {
        panic!()
    };
    assert_eq!(lines[0].words.len(), 1);
    let urls: Vec<_> = rx.iter().collect();
    assert_eq!(urls.len(), 3);
    assert!(urls[1].starts_with("/api/v2/search?track_name=Song+%26+Co&artist_name=An+Artist|"));
    assert!(urls[2].starts_with("/api/get/6|"));
    for url in urls {
        assert!(url.ends_with(&format!(
            "|Flowy/{} (https://github.com/alperensu/flowy)",
            env!("CARGO_PKG_VERSION")
        )));
    }
}

#[tokio::test]
async fn preserves_first_result_on_mismatch_or_failure() {
    let expected = parse_response(FIRST).unwrap();
    for (status, body) in [
        (200, sibling("A B", 1501)),
        (200, sibling("A C", 1000)),
        (200, b"bad".to_vec()),
        (429, vec![]),
        (404, vec![]),
        (302, vec![]),
        (200, vec![0; 1024 * 1024 + 1]),
    ] {
        let (base, rx) = serve_many(vec![
            (200, FIRST.to_vec()),
            (200, SEARCH.to_vec()),
            (status, body),
        ]);
        assert_eq!(
            LrcLib::with_base_url(&base).lyrics(&track()).await.unwrap(),
            expected
        );
        assert_eq!(rx.iter().count(), 3);
    }
    for (status, body) in [(429, b"".as_slice()), (200, b"[]"), (200, b"bad")] {
        let (base, rx) = serve_many(vec![(200, FIRST.to_vec()), (status, body.to_vec())]);
        assert_eq!(
            LrcLib::with_base_url(&base).lyrics(&track()).await.unwrap(),
            expected
        );
        assert_eq!(rx.iter().count(), 2);
    }
}

#[tokio::test]
async fn timeout_keeps_signature_lyrics() {
    let (base, _rx) = serve_many(vec![
        (200, FIRST.to_vec()),
        (200, SEARCH.to_vec()),
        (408, vec![]),
    ]);
    let result = tokio::time::timeout(
        std::time::Duration::from_millis(900),
        LrcLib::with_base_url(&base).lyrics(&track()),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(result, parse_response(FIRST).unwrap());
}

#[tokio::test]
async fn direct_word_sync_needs_no_search_and_plain_requires_matching_text() {
    let (base, rx) = serve(200, sibling("İz", 1000));
    let result = LrcLib::with_base_url(&base).lyrics(&track()).await.unwrap();
    assert!(matches!(result, Some(Lyrics::Synced(lines)) if lines[0].words.len() == 1));
    assert_eq!(rx.iter().count(), 1);
    for text in ["A B", "X Y"] {
        let (base, _rx) = serve_many(vec![
            (200, br#"{"plainLyrics":"A B"}"#.to_vec()),
            (200, SEARCH.to_vec()),
            (200, sibling(text, 1000)),
        ]);
        let result = LrcLib::with_base_url(&base).lyrics(&track()).await.unwrap();
        assert_eq!(matches!(result, Some(Lyrics::Synced(_))), text == "A B");
    }
}
