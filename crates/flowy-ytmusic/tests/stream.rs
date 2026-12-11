use flowy_plugin_api::{AudioCodec, ErrorKind};
use flowy_ytmusic::parse_player_response;

fn fixture(name: &str) -> serde_json::Value {
    let p = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}

#[test]
fn ok_response_aac_first_by_bitrate() {
    let s = parse_player_response(&fixture("player_ok.json")).unwrap();
    assert_eq!(s.len(), 3);
    assert_eq!(s[0].codec, AudioCodec::Aac);
    assert!(s[0].url.contains("itag=140"));
    assert_eq!(s[1].codec, AudioCodec::Aac);
    assert!(s[1].url.contains("itag=139"));
    assert!(s[0].bitrate > s[1].bitrate);
    assert_eq!(s[2].codec, AudioCodec::Opus);
}

#[test]
fn ok_response_expiry_loudness_headers() {
    let s = parse_player_response(&fixture("player_ok.json")).unwrap();
    assert_eq!(s[0].expires_at, Some(1790000000));
    assert!((s[0].loudness_db.unwrap() - 0.99).abs() < 0.01);
    assert!(s[0].content_length.unwrap() > 0);
    assert!(
        s[0].headers
            .iter()
            .any(|(k, v)| k == "User-Agent" && v.contains("Safari"))
    );
}

#[test]
fn unplayable_is_unavailable() {
    let e = parse_player_response(&fixture("player_unplayable.json")).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Unavailable);
}

#[test]
fn login_required_is_auth() {
    let e = parse_player_response(&fixture("player_login.json")).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Auth);
}

#[test]
fn ok_without_audio_is_unavailable() {
    let j = serde_json::json!({"playabilityStatus":{"status":"OK"},"streamingData":{"adaptiveFormats":[]}});
    assert_eq!(
        parse_player_response(&j).unwrap_err().kind,
        ErrorKind::Unavailable
    );
}

#[test]
fn stream_url_validation() {
    use flowy_ytmusic::is_stream_url;
    assert!(is_stream_url(
        "https://rr1---sn-a.googlevideo.com/videoplayback?x=1"
    ));
    assert!(!is_stream_url("http://rr1---sn-a.googlevideo.com/x"));
    assert!(!is_stream_url("https://evil.com/x.googlevideo.com"));
    assert!(!is_stream_url("https://googlevideo.com.evil.com/x"));
    assert!(!is_stream_url("https://a.googlevideo.com@evil.com/x"));
    assert!(!is_stream_url("file:///etc/passwd"));
}

#[test]
fn foreign_urls_are_dropped_from_player_response() {
    let mut j = fixture("player_ok.json");
    for f in j["streamingData"]["adaptiveFormats"]
        .as_array_mut()
        .unwrap()
    {
        f["url"] = "https://evil.example/videoplayback".into();
    }
    assert_eq!(
        parse_player_response(&j).unwrap_err().kind,
        ErrorKind::Unavailable
    );
}

#[test]
fn video_id_validation() {
    use flowy_ytmusic::is_valid_video_id;
    assert!(is_valid_video_id("dQw4w9WgXcQ"));
    assert!(is_valid_video_id("a_b-c1234567"[..11].as_ref()));
    assert!(!is_valid_video_id("short"));
    assert!(!is_valid_video_id("dQw4w9WgXc;"));
    assert!(!is_valid_video_id("--exec=evil1"));
    assert!(!is_valid_video_id("dQw4w9WgXcQQ"));
}
