//! Command and event types spoken between the UI and the core.

use flowy_audio::PlaybackState;
use flowy_plugin_api::{Lyrics, Track};
use flowy_store::{CollectionKind, DownloadState};

use crate::queue::{QueueSource, RepeatMode};
use crate::sleep::SleepTimer;

#[derive(Debug, Clone)]
pub enum AppCommand {
    PlayContext {
        tracks: Vec<Track>,
        start: usize,
        source: QueueSource,
    },
    PlayTrack(Track),
    AddNext(Track),
    AddLast(Track),
    Next,
    Prev,
    TogglePlay,
    Seek(u64),
    SetVolume(f32),
    SetRepeat(RepeatMode),
    SetShuffle(bool),
    SetCrossfadeMs(u32),
    SetNormalize(bool),
    StartRadio(Track),
    ToggleLike(Track),
    SetPrivateSession(bool),
    SetSleepTimer(Option<SleepTimer>),
    RemoveUpcoming(usize),
    MoveUpcoming(usize, usize),
    ClearUpcoming,
    /// Plays one track as a short preview (playlist import). The first preview saves the
    /// queue, the current track and the position; previews never reach the history or the
    /// listening statistics.
    Preview(Track),
    /// Ends previewing: restores the saved queue and current track, paused at the saved
    /// position (stopped if nothing was loaded). No-op when no preview is active.
    EndPreview,
    /// Downloads one track for offline play (no-op if already downloaded).
    DownloadTrack(Track),
    /// Downloads a playlist / album / the liked songs and remembers the collection.
    DownloadCollection {
        kind: CollectionKind,
        id: String,
        title: String,
        tracks: Vec<Track>,
    },
    /// Removes a download (stops it if running) and deletes its file.
    RemoveDownload(Track),
    /// Removes a downloaded collection and its tracks that no other collection holds.
    RemoveCollectionDownload {
        kind: CollectionKind,
        id: String,
    },
    /// Pauses one download, or all (`None`).
    PauseDownloads(Option<Track>),
    /// Resumes or retries one download, or all paused / failed ones (`None`).
    ResumeDownloads(Option<Track>),
    /// Cancels an unfinished download.
    CancelDownload(Track),
    /// Applies a changed `cache.max_bytes` now (evicts down to the new cap).
    EnforceCacheLimit,
    /// Deletes every cached (not downloaded) track.
    ClearCache,
    /// Flushes the in-progress listen to the statistics and stops the controller loop.
    /// Send on app quit, then drain the `CoreEvent` receiver until it disconnects (with a
    /// short timeout) so the final write completes.
    Shutdown,
}

#[derive(Debug, Clone, PartialEq)]
pub struct NowPlaying {
    pub track: Option<Track>,
    pub state: PlaybackState,
    pub repeat: RepeatMode,
    pub shuffle: bool,
    pub volume: f32,
    pub liked: bool,
    pub private_session: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum CoreEvent {
    NowPlaying(NowPlaying),
    Position {
        ms: u64,
        duration_ms: Option<u64>,
    },
    /// The upcoming tracks in play order. The first `manual` entries are user-added
    /// (play next / add to queue); the rest come from the playing context.
    QueueChanged {
        tracks: Vec<Track>,
        manual: usize,
    },
    Lyrics(Option<Lyrics>),
    LikedChanged {
        key: String,
        liked: bool,
    },
    /// User-visible message (Turkish).
    Toast(String),
    /// Remaining milliseconds, or `None` when no timer is set. For `EndOfTrack`, the remaining
    /// time of the current track at the moment the timer was set (0 if unknown).
    SleepTimerChanged(Option<u64>),
    /// A download was queued, progressed, paused, finished or failed.
    DownloadChanged(DownloadUpdate),
    /// A download was removed (key as in [`crate::track_key`]).
    DownloadRemoved {
        key: String,
    },
}

/// Progress of one download.
#[derive(Debug, Clone, PartialEq)]
pub struct DownloadUpdate {
    /// [`crate::track_key`] of the track.
    pub key: String,
    pub track: Track,
    pub state: DownloadState,
    pub bytes_done: u64,
    pub bytes_total: Option<u64>,
    /// Turkish reason when `state` is `Failed` (e.g. "Disk dolu").
    pub error: Option<String>,
}
