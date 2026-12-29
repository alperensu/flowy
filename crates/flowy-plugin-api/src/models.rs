use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Thumbnail {
    pub url: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArtistRef {
    pub id: Option<String>,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AlbumRef {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Track {
    pub provider: String,
    pub id: String,
    pub title: String,
    pub artists: Vec<ArtistRef>,
    pub album: Option<AlbumRef>,
    pub duration_ms: Option<u64>,
    pub thumbnails: Vec<Thumbnail>,
    pub explicit: bool,
    /// Public play/view count shown by the provider; `None` when it is not given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view_count: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AlbumSummary {
    pub provider: String,
    pub id: String,
    pub title: String,
    pub artists: Vec<ArtistRef>,
    pub year: Option<u16>,
    pub thumbnails: Vec<Thumbnail>,
    /// Yayın türü (sağlayıcı vermiyorsa ya da eski önbellekte `None`).
    #[serde(default)]
    pub kind: Option<AlbumKind>,
}

/// Albüm, EP ya da single.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlbumKind {
    Album,
    Ep,
    Single,
}

impl AlbumKind {
    /// Kartlarda gösterilen ad.
    pub fn label(self) -> &'static str {
        match self {
            AlbumKind::Album => "Albüm",
            AlbumKind::Ep => "EP",
            AlbumKind::Single => "Single",
        }
    }
}

/// Bir sanatçının yayınlarının tek sayfası (diskografi).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ReleasePage {
    /// Kaynağın verdiği sırayla yayınlar.
    pub releases: Vec<AlbumSummary>,
    /// Sonraki sayfanın sağlayıcıya özel anahtarı; `None`: başka sayfa yok.
    #[serde(default)]
    pub next: Option<String>,
    /// Kaynak yayınları tarihe göre (yeniden eskiye) sıraladı mı.
    #[serde(default)]
    pub ordered: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Album {
    pub summary: AlbumSummary,
    pub tracks: Vec<Track>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArtistSummary {
    pub provider: String,
    pub id: String,
    pub name: String,
    pub thumbnails: Vec<Thumbnail>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Artist {
    /// Public subscriber count when exposed by the provider.
    #[serde(default)]
    pub subscriber_count: Option<u64>,
    pub summary: ArtistSummary,
    pub top_tracks: Vec<Track>,
    pub albums: Vec<AlbumSummary>,
    pub singles: Vec<AlbumSummary>,
    pub related: Vec<ArtistSummary>,
    pub radio_seed: Option<String>,
    /// Sanatçının yer aldığı listeler ve karışımlar (sağlayıcı vermiyorsa boş).
    #[serde(default)]
    pub playlists: Vec<PlaylistSummary>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlaylistSummary {
    pub provider: String,
    pub id: String,
    pub title: String,
    pub owner: Option<String>,
    pub thumbnails: Vec<Thumbnail>,
    pub track_count: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Playlist {
    pub summary: PlaylistSummary,
    pub tracks: Vec<Track>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchResults {
    pub tracks: Vec<Track>,
    pub albums: Vec<AlbumSummary>,
    pub artists: Vec<ArtistSummary>,
    pub playlists: Vec<PlaylistSummary>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum MediaItem {
    Track(Track),
    Album(AlbumSummary),
    Artist(ArtistSummary),
    Playlist(PlaylistSummary),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HomeShelf {
    pub title: String,
    pub items: Vec<MediaItem>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum AudioCodec {
    Aac,
    Opus,
    Mp3,
    Flac,
    Other(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioStream {
    pub url: String,
    pub codec: AudioCodec,
    pub bitrate: u32,
    pub content_length: Option<u64>,
    pub expires_at: Option<i64>,
    pub loudness_db: Option<f32>,
    pub headers: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LyricsLine {
    pub start_ms: u64,
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub words: Vec<LyricWord>,
}

/// Satır metnindeki Unicode kod noktaları, başlangıç dahil ve bitiş hariç.
/// Zamanlar parçanın başından itibaren milisaniye cinsinden.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LyricWord {
    pub start_char: usize,
    pub end_char: usize,
    pub start_ms: u64,
    pub end_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Lyrics {
    Synced(Vec<LyricsLine>),
    Plain(String),
}

impl Lyrics {
    /// Herhangi bir satırda kelime zamanlaması var mı.
    pub fn has_words(&self) -> bool {
        matches!(self, Lyrics::Synced(lines) if lines.iter().any(|l| !l.words.is_empty()))
    }
}

/// Picks the smallest thumbnail whose width and height both satisfy `min_px`;
/// falls back to the largest one if none does.
pub fn best_thumbnail(thumbs: &[Thumbnail], min_px: u32) -> Option<&Thumbnail> {
    thumbs
        .iter()
        .filter(|t| t.width.min(t.height) >= min_px)
        .min_by_key(|t| t.width.min(t.height))
        .or_else(|| thumbs.iter().max_by_key(|t| t.width.min(t.height)))
}

impl Track {
    pub fn best_thumbnail(&self, min_px: u32) -> Option<&Thumbnail> {
        best_thumbnail(&self.thumbnails, min_px)
    }

    pub fn artist_line(&self) -> String {
        self.artists
            .iter()
            .map(|a| a.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

#[cfg(test)]
mod lyric_tests {
    use super::*;

    #[test]
    fn lyrics_cache_is_compatible_in_both_directions() {
        let old = r#"{"Synced":[{"start_ms":50,"text":"İz"}]}"#;
        let Lyrics::Synced(mut lines) = serde_json::from_str(old).unwrap() else {
            panic!()
        };
        assert!(lines[0].words.is_empty());
        assert_eq!(
            serde_json::to_string(&Lyrics::Synced(lines.clone())).unwrap(),
            old
        );
        lines[0].words.push(LyricWord {
            start_char: 0,
            end_char: 2,
            start_ms: 50,
            end_ms: 320,
        });
        let lyrics = Lyrics::Synced(lines);
        let json = serde_json::to_string(&lyrics).unwrap();
        assert_eq!(serde_json::from_str::<Lyrics>(&json).unwrap(), lyrics);

        #[derive(Deserialize)]
        struct OldLine {
            start_ms: u64,
            text: String,
        }
        #[derive(Deserialize)]
        enum OldLyrics {
            Synced(Vec<OldLine>),
        }
        let OldLyrics::Synced(lines) = serde_json::from_str(&json).unwrap();
        assert_eq!(lines[0].start_ms, 50);
        assert_eq!(lines[0].text, "İz");
    }
}
