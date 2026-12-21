//! Arama: debounce anahtarı ve sonuç sekmeleri.

use std::time::Duration;

use flowy_plugin_api::SearchResults;

use super::{album_card, artist_card, playlist_card, track_row};
use crate::{CardItem, TrackRow};

/// Öneri isteği yazmayı bu kadar bekler.
pub const DEBOUNCE: Duration = Duration::from_millis(250);

pub fn spotlight_track(track: flowy_plugin_api::Track, mode: i32) -> flowy_core::AppCommand {
    if mode == 1 {
        flowy_core::AppCommand::AddLast(track)
    } else {
        flowy_core::AppCommand::PlayTrack(track)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn spotlight_key_routing() {
        let track = flowy_plugin_api::Track {
            provider: "test".into(),
            id: "1".into(),
            title: "Test".into(),
            artists: vec![],
            album: None,
            duration_ms: None,
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        };
        assert!(matches!(
            super::spotlight_track(track.clone(), 0),
            flowy_core::AppCommand::PlayTrack(_)
        ));
        assert!(matches!(
            super::spotlight_track(track.clone(), 1),
            flowy_core::AppCommand::AddLast(_)
        ));
        assert!(matches!(
            super::spotlight_track(track, 2),
            flowy_core::AppCommand::PlayTrack(_)
        ));
    }
}

/// Debounce/istek anahtarı: `flowy_ytmusic::normalize_query` ile aynı kural (kırp, boşsa
/// `None`, 200 karakterde kes). Boş sorguda istek yapılmaz.
pub fn debounce_key(q: &str) -> Option<String> {
    flowy_ytmusic::normalize_query(q)
}

/// Sonuç sekmeleri: 0 Şarkılar, 1 Sanatçılar, 2 Albümler, 3 Listeler.
pub const TAB_TITLES: [&str; 4] = ["Şarkılar", "Sanatçılar", "Albümler", "Listeler"];

#[derive(Debug, Clone, Default)]
pub struct SearchTabs {
    pub tracks: Vec<TrackRow>,
    pub artists: Vec<CardItem>,
    pub albums: Vec<CardItem>,
    pub playlists: Vec<CardItem>,
}

impl SearchTabs {
    pub fn counts(&self) -> [usize; 4] {
        [
            self.tracks.len(),
            self.artists.len(),
            self.albums.len(),
            self.playlists.len(),
        ]
    }

    pub fn is_empty(&self) -> bool {
        self.counts().iter().all(|&n| n == 0)
    }

    /// Sonuç varsa ilk dolu sekme; yoksa 0.
    pub fn first_tab(&self) -> i32 {
        self.counts().iter().position(|&n| n > 0).unwrap_or(0) as i32
    }
}

/// `SearchResults` → sekme modelleri (sayılar korunur, sıra korunur).
pub fn search_tabs(
    r: &SearchResults,
    is_liked: impl Fn(&flowy_plugin_api::Track) -> bool,
) -> SearchTabs {
    SearchTabs {
        tracks: r
            .tracks
            .iter()
            .enumerate()
            .map(|(i, t)| track_row(t, i + 1, is_liked(t)))
            .collect(),
        artists: r.artists.iter().map(artist_card).collect(),
        albums: r.albums.iter().map(album_card).collect(),
        playlists: r.playlists.iter().map(playlist_card).collect(),
    }
}

/// Sekme etiketi: "Şarkılar 20".
pub fn tab_label(i: usize, count: usize) -> String {
    format!("{} {count}", TAB_TITLES.get(i).copied().unwrap_or(""))
}
