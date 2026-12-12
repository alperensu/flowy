use std::time::Duration;

use flowy_plugin_api::{
    AlbumRef, ArtistRef, ErrorKind, Thumbnail, Track, best_thumbnail, with_timeout,
};

fn thumb(px: u32) -> Thumbnail {
    Thumbnail {
        url: format!("https://img/{px}"),
        width: px,
        height: px,
    }
}

fn track() -> Track {
    Track {
        provider: "youtube".into(),
        id: "abc".into(),
        title: "Şarkı".into(),
        artists: vec![
            ArtistRef {
                id: Some("a1".into()),
                name: "A".into(),
            },
            ArtistRef {
                id: None,
                name: "B".into(),
            },
        ],
        album: Some(AlbumRef {
            id: "al".into(),
            name: "Albüm".into(),
        }),
        duration_ms: Some(180_000),
        thumbnails: vec![thumb(60), thumb(120), thumb(544)],
        explicit: false,
        view_count: None,
    }
}

#[test]
fn track_roundtrips_json() {
    let t = track();
    let json = serde_json::to_string(&t).unwrap();
    let back: Track = serde_json::from_str(&json).unwrap();
    assert_eq!(t, back);
}

#[test]
fn view_count_is_optional_and_omitted_when_unknown() {
    let mut t = track();
    assert_eq!(t.view_count, None);
    assert!(!serde_json::to_string(&t).unwrap().contains("view_count"));
    // Saved queues from older versions have no such field.
    let mut json: serde_json::Value = serde_json::to_value(&t).unwrap();
    json.as_object_mut().unwrap().remove("view_count");
    assert_eq!(
        serde_json::from_value::<Track>(json).unwrap().view_count,
        None
    );
    t.view_count = Some(42);
    let back: Track = serde_json::from_str(&serde_json::to_string(&t).unwrap()).unwrap();
    assert_eq!(back.view_count, Some(42));
}

#[test]
fn best_thumbnail_picks_smallest_sufficient() {
    let thumbs = vec![thumb(544), thumb(60), thumb(120)];
    assert_eq!(best_thumbnail(&thumbs, 100).unwrap().width, 120);
    assert_eq!(best_thumbnail(&thumbs, 1000).unwrap().width, 544);
    assert!(best_thumbnail(&[], 100).is_none());
    assert_eq!(track().best_thumbnail(100).unwrap().width, 120);
}

#[test]
fn artist_line_joins() {
    assert_eq!(track().artist_line(), "A, B");
}

#[tokio::test(start_paused = true)]
async fn with_timeout_maps_to_timeout_kind() {
    let r: Result<(), _> = with_timeout(
        Duration::from_millis(10),
        std::future::pending::<flowy_plugin_api::ProviderResult<()>>(),
    )
    .await;
    assert_eq!(r.unwrap_err().kind, ErrorKind::Timeout);
}

#[test]
fn no_rewrite_is_identity() {
    use flowy_plugin_api::{NoRewrite, UrlRewriter};
    let n = NoRewrite;
    assert_eq!(n.rewrite("https://x/y"), "https://x/y");
    assert_eq!(n.failover("https://x/y"), None);
    n.remember("a", "b");
}
