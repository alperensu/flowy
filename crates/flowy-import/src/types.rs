use flowy_plugin_api::Track;
use serde::{Deserialize, Serialize};

/// Where an import comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SourceKind {
    SpotifyPlaylist,
    SpotifyAlbum,
    YouTubePlaylist,
    /// Pasted Spotify track links (Spotify: select all → copy).
    SpotifyTracks,
    SpotifyExport,
    /// A `.flowy-share` file a friend sent (see [`crate::share_file`]).
    ShareFile,
    /// Exportify CSV (Spotify list exported in the user's own browser).
    ExportifyCsv,
    /// Any other CSV / tab-separated table with a recognisable header row (Apple Music
    /// text export, spreadsheets). See [`crate::formats`].
    CsvFile,
    /// Apple Music / iTunes library XML (property list).
    AppleLibrary,
    /// M3U / M3U8 playlist file (only the `#EXTINF` text is read, never a path).
    M3u,
    /// One song per line ("artist - title", either order) from a file or pasted text.
    PlainText,
}

impl SourceKind {
    /// Sources read from a local file or pasted text list: matched list by list through
    /// [`crate::Importer::match_tracks`], no network before matching starts.
    pub fn is_file_list(self) -> bool {
        matches!(
            self,
            SourceKind::SpotifyExport
                | SourceKind::ExportifyCsv
                | SourceKind::CsvFile
                | SourceKind::AppleLibrary
                | SourceKind::M3u
                | SourceKind::PlainText
        )
    }

    /// The order of artist and title is not reliable (free text lines, M3U names):
    /// the matcher also tries the swapped reading when the first one finds nothing sure.
    pub fn either_order(self) -> bool {
        matches!(self, SourceKind::M3u | SourceKind::PlainText)
    }
}

/// Result of [`crate::Importer::inspect`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImportSource {
    pub kind: SourceKind,
    pub title: String,
    pub owner: Option<String>,
    /// Total tracks in the source when known (may exceed what can be imported).
    pub track_count: Option<u32>,
}

/// Track metadata as read from the source service.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SourceTrack {
    pub title: String,
    pub artists: Vec<String>,
    /// Not available from the Spotify playlist embed; set for albums.
    pub album: Option<String>,
    pub duration_ms: Option<u64>,
    /// Not exposed by the anonymous Spotify pages; kept for future sources.
    pub isrc: Option<String>,
    /// Spotify track id when the source exposes it (pasted links; playlist embeds that
    /// carry a `spotify:track:` uri). Used to skip duplicates when appending.
    #[serde(default)]
    pub spotify_id: Option<String>,
}

/// How a source track resolved to YouTube Music.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum MatchOutcome {
    /// Confident match; `confidence` is in `0.0..=1.0`.
    Matched {
        track: Track,
        confidence: f32,
    },
    /// Plausible but not certain; the UI may let the user choose.
    Uncertain {
        best: Track,
        confidence: f32,
        alternatives: Vec<Track>,
    },
    NotFound,
    /// Searching or reading failed (network, rate limit, timeout); `reason` is Turkish.
    /// `kind` says which kind of failure it was (and whether trying again can help).
    Failed {
        reason: String,
        kind: FailKind,
    },
}

/// Why a track did not make it into the result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FailKind {
    /// Spotify or YouTube Music has no such track.
    NotFound,
    /// Spotify kept rate limiting and the track could not be read in time.
    SpotifyLimit,
    /// Network trouble or a search service error.
    Network,
}

impl FailKind {
    /// Turkish category label for the result list.
    pub fn label(self) -> &'static str {
        match self {
            FailKind::NotFound => "Bulunamadı",
            FailKind::SpotifyLimit => "Spotify sınırı",
            FailKind::Network => "Ağ hatası",
        }
    }

    /// Trying again may help.
    pub fn retryable(self) -> bool {
        !matches!(self, FailKind::NotFound)
    }
}

impl MatchOutcome {
    /// The track to persist by default (matched or best uncertain guess).
    pub fn track(&self) -> Option<&Track> {
        match self {
            MatchOutcome::Matched { track, .. } => Some(track),
            MatchOutcome::Uncertain { best, .. } => Some(best),
            MatchOutcome::NotFound | MatchOutcome::Failed { .. } => None,
        }
    }
}

/// One entry of an import, in source order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImportItem {
    pub source: SourceTrack,
    pub outcome: MatchOutcome,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImportResult {
    pub title: String,
    pub kind: SourceKind,
    pub items: Vec<ImportItem>,
    /// True when the source has more tracks than were fetched.
    pub truncated: bool,
    /// Total tracks in the source when known.
    pub source_total: Option<u32>,
    /// Set when matching stopped early (e.g. the import time limit); unfinished items
    /// are `Failed`. Turkish reason for the UI.
    pub stopped: Option<String>,
}

impl ImportResult {
    /// Turkish summary line for the UI, e.g. "ilk 100 şarkı aktarıldı (toplam 150)".
    pub fn summary(&self) -> String {
        let n = self.items.len();
        let matched = self
            .items
            .iter()
            .filter(|i| matches!(i.outcome, MatchOutcome::Matched { .. }))
            .count();
        let uncertain = self
            .items
            .iter()
            .filter(|i| matches!(i.outcome, MatchOutcome::Uncertain { .. }))
            .count();
        let failed = self
            .items
            .iter()
            .filter(|i| matches!(i.outcome, MatchOutcome::Failed { .. }))
            .count();
        let head = match (self.truncated, self.source_total) {
            (true, Some(t)) => format!("ilk {n} şarkı aktarıldı (toplam {t})"),
            (true, None) => format!("ilk {n} şarkı aktarıldı"),
            (false, _) => format!("{n} şarkı aktarıldı"),
        };
        let mut s = format!(
            "{head}; {matched} eşleşti, {uncertain} belirsiz, {} bulunamadı",
            n - matched - uncertain - failed
        );
        if failed > 0 {
            s.push_str(&format!(", {failed} aranamadı"));
        }
        if let Some(r) = &self.stopped {
            s.push_str(&format!(" ({r})"));
        }
        s
    }
}

/// Progress events sent while importing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ImportProgress {
    /// Reading the source list.
    Fetching,
    /// Reading pasted Spotify track links one by one (`done` of `total`).
    Reading { done: usize, total: usize },
    /// Source list read; `total` tracks will be processed.
    Listed { title: String, total: usize },
    /// One more track finished (`index` is its source position).
    Track {
        index: usize,
        done: usize,
        total: usize,
    },
    /// Spotify asked us to slow down; reading resumes by itself in `secs` seconds.
    Waiting {
        secs: u64,
        done: usize,
        total: usize,
    },
}

/// Longest external string kept (titles, names), in characters.
pub const MAX_TEXT_CHARS: usize = 300;
/// Most artists kept per track.
pub const MAX_ARTISTS: usize = 10;

/// Trims and caps an external string at [`MAX_TEXT_CHARS`] characters.
pub fn cap_text(s: &str) -> String {
    s.trim().chars().take(MAX_TEXT_CHARS).collect()
}

/// Control characters plus invisible/bidi formatting code points that can disguise text
/// in a UI (RTL override, marks, zero-width characters, ...). Shared by every importer
/// and the app's display sanitizer.
pub fn is_unsafe_text_char(c: char) -> bool {
    c.is_control()
        || matches!(c,
            // U+200C/U+200D (ZWNJ/ZWJ) stay: emoji sequences and Persian text need them.
            '\u{00AD}' | '\u{061C}' | '\u{180E}' | '\u{200B}' | '\u{200E}' | '\u{200F}'
            | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{206F}'
            | '\u{FEFF}' | '\u{FFF9}'..='\u{FFFB}')
}
