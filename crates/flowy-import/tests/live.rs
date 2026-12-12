//! Live network tests; run with `cargo test -p flowy-import --test live -- --ignored --nocapture`.
//! They use a temporary cache and a mock keyring, so no linked account is involved.

use std::sync::Arc;

use flowy_import::{ImportProgress, Importer, MatchOutcome, SourceKind};
use flowy_ytmusic::YtMusic;

fn importer(dir: &tempfile::TempDir) -> Importer {
    keyring::set_default_credential_builder(keyring::mock::default_credential_builder());
    let entry = keyring::Entry::new("flowy-import-live-test", "anon").unwrap();
    let yt: Arc<YtMusic> = YtMusic::with_keyring_entry(dir.path(), entry).unwrap();
    Importer::new(yt).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn spotify_inspect_counts() {
    let dir = tempfile::tempdir().unwrap();
    let imp = importer(&dir);
    for (url, kind) in [
        (
            "https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M",
            SourceKind::SpotifyPlaylist,
        ),
        (
            "https://open.spotify.com/playlist/37i9dQZF1DX4UtSsGT1Sbe",
            SourceKind::SpotifyPlaylist,
        ),
        (
            "https://open.spotify.com/album/4aawyAB9vmqN3uQ7FjRGTy",
            SourceKind::SpotifyAlbum,
        ),
    ] {
        let s = imp.inspect(url).await.unwrap();
        println!("{url}: {s:?}");
        assert_eq!(s.kind, kind);
        assert!(s.track_count.unwrap_or(0) > 0 || s.kind == SourceKind::SpotifyPlaylist);
    }
    let missing = imp
        .inspect("https://open.spotify.com/playlist/0000000000000000000000")
        .await;
    println!("missing: {missing:?}");
    assert!(missing.is_err());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn spotify_import_and_match() {
    let dir = tempfile::tempdir().unwrap();
    let imp = importer(&dir);
    let url = std::env::var("FLOWY_IMPORT_URL")
        .unwrap_or_else(|_| "https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M".into());
    let (mut rx, h) = imp.import(&url);
    let mut events = 0;
    while let Some(p) = rx.recv().await {
        if let ImportProgress::Listed { total, .. } = &p {
            println!("listed {total}");
        }
        events += 1;
    }
    let r = h.await.unwrap().unwrap();
    println!("{} (events {events})", r.summary());
    for it in &r.items {
        let tag = match &it.outcome {
            MatchOutcome::Matched { track, confidence } => {
                format!(
                    "OK  {confidence:.2} {} / {:?}",
                    track.title,
                    track.artists.first().map(|a| &a.name)
                )
            }
            MatchOutcome::Uncertain {
                best, confidence, ..
            } => {
                format!(
                    "??  {confidence:.2} {} / {:?}",
                    best.title,
                    best.artists.first().map(|a| &a.name)
                )
            }
            MatchOutcome::NotFound => "--".into(),
            MatchOutcome::Failed { reason, .. } => format!("!! {reason}"),
        };
        println!("{} - {:?} => {tag}", it.source.title, it.source.artists);
    }
    assert!(!r.items.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn youtube_playlist_over_100() {
    let dir = tempfile::tempdir().unwrap();
    let imp = importer(&dir);
    let url = std::env::var("FLOWY_IMPORT_YT_URL").unwrap_or_else(|_| {
        // Public YouTube Music chart playlist (Top 100 Songs Global).
        "https://music.youtube.com/playlist?list=PL4fGSI1pDJn6puJdseH2Rt9sMvt9E2M4i".into()
    });
    let s = imp.inspect(&url).await.unwrap();
    println!("inspect: {s:?}");
    let (mut rx, h) = imp.import(&url);
    while rx.recv().await.is_some() {}
    let r = h.await.unwrap().unwrap();
    println!("{}; truncated={}", r.summary(), r.truncated);
    assert!(!r.items.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn cancel_by_dropping_receiver() {
    let dir = tempfile::tempdir().unwrap();
    let imp = importer(&dir);
    let (rx, h) = imp.import("https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M");
    drop(rx);
    let r = h.await.unwrap();
    assert_eq!(r.unwrap_err(), flowy_import::ImportError::Cancelled);
}
