//! Automatic playlists: made on this device from the local listening history and, for some of
//! them, the metadata provider's radios and discographies. A list is fixed within its period;
//! the same date and the same history give the same list. [`ListEngine`] is the entry point.
//!
//! Text for the user is returned as keys and data; the UI translates. Nothing here logs a song.

mod build;
mod engine;
mod gate;
mod period;
mod radio;
#[cfg(test)]
mod tests;

use flowy_plugin_api::Track;
use serde::{Deserialize, Serialize};

pub use engine::{Conditions, ListEngine, Postponed, Refreshed, RoundOutcome};
pub use period::{Cadence, DayPart, LocalNow};
pub use radio::{RadioPool, RadioSettings, tune_radio};

/// Setting key (bool, default `true`): off, no background request is made for the lists.
pub const LISTS_ENABLED_KEY: &str = "lists.enabled";
/// Below this many counted listens no personal list is made.
pub const MIN_COUNTED_LISTENS: usize = 20;
/// Counted listens a song needs to enter a list built from habit.
pub const MIN_SONG_LISTENS: usize = 3;
/// Most daily mixes.
pub const MAX_DAILY_MIXES: u8 = 6;
/// Past weekly discoveries stay readable this many weeks.
pub const DISCOVERY_WEEKS_KEPT: i64 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ListId {
    /// Songs usually played at this time of day.
    Moment,
    OnRepeat,
    /// 1..=[`MAX_DAILY_MIXES`].
    DailyMix(u8),
    WeeklyDiscovery,
    NewReleases,
    /// One artist and similar ones.
    ArtistMix,
    OnceLoved,
    ForgottenLikes,
}

impl ListId {
    /// Stable name used in the database.
    pub fn key(self) -> String {
        match self {
            ListId::Moment => "moment".into(),
            ListId::OnRepeat => "on_repeat".into(),
            ListId::DailyMix(n) => format!("daily_mix_{n}"),
            ListId::WeeklyDiscovery => "weekly_discovery".into(),
            ListId::NewReleases => "new_releases".into(),
            ListId::ArtistMix => "artist_mix".into(),
            ListId::OnceLoved => "once_loved".into(),
            ListId::ForgottenLikes => "forgotten_likes".into(),
        }
    }

    pub fn parse(key: &str) -> Option<ListId> {
        if let Some(n) = key.strip_prefix("daily_mix_") {
            let n = n.parse().ok()?;
            return (1..=MAX_DAILY_MIXES)
                .contains(&n)
                .then_some(ListId::DailyMix(n));
        }
        [
            ListId::Moment,
            ListId::OnRepeat,
            ListId::WeeklyDiscovery,
            ListId::NewReleases,
            ListId::ArtistMix,
            ListId::OnceLoved,
            ListId::ForgottenLikes,
        ]
        .into_iter()
        .find(|id| id.key() == key)
    }

    /// Translation key of the title. The artist mix takes the artist's name
    /// ([`ListContent::artists`]), a daily mix its number.
    pub fn title_key(self) -> &'static str {
        match self {
            ListId::Moment => "lists.moment",
            ListId::OnRepeat => "lists.on_repeat",
            ListId::DailyMix(_) => "lists.daily_mix",
            ListId::WeeklyDiscovery => "lists.weekly_discovery",
            ListId::NewReleases => "lists.new_releases",
            ListId::ArtistMix => "lists.artist_mix",
            ListId::OnceLoved => "lists.once_loved",
            ListId::ForgottenLikes => "lists.forgotten_likes",
        }
    }

    pub fn cadence(self) -> Cadence {
        match self {
            ListId::Moment => Cadence::DayParts,
            ListId::WeeklyDiscovery => Cadence::Mondays,
            ListId::NewReleases => Cadence::Fridays,
            ListId::OnceLoved => Cadence::Mondays,
            ListId::OnRepeat | ListId::DailyMix(_) | ListId::ArtistMix | ListId::ForgottenLikes => {
                Cadence::Daily
            }
        }
    }

    /// Whether making it asks the metadata provider.
    pub fn uses_network(self) -> bool {
        matches!(
            self,
            ListId::DailyMix(_) | ListId::WeeklyDiscovery | ListId::NewReleases | ListId::ArtistMix
        )
    }
}

/// What a snapshot holds; also the data for its title and subtitle.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ListContent {
    pub tracks: Vec<Track>,
    /// Artists the list is built around (mixes), at most five.
    pub artists: Vec<String>,
    /// The part of the day ([`ListId::Moment`]).
    pub day_part: Option<DayPart>,
    /// [`ListId::NewReleases`]: `true` when every release appeared in the last 28 days; `false`
    /// when none is known to be that new and the list holds this year's releases instead.
    pub recent_releases: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListState {
    Ready,
    /// Waiting for its first background round or a refresh.
    NotGenerated,
    NeedMoreHistory {
        counted: usize,
        needed: usize,
    },
    /// Listening statistics are off, so there is no history to build from.
    HistoryOff,
    /// Generated, and nothing qualified.
    Empty,
}

/// One list as the UI shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct ListView {
    pub id: ListId,
    pub title_key: &'static str,
    pub state: ListState,
    pub content: ListContent,
    /// Ordinal of the period the snapshot belongs to (see [`Cadence`]).
    pub period: i64,
    /// Unix ms of the last successful refresh.
    pub refreshed_at_ms: Option<i64>,
    /// The last refresh failed; `content` is the previous one.
    pub refresh_failed: bool,
}
