//! Command and event types spoken between the UI and the core.

use flowy_audio::PlaybackState;
use flowy_plugin_api::{Lyrics, Track};

use crate::queue::{QueueSource, RepeatMode};
use crate::sleep::SleepTimer;

/// The queue as saved on exit: current track first, then the upcoming ones in play order.
#[derive(Debug, Clone, PartialEq)]
pub struct QueueSnapshot {
    pub tracks: Vec<Track>,
    pub source: QueueSource,
    pub position_ms: u64,
}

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
    /// Removes rows of the queue as of `revision`; `op_id` (chosen by the caller) names the
    /// operation in the [`CoreEvent::QueueRemoved`] / [`CoreEvent::QueueRemoveRejected`] reply.
    RemoveUpcomingGroup {
        op_id: u64,
        revision: u64,
        indices: Vec<usize>,
    },
    /// Undoes the confirmed `RemoveUpcomingGroup` named `op_id`, putting the rows back at their
    /// old positions. Only while the queue is exactly as the removal left it (no other change
    /// and no track change); otherwise `QueueRemoveRejected` is sent. Single use.
    RestoreUpcomingGroup {
        op_id: u64,
    },
    MoveUpcomingGroup {
        revision: u64,
        indices: Vec<usize>,
        from: usize,
        to: usize,
    },
    ClearUpcoming,
    /// Replies with the user's real queue (during a preview: the saved one), or `None` when
    /// nothing is queued. Used to save the queue on exit.
    SnapshotQueue(crossbeam_channel::Sender<Option<QueueSnapshot>>),
    /// Preloading the next track near the end of the current one (on by default).
    SetPreload(bool),
    /// Deletes the listening statistics and drops the running listen, so it cannot write
    /// pre-clear listening time back. Replies with the result.
    ClearStats(crossbeam_channel::Sender<bool>),
    /// Restores a saved queue (app start): `tracks[start]` becomes current, paused at
    /// `position_ms` and loaded in the background; nothing plays until `TogglePlay`.
    /// Ignored when something is already loaded or `start` is out of range.
    RestoreQueue {
        tracks: Vec<Track>,
        start: usize,
        source: QueueSource,
        position_ms: u64,
    },
    /// Plays one track as a short preview (playlist import). The first preview saves the
    /// queue, the current track and the position; previews never reach the history or the
    /// listening statistics.
    Preview(Track),
    /// Ends previewing: restores the saved queue and current track, paused at the saved
    /// position (stopped if nothing was loaded). No-op when no preview is active.
    EndPreview,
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
    /// Where the queue came from (album, playlist...); `None` when nothing is queued.
    /// The UI compares it with the open page to make its play button pause/resume.
    pub source: Option<QueueSource>,
}

// `NowPlaying` is the largest variant; events are moved once per change, boxing it would only
// add an allocation to the most frequent UI update.
#[allow(clippy::large_enum_variant)]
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
        revision: u64,
    },
    /// The `RemoveUpcomingGroup` named `op_id` was applied and removed `count` rows; it can
    /// be undone once with `RestoreUpcomingGroup`.
    QueueRemoved {
        op_id: u64,
        count: usize,
    },
    /// The `RemoveUpcomingGroup` named `op_id` changed nothing, or its undo is no longer
    /// possible (the queue changed since).
    QueueRemoveRejected {
        op_id: u64,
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
}
