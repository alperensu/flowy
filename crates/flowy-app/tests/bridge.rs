use flowy_app::Page;
use flowy_app::backend::select_backend;
use flowy_app::bridge::{NavStack, format_ms, now_playing_view, sleep_label};
use flowy_app::images::{DEFAULT_ACCENT, accent_from_rgba};
use flowy_audio::PlaybackState;
use flowy_core::{NowPlaying, RepeatMode};
use flowy_plugin_api::{ArtistRef, Track};

fn track() -> Track {
    Track {
        provider: "ytmusic".into(),
        id: "abc".into(),
        title: "Gidiyorum".into(),
        artists: vec![
            ArtistRef {
                id: Some("UC1".into()),
                name: "Sezen Aksu".into(),
            },
            ArtistRef {
                id: None,
                name: "Konuk".into(),
            },
        ],
        album: None,
        duration_ms: Some(185_000),
        thumbnails: vec![],
        explicit: false,
    }
}

fn np(track: Option<Track>, liked: bool) -> NowPlaying {
    NowPlaying {
        track,
        state: PlaybackState::Playing,
        repeat: RepeatMode::One,
        shuffle: true,
        volume: 0.2,
        liked,
        private_session: false,
    }
}

#[test]
fn format_ms_minutes_and_hours() {
    assert_eq!(format_ms(185_000), "3:05");
    assert_eq!(format_ms(3_723_000), "1:02:03");
    assert_eq!(format_ms(0), "0:00");
    assert_eq!(format_ms(59_999), "0:59");
}

#[test]
fn backend_names() {
    assert_eq!(select_backend(false), "winit-skia-opengl");
    assert_eq!(select_backend(true), "winit-skia-software");
}

#[test]
fn now_playing_view_copies_like_and_duration() {
    let v = now_playing_view(&np(Some(track()), true));
    assert!(v.has_track);
    assert!(v.liked);
    assert_eq!(v.duration_ms, 185_000);
    assert_eq!(v.duration_text, "3:05");
    assert_eq!(v.title, "Gidiyorum");
    assert_eq!(v.artist, "Sezen Aksu, Konuk");
    assert_eq!(v.artist_id, "UC1");
    assert!(v.playing);
    assert!(v.shuffle);
    assert_eq!(v.repeat, 2);

    let v = now_playing_view(&np(Some(track()), false));
    assert!(!v.liked);
}

#[test]
fn now_playing_view_without_track_or_duration() {
    let v = now_playing_view(&np(None, false));
    assert!(!v.has_track);
    assert_eq!(v.duration_ms, 0);
    assert_eq!(v.duration_text, "0:00");

    let mut t = track();
    t.duration_ms = None;
    let v = now_playing_view(&np(Some(t), false));
    assert_eq!(v.duration_ms, 0);
    assert_eq!(v.duration_text, "–:––");
}

#[test]
fn nav_stack_push_and_back() {
    let mut nav = NavStack::new();
    assert_eq!(nav.current(), (Page::Home, String::new()));
    assert!(!nav.can_go_back());
    nav.push(Page::Search, "");
    nav.push(Page::Artist, "UC1");
    // Same route twice does not grow the stack.
    nav.push(Page::Artist, "UC1");
    assert!(nav.can_go_back());
    assert_eq!(nav.back(), Some((Page::Search, String::new())));
    assert_eq!(nav.back(), Some((Page::Home, String::new())));
    assert_eq!(nav.back(), None);
    assert_eq!(nav.current(), (Page::Home, String::new()));
}

#[test]
fn sleep_label_rounds_up_minutes() {
    assert_eq!(sleep_label(None), "");
    assert_eq!(sleep_label(Some(0)), "");
    assert_eq!(sleep_label(Some(30_000)), "1 dk");
    assert_eq!(sleep_label(Some(23 * 60_000 + 1)), "24 dk");
}

#[test]
fn accent_is_readable_and_not_spotify_green() {
    // Pure dark navy: lightness clamped up.
    let px: Vec<u8> = (0..64).flat_map(|_| [10u8, 20, 60, 255]).collect();
    let (r, g, b) = accent_from_rgba(&px);
    let l = (r.max(g).max(b) as f32 + r.min(g).min(b) as f32) / 510.0;
    assert!(l >= 0.66, "lightness {l}");
    assert!(b > r && b > g);

    // Spotify-like green: saturation capped low.
    let px: Vec<u8> = (0..64).flat_map(|_| [30u8, 215, 96, 255]).collect();
    let (r, g, b) = accent_from_rgba(&px);
    let (mx, mn) = (
        r.max(g).max(b) as f32 / 255.0,
        r.min(g).min(b) as f32 / 255.0,
    );
    let l = (mx + mn) / 2.0;
    let s = (mx - mn) / (1.0 - (2.0 * l - 1.0).abs());
    assert!(s <= 0.32, "saturation {s}");

    // All grey or empty: default accent.
    let px: Vec<u8> = (0..64).flat_map(|_| [128u8, 128, 128, 255]).collect();
    assert_eq!(accent_from_rgba(&px), DEFAULT_ACCENT);
    assert_eq!(accent_from_rgba(&[]), DEFAULT_ACCENT);
}
