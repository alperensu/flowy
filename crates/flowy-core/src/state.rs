//! Command and event types spoken between the UI and the core.

use std::sync::Arc;
use std::time::Instant;

use flowy_audio::{EqSettings, PlaybackState};
use flowy_plugin_api::{Lyrics, Track};
use flowy_store::{CollectionKind, DownloadState};

use crate::queue::{QueueSource, RepeatMode, SharedContext};
use crate::sleep::SleepTimer;

/// The queue as saved on exit: current track first, then the upcoming ones in play order.
#[derive(Debug, Clone, PartialEq)]
pub struct QueueSnapshot {
    pub tracks: Vec<Track>,
    pub source: QueueSource,
    pub position_ms: u64,
    /// Row for row with `tracks`: it came with `source` (not queued by hand).
    pub from_source: Vec<bool>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum PreloadMode {
    Off,
    UrlOnly,
    #[default]
    FirstChunk,
    TwoTracks,
}

/// The check of a [`AppCommand::Guarded`] command: gets the player's playback generation at the
/// moment the command would run and says whether it still may.
#[derive(Clone)]
pub struct CommandGuard(pub Arc<dyn Fn(u64) -> bool + Send + Sync>);

impl std::fmt::Debug for CommandGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CommandGuard")
    }
}

/// How the player talks back about a handed-over queue, on the player thread:
/// - `commit` is asked once the queue is prepared and playable, right before anything changes;
///   it takes the final decision (permission, deadline, sender still waiting) and says whether
///   to apply;
/// - `done` tells the result afterwards: `true` = the queue was taken.
#[derive(Clone)]
pub struct HandoffAck {
    pub commit: Arc<dyn Fn() -> bool + Send + Sync>,
    pub done: Arc<dyn Fn(bool) + Send + Sync>,
}

impl HandoffAck {
    /// Only the result is reported (nothing to decide before applying).
    pub fn done_only(done: impl Fn(bool) + Send + Sync + 'static) -> Self {
        Self {
            commit: Arc::new(|| true),
            done: Arc::new(done),
        }
    }
}

impl std::fmt::Debug for HandoffAck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HandoffAck")
    }
}

/// What a device hands over, read in one step on the player thread: the queue, whether it is
/// playing and the repeat mode, with the identity of this very play (`start_gen` changes with
/// every new play start, also of the same track) and of the private-session period.
#[derive(Debug, Clone, PartialEq)]
pub struct HandoffSnapshot {
    pub queue: QueueSnapshot,
    pub playing: bool,
    pub repeat: RepeatMode,
    pub start_gen: u64,
    pub private_epoch: u64,
}

#[derive(Debug, Clone)]
pub enum AppCommand {
    /// Reads what a handoff would carry, atomically with the private-session check: `None`
    /// during a private session or when nothing plays. Nothing private ever leaves the player.
    SnapshotHandoff(crossbeam_channel::Sender<Option<HandoffSnapshot>>),
    /// Whether the player still is in the private-session period `private_epoch` and not in a
    /// private session (a handoff read before is still allowed to leave).
    HandoffStillAllowed {
        private_epoch: u64,
        reply: crossbeam_channel::Sender<bool>,
    },
    /// Pauses only if this very play (`start_gen`) still runs in the same private-session
    /// period: a handoff the other side took must not pause a newer play.
    PauseIfHandedOff {
        start_gen: u64,
        private_epoch: u64,
    },
    /// A command that is judged by `guard` on the player thread, right before it is applied
    /// (remote control over the LAN: permission, deadline and playback generation must still
    /// hold at the real execution point). A refused command is dropped without effect.
    Guarded {
        cmd: Box<AppCommand>,
        guard: CommandGuard,
    },
    /// The app deleted or renamed a local playlist: the player bar re-reads its source now.
    LocalPlaylistChanged,
    PlayContext {
        tracks: Vec<Track>,
        start: usize,
        source: QueueSource,
    },
    /// Add-recency ranks (track key -> 0 oldest .. 1 newest, see `recency_ranks`) for the very
    /// next `PlayContext`: a shuffle leans slightly towards recently added tracks. Any
    /// `PlayContext` uses them up; without this command a context has no recency.
    PlayRecency(std::collections::HashMap<String, f32>),
    PlayTrack(Track),
    /// Starts a single track with the position and playback state of a shared session.
    PlayTrackAt {
        track: Track,
        ms: u64,
        playing: bool,
    },
    /// Starts a remotely shared context at the specified source index and position.
    PlaySharedContext {
        tracks: Vec<Track>,
        start: usize,
        source: QueueSource,
        seed: Option<u64>,
        ms: u64,
        playing: bool,
    },
    /// Continues another device's playback here ("Bu cihazda devam et"): `tracks` in play
    /// order, `tracks[start]` starts at `ms`, playing or paused; the order is kept (shuffle off,
    /// no smart shuffle) and `repeat` applies. Unlike `PlaySharedContext` this is ordinary
    /// playback (no shared session); unlike `RestoreQueue` it replaces what is playing.
    /// Ignored when `start` is out of range.
    PlayHandoff {
        tracks: Vec<Track>,
        start: usize,
        ms: u64,
        playing: bool,
        repeat: RepeatMode,
        /// Told whether the queue was really taken (see [`HandoffAck`]).
        accepted: Option<HandoffAck>,
    },
    /// The host has gained its first listener or lost its last one.
    SetHosting(bool),
    /// Ends shared playback behavior while keeping the current track and queue.
    EndSharedPlayback,
    /// Adds an allowed, unique guest suggestion to the host's queue.
    AddGuestSuggestion {
        session: String,
        track: Box<Track>,
    },
    /// Only corrects playback if the specified track is still current.
    SyncTrack {
        key: String,
        ms: Option<u64>,
        playing: bool,
    },
    AddNext(Track),
    AddLast(Track),
    /// Whole batch in one queue update (a dropped collection), keeping the given order.
    AddNextMany(Vec<Track>),
    AddLastMany(Vec<Track>),
    /// Tracks dropped between two rows of the upcoming list: in front of row `gap` of that
    /// revision. A queue that changed meanwhile takes them at the end of the manual part.
    AddAt {
        revision: u64,
        gap: usize,
        tracks: Vec<Track>,
    },
    Next,
    Prev,
    TogglePlay,
    /// Idempotent: starts (or resumes) playback; does nothing when already playing. Media
    /// sessions (Android) use it so a late or repeated command never inverts the state.
    Play,
    /// Idempotent: pauses; does nothing unless playing.
    Pause,
    Seek(u64),
    /// Temporary output multiplier (audio-focus ducking), kept apart from the user's volume:
    /// the engine plays at `volume * factor`, `NowPlaying::volume` stays the user's value.
    /// `1.0` restores.
    SetDuck(f32),
    /// Analyses the chords of the track from its cached audio file (`None` cancels a running
    /// analysis). Answered with `CoreEvent::Chords`; never downloads anything.
    AnalyzeChords(Option<Track>),
    /// Computes (or reads from the store) the waveform peaks of this track from its cached
    /// audio file; `None` cancels a running computation. Answered with `CoreEvent::Peaks`;
    /// nothing is downloaded and a track whose file is not cached yet is computed once it is.
    ComputePeaks(Option<Track>),
    /// Sent after `ComputePeaks`: true when the user is waiting for that waveform, so the rest
    /// of the playing track's audio is fetched into the cache now instead of with playback.
    /// Nothing is fetched while offline or once another track plays; false (or a new
    /// `ComputePeaks`) ends it and keeps what is on disk.
    FinishPeaksFile(bool),
    SetVolume(f32),
    SetRepeat(RepeatMode),
    SetShuffle(bool),
    SetCrossfadeMs(u32),
    SetNormalize(bool),
    StartRadio(Track),
    ToggleLike(Track),
    /// The likes in the store changed behind the controller's back (a profile transfer):
    /// re-reads the playing track's like state and announces it.
    RefreshLiked,
    SetPrivateSession(bool),
    /// Arms (or with `None` cancels) the sleep timer. The last 10–30 s (see
    /// `SetSleepFadeSecs`) fade out before playback pauses; cancelling restores the volume.
    SetSleepTimer(Option<SleepTimer>),
    /// Sleep-timer fade-out length in seconds, clamped to 10..=30 (default 20). Persisted.
    SetSleepFadeSecs(u32),
    /// Equalizer on/off (the curve is kept). Persisted.
    SetEqEnabled(bool),
    /// Selects a built-in preset (`flowy_audio::EQ_PRESETS` id) or `"ozel"` for the user's
    /// own curve; enables the equalizer. Unknown ids are ignored. Persisted.
    SetEqPreset(String),
    /// Resets the equalizer to its default: off, flat, and the custom curve cleared. Persisted.
    ResetEq,
    /// Sets one band (0..10, dB, clamped to ±12); switches to the custom ("Özel") curve and
    /// enables the equalizer. Persisted.
    SetEqBand {
        band: usize,
        gain_db: f32,
    },
    /// Sets the preamp (dB, clamped to −12..=+6); switches to the custom curve. Persisted.
    SetEqPreamp(f32),
    /// Trim silence at the start and the end of tracks (default off). Persisted.
    SetSkipSilence(bool),
    /// Playback speed, 0.5..=2.0 in steps of 0.05 (snapped). Per session unless "remember" is on.
    SetSpeed(f32),
    /// Pitch shift in whole semitones, -6..=+6 (snapped). Per session unless "remember" is on.
    SetPitch(f32),
    /// Keep the pitch when the speed changes (default on).
    SetPreservePitch(bool),
    /// Sound effect (off by default). Per session unless "remember" is on.
    SetEffect(flowy_audio::EffectKind),
    /// Effect strength, 0..=1 in steps of 0.05 (snapped).
    SetEffectAmount(f32),
    /// One-tap speed + pitch + effect.
    ApplyTunePreset(crate::audio_extras::TunePreset),
    /// Speed 1.0, pitch 0, pitch preserved, effect off.
    ResetTune,
    /// "Bu şarkıda hatırla": the current speed, pitch and pitch-follow become this song's own
    /// (on), or are forgotten and the general values return (off). Persisted per song.
    SetSongTune(bool),
    /// "Hızı ve efekti hatırla": speed, pitch and effect survive a restart. Persisted.
    SetRememberTune(bool),
    /// Sets loop point A (B) to the current playback position. Both set: the engine loops
    /// between them. Cleared on a track change.
    SetLoopA,
    SetLoopB,
    ClearLoop,
    /// Sets the current song's trim boundary to the listener's real position.
    SetSongTrimStartNow,
    SetSongTrimEndNow,
    /// Starts this song again at its saved trim start.
    ListenToSongTrim,
    /// Removes this song's trim.
    ResetSongTrim,
    /// Per-output-device equalizer curves (default off). Persisted.
    SetEqPerDevice(bool),
    /// Saves the current curve as a named preset (an existing name is overwritten); selects it.
    SaveEqPreset(String),
    RenameEqPreset {
        id: String,
        name: String,
    },
    DeleteEqPreset(String),
    /// Headphone crossfeed strength (default off). Persisted.
    SetCrossfeed(flowy_audio::CrossfeedLevel),
    /// Smart transitions (default on, only effective with a crossfade). Persisted.
    SetSmartTransitions(bool),
    /// Beat-matched transitions (default off, only effective with a crossfade). Persisted.
    SetBeatMatch(bool),
    /// Beats are not measured now (game mode, battery saver, the power-saving preset). On
    /// until the app has said otherwise.
    SetBeatQuiet(bool),
    /// The persisted audio settings were replaced behind the core's back (settings import):
    /// read them again, apply them to the engine and tell the UI.
    ReloadAudioSettings,
    SetOutputDevice(Option<String>),
    /// A correction belongs to the current output, independently of the ten-band EQ.
    SelectHeadphoneProfile(flowy_audio::HeadphoneProfile),
    /// A file picker can finish after the output changes. Apply only to the original output.
    ImportHeadphoneEq {
        device: String,
        text: String,
    },
    SetHeadphoneEqEnabled(bool),
    RemoveHeadphoneProfile,
    /// Asks for a `CoreEvent::AudioSettings` with the current values (send once at startup).
    RequestAudioSettings,
    /// Sets the shuffle mode (off, shuffle, smart shuffle). Smart shuffle works in any queue
    /// context and stays on across contexts until the user changes it; turning it off removes
    /// the recommendations that have not played yet. (`SetShuffle` keeps the smart choice.)
    SetShuffleMode(crate::smart::ShuffleMode),
    /// The shuffle button / Ctrl+S: steps off -> shuffle -> smart shuffle -> off from the core's
    /// own current mode (`smart_allowed` false skips the smart step), so rapid clicks cannot
    /// both read the same stale mode.
    CycleShuffle {
        smart_allowed: bool,
    },
    /// Adds a recommendation from the displayed queue revision to its local playlist.
    AcceptRecommendation {
        revision: u64,
        index: usize,
    },
    /// Adds the currently playing recommendation to its local playlist or, outside a local
    /// playlist, to the liked list. Ignored if the queue is no longer at `revision`.
    AcceptCurrentRecommendation {
        revision: u64,
        track: Track,
    },
    /// "Bunu önerme": removes a recommended track from the queue and never suggests it again.
    RejectRecommendation(Track),
    /// Rejects the currently playing recommendation, blocks it (in memory only during a
    /// private session) and skips it. Ignored if the queue is no longer at `revision`.
    RejectCurrentRecommendation {
        revision: u64,
        track: Track,
    },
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
    QueueEditHistory {
        redo: bool,
    },
    ClearUpcoming,
    ClearManual,
    /// "Bu sanatçıyı çalma": drops the upcoming tracks (and pooled recommendations) of every
    /// hidden artist from the queue; the playing track stays.
    DropHiddenArtistTracks,
    /// Replies with the user's real queue (during a preview: the saved one), or `None` when
    /// nothing is queued. Used to save the queue on exit.
    SnapshotQueue(crossbeam_channel::Sender<Option<QueueSnapshot>>),
    SetPreload(PreloadMode),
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
        /// See [`QueueSnapshot::from_source`]; empty (an older save) counts for no source.
        from_source: Vec<bool>,
    },
    /// Title and cover of a source about to be played: kept with it when the next
    /// `PlayContext` of that very source is accepted (a choice that never plays leaves nothing).
    PlayedMeta {
        source: QueueSource,
        title: String,
        subtitle: String,
        art_url: String,
    },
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
    /// Deletes the automatic (frequent / liked) downloads; the user's own stay.
    ClearAutoDownloads,
    /// Something changed that may start an automatic download (a play, a like, a setting).
    ReconcileAutoDownloads,
    /// A list was opened from the network: songs it gained since it was downloaded are
    /// downloaded too, when the collection follows its list.
    SyncCollectionDownload {
        kind: CollectionKind,
        id: String,
        tracks: Vec<Track>,
        /// `tracks` is the whole list (not only its first page): members that left it stop
        /// counting against the collection's room.
        complete: bool,
    },
    /// The stream quality setting changed: URLs resolved and preloaded under the old one go.
    RefreshStreamQuality,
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
    /// Holds (`true`) or releases all download work (game mode). Running downloads go back
    /// to the queue and continue on release; what the user paused stays paused. In memory
    /// only.
    HoldDownloads(bool),
    /// Applies a changed `cache.max_bytes` now (evicts down to the new cap).
    EnforceCacheLimit,
    /// Deletes every cached (not downloaded) track.
    ClearCache,
    UpdateCacheAndReport {
        clear: bool,
        reply: crossbeam_channel::Sender<u64>,
    },
    SetAutoRadio(bool),
    /// Skip non-music sections of YouTube Music tracks (SponsorBlock); persisted by the app.
    SetSponsorBlock(bool),
    TrackBlockChanged {
        track: Track,
        blocked: bool,
    },
    /// The user's "other recording" choice for this track was stored or cleared (the store
    /// holds it; resolution reads it): forget what was resolved or cached for the old
    /// recording and, if the track is playing, continue it from the same spot on the new one.
    AlternativeChanged(Track),
    /// Asks for everything the core knows about the track's audio (stream facts of this
    /// session, cache row, file header, chosen alternative, import match). Answered on `reply`;
    /// never touches the network.
    TrackDetails {
        track: Track,
        reply: crossbeam_channel::Sender<crate::stream_info::TrackDetails>,
    },
    /// Flushes the in-progress listen to the statistics and stops the controller loop.
    /// Send on app quit, then drain the `CoreEvent` receiver until it disconnects (with a
    /// short timeout) so the final write completes.
    Shutdown,
}

impl AppCommand {
    /// These controls must not change the speed or its saved values during shared playback.
    pub fn is_tune_control(&self) -> bool {
        matches!(
            self,
            Self::SetSpeed(_)
                | Self::SetPitch(_)
                | Self::SetPreservePitch(_)
                | Self::ApplyTunePreset(_)
                | Self::ResetTune
                | Self::SetSongTune(_)
                | Self::SetRememberTune(_)
        )
    }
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
    /// The track is a smart-shuffle recommendation ("Öneri").
    pub recommended: bool,
    /// Smart shuffle is on (shuffle is on too).
    pub smart: bool,
    /// What smart shuffle is doing (fetching, unavailable), for an inline hint.
    pub smart_status: crate::smart::SmartStatus,
}

// `NowPlaying` is the largest variant; events are moved once per change, boxing it would only
// add an allocation to the most frequent UI update.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum CoreEvent {
    /// What the controller knows about the stream it just loaded (sent with each load).
    StreamInfo(crate::stream_info::StreamInfo),
    /// Result arrives before QueueChanged, so the new queue row can display its guest badge.
    GuestSuggestionResult {
        session: String,
        id: String,
        added: bool,
    },
    NowPlaying(NowPlaying),
    /// The engine acknowledged an explicit seek on the current stream.
    #[cfg(target_os = "linux")]
    Seeked {
        ms: u64,
    },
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
        /// Row for row: is the upcoming track a smart-shuffle recommendation?
        recommended: Vec<bool>,
        shared_context: Option<SharedContext>,
    },
    /// Tracks were added to a local playlist outside the playlist page (a recommendation was
    /// accepted); `playlist` is its key, e.g. `local:3`.
    PlaylistChanged {
        playlist: String,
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
    /// A persistent rejection was saved. The UI can now refresh lists and offer undo.
    RecommendationRejected(Track),
    /// User-visible message (Turkish).
    Toast(String),
    /// Remaining milliseconds, or `None` when no timer is set. For `EndOfTrack`, the remaining
    /// time of the current track at the moment the timer was set (0 if unknown).
    SleepTimerChanged(Option<u64>),
    /// Kind and progress of the sleep timer, sent right before every `SleepTimerChanged`:
    /// `end_of_track` is the "stop when the song ends" timer (no minutes countdown), `running`
    /// is false while a minutes countdown stands still (paused or buffering), so a UI must not
    /// count it down on its own. Both are false when no timer is set.
    SleepTimerMode {
        end_of_track: bool,
        running: bool,
    },
    /// A download was queued, progressed, paused, finished or failed.
    DownloadChanged(DownloadUpdate),
    /// A download was removed (key as in [`crate::track_key`]).
    DownloadRemoved {
        key: String,
    },
    /// The set of downloaded collections changed (one was added or removed), also when no
    /// single track download did.
    DownloadCollectionsChanged,
    /// The set of songs playable offline may have changed (a cache file completed or was
    /// cleared). Frequent; the UI batches it.
    OfflineReadyChanged,
    /// The connection was lost (`true`: a resolve failed for lack of network) or came back.
    /// Sent only when the state changes.
    OfflineChanged(bool),
    /// Equalizer, skip-silence and sleep-fade settings; sent after every change and on
    /// `AppCommand::RequestAudioSettings`.
    AudioSettings(AudioSettings),
    /// A listen counted in the local history and may be reported to the Flowy-wide listen
    /// counter. `prepared_at` lets the sender discard events after a change in consent.
    ListenCounted {
        artist_id: String,
        track_id: Option<String>,
        prepared_at: Instant,
    },
    /// Playback started from this album, artist or list and it is now the latest played one.
    SourcePlayed(QueueSource),
    /// Progress or result of `AppCommand::AnalyzeChords` for the track `key`.
    Chords {
        key: String,
        state: ChordsState,
    },
    /// Waveform peaks (`PEAK_BUCKETS` values, 0..=255) of the track `key`.
    Peaks {
        key: String,
        peaks: Arc<Vec<u8>>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum ChordsState {
    /// Analysis running, 0..1.
    Progress(f32),
    /// No complete cached audio file: nothing is downloaded for the analysis.
    NeedsCache,
    Ready(std::sync::Arc<flowy_chords::Analysis>),
    Failed,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AudioSettings {
    pub eq: EqSettings,
    pub headphone: flowy_audio::HeadphoneEqSettings,
    pub headphone_device: String,
    pub skip_silence: bool,
    pub sleep_fade_secs: u32,
    pub eq_per_device: bool,
    /// The user's named equalizer presets, in saving order (at most 30).
    pub eq_user_presets: Vec<flowy_audio::UserEqPreset>,
    pub crossfeed: flowy_audio::CrossfeedLevel,
    pub smart_transitions: bool,
    pub beat_match: bool,
    pub tune: flowy_audio::Tune,
    /// The playing song has its own remembered speed and pitch.
    pub song_tune: bool,
    pub effect: flowy_audio::Effect,
    pub remember_tune: bool,
    pub loop_a_ms: Option<u64>,
    pub loop_b_ms: Option<u64>,
    /// The current song's trim (none in a shared session).
    pub song_trim: Option<flowy_store::SongTrim>,
    pub song_trim_allowed: bool,
}

impl Default for AudioSettings {
    fn default() -> Self {
        AudioSettings {
            eq: EqSettings::default(),
            headphone: flowy_audio::HeadphoneEqSettings::default(),
            headphone_device: crate::device_key(None),
            skip_silence: false,
            sleep_fade_secs: crate::sleep::SLEEP_FADE_DEFAULT_SECS,
            eq_per_device: false,
            eq_user_presets: Vec::new(),
            crossfeed: flowy_audio::CrossfeedLevel::Off,
            smart_transitions: false,
            beat_match: false,
            tune: flowy_audio::Tune::default(),
            song_tune: false,
            effect: flowy_audio::Effect::default(),
            remember_tune: false,
            loop_a_ms: None,
            loop_b_ms: None,
            song_trim: None,
            song_trim_allowed: true,
        }
    }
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
