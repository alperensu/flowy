use std::sync::mpsc;
use std::thread;
use std::time::Duration;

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
    serve_delayed(
        responses
            .into_iter()
            .map(|(status, body)| (status, body, Duration::ZERO))
            .collect(),
    )
}

fn serve_delayed(responses: Vec<(u16, Vec<u8>, Duration)>) -> (String, mpsc::Receiver<String>) {
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr().to_ip().unwrap());
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for (status, body, delay) in responses {
            let Ok(Some(req)) = server.recv_timeout(Duration::from_secs(2)) else {
                break;
            };
            let ua = req
                .headers()
                .iter()
                .find(|h| h.field.equiv("User-Agent"))
                .map(|h| h.value.to_string())
                .unwrap_or_default();
            let _ = tx.send(format!("{}|{}", req.url(), ua));
            if !delay.is_zero() {
                thread::sleep(delay);
            }
            let _ = req.respond(tiny_http::Response::from_data(body).with_status_code(status));
        }
    });
    (base, rx)
}

fn serve_rate_limited_then_signature(
    retry_after: Option<&'static str>,
) -> (String, mpsc::Receiver<String>) {
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr().to_ip().unwrap());
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for i in 0..2 {
            let Ok(Some(req)) = server.recv_timeout(Duration::from_secs(2)) else {
                break;
            };
            let _ = tx.send(req.url().to_owned());
            let response = if i == 0 {
                let mut response =
                    tiny_http::Response::from_data(b"x".to_vec()).with_status_code(429);
                if let Some(after) = retry_after {
                    response.add_header(
                        tiny_http::Header::from_bytes(
                            b"Retry-After".to_vec(),
                            after.as_bytes().to_vec(),
                        )
                        .unwrap(),
                    );
                }
                response
            } else {
                tiny_http::Response::from_data(FIRST.to_vec()).with_status_code(200)
            };
            let _ = req.respond(response);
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
    assert!(rx.try_recv().is_err());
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
async fn rate_limit_pauses_enrichment_but_not_signature_lyrics_requests() {
    for (header, expected) in [
        (Some("120"), Duration::from_secs(120)),
        (Some("1"), Duration::from_secs(60)),
        (Some("7200"), Duration::from_secs(60 * 60)),
        (
            Some("Sun, 06 Nov 1994 08:49:37 GMT"),
            Duration::from_secs(60),
        ),
        (None, Duration::from_secs(5 * 60)),
    ] {
        let (base, rx) = serve_rate_limited_then_signature(header);
        let provider = LrcLib::with_base_url(&base);
        let error = provider
            .word_timed(&track(), &first_synced())
            .await
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::RateLimited);
        assert_eq!(error.retry_after, Some(expected));
        assert!(rx.try_recv().is_ok(), "the first search reaches the server");

        assert!(
            provider
                .word_timed(&track(), &first_synced())
                .await
                .is_err()
        );
        assert!(
            rx.try_recv().is_err(),
            "enrichment made a request in cooldown"
        );

        assert_eq!(
            provider.lyrics(&track()).await.unwrap(),
            Some(first_synced())
        );
        assert_eq!(rx.iter().count(), 1);
    }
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

const FIRST: &[u8] = br#"{"hasWordSync":false,"syncedLyrics":"[00:01]Lanterns glow down the road\n[00:04]Soft wind carries the night\n[00:07]Footsteps fade in the mist\n[00:10]Morning waits on the hill"}"#;
const SEARCH: &[u8] = br#"[
    {"id":1,"trackName":"Song & Co","artistName":"An Artist","duration":202.401,"hasWordSync":true},
    {"id":2,"trackName":"Song & Co","artistName":"Another","duration":200,"hasWordSync":true},
    {"id":3,"trackName":"Song & Co","artistName":"An Artist","duration":200,"hasWordSync":false},
    {"id":4,"trackName":"Song & Co","artistName":"An Artist","duration":200,"instrumental":true,"hasWordSync":true},
    {"id":5,"trackName":"Other","artistName":"An Artist","duration":200,"hasWordSync":true},
    {"id":6,"trackName":" song   & co ","artistName":"AN ARTIST","duration":202.4,"hasWordSync":true},
    {"id":7,"trackName":"Song & Co","artistName":"An Artist","duration":200,"hasWordSync":true}
]"#;

fn word_doc(lines: &[(&str, u64)]) -> Vec<u8> {
    let mut yaml = String::from("lines:\n");
    for &(text, start) in lines {
        let parts: Vec<&str> = text.split_whitespace().collect();
        let end = start + (parts.len().max(1) as u64) * 150 + 300;
        yaml.push_str(&format!(
            "  - text: {}\n    start_ms: {start}\n    end_ms: {end}\n    words:\n",
            serde_json::to_string(text).unwrap()
        ));
        for (i, part) in parts.iter().enumerate() {
            let w_text = if i + 1 < parts.len() {
                format!("{part} ")
            } else {
                (*part).to_string()
            };
            let w_start = start + (i as u64) * 150;
            yaml.push_str(&format!(
                "      - {{text: {}, start_ms: {w_start}}}\n",
                serde_json::to_string(&w_text).unwrap()
            ));
        }
    }
    serde_json::json!({"hasWordSync": true, "lyricsfile": yaml})
        .to_string()
        .into_bytes()
}

fn first_synced() -> Lyrics {
    parse_response(FIRST).unwrap().unwrap()
}

#[tokio::test]
async fn lyrics_returns_immediately_without_sibling_search() {
    let (base, rx) = serve_many(vec![(200, FIRST.to_vec()), (200, SEARCH.to_vec())]);
    let got = LrcLib::with_base_url(&base).lyrics(&track()).await.unwrap();
    assert_eq!(got, Some(first_synced()));
    let first_url = rx.recv().unwrap();
    assert!(first_url.starts_with("/api/get?"), "{first_url}");
    assert!(rx.try_recv().is_err(), "lyrics() must not search siblings");
}

#[tokio::test]
async fn word_timed_picks_nearest_duration_sibling_with_same_ua_and_accepts_500_ms() {
    let sibling = word_doc(&[
        ("Lanterns glow down the road", 1_500),
        ("Soft wind carries the night", 4_500),
        ("Footsteps fade in the mist", 7_500),
        ("Morning waits on the hill", 10_500),
    ]);
    let (base, rx) = serve_many(vec![(200, SEARCH.to_vec()), (200, sibling)]);
    let Some(Lyrics::Synced(lines)) = LrcLib::with_base_url(&base)
        .word_timed(&track(), &first_synced())
        .await
        .unwrap()
    else {
        panic!("expected word-timed lyrics")
    };
    assert_eq!(lines.len(), 4);
    assert!(lines.iter().all(|l| !l.words.is_empty()));
    let urls: Vec<_> = rx.iter().collect();
    assert_eq!(urls.len(), 2);
    assert!(urls[0].starts_with("/api/v2/search?track_name=Song+%26+Co&artist_name=An+Artist|"));
    // id 7 (200 s) is nearer to 200.4 s than id 6 (202.4 s).
    assert!(urls[1].starts_with("/api/get/7|"), "{urls:?}");
    for url in urls {
        assert!(url.ends_with(&format!(
            "|Flowy/{} (https://github.com/alperensu/flowy)",
            env!("CARGO_PKG_VERSION")
        )));
    }
}

#[tokio::test]
async fn word_timed_accepts_differently_split_lines_and_uses_sibling_lines() {
    let sibling = word_doc(&[
        ("Lanterns glow", 1_050),
        ("down the road!", 2_100),
        ("Soft wind carries the night.", 4_200),
        ("Footsteps fade in the mist", 7_100),
        ("Morning waits on the hill", 10_300),
    ]);
    let (base, _rx) = serve_many(vec![(200, SEARCH.to_vec()), (200, sibling)]);
    let Some(Lyrics::Synced(lines)) = LrcLib::with_base_url(&base)
        .word_timed(&track(), &first_synced())
        .await
        .unwrap()
    else {
        panic!("differently split lines should agree")
    };
    assert_eq!(lines.len(), 5);
    assert_eq!(lines[0].text, "Lanterns glow");
    assert_eq!(lines[1].text, "down the road!");
}

#[tokio::test]
async fn word_timed_rejects_mismatch_or_shift_and_propagates_errors() {
    let shifted_3s = word_doc(&[
        ("Lanterns glow down the road", 4_000),
        ("Soft wind carries the night", 7_000),
        ("Footsteps fade in the mist", 10_000),
        ("Morning waits on the hill", 13_000),
    ]);
    let shifted_501ms = word_doc(&[
        ("Lanterns glow down the road", 1_501),
        ("Soft wind carries the night", 4_501),
        ("Footsteps fade in the mist", 7_501),
        ("Morning waits on the hill", 10_501),
    ]);
    let different_song = word_doc(&[
        ("Crimson waves crash on the cliff", 1_000),
        ("Stormy skies above the bay", 4_000),
        ("Anchor drops into the deep", 7_000),
        ("Harbor lights are far away", 10_000),
    ]);
    // Conclusive declines / not found -> Ok(None).
    for (status, body) in [
        (200, shifted_3s),
        (200, shifted_501ms),
        (200, different_song),
        (404, vec![]),
    ] {
        let (base, rx) = serve_many(vec![(200, SEARCH.to_vec()), (status, body)]);
        assert_eq!(
            LrcLib::with_base_url(&base)
                .word_timed(&track(), &first_synced())
                .await
                .unwrap(),
            None
        );
        assert_eq!(rx.iter().count(), 2);
    }
    let (base, rx) = serve_many(vec![(200, b"[]".to_vec())]);
    assert_eq!(
        LrcLib::with_base_url(&base)
            .word_timed(&track(), &first_synced())
            .await
            .unwrap(),
        None
    );
    assert_eq!(rx.iter().count(), 1);

    // Failures -> Err (not cached as conclusive "no word timings").
    for (status, body) in [
        (200, b"bad".to_vec()),
        (429, vec![]),
        (302, vec![]),
        (200, vec![0; 1024 * 1024 + 1]),
    ] {
        let (base, rx) = serve_many(vec![(200, SEARCH.to_vec()), (status, body)]);
        assert!(
            LrcLib::with_base_url(&base)
                .word_timed(&track(), &first_synced())
                .await
                .is_err()
        );
        assert_eq!(rx.iter().count(), 2);
    }
    for (status, body) in [(429, b"".as_slice()), (200, b"bad")] {
        let (base, rx) = serve_many(vec![(status, body.to_vec())]);
        assert!(
            LrcLib::with_base_url(&base)
                .word_timed(&track(), &first_synced())
                .await
                .is_err()
        );
        assert_eq!(rx.iter().count(), 1);
    }
}

#[tokio::test]
async fn word_timed_is_not_cut_off_at_350_ms() {
    let sibling = word_doc(&[
        ("Lanterns glow down the road", 1_000),
        ("Soft wind carries the night", 4_000),
        ("Footsteps fade in the mist", 7_000),
        ("Morning waits on the hill", 10_000),
    ]);
    let (base, _rx) = serve_delayed(vec![
        (200, SEARCH.to_vec(), Duration::from_millis(200)),
        (200, sibling, Duration::from_millis(300)),
    ]);
    let result = LrcLib::with_base_url(&base)
        .word_timed(&track(), &first_synced())
        .await
        .unwrap();
    assert!(matches!(result, Some(Lyrics::Synced(lines)) if lines.len() == 4));
}

#[tokio::test]
async fn direct_word_sync_skips_search_and_plain_uses_text_rule() {
    let direct = word_doc(&[("İz sürer gece", 1_000)]);
    let (base, rx) = serve(200, direct);
    let provider = LrcLib::with_base_url(&base);
    let first = provider.lyrics(&track()).await.unwrap().unwrap();
    assert!(first.has_words());
    assert_eq!(rx.iter().count(), 1);

    // Calling word_timed on already word-timed lyrics makes no HTTP request at all.
    let (unused_base, unused_rx) = serve(500, vec![]);
    assert_eq!(
        LrcLib::with_base_url(&unused_base)
            .word_timed(&track(), &first)
            .await
            .unwrap(),
        None
    );
    assert!(unused_rx.try_recv().is_err());

    let plain = Lyrics::Plain("Silver road ahead\nQuiet stars above".into());
    for (lines, want) in [
        (
            vec![("Silver road ahead", 1_000), ("Quiet stars above", 4_000)],
            true,
        ),
        (
            vec![
                ("Totally other song", 1_000),
                ("Different words here", 4_000),
            ],
            false,
        ),
    ] {
        let (base, _rx) = serve_many(vec![(200, SEARCH.to_vec()), (200, word_doc(&lines))]);
        let result = LrcLib::with_base_url(&base)
            .word_timed(&track(), &plain)
            .await
            .unwrap();
        assert_eq!(matches!(result, Some(Lyrics::Synced(_))), want);
    }
}

#[tokio::test]
async fn search_inspects_at_most_20_hits() {
    let mut hits: Vec<serde_json::Value> = (1..=20)
        .map(|id| {
            serde_json::json!({
                "id": id,
                "trackName": "Song & Co",
                "artistName": "An Artist",
                "duration": 200.4,
                "hasWordSync": false
            })
        })
        .collect();
    hits.push(serde_json::json!({
        "id": 21,
        "trackName": "Song & Co",
        "artistName": "An Artist",
        "duration": 200.4,
        "hasWordSync": true
    }));
    let body = serde_json::to_vec(&hits).unwrap();
    let (base, rx) = serve_many(vec![(200, body)]);
    assert_eq!(
        LrcLib::with_base_url(&base)
            .word_timed(&track(), &first_synced())
            .await
            .unwrap(),
        None
    );
    assert_eq!(rx.iter().count(), 1);
}
