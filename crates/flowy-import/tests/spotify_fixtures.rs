//! Offline parsing of trimmed Spotify embed pages (metadata fields only).

use flowy_import::spotify::{EMBED_TRACK_LIMIT, SpotifyKind, parse_embed, truncation};

const PLAYLIST_100: &str = include_str!("fixtures/spotify_embed_playlist_100.html");
const ALBUM: &str = include_str!("fixtures/spotify_embed_album.html");
const MISSING: &str = include_str!("fixtures/spotify_embed_404.html");

#[test]
fn playlist_embed_parses_and_is_capped() {
    let l = parse_embed(PLAYLIST_100, SpotifyKind::Playlist)
        .unwrap()
        .unwrap();
    assert_eq!(l.title, "All Out 80s");
    assert_eq!(l.owner.as_deref(), Some("Spotify"));
    assert_eq!(l.tracks.len(), EMBED_TRACK_LIMIT);
    let t = &l.tracks[0];
    assert_eq!(t.title, "Hungry Like the Wolf - 2009 Remaster");
    assert_eq!(t.artists, vec!["Duran Duran"]);
    assert_eq!(t.duration_ms, Some(220_626));
    assert_eq!(t.album, None);
    assert_eq!(t.isrc, None);
    assert!(l.tracks.iter().all(|t| !t.artists.is_empty()));
    // The real playlist has 150 tracks (from the page's music:song_count).
    assert_eq!(truncation(l.tracks.len(), Some(150)), (Some(150), true));
    // Without a known total, a full embed page is still reported as truncated.
    assert_eq!(truncation(l.tracks.len(), None), (None, true));
}

#[test]
fn album_embed_parses_multi_artist_tracks() {
    let l = parse_embed(ALBUM, SpotifyKind::Album).unwrap().unwrap();
    assert_eq!(l.title, "Global Warming");
    assert_eq!(l.owner.as_deref(), Some("Pitbull"));
    assert_eq!(l.tracks.len(), 18);
    let t = &l.tracks[0];
    assert_eq!(t.title, "Global Warming (feat. Sensato)");
    assert_eq!(t.artists, vec!["Pitbull", "Sensato"]);
    assert_eq!(t.album.as_deref(), Some("Global Warming"));
    assert_eq!(truncation(l.tracks.len(), None), (None, false));
}

#[test]
fn missing_entity_is_none() {
    assert_eq!(parse_embed(MISSING, SpotifyKind::Playlist).unwrap(), None);
}

#[test]
fn garbage_is_parse_error() {
    assert!(parse_embed("<html>nothing</html>", SpotifyKind::Playlist).is_err());
    let broken = r#"<script id="__NEXT_DATA__" type="application/json">{not json</script>"#;
    assert!(parse_embed(broken, SpotifyKind::Playlist).is_err());
}

#[test]
fn fixtures_hold_no_session_data() {
    for f in [PLAYLIST_100, ALBUM, MISSING] {
        for needle in [
            "accessToken",
            "clientId",
            "correlationId",
            "scdn",
            "session",
        ] {
            assert!(!f.contains(needle), "{needle}");
        }
    }
}
