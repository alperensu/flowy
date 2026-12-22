use flowy_app::Page;
use flowy_app::backend::select_backend;
use flowy_app::bridge::{
    NavStack, format_ms, like_flip_needed, now_playing_view, sleep_label, sleep_view,
};
use flowy_app::images::{DEFAULT_ACCENT, accent_from_rgba, mean_luma, normalize_background};
use flowy_audio::PlaybackState;
use flowy_core::{NowPlaying, RepeatMode};
use flowy_plugin_api::{ArtistRef, Track};
use slint::Model;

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
        view_count: None,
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
        source: None,
        recommended: false,
        smart: false,
        smart_status: flowy_core::SmartStatus::Idle,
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
    assert_eq!(v.artists.row_count(), 2);
    assert_eq!(v.artists.row_data(0).unwrap().id, "UC1");
    assert_eq!(v.artists.row_data(1).unwrap().name, "Konuk");
    assert_eq!(v.artists.row_data(1).unwrap().id, "");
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
fn nav_stack_back_forward_round_trip() {
    let mut nav = NavStack::new();
    assert!(!nav.can_go_forward());
    assert_eq!(nav.forward(), None);
    nav.push(Page::Search, "");
    nav.push(Page::Artist, "UC1");
    assert!(!nav.can_go_forward());

    assert_eq!(nav.back(), Some((Page::Search, String::new())));
    assert!(nav.can_go_forward());
    assert!(nav.can_go_back());
    assert_eq!(nav.back(), Some((Page::Home, String::new())));
    assert!(!nav.can_go_back());

    assert_eq!(nav.forward(), Some((Page::Search, String::new())));
    assert_eq!(nav.forward(), Some((Page::Artist, "UC1".to_string())));
    assert_eq!(nav.current(), (Page::Artist, "UC1".to_string()));
    assert!(!nav.can_go_forward());
    assert!(nav.can_go_back());
    assert_eq!(nav.forward(), None);
}

#[test]
fn nav_stack_new_navigation_clears_forward() {
    let mut nav = NavStack::new();
    nav.push(Page::Search, "");
    nav.push(Page::Artist, "UC1");
    nav.back();
    assert!(nav.can_go_forward());
    // Aynı rotaya tekrar gitmek ileri geçmişi korur.
    nav.push(Page::Search, "");
    assert!(nav.can_go_forward());
    // Başka bir rota ileri geçmişi siler.
    nav.push(Page::Library, "");
    assert!(!nav.can_go_forward());
    assert_eq!(nav.forward(), None);
    assert_eq!(nav.back(), Some((Page::Search, String::new())));
}

#[test]
fn nav_stack_back_discarding_leaves_no_forward_route() {
    let mut nav = NavStack::new();
    nav.push(Page::Playlist, "silinen");
    assert_eq!(nav.back_discarding(), Some((Page::Home, String::new())));
    assert!(
        !nav.can_go_forward(),
        "silinen rota ileri yığınında kalmamalı"
    );
    assert_eq!(nav.forward(), None);
    // Önceden var olan ileri geçmiş korunur: yalnız bırakılan rota atılır.
    nav.push(Page::Search, "");
    nav.push(Page::Playlist, "silinen");
    nav.back();
    nav.back();
    assert!(nav.can_go_forward());
    nav.forward();
    assert_eq!(nav.back_discarding(), Some((Page::Home, String::new())));
    assert!(nav.can_go_forward());
}

#[test]
fn nav_stack_caps_both_stacks() {
    let mut nav = NavStack::new();
    for i in 0..200 {
        nav.push(Page::Artist, &format!("a{i}"));
    }
    let mut backs = 0;
    while nav.back().is_some() {
        backs += 1;
    }
    // Geri yığını başlangıç sayfası dahil 50 öğe: 49 geri adım.
    assert_eq!(backs, 49);
    assert_eq!(nav.current(), (Page::Home, String::new()));
    let mut forwards = 0;
    while nav.forward().is_some() {
        forwards += 1;
    }
    assert_eq!(forwards, 49);
    assert_eq!(nav.current(), (Page::Artist, "a199".to_string()));
}

#[test]
fn external_like_requests_are_validated_at_execution() {
    // Hedef çalan parça ve durum farklı: ters çevrilir.
    assert!(like_flip_needed(Some("a"), "a", false, true));
    assert!(like_flip_needed(Some("a"), "a", true, false));
    // İstenen durum zaten ulaşılmış (çift dokunuş, bilgisayar beğenisi dolu).
    assert!(!like_flip_needed(Some("a"), "a", true, true));
    assert!(!like_flip_needed(Some("a"), "a", false, false));
    // Gecikmiş istek: ekranda A varken basıldı, çalan artık B.
    assert!(!like_flip_needed(Some("b"), "a", false, true));
    assert!(!like_flip_needed(None, "a", false, true));
    assert!(!like_flip_needed(Some(""), "", false, true));
}

#[test]
fn sleep_view_follows_core_kind_and_progress() {
    // Akan dakika sayacı: arayüz kendi azaltır.
    let v = sleep_view(Some(300_000), false, true);
    assert!(v.ticking && !v.end_of_track);
    assert_eq!(v.text, "5 dk");
    // Duraklatılmış sayaç sabit kalır (kendi başına azalmaz) ama süre metni durur.
    let v = sleep_view(Some(300_000), false, false);
    assert!(!v.ticking && !v.end_of_track);
    assert_eq!(v.text, "5 dk");
    // Parça sonu kipi: süre metni boş olsa da dakika sayacı sanılmaz, azalma yok.
    let v = sleep_view(Some(0), true, false);
    assert!(v.end_of_track && !v.ticking);
    let v = sleep_view(Some(90_000), true, true);
    assert!(v.end_of_track && !v.ticking);
    // Süresi dolmuş dakika sayacı (metin boş) parça sonu kipi sayılmaz.
    let v = sleep_view(Some(0), false, true);
    assert!(!v.end_of_track && v.text.is_empty());
    // Zamanlayıcı yok.
    let v = sleep_view(None, false, false);
    assert!(!v.end_of_track && !v.ticking && v.text.is_empty());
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

fn solid(rgb: [u8; 3], n: usize) -> Vec<u8> {
    (0..n).flat_map(|_| [rgb[0], rgb[1], rgb[2], 255]).collect()
}

#[test]
fn background_light_cover_becomes_dark_room() {
    let mut px = solid([235, 232, 228], 256);
    normalize_background(&mut px);
    let l = mean_luma(&px);
    assert!((0.12..=0.18).contains(&l), "luma {l}");
}

#[test]
fn background_colorful_cover_keeps_hue_and_saturation() {
    let mut px = solid([40, 90, 230], 256);
    let sat_before = 1.0 - 40.0 / 230.0;
    normalize_background(&mut px);
    let l = mean_luma(&px);
    assert!((0.12..=0.18).contains(&l), "luma {l}");
    let (r, g, b) = (px[0] as f32, px[1] as f32, px[2] as f32);
    assert!(b > g && g > r, "hue changed: {r} {g} {b}");
    let sat_after = 1.0 - r / b;
    assert!(
        sat_after >= sat_before - 0.02,
        "saturation {sat_after} < {sat_before}"
    );
}

#[test]
fn background_dark_cover_is_lifted_but_not_blown_out() {
    let mut px = solid([12, 6, 20], 256);
    let before = mean_luma(&px);
    normalize_background(&mut px);
    let after = mean_luma(&px);
    assert!(after >= before && after <= 0.18, "{before} -> {after}");
    // Pure black stays black (no division by zero).
    let mut black = solid([0, 0, 0], 16);
    normalize_background(&mut black);
    assert_eq!(mean_luma(&black), 0.0);
}

#[test]
fn data_dirs_override_and_default() {
    use flowy_app::data_dirs;
    use std::path::PathBuf;
    let d = data_dirs(
        Some(PathBuf::from("X:/tmp/f")),
        PathBuf::from("R:/roam"),
        PathBuf::from("L:/local"),
    );
    assert_eq!(d.db, PathBuf::from("X:/tmp/f/flowy.db"));
    assert_eq!(d.images, PathBuf::from("X:/tmp/f/images"));
    assert_eq!(d.ytmusic, PathBuf::from("X:/tmp/f/ytmusic"));
    assert_eq!(d.logs, PathBuf::from("X:/tmp/f/logs"));
    let d = data_dirs(None, PathBuf::from("R:/roam"), PathBuf::from("L:/local"));
    assert_eq!(d.db, PathBuf::from("R:/roam/Flowy/flowy.db"));
    assert_eq!(d.images, PathBuf::from("L:/local/Flowy/images"));
    assert_eq!(d.logs, PathBuf::from("L:/local/Flowy/logs"));
}

#[test]
fn volume_throttle_sends_on_step_or_interval() {
    use flowy_app::bridge::VolumeThrottle;
    use std::time::{Duration, Instant};
    let t0 = Instant::now();
    let mut th = VolumeThrottle::default();
    assert!(th.should_send(0.50, t0));
    assert!(!th.should_send(0.505, t0 + Duration::from_millis(10)));
    assert!(th.should_send(0.52, t0 + Duration::from_millis(20)));
    assert!(th.should_send(0.521, t0 + Duration::from_millis(80)));
}

#[test]
fn position_throttle_limits_redraws() {
    use flowy_app::bridge::PositionThrottle;
    let mut th = PositionThrottle::default();
    assert!(th.should_update(0));
    assert!(!th.should_update(100));
    assert!(!th.should_update(200));
    assert!(th.should_update(250));
    // Backward jump (seek/new track) always updates.
    assert!(th.should_update(50));
    // Large forward jump (seek) updates immediately.
    assert!(th.should_update(60_000));
}
