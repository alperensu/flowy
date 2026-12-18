use std::sync::mpsc;
use std::thread;

use flowy_sponsorblock::{
    Decision, Segment, SegmentSource, SkipTracker, SponsorBlock, hash_prefix, parse_segments,
};

fn seg(start: f64, end: f64) -> Segment {
    Segment { start, end }
}

fn tracker(segs: &[(f64, f64)]) -> SkipTracker {
    let mut t = SkipTracker::new();
    t.set_segments(segs.iter().map(|&(s, e)| seg(s, e)).collect());
    t
}

const DUR: Option<u64> = Some(200_000);

#[test]
fn hash_prefix_is_four_hex_chars_of_sha256() {
    // sha256("abc") = ba7816bf...
    assert_eq!(hash_prefix("abc"), "ba78");
    assert_eq!(hash_prefix("dQw4w9WgXcQ").len(), 4);
}

#[test]
fn response_is_filtered_by_video_and_category() {
    let body = br#"[
      {"videoID":"other","hash":"ba78","segments":[
        {"category":"music_offtopic","actionType":"skip","segment":[1,5]}]},
      {"videoID":"abc","hash":"ba78","segments":[
        {"category":"music_offtopic","actionType":"skip","segment":[30.5,40]},
        {"category":"sponsor","actionType":"skip","segment":[50,60]},
        {"category":"music_offtopic","actionType":"mute","segment":[70,80]},
        {"category":"music_offtopic","actionType":"skip","segment":[10,20]},
        {"category":"music_offtopic","segment":[90,95]},
        {"category":"music_offtopic","actionType":"skip","segment":[5,5]},
        {"category":"music_offtopic","actionType":"skip","segment":[-3,5]},
        {"category":"music_offtopic","actionType":"skip","segment":[1]}]}
    ]"#;
    let got = parse_segments(body, "abc").unwrap();
    assert_eq!(got, vec![seg(10.0, 20.0), seg(30.5, 40.0), seg(90.0, 95.0)]);
    assert!(parse_segments(body, "nope").unwrap().is_empty());
    assert!(parse_segments(b"not json", "abc").is_err());
}

#[test]
fn request_sends_only_the_prefix() {
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr().to_ip().unwrap());
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        if let Ok(req) = server.recv() {
            let _ = tx.send(req.url().to_string());
            let body = br#"[{"videoID":"abc","segments":[{"category":"music_offtopic","actionType":"skip","segment":[2,9]}]}]"#.to_vec();
            let _ = req.respond(tiny_http::Response::from_data(body));
        }
    });
    let got = tokio_block(async { SponsorBlock::with_base_url(&base).segments("abc").await });
    assert_eq!(got.unwrap(), vec![seg(2.0, 9.0)]);
    let url = rx.recv().unwrap();
    assert!(url.starts_with("/api/skipSegments/ba78?"), "{url}");
    assert!(
        url.contains("categories=%5B%22music_offtopic%22%5D"),
        "{url}"
    );
    assert!(!url.contains("abc"), "{url}");
}

#[test]
fn not_found_is_an_empty_result_and_server_errors_are_errors() {
    for (status, ok) in [(404u16, true), (500, false)] {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr().to_ip().unwrap());
        thread::spawn(move || {
            if let Ok(req) = server.recv() {
                let _ = req.respond(tiny_http::Response::empty(status));
            }
        });
        let got = tokio_block(async { SponsorBlock::with_base_url(&base).segments("abc").await });
        assert_eq!(got.is_ok(), ok, "{status}");
        if ok {
            assert!(got.unwrap().is_empty());
        }
    }
}

#[test]
fn default_client_is_locked_to_the_https_host() {
    let url = SponsorBlock::new().request_url("abc").unwrap();
    assert_eq!(url.scheme(), "https");
    assert_eq!(url.host_str(), Some("sponsor.ajay.app"));
}

fn tokio_block<F: std::future::Future>(f: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(f)
}

#[test]
fn entering_a_segment_seeks_to_its_end_once() {
    let mut t = tracker(&[(30.0, 50.0)]);
    assert_eq!(t.on_position(29_900, DUR), Decision::Nothing);
    assert_eq!(t.on_position(30_000, DUR), Decision::SeekTo(50_000));
    // Playback lands at the end; positions inside it again (a seek back) do not skip twice.
    assert_eq!(t.on_position(50_000, DUR), Decision::Nothing);
    assert_eq!(t.on_position(35_000, DUR), Decision::Nothing);
}

#[test]
fn manual_seek_into_a_segment_is_respected() {
    let mut t = tracker(&[(30.0, 50.0)]);
    t.note_manual_seek(40_000);
    assert_eq!(t.on_position(40_100, DUR), Decision::Nothing);
    assert_eq!(t.on_position(41_000, DUR), Decision::Nothing);
    // Seeking back after an automatic skip counts as manual too.
    let mut t = tracker(&[(30.0, 50.0)]);
    assert_eq!(t.on_position(30_000, DUR), Decision::SeekTo(50_000));
    t.note_manual_seek(32_000);
    assert_eq!(t.on_position(32_100, DUR), Decision::Nothing);
    // A restore position inside a segment that is fetched later is respected as well.
    let mut t = SkipTracker::new();
    t.note_manual_seek(31_000);
    t.set_segments(vec![seg(30.0, 50.0)]);
    assert_eq!(t.on_position(31_200, DUR), Decision::Nothing);
}

#[test]
fn a_segment_that_is_nearly_over_is_not_worth_a_seek() {
    let mut t = tracker(&[(30.0, 50.0)]);
    assert_eq!(t.on_position(49_000, DUR), Decision::Nothing);
    let mut t = tracker(&[(30.0, 50.0)]);
    assert_eq!(t.on_position(48_900, DUR), Decision::SeekTo(50_000));
}

#[test]
fn a_segment_reaching_the_end_advances_to_the_next_track() {
    let mut t = tracker(&[(180.0, 199.6)]);
    assert_eq!(t.on_position(180_000, DUR), Decision::NextTrack);
    let mut t = tracker(&[(180.0, 200.0)]);
    assert_eq!(t.on_position(181_000, DUR), Decision::NextTrack);
    // End within the 5 s slack past the duration is still accepted.
    let mut t = tracker(&[(180.0, 204.0)]);
    assert_eq!(t.on_position(181_000, DUR), Decision::NextTrack);
    // Just before the margin: a seek.
    let mut t = tracker(&[(180.0, 199.4)]);
    assert_eq!(t.on_position(181_000, DUR), Decision::SeekTo(199_400));
}

#[test]
fn overlapping_segments_are_crossed_in_one_jump() {
    let mut t = tracker(&[(40.0, 70.0), (30.0, 50.0), (60.0, 90.0)]);
    assert_eq!(t.on_position(30_000, DUR), Decision::SeekTo(90_000));
    assert_eq!(t.on_position(90_000, DUR), Decision::Nothing);
    assert_eq!(t.on_position(45_000, DUR), Decision::Nothing);
}

#[test]
fn malformed_segments_are_ignored() {
    let mut t = tracker(&[
        (50.0, 40.0),
        (-5.0, 10.0),
        (60.0, 60.0),
        (f64::NAN, 70.0),
        (100.0, 300.0),
        (150.0, f64::INFINITY),
    ]);
    assert!(t.has_segments());
    for ms in [0, 5_000, 45_000, 60_000, 120_000, 160_000, 199_000] {
        assert_eq!(t.on_position(ms, DUR), Decision::Nothing, "{ms}");
    }
    // Unknown duration: nothing is skipped.
    let mut t = tracker(&[(30.0, 50.0)]);
    assert_eq!(t.on_position(31_000, None), Decision::Nothing);
}

#[test]
fn reset_forgets_segments_and_manual_seeks() {
    let mut t = tracker(&[(30.0, 50.0)]);
    t.note_manual_seek(31_000);
    t.reset();
    assert!(!t.has_segments());
    t.set_segments(vec![seg(30.0, 50.0)]);
    assert_eq!(t.on_position(31_000, DUR), Decision::SeekTo(50_000));
}

#[test]
fn a_zero_duration_counts_as_unknown() {
    let mut t = tracker(&[(0.0, 4.0)]);
    assert_eq!(t.on_position(0, Some(0)), Decision::Nothing);
    assert_eq!(t.on_position(1_000, Some(0)), Decision::Nothing);
}
