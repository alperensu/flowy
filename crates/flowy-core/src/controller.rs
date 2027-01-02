//! The playback controller: turns UI commands and audio engine events into queue moves,
//! stream resolution, history records and `CoreEvent`s.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossbeam_channel::{Receiver, Sender};
use flowy_audio::cache::{CacheKey, format_of};
use flowy_audio::decoder::IO_ERROR_PREFIX;
use flowy_audio::{
    AudioHandle, EQ_BANDS, EqParams, EqSettings, PlaybackState, PlayerCommand, PlayerEvent,
    UrlRewriter,
};
use flowy_plugin_api::{
    AudioCodec, AudioProvider, AudioStream, ErrorKind, Lyrics, LyricsProvider, MetadataProvider,
    ProviderError, ProviderResult, Track, with_timeout,
};
use flowy_sponsorblock::{Decision, Segment, SegmentSource, SkipTracker, SponsorBlock};
use flowy_store::{EndedReason, ListenEvent, Store};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::watch;

use crate::audio_extras::AudioExtras;
use crate::downloads::{CoverUrls, DownloadManager};
use crate::listen::{ListenAccumulator, ListenClock, ListenSession, monotonic_clock};
use crate::local::is_local;
use crate::media::MediaCache;
use crate::queue::{Queue, QueueSource, RepeatMode, track_key};
use crate::sleep::{SLEEP_FADE_DEFAULT_SECS, SleepState, SleepTimer, clamp_fade_secs};
use crate::smart::{
    POOL_LOW, POOL_MAX, SEEDS_PER_BATCH, ShuffleMode, SmartStatus, artist_hidden,
    hidden_artist_set, local_playlist_id, pick_seeds, select_recommendations, smart_status,
};
use crate::state::{AppCommand, AudioSettings, CoreEvent, NowPlaying, PreloadMode};

fn tune_command(t: &flowy_audio::Tune) -> PlayerCommand {
    PlayerCommand::SetTune {
        speed: t.speed,
        pitch_semitones: t.pitch_semitones,
        preserve_pitch: t.preserve_pitch,
    }
}

fn preset_error_text(e: flowy_audio::PresetError) -> &'static str {
    match e {
        flowy_audio::PresetError::EmptyName => "Ayar adı boş olamaz",
        flowy_audio::PresetError::NameTaken => "Bu ad başka bir ayarda kullanılıyor",
        flowy_audio::PresetError::Full => "En fazla 30 ayar kaydedilebilir",
        flowy_audio::PresetError::NotFound => "Ayar bulunamadı",
    }
}

/// Both tracks are on the same album (by album id, else by name).
fn same_album(a: &Track, b: &Track) -> bool {
    fn pair(t: &Track) -> Option<(&str, &str)> {
        t.album
            .as_ref()
            .map(|al| (al.id.as_str(), al.name.as_str()))
    }
    flowy_audio::transition::same_album(pair(a), pair(b))
}

/// A trimmed song keeps at least this much music.
const MIN_TRIMMED_MS: u64 = 10_000;

/// A position step larger than this is treated as a seek (positions come every ~100 ms).
const SEEK_JUMP_MS: u64 = 1000;
/// Cache files being filled whose metadata waits for completion (a burst beyond this forgets
/// the older ones: the list falls back to history and library metadata).
const CACHE_META_PENDING: usize = 64;
/// Equalizer edits are saved this long after the last change (slider drags).
const EQ_SAVE_DELAY: Duration = Duration::from_millis(400);

/// Bulk queue removals that stay undoable.
const MAX_QUEUE_UNDOS: usize = 8;
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(20);
/// Resolve timeout once the connection is known to be down (also bounds a recheck).
const OFFLINE_RESOLVE_TIMEOUT: Duration = Duration::from_secs(5);
/// While offline, tracks that are not cached are skipped without trying to resolve them;
/// after this long the next one is tried again (a connectivity check).
const OFFLINE_RECHECK: Duration = Duration::from_secs(60);
/// The "disk full" notice is shown at most this often.
const DISK_FULL_NOTICE_EVERY: Duration = Duration::from_secs(600);
const LYRICS_TIMEOUT: Duration = Duration::from_secs(25);
const LYRICS_WORDS_TIMEOUT: Duration = Duration::from_secs(10);
const RADIO_TIMEOUT: Duration = Duration::from_secs(20);
const RECENT_WINDOW_SECS: i64 = 7 * 24 * 3600;
/// After a smart-shuffle batch that brought nothing, wait this long before asking again.
const SMART_RETRY: Duration = Duration::from_secs(45);
/// At least this long between two smart-shuffle fetches, whatever the user clicks meanwhile.
const SMART_MIN_INTERVAL: Duration = Duration::from_secs(2);
/// Placed recommendations waiting to play are tracked up to this many (oldest forgotten).
const REC_PLACED_MAX: usize = 256;
/// The set of recommendations already seen this session is emptied past this size.
const REC_SEEN_MAX: usize = 5000;
/// Rejections kept in memory during a private session (the store keeps the same number).
const REC_BLOCKED_MAX: usize = 5000;
/// "Prev" restarts the current track when it is past this position.
const PREV_RESTART_MS: u64 = 3000;

/// Previous-track rule shared by every surface (Android media session, headset keys and the
/// desktop all end in `AppCommand::Prev`): past 3 s the current track restarts, otherwise the
/// previous track plays.
pub fn prev_restarts_track(position_ms: u64) -> bool {
    position_ms > PREV_RESTART_MS
}
/// Songs whose beat measurement failed that are remembered.
const MAX_BEAT_FAILED: usize = 256;

/// The running beat measurement.
struct BeatJob {
    generation: u64,
    key: String,
    track: Track,
    /// The file being read and what it looked like then.
    path: std::path::PathBuf,
    file: Option<(u64, Option<std::time::SystemTime>)>,
    cancel: Arc<std::sync::atomic::AtomicBool>,
}

/// Position jumps bigger than this (seeks) do not count as listening.
const MAX_LISTEN_STEP_MS: u64 = 3000;
/// Stop skipping unplayable tracks after this many in a row.
const MAX_SKIPS: u32 = 5;
/// Re-resolves allowed per track after stream expiry, with the delay before each attempt.
const EXPIRY_BACKOFF: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(3),
    Duration::from_secs(9),
];
/// The expiry counter resets after this much successful playback.
const EXPIRY_RESET_MS: u64 = 30_000;

/// Prefetch of upcoming tracks starts after this much playback of the current one.
pub const AUTO_RADIO_KEY: &str = "player.auto_radio";

/// Setting: skip non-music sections of YouTube Music tracks (SponsorBlock). Off by default.
pub const SPONSORBLOCK_KEY: &str = "integrations.sponsorblock";
/// SponsorBlock answers kept in memory per session (empty ones too).
const SEGMENT_CACHE_MAX: usize = 500;
/// A SponsorBlock request is given up after this long.
const SEGMENT_TIMEOUT: Duration = Duration::from_secs(5);
/// The only provider whose track ids are YouTube video ids.
const SEGMENT_PROVIDER: &str = "ytmusic";

const PREFETCH_AFTER_MS: u64 = 4000;
/// Resolved stream URLs kept in memory (never on disk) for the next track change.
const MEMO_MAX: usize = 8;
/// A memoized stream URL is used only while it stays valid this much longer.
const MEMO_MARGIN_SECS: i64 = 10 * 60;
/// Stream URLs without an expiry are reused only this long.
const MEMO_UNDATED: Duration = Duration::from_secs(10 * 60);
/// Shown once per offline spell, when unavailable tracks are skipped for cached ones.
pub const OFFLINE_SKIP_MESSAGE: &str = "Çevrimdışısın: indirilmemiş şarkılar atlanıyor";

/// Error text for a provider call that panicked (see [`guarded`]).
pub const PROVIDER_PANIC_MESSAGE: &str = "Sağlayıcı beklenmedik bir hata verdi";

/// Runs a provider call in its own task. A panic inside the provider (rustypipe `unwrap`s
/// when offline) would otherwise kill the spawned task silently and the controller would
/// never hear back (track left paused with no duration); here it becomes an error.
async fn guarded<T: Send + 'static>(
    fut: impl Future<Output = ProviderResult<T>> + Send + 'static,
) -> ProviderResult<T> {
    match tokio::spawn(fut).await {
        Ok(r) => r,
        Err(e) if e.is_panic() => Err(ProviderError::new(
            ErrorKind::Internal,
            PROVIDER_PANIC_MESSAGE,
        )),
        Err(_) => Err(ProviderError::new(
            ErrorKind::Other,
            "sağlayıcı isteği iptal edildi",
        )),
    }
}

/// Where the controller sends audio commands; implemented for the real engine handle and by fakes in tests.
pub trait AudioSink: Send + Sync {
    fn send(&self, cmd: PlayerCommand);
}

impl AudioSink for AudioHandle {
    fn send(&self, cmd: PlayerCommand) {
        AudioHandle::send(self, cmd)
    }
}

#[derive(Clone)]
pub struct ControllerHandle {
    tx: UnboundedSender<AppCommand>,
    playback_gen: Arc<AtomicU64>,
    private_epoch: Arc<AtomicU64>,
    offline_since: watch::Receiver<Option<Instant>>,
    play_requests: Arc<AtomicU64>,
}

/// Commands by which somebody chooses or steers what plays now (queue additions are not).
fn steers_playback(cmd: &AppCommand) -> bool {
    match cmd {
        AppCommand::Guarded { cmd, .. } => steers_playback(cmd),
        AppCommand::PlayContext { .. }
        | AppCommand::PlayTrack(_)
        | AppCommand::PlayTrackAt { .. }
        | AppCommand::PlaySharedContext { .. }
        | AppCommand::PlayHandoff { .. }
        | AppCommand::StartRadio(_)
        | AppCommand::Next
        | AppCommand::Prev
        | AppCommand::TogglePlay
        | AppCommand::Play
        | AppCommand::Pause
        | AppCommand::Preview(_) => true,
        _ => false,
    }
}

impl ControllerHandle {
    /// A play choice whose tracks still have to be fetched: takes a ticket now; the result may
    /// be played only while [`Self::play_requests`] still returns it.
    pub fn begin_play_request(&self) -> u64 {
        self.play_requests.fetch_add(1, AtomicOrdering::SeqCst) + 1
    }

    pub fn play_requests(&self) -> u64 {
        self.play_requests.load(AtomicOrdering::SeqCst)
    }

    /// Whether playback recently detected that the network is unavailable.
    pub fn known_offline(&self) -> bool {
        self.offline_since
            .borrow()
            .is_some_and(|t| t.elapsed() < OFFLINE_RECHECK)
    }

    pub fn send(&self, cmd: AppCommand) {
        self.try_send(cmd);
    }

    /// The playback generation: it changes whenever another track becomes the current one.
    /// Remote control uses it to tell "the track the sender saw" from "a newer one".
    pub fn playback_gen(&self) -> u64 {
        self.playback_gen.load(AtomicOrdering::SeqCst)
    }

    /// The private-session period: it moves whenever a private session starts or ends (the
    /// same counter [`HandoffSnapshot::private_epoch`] carries). Lock-free, so a check that
    /// must not wait for the player (a handoff about to leave) can read it anywhere.
    ///
    /// [`HandoffSnapshot::private_epoch`]: crate::HandoffSnapshot::private_epoch
    pub fn private_epoch(&self) -> u64 {
        self.private_epoch.load(AtomicOrdering::SeqCst)
    }

    pub fn try_send(&self, cmd: AppCommand) -> bool {
        if steers_playback(&cmd) {
            self.play_requests.fetch_add(1, AtomicOrdering::SeqCst);
        }
        self.tx.send(cmd).is_ok()
    }

    /// A command the player sends on its own (pause while muted): nobody chose anything, so a
    /// play choice still being fetched stays wanted.
    pub fn try_send_automatic(&self, cmd: AppCommand) -> bool {
        self.tx.send(cmd).is_ok()
    }
}

enum Internal {
    /// A beat measurement ended.
    BeatsDone {
        generation: u64,
        beats: Option<flowy_audio::SongBeats>,
    },
    Resolved {
        epoch: u64,
        /// `private_epoch` when the request started (a private session that ended meanwhile
        /// still keeps the result out of the remembered cache metadata).
        private_epoch: u64,
        track: Track,
        start_ms: u64,
        autoplay: bool,
        result: ProviderResult<Vec<AudioStream>>,
    },
    Preload {
        epoch: u64,
        slot: usize,
        track: Track,
        result: ProviderResult<Vec<AudioStream>>,
    },
    Prefetched {
        generation: u64,
        alt_epoch: u64,
        private_epoch: u64,
        track: Track,
        result: ProviderResult<Vec<AudioStream>>,
    },
    Lyrics {
        epoch: u64,
        key: String,
        lyrics: Option<Lyrics>,
    },
    /// SponsorBlock answer for the track that was current at `epoch` (`track_gen`).
    Segments {
        epoch: u64,
        video_id: String,
        result: Result<Vec<Segment>, String>,
    },
    /// A cache file became complete (chord analysis waits for it).
    CacheComplete { provider: String, track_id: String },
    RetryResolve {
        epoch: u64,
        track: Track,
        at_ms: u64,
        autoplay: bool,
    },
    Radio {
        epoch: u64,
        seed: Track,
        automatic: bool,
        result: ProviderResult<Vec<Track>>,
    },
    /// One smart-shuffle batch: the provider answer for each seed.
    Recommendations {
        epoch: u64,
        answers: Vec<ProviderResult<Vec<Track>>>,
    },
}

pub struct Controller {
    queue_revision: u64,
    queue_edit_undo: Vec<(Queue, Queue)>,
    queue_edit_redo: Vec<(Queue, Queue)>,
    queue_edit_revision: u64,
    /// See [`ControllerHandle::playback_gen`], and the key of the track it was last bumped for.
    playback_gen: Arc<AtomicU64>,
    playback_gen_key: std::cell::RefCell<Option<String>>,
    /// See [`ControllerHandle::private_epoch`]; always equal to `private_epoch`.
    private_epoch_pub: Arc<AtomicU64>,
    /// Applied bulk removals that can still be undone: `(op_id, `Queue::revision` right after
    /// the removal, rows)`. An undo applies only if that revision is still current.
    queue_undos: VecDeque<(u64, u64, Vec<crate::queue::RemovedUpcoming>)>,
    queue: Queue,
    sink: Arc<dyn AudioSink>,
    meta: Arc<dyn MetadataProvider>,
    audio_src: Arc<dyn AudioProvider>,
    lyrics: Arc<dyn LyricsProvider>,
    /// One active fetch/enrichment chain per track; the target epoch follows same-track replays.
    lyrics_inflight: Arc<Mutex<HashMap<String, Arc<AtomicU64>>>>,
    store: Store,
    events: Sender<CoreEvent>,
    internal_tx: UnboundedSender<Internal>,

    state: PlaybackState,
    volume: f32,
    private_session: bool,
    /// Bumped whenever the private session starts or ends: a stream requested under another
    /// value leaves no cache metadata behind.
    private_epoch: u64,
    /// Tracks whose cache file is being filled outside a private session: their metadata is
    /// remembered once the file is complete (never for a file that is not).
    cache_meta: HashMap<(String, String), Track>,
    /// The playing track started from a playlist excluded from the taste profile.
    cur_taste_off: bool,
    liked: bool,
    sleep: SleepState,
    sleep_fade_secs: u32,
    eq: EqSettings,
    /// Set while an equalizer change waits to be saved.
    eq_save_at: Option<tokio::time::Instant>,
    skip_silence: bool,
    /// Speed/pitch, A-B loop, per-device equalizer, saved presets, crossfeed, smart transitions.
    ax: AudioExtras,
    /// The sleep timer stopped playback: nothing may start playing by itself (late stream
    /// results, skips past unplayable tracks, expiry reloads) until the user plays again.
    sleep_stopped: bool,
    /// Seek generation of the last engine position: a newer one marks a jump (sleep fade
    /// re-positioning), whatever its size.
    seek_gen: u64,

    /// Bumped for every new current track (guards lyrics and preloads).
    track_gen: u64,
    /// Bumped for every Load (guards stream resolution).
    load_gen: u64,
    position_ms: u64,
    seek_id: u64,
    pending_seek: Option<(u64, u64)>,
    duration_ms: Option<u64>,
    last_pos: u64,
    listened_ms: u64,
    recorded: bool,
    /// The current play was private at some moment: it never enters the history, also after
    /// private mode is switched off again.
    private_play: bool,
    near_end_seen: bool,
    preload_targets: [Option<String>; 2],
    resolved_ahead: [Option<(String, AudioStream)>; 2],
    /// Preloads sent to the engine's next slot (0) for the current track, by id: what the
    /// engine's echoes (`CrossfadeStarted`, `PreloadDropped`, `PreloadFailed`) refer to.
    preloads: Vec<(u64, Track)>,
    /// The queue row each of them was preloaded for (`Queue::next_entry`), by preload id: a
    /// hand-over advances to that row, not to another copy of the same track.
    preload_entries: HashMap<u64, u64>,
    /// Id of the preload in the engine's next slot (the queue's next track). Only a send or
    /// an engine event with this id changes it (besides a new current track).
    preload_slot: Option<u64>,
    /// Id of the preload the engine is crossfading into: committed, it plays next whatever
    /// the queue says, and nothing replaces it until its `TrackEnded` or `PreloadDropped`.
    incoming: Option<u64>,
    /// The preload the engine reported as having taken over at the end that is being reported
    /// (`TakeOver`, right before its `TrackEnded`): the successor, whatever the slot holds now.
    heard_successor: Option<u64>,
    /// A seek the engine could not apply because the mixer had already moved on to the
    /// successor: `(seek ms, key of the track it was aimed at)`. Re-applied after the take-over
    /// if the track the user sought in is still what is shown.
    deferred_seek: Option<(u64, String)>,
    skips: u32,
    /// Expiry re-resolves used for the current track.
    expiries: usize,
    /// Where the current track stopped because its stream could not be loaded any more: Play
    /// continues there instead of at the start. A seek moves it; `None` once a stream was loaded
    /// or the track changed.
    failed_at_ms: Option<u64>,
    /// Playback since the last expiry reload (resets the counter at 30 s).
    played_since_expiry: u64,
    /// Bumped for every Load, expiry reload and new track (guards in-flight preloads).
    preload_epoch: u64,
    /// Last preload id sent to the engine (never reused).
    preload_seq: u64,
    /// Next generation id of a `Load` (counts down; see `dispatch_load`).
    load_seq: u64,
    /// Bumped when the user starts something new (guards late radio results).
    radio_epoch: u64,
    auto_radio: bool,
    shared_playback: bool,
    hosting: bool,
    /// Preload id the engine was given a trim for.
    next_trimmed: u64,
    /// The current play began at "the start of the song", not at a place someone chose.
    from_start: bool,
    /// The trimmed start that play was given.
    applied_start: u64,
    /// The set crossfade length (beat matching is a mode of it).
    crossfade_ms: u32,
    /// No beat measurement now (`AppCommand::SetBeatQuiet`).
    beat_quiet: bool,
    /// The one running beat measurement; a cancelled one keeps the place until it ends.
    beat_job: Option<BeatJob>,
    beat_generation: u64,
    /// Current and next track the measurements were last looked at for.
    beat_seen: Option<(Option<String>, Option<String>)>,
    /// Tracks whose file could not be measured in this run.
    beat_failed: HashSet<String>,
    /// Preload id the engine holds a beat cue for.
    beat_cued: u64,
    /// Real durations heard for trimmed songs (metadata may be missing or wrong).
    trim_lengths: HashMap<String, u64>,
    /// The trim and whether it applies, as last told to the UI.
    trim_shown: std::cell::Cell<(Option<flowy_store::SongTrim>, bool)>,
    /// A speed or pitch other than normal was sent to the engine: every start says its own.
    engine_tuned: bool,
    /// Preload id the engine was given a speed and pitch for.
    next_tuned: u64,
    /// From `AppCommand::PlayedMeta`: source, title, subtitle, cover.
    pending_meta: Option<(QueueSource, String, String, String)>,
    /// From `AppCommand::PlayRecency`, used up by the next `PlayContext`.
    pending_recency: HashMap<String, f32>,
    blocked_tracks: std::collections::HashSet<String>,
    /// Smart shuffle: fetched, filtered recommendations not yet in the queue (memory only).
    rec_pool: VecDeque<Track>,
    /// Recommendations placed in the queue this session (never placed twice).
    rec_seen: HashSet<String>,
    /// Placed recommendations not yet played, rejected or adopted, oldest first, at most
    /// `REC_PLACED_MAX`. One that leaves the queue unplayed is released from `rec_seen` again.
    rec_placed: VecDeque<String>,
    /// Existence of the playing local playlist, as last read from the store: (queue key,
    /// exists). Dropped when a local playlist is deleted or renamed.
    local_source: RefCell<Option<(String, bool)>>,
    /// Rejections of a private session: never written to disk, forgotten when it ends.
    rec_rejected_private: VecDeque<String>,
    /// Private plays used only to prevent repeats during the current private session.
    rec_private_recent: HashMap<String, i64>,
    /// Bumped when the smart-shuffle context changes (guards late batches).
    rec_epoch: u64,
    rec_inflight: bool,
    /// The last batch brought nothing (offline or empty): plain shuffle, quiet hint.
    rec_failed: bool,
    /// No new batch before this moment after a failed one (no hammering while offline).
    rec_retry_at: Option<Instant>,
    /// Earliest start of the next fetch (a global pause; context changes do not reset it).
    rec_not_before: Option<Instant>,
    /// When the select loop should try the next fetch (it was held back by a pause).
    rec_wake_at: Option<Instant>,
    /// Batches asked so far; rotates the playlist samples.
    rec_round: usize,
    /// Smart shuffle is chosen (survives context changes; implies shuffle).
    smart_pref: bool,
    /// The hint state last announced in `NowPlaying`.
    rec_status: SmartStatus,
    /// True once the engine confirmed our latest Load (its `LoadStarted`). Until then,
    /// playback events still belong to the previous track and are ignored.
    engine_ready: bool,
    /// A paused load (restored queue) is still resolving: no Load has reached the engine yet,
    /// so a Play now would be ignored there. Play is remembered in `pending_play` instead.
    paused_resolve: bool,
    pending_play: bool,
    restored_awaiting_play: bool,
    /// Latest requested play state (Play/Pause/TogglePlay) the engine has not confirmed yet.
    /// While set it decides what the next request means instead of the engine's lagging state.
    /// Cleared when an engine `State` matches it, on track load, Stop, resolve failure and error.
    /// `desired_at` bounds a desire the engine never answers (e.g. paused loads emit no State).
    desired_playing: Option<bool>,
    /// A toggle while a stopped track was still resolving cancelled its autoplay: the load
    /// arrives paused. Reset by the next `enter_current_at`.
    autoplay_cancelled: bool,
    desired_at: Option<Instant>,
    /// Ducking multiplier applied on top of `volume` (1.0 = none).
    duck: f32,
    /// Why the current track cannot play (shown once when it is skipped).
    unplayable_reason: Option<String>,
    /// Generation id of the engine stream that belongs to the current track: the id of the
    /// last `Load` sent for it, or of the preload that took over into it. 0 while the current
    /// track has no stream in the engine yet (still resolving). Every stream-specific engine
    /// event carries an id; one that is not this id (a late answer of an earlier load, a
    /// failure of a successor that is not heard yet) is never applied to the current track.
    cur_load: u64,
    /// Local entries (track keys) that failed to open in this play context: auto-advance and
    /// preloads never pick them again until the user starts something new.
    failed_local: HashSet<String>,
    preload_mode: PreloadMode,
    /// Last non-stopped engine state; decides autoplay after a stream expiry.
    last_active: PlaybackState,
    /// Stream facts of the last load (for the track details panel).
    /// Streams handed to or prepared for the engine this session (newest last, bounded).
    known_streams: Vec<crate::stream_info::StreamInfo>,
    /// Bumped whenever a track's "other recording" changes; results resolved under an older
    /// choice are dropped.
    alt_epoch: u64,
    /// Mirrors the engine's buffering flag.
    buffering: bool,
    /// The current track instance for the listening statistics.
    listen: Option<ListenSession>,
    clock: ListenClock,
    /// Set while previewing (playlist import): the user's queue and position to restore.
    preview: Option<PreviewSnapshot>,
    /// Disk audio cache (played tracks, prefetch, downloads); `None` disables all of it.
    media: Option<Arc<MediaCache>>,
    downloads: Option<DownloadManager>,
    /// Resolved stream URLs by track key (memory only; dropped when close to expiry).
    memo: HashMap<String, (AudioStream, Instant)>,
    last_stream_quality: String,
    /// `track_gen` for which the upcoming tracks were already prefetched.
    prefetched_gen: u64,
    /// The offline skip message was shown (reset by the next successful resolve).
    offline_notified: bool,
    /// Last value sent as `CoreEvent::OfflineChanged`.
    offline_reported: bool,
    /// Set by a resolve that failed for lack of connection, cleared by one that worked.
    offline_since: watch::Sender<Option<Instant>>,
    /// Timeouts and internal errors in a row (two of them count as offline).
    unclear_failures: u32,
    /// When the first of those failures happened, and the tracks that failed (a track that
    /// fails in prefetch and again in preload counts once).
    unclear_since: Option<Instant>,
    unclear_tracks: Vec<String>,
    /// The current track plays from a complete cache file: `(track key, cache key)`. A decoder
    /// error then means the file is bad: it is dropped and the track is fetched again.
    disk_load: Option<(String, CacheKey)>,
    /// The same for the track preloaded from the cache.
    preload_disk: Option<(String, CacheKey)>,
    /// When the "disk full" notice was last shown.
    disk_full_notice: Option<Instant>,
    /// When the current load started and where it is served from (timing log).
    ttfa: Option<(Instant, &'static str)>,
    /// Cancel flag of the running chord analysis.
    chords_cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// Track whose analysis answered `NeedsCache`: started when its cache file completes.
    chords_waiting: Option<Track>,
    /// SponsorBlock: skip non-music sections (setting `integrations.sponsorblock`).
    sponsorblock: bool,
    segment_source: Arc<dyn SegmentSource>,
    /// Segments by video id for this session, oldest first in `segment_order`.
    segment_cache: HashMap<String, Vec<Segment>>,
    segment_order: VecDeque<String>,
    /// Skip state of the current play.
    skipper: SkipTracker,
    /// The recording whose timeline the segments belong to: the chosen alternative's id when one
    /// plays, else the track's own; empty when SponsorBlock cannot apply to it.
    sb_video: String,
    /// Cancel flag of the running waveform computation.
    peaks_cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// Track whose waveform waits for its cache file to complete.
    peaks_waiting: Option<Track>,
    /// The user waits for `peaks_waiting` (`AppCommand::FinishPeaksFile`).
    peaks_urgent: bool,
    /// Streams last sent to the engine through the cache, by track (newest last).
    cached_streams: VecDeque<(String, AudioStream, CacheKey)>,
    /// URL of the running `PlayerCommand::FillCache`.
    fill_sent: Option<String>,
    /// URL whose `FillCache` gave up, and when it may be tried again.
    fill_failed: Option<(String, Instant)>,
}

/// Pause before the network is tried again for a waveform the user still waits for.
const FILL_AGAIN: Duration = Duration::from_secs(30);

/// Entries of `Controller::cached_streams` (the playing track and those preloaded after it).
const CACHED_STREAMS: usize = 4;

/// Disk cache and downloads for [`Controller::new_with_media`].
#[derive(Clone)]
pub struct MediaOptions {
    pub media: Arc<MediaCache>,
    /// The engine's URL rewriter (node failover) for downloads.
    pub rewriter: Arc<dyn UrlRewriter>,
    /// Image cache directory: covers of downloaded tracks are pinned there.
    pub images_dir: Option<PathBuf>,
    /// The image keys the UI requests for a track (default: best thumbnail per size).
    pub cover_urls: Option<CoverUrls>,
}

/// What `AppCommand::EndPreview` restores.
struct PreviewSnapshot {
    queue: Queue,
    position_ms: u64,
    /// The saved queue was restored at startup and not yet played: ending the preview re-arms
    /// the no-autoplay latch.
    restored_awaiting_play: bool,
    /// See `Controller::private_play`, for the play the preview interrupted.
    private_play: bool,
}

struct Wiring {
    core: Controller,
    cmd_rx: UnboundedReceiver<AppCommand>,
    player_rx: UnboundedReceiver<PlayerEvent>,
    internal_rx: UnboundedReceiver<Internal>,
}

impl Controller {
    #[allow(clippy::new_ret_no_self)]
    /// Starts the controller on its own thread (with its own small tokio runtime).
    pub fn new(
        meta: Arc<dyn MetadataProvider>,
        audio_src: Arc<dyn AudioProvider>,
        lyrics: Arc<dyn LyricsProvider>,
        audio: AudioHandle,
        events: Receiver<PlayerEvent>,
        store: Store,
    ) -> (ControllerHandle, Receiver<CoreEvent>) {
        Self::new_with_sink(meta, audio_src, lyrics, Arc::new(audio), events, store)
    }

    /// Like [`Controller::new`] with any audio sink.
    pub fn new_with_sink(
        meta: Arc<dyn MetadataProvider>,
        audio_src: Arc<dyn AudioProvider>,
        lyrics: Arc<dyn LyricsProvider>,
        sink: Arc<dyn AudioSink>,
        events: Receiver<PlayerEvent>,
        store: Store,
    ) -> (ControllerHandle, Receiver<CoreEvent>) {
        Self::new_with_sink_and_clock(
            meta,
            audio_src,
            lyrics,
            sink,
            events,
            store,
            monotonic_clock(),
        )
    }

    /// Like [`Controller::new_with_sink`] with an injected monotonic clock (milliseconds)
    /// for listened-time tracking; used by tests.
    pub fn new_with_sink_and_clock(
        meta: Arc<dyn MetadataProvider>,
        audio_src: Arc<dyn AudioProvider>,
        lyrics: Arc<dyn LyricsProvider>,
        sink: Arc<dyn AudioSink>,
        events: Receiver<PlayerEvent>,
        store: Store,
        clock: ListenClock,
    ) -> (ControllerHandle, Receiver<CoreEvent>) {
        Self::start_thread(
            meta, audio_src, lyrics, sink, events, store, clock, None, None,
        )
    }

    /// Like [`Controller::new_with_sink`] with another SponsorBlock source; used by tests.
    #[doc(hidden)]
    pub fn new_with_sink_and_segments(
        meta: Arc<dyn MetadataProvider>,
        audio_src: Arc<dyn AudioProvider>,
        lyrics: Arc<dyn LyricsProvider>,
        sink: Arc<dyn AudioSink>,
        events: Receiver<PlayerEvent>,
        store: Store,
        segments: Arc<dyn SegmentSource>,
    ) -> (ControllerHandle, Receiver<CoreEvent>) {
        Self::start_thread(
            meta,
            audio_src,
            lyrics,
            sink,
            events,
            store,
            monotonic_clock(),
            None,
            Some(segments),
        )
    }

    /// Like [`Controller::new_with_sink`] with the disk cache, prefetch and downloads.
    pub fn new_with_media(
        meta: Arc<dyn MetadataProvider>,
        audio_src: Arc<dyn AudioProvider>,
        lyrics: Arc<dyn LyricsProvider>,
        sink: Arc<dyn AudioSink>,
        events: Receiver<PlayerEvent>,
        store: Store,
        media: MediaOptions,
    ) -> (ControllerHandle, Receiver<CoreEvent>) {
        Self::start_thread(
            meta,
            audio_src,
            lyrics,
            sink,
            events,
            store,
            monotonic_clock(),
            Some(media),
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn start_thread(
        meta: Arc<dyn MetadataProvider>,
        audio_src: Arc<dyn AudioProvider>,
        lyrics: Arc<dyn LyricsProvider>,
        sink: Arc<dyn AudioSink>,
        events: Receiver<PlayerEvent>,
        store: Store,
        clock: ListenClock,
        media: Option<MediaOptions>,
        segments: Option<Arc<dyn SegmentSource>>,
    ) -> (ControllerHandle, Receiver<CoreEvent>) {
        let (w, handle, rx) = Self::wire(
            meta, audio_src, lyrics, sink, events, store, clock, media, segments,
        );
        std::thread::Builder::new()
            .name("flowy-core".into())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("tokio runtime");
                rt.block_on(w.run());
            })
            .expect("spawn core thread");
        (handle, rx)
    }

    /// Starts the controller as a task on the current tokio runtime.
    pub fn spawn(
        meta: Arc<dyn MetadataProvider>,
        audio_src: Arc<dyn AudioProvider>,
        lyrics: Arc<dyn LyricsProvider>,
        sink: Arc<dyn AudioSink>,
        events: Receiver<PlayerEvent>,
        store: Store,
    ) -> (ControllerHandle, Receiver<CoreEvent>) {
        let (w, handle, rx) = Self::wire(
            meta,
            audio_src,
            lyrics,
            sink,
            events,
            store,
            monotonic_clock(),
            None,
            None,
        );
        tokio::spawn(w.run());
        (handle, rx)
    }

    #[allow(clippy::too_many_arguments)]
    fn wire(
        meta: Arc<dyn MetadataProvider>,
        audio_src: Arc<dyn AudioProvider>,
        lyrics: Arc<dyn LyricsProvider>,
        sink: Arc<dyn AudioSink>,
        events: Receiver<PlayerEvent>,
        store: Store,
        clock: ListenClock,
        media: Option<MediaOptions>,
        segments: Option<Arc<dyn SegmentSource>>,
    ) -> (Wiring, ControllerHandle, Receiver<CoreEvent>) {
        // Every stream (playback, prefetch, preload, downloads) honours the user's "other
        // recording" choice.
        let audio_src: Arc<dyn AudioProvider> = Arc::new(crate::alternatives::OverrideAudio::new(
            audio_src,
            store.clone(),
        ));
        // Local tracks never reach the online provider: they resolve to a file of the local
        // library (and the engine opens that file through the same library).
        let local_files: Arc<dyn flowy_audio::local::LocalFiles> =
            Arc::new(crate::local::LibraryFiles::new(store.clone()));
        flowy_audio::local::install(local_files.clone());
        let audio_src: Arc<dyn AudioProvider> =
            Arc::new(crate::local::LocalFirstAudio::new(audio_src, local_files));
        let (cmd_tx, cmd_rx) = unbounded_channel();
        let playback_gen = Arc::new(AtomicU64::new(0));
        let private_epoch = Arc::new(AtomicU64::new(0));
        let (player_tx, player_rx) = unbounded_channel();
        let (internal_tx, internal_rx) = unbounded_channel();
        let (ev_tx, ev_rx) = crossbeam_channel::unbounded();
        // Bridge the blocking engine channel into the async loop.
        std::thread::Builder::new()
            .name("flowy-core-events".into())
            .spawn(move || {
                while let Ok(ev) = events.recv() {
                    if player_tx.send(ev).is_err() {
                        break;
                    }
                }
            })
            .expect("spawn event bridge");
        let downloads = media.as_ref().map(|m| {
            let d = DownloadManager::start(
                store.clone(),
                m.media.clone(),
                audio_src.clone(),
                m.rewriter.clone(),
                m.images_dir.clone(),
                ev_tx.clone(),
            );
            if let Some(f) = &m.cover_urls {
                d.set_cover_urls(f.clone());
            }
            d
        });
        let (offline_since, offline_status) = watch::channel(None);
        if let Some(m) = &media {
            let tx = internal_tx.clone();
            m.media
                .set_complete_hook(Box::new(move |provider, track_id| {
                    let _ = tx.send(Internal::CacheComplete {
                        provider: provider.to_string(),
                        track_id: track_id.to_string(),
                    });
                }));
        }
        let blocked_tracks = match store.blocked_tracks() {
            Ok(tracks) => tracks.iter().map(track_key).collect(),
            Err(_) => {
                let _ = ev_tx.send(CoreEvent::Toast(
                    "Çalma engelleri listesi yüklenemedi".into(),
                ));
                HashSet::new()
            }
        };
        let auto_radio = store.get(AUTO_RADIO_KEY).unwrap_or(false);
        let sponsorblock = store.get(SPONSORBLOCK_KEY).unwrap_or(false);
        let last_stream_quality = crate::network::stream_quality(&store);
        let core = Controller {
            queue_revision: 0,
            queue_edit_undo: Vec::new(),
            queue_edit_redo: Vec::new(),
            queue_edit_revision: 0,
            playback_gen: playback_gen.clone(),
            playback_gen_key: std::cell::RefCell::new(None),
            private_epoch_pub: private_epoch.clone(),
            queue_undos: VecDeque::new(),
            queue: Queue::new(),
            sink,
            meta,
            audio_src,
            lyrics,
            lyrics_inflight: Arc::new(Mutex::new(HashMap::new())),
            store,
            events: ev_tx,
            internal_tx,
            state: PlaybackState::Stopped,
            volume: 1.0,
            private_session: false,
            private_epoch: 0,
            cache_meta: HashMap::new(),
            cur_taste_off: false,
            liked: false,
            sleep: SleepState::Off,
            sleep_fade_secs: SLEEP_FADE_DEFAULT_SECS,
            eq: EqSettings::default(),
            eq_save_at: None,
            skip_silence: false,
            ax: AudioExtras::default(),
            sleep_stopped: false,
            seek_gen: 0,
            track_gen: 0,
            load_gen: 0,
            position_ms: 0,
            seek_id: 0,
            pending_seek: None,
            duration_ms: None,
            last_pos: 0,
            listened_ms: 0,
            recorded: false,
            private_play: false,
            near_end_seen: false,
            preload_targets: Default::default(),
            resolved_ahead: Default::default(),
            preloads: Vec::new(),
            preload_entries: HashMap::new(),
            preload_slot: None,
            incoming: None,
            heard_successor: None,
            deferred_seek: None,
            skips: 0,
            expiries: 0,
            failed_at_ms: None,
            played_since_expiry: 0,
            preload_epoch: 0,
            preload_seq: 0,
            load_seq: u64::MAX,
            radio_epoch: 0,
            auto_radio,
            shared_playback: false,
            hosting: false,
            next_trimmed: 0,
            from_start: false,
            applied_start: 0,
            trim_lengths: HashMap::new(),
            crossfade_ms: 0,
            // Until the app has said how things stand.
            beat_quiet: true,
            beat_job: None,
            beat_generation: 0,
            beat_seen: None,
            beat_failed: HashSet::new(),
            beat_cued: 0,
            trim_shown: std::cell::Cell::new((None, true)),
            engine_tuned: false,
            next_tuned: 0,
            pending_recency: HashMap::new(),
            pending_meta: None,
            blocked_tracks,
            rec_pool: VecDeque::new(),
            rec_seen: HashSet::new(),
            rec_placed: VecDeque::new(),
            local_source: RefCell::new(None),
            rec_rejected_private: VecDeque::new(),
            rec_private_recent: HashMap::new(),
            rec_epoch: 0,
            rec_inflight: false,
            rec_failed: false,
            rec_retry_at: None,
            rec_not_before: None,
            rec_wake_at: None,
            rec_round: 0,
            smart_pref: false,
            rec_status: SmartStatus::Idle,
            engine_ready: false,
            paused_resolve: false,
            pending_play: false,
            restored_awaiting_play: false,
            desired_playing: None,
            autoplay_cancelled: false,
            desired_at: None,
            duck: 1.0,
            unplayable_reason: None,
            cur_load: 0,
            failed_local: HashSet::new(),
            preload_mode: PreloadMode::default(),
            last_active: PlaybackState::Playing,
            known_streams: Vec::new(),
            alt_epoch: 0,
            buffering: false,
            listen: None,
            clock,
            preview: None,
            media: media.map(|m| m.media),
            downloads,
            memo: HashMap::new(),
            last_stream_quality,
            prefetched_gen: 0,
            offline_notified: false,
            offline_reported: false,
            offline_since,
            unclear_failures: 0,
            unclear_since: None,
            unclear_tracks: Vec::new(),
            disk_load: None,
            preload_disk: None,
            disk_full_notice: None,
            ttfa: None,
            chords_cancel: None,
            chords_waiting: None,
            sponsorblock,
            segment_source: segments.unwrap_or_else(|| Arc::new(SponsorBlock::new())),
            segment_cache: HashMap::new(),
            segment_order: VecDeque::new(),
            skipper: SkipTracker::new(),
            sb_video: String::new(),
            peaks_cancel: None,
            peaks_waiting: None,
            peaks_urgent: false,
            cached_streams: VecDeque::new(),
            fill_sent: None,
            fill_failed: None,
        };
        let mut core = core;
        core.ax.output_device = core.store.get(flowy_store::keys::AUDIO_OUTPUT_DEVICE);
        core.restore_audio_settings();
        if core.headphone_params().is_some() {
            core.send_headphone_eq();
        }
        core.restore_shuffle_mode();
        (
            Wiring {
                core,
                cmd_rx,
                player_rx,
                internal_rx,
            },
            ControllerHandle {
                tx: cmd_tx,
                playback_gen,
                private_epoch,
                offline_since: offline_status,
                play_requests: Arc::default(),
            },
            ev_rx,
        )
    }
}

impl Wiring {
    async fn run(self) {
        let Wiring {
            mut core,
            mut cmd_rx,
            mut player_rx,
            mut internal_rx,
        } = self;
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let minutes = core.sleep.is_minutes();
            let wake = core.sleep.wake(core.sleep_fade());
            let save_at = core.eq_save_at;
            // Offline mode lapses [`OFFLINE_RECHECK`] after the last network failure: tell
            // the UI then, not only at the next resolve.
            let offline_end = core
                .offline_reported
                .then(|| *core.offline_since.borrow())
                .flatten()
                .map(|t| tokio::time::Instant::from_std(t + OFFLINE_RECHECK));
            let rec_retry = core
                .rec_retry_at
                .max(core.rec_wake_at)
                .map(tokio::time::Instant::from_std);
            tokio::select! {
                cmd = cmd_rx.recv() => match cmd {
                    Some(AppCommand::Shutdown) | None => break,
                    Some(c) => core.on_command(c),
                },
                Some(ev) = player_rx.recv() => core.on_player(ev),
                Some(i) = internal_rx.recv() => core.on_internal(i),
                _ = async {
                    match wake {
                        Some(d) => tokio::time::sleep_until(d).await,
                        None => std::future::pending::<()>().await,
                    }
                }, if wake.is_some() => core.on_sleep_wake(),
                _ = async {
                    match save_at {
                        Some(d) => tokio::time::sleep_until(d).await,
                        None => std::future::pending::<()>().await,
                    }
                }, if save_at.is_some() => core.save_eq(),
                // Re-sent every second (also while paused, when it stands still) so the UI's
                // local countdown stays in step with played time.
                _ = async {
                    match offline_end {
                        Some(d) => tokio::time::sleep_until(d).await,
                        None => std::future::pending::<()>().await,
                    }
                }, if offline_end.is_some() => {
                    core.sync_offline();
                    // The connection may be back: a smart-shuffle batch that was waiting can go.
                    if !core.known_offline() {
                        core.smart_refill();
                    }
                }
                // The pause after an empty smart-shuffle batch is over: ask again, even while
                // the current track is long or paused.
                _ = async {
                    match rec_retry {
                        Some(d) => tokio::time::sleep_until(d).await,
                        None => std::future::pending::<()>().await,
                    }
                }, if rec_retry.is_some() => {
                    core.rec_wake_at = None;
                    if core.rec_retry_at.is_some_and(|t| Instant::now() >= t) {
                        core.rec_retry_at = None;
                    }
                    core.smart_refill();
                }
                _ = tick.tick(), if minutes => {
                    let rem = core.sleep.remaining_ms();
                    core.emit_sleep(rem);
                }
            }
            core.sync_listen();
            core.sync_sleep();
            core.sync_fill();
            core.sync_beats();
        }
        core.cancel_beat_job();
        core.peaks_urgent = false;
        core.sync_fill();
        // Quit (Shutdown or every handle dropped): save pending settings, flush the listen.
        core.save_eq();
        core.finish_listen(EndedReason::Stopped);
        if let Some(d) = &core.downloads {
            d.shutdown();
        }
    }
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// The engine decodes AAC only; resolve results come sorted AAC-first.
fn pick_stream(streams: Vec<AudioStream>, store: &Store) -> Option<AudioStream> {
    // AAC for online tracks; a local file or a LAN stream is accepted in any format (the engine
    // probes it).
    let mut supported = streams.into_iter().filter(|s| {
        s.codec == AudioCodec::Aac
            || flowy_audio::local::track_id_of(&s.url).is_some()
            || s.headers
                .iter()
                .any(|(k, _)| k == flowy_store::LAN_STREAM_HEADER)
    });
    match crate::network::stream_quality(store).as_str() {
        "best" => supported.max_by_key(|s| s.bitrate),
        "saver" => supported.min_by_key(|s| s.bitrate),
        _ => supported.next(),
    }
}

impl Controller {
    /// Chords of `track` from the store, else from its complete cached file in the background.
    fn analyze_chords(&mut self, track: Option<Track>) {
        if let Some(c) = self.chords_cancel.take() {
            c.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.chords_waiting = None;
        let Some(track) = track else { return };
        let key = track_key(&track);
        let state = |state| CoreEvent::Chords {
            key: key.clone(),
            state,
        };
        if let Some(a) = crate::chords::stored(&self.store, &track.provider, &track.id) {
            self.emit(state(crate::state::ChordsState::Ready(Arc::new(a))));
            return;
        }
        let path = self
            .media
            .as_ref()
            .and_then(|m| m.lookup(&track).map(|hit| m.complete_file(&hit.key)));
        let Some(path) = path else {
            self.chords_waiting = Some(track.clone());
            self.emit(state(crate::state::ChordsState::NeedsCache));
            return;
        };
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.chords_cancel = Some(cancel.clone());
        crate::chords::spawn(crate::chords::Job {
            key: key.clone(),
            provider: track.provider.clone(),
            track_id: track.id.clone(),
            path,
            store: self.store.clone(),
            events: self.events.clone(),
            cancel,
        });
    }

    /// Waveform peaks for the player bar: from the store, else computed in the background from
    /// the complete cache file (never downloaded for this, never on the UI thread).
    fn compute_peaks(&mut self, track: Option<Track>) {
        if let Some(c) = self.peaks_cancel.take() {
            c.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.peaks_waiting = None;
        self.peaks_urgent = false;
        let Some(track) = track else { return };
        let key = track_key(&track);
        if let Some(p) = crate::peaks::stored(&self.store, &track.provider, &track.id) {
            self.emit(CoreEvent::Peaks {
                key,
                peaks: Arc::new(p),
            });
            return;
        }
        let path = self
            .media
            .as_ref()
            .and_then(|m| m.lookup(&track).map(|hit| m.complete_file(&hit.key)));
        let Some(path) = path else {
            self.peaks_waiting = Some(track);
            return;
        };
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.peaks_cancel = Some(cancel.clone());
        crate::peaks::spawn(crate::peaks::Job {
            key,
            provider: track.provider.clone(),
            track_id: track.id.clone(),
            path,
            store: self.store.clone(),
            events: self.events.clone(),
            cancel,
        });
    }

    fn cancel_beat_job(&self) {
        if let Some(job) = &self.beat_job {
            job.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Keeps the beat grids of the playing and the next song measured, one file at a time,
    /// while beat matching is on with a crossfade and nothing asks for quiet. Runs after
    /// every event; the store is only asked when one of the two songs changes.
    fn sync_beats(&mut self) {
        if !self.ax.beat_match || self.crossfade_ms == 0 || self.beat_quiet || self.shared_tune() {
            self.cancel_beat_job();
            self.beat_seen = None;
            return;
        }
        let next = self.queue.peek_next();
        let seen = (
            self.queue.current().map(track_key),
            next.as_ref().map(track_key),
        );
        if self.beat_seen.as_ref() == Some(&seen) {
            return;
        }
        if let Some(job) = &self.beat_job
            && seen.0.as_ref() != Some(&job.key)
            && seen.1.as_ref() != Some(&job.key)
        {
            self.cancel_beat_job();
        }
        if self.beat_job.is_none() {
            for track in self.queue.current().cloned().into_iter().chain(next) {
                if self.start_beat_job(&track) {
                    break;
                }
            }
        }
        self.beat_seen = Some(seen);
    }

    /// Measures `track` from its complete cached file, unless that is done or impossible.
    fn start_beat_job(&mut self, track: &Track) -> bool {
        let key = track_key(track);
        if self.beat_failed.contains(&key)
            || crate::beats::stored(&self.store, &track.provider, &track.id).is_some()
        {
            return false;
        }
        let Some(path) = self
            .media
            .as_ref()
            .and_then(|m| m.lookup(track).map(|hit| m.complete_file(&hit.key)))
        else {
            return false;
        };
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.beat_generation += 1;
        let generation = self.beat_generation;
        let tx = self.internal_tx.clone();
        let file = crate::beats::file_id(&path);
        let started = crate::beats::spawn(crate::beats::Job {
            path: path.clone(),
            cancel: cancel.clone(),
            done: Box::new(move |beats| {
                let _ = tx.send(Internal::BeatsDone { generation, beats });
            }),
        });
        if started {
            self.beat_job = Some(BeatJob {
                generation,
                key,
                track: track.clone(),
                path,
                file,
                cancel,
            });
        }
        started
    }

    fn on_beats_done(&mut self, generation: u64, beats: Option<flowy_audio::SongBeats>) {
        let Some(job) = self.beat_job.take_if(|j| j.generation == generation) else {
            return;
        };
        // The other song's turn, or the one waiting for this job to end.
        self.beat_seen = None;
        if job.cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        let Some(beats) = beats else {
            // A file that cannot be read is not tried again.
            if self.beat_failed.len() >= MAX_BEAT_FAILED {
                self.beat_failed.clear();
            }
            self.beat_failed.insert(job.key);
            return;
        };
        // Stored only if the song still plays from the very file that was read.
        let now = self
            .media
            .as_ref()
            .and_then(|m| m.lookup(&job.track).map(|hit| m.complete_file(&hit.key)));
        if now.as_ref() == Some(&job.path) && crate::beats::file_id(&job.path) == job.file {
            crate::beats::save(&self.store, &job.track.provider, &job.track.id, beats);
            self.refresh_beat_cue();
        }
    }

    fn forget_beats(&mut self, track: &Track) {
        self.store.beats_forget(&track.provider, &track.id);
        let key = track_key(track);
        // What is being read is the old recording.
        if self.beat_job.as_ref().is_some_and(|j| j.key == key) {
            self.cancel_beat_job();
        }
        self.beat_failed.remove(&key);
        self.beat_seen = None;
    }

    /// The preload of the same album was decided without a hint while both transition modes
    /// were off: say it now.
    fn send_album_hint(&mut self) {
        if self.ax.beat_match
            && let Some(id) = self.engine_next()
            && let Some(track) = self.preload_track(id)
            && let Some(current) = self.queue.current()
            && same_album(current, track)
        {
            self.sink.send(PlayerCommand::PreloadHint {
                id,
                same_album: true,
            });
        }
    }

    /// The grids a beat-matched hand-over from the current song into `next` would use; `None`
    /// keeps the normal transition.
    fn beat_cue(&self, next: &Track) -> Option<(flowy_audio::BeatGrid, flowy_audio::BeatGrid)> {
        /// The pulse is checked at the ends of the file: a trim further in than this is not.
        const SLACK_MS: u64 = 5_000;
        if !self.ax.beat_match || self.shared_tune() {
            return None;
        }
        let current = self.queue.current()?;
        if same_album(current, next) {
            return None;
        }
        if let Some(end) = self.current_trim().and_then(|t| t.end_ms)
            && self.duration_ms.is_none_or(|d| end + SLACK_MS < d)
        {
            return None;
        }
        if self
            .song_trim_for(next)
            .is_some_and(|t| t.start_ms > SLACK_MS)
        {
            return None;
        }
        let out = crate::beats::stored(&self.store, &current.provider, &current.id)?.tail?;
        let inc = crate::beats::stored(&self.store, &next.provider, &next.id)?.head?;
        Some((out, inc))
    }

    fn send_beat_cue(&mut self, id: u64, next: &Track) {
        let cue = self.beat_cue(next);
        if cue.is_some() || self.beat_cued == id {
            self.beat_cued = if cue.is_some() { id } else { 0 };
            self.sink.send(PlayerCommand::SetBeatCue { id, cue });
        }
    }

    fn refresh_beat_cue(&mut self) {
        if let Some(id) = self.engine_next()
            && let Some(track) = self.preload_track(id).cloned()
        {
            self.send_beat_cue(id, &track);
        }
    }

    /// Remembers what the engine reads through the cache, so `sync_fill` continues the very
    /// same file.
    fn note_cached_stream(&mut self, track: &Track, stream: &AudioStream, key: Option<&CacheKey>) {
        let id = track_key(track);
        self.cached_streams.retain(|(k, ..)| *k != id);
        // Played without the cache, or from a complete file (which is loaded without an
        // address): there is nothing to fetch.
        let Some(key) = key.filter(|_| !stream.url.is_empty()) else {
            return;
        };
        if self.cached_streams.len() >= CACHED_STREAMS {
            self.cached_streams.pop_front();
        }
        self.cached_streams
            .push_back((id, stream.clone(), key.clone()));
    }

    /// Starts or ends fetching the rest of the playing track's file for a waveform the user
    /// waits for. Runs after every event, so a track change, going offline or the finished file
    /// ends it, and coming back resumes it.
    fn sync_fill(&mut self) {
        if !self.peaks_urgent && self.fill_sent.is_none() && self.fill_failed.is_none() {
            return;
        }
        let wanted = self
            .peaks_waiting
            .as_ref()
            .filter(|t| self.peaks_urgent && !is_local(t) && !self.known_offline())
            .map(track_key)
            .filter(|k| self.queue.current().map(track_key).as_ref() == Some(k))
            .and_then(|k| self.cached_streams.iter().find(|(id, ..)| *id == k))
            .filter(|(_, s, _)| s.expires_at.is_none_or(|t| t > now_unix()))
            .map(|(_, s, key)| (s.clone(), key.clone()));
        match wanted {
            Some((stream, key)) => {
                let failed = self
                    .fill_failed
                    .as_ref()
                    .is_some_and(|(url, again)| *url == stream.url && Instant::now() < *again);
                if self.fill_sent.as_ref() != Some(&stream.url)
                    && !failed
                    && self.media.as_ref().is_some_and(|m| m.enabled())
                {
                    self.fill_failed = None;
                    self.fill_sent = Some(stream.url.clone());
                    self.sink.send(PlayerCommand::FillCache { stream, key });
                }
            }
            None => {
                self.fill_failed = None;
                if self.fill_sent.take().is_some() {
                    self.sink.send(PlayerCommand::StopFillCache);
                }
            }
        }
    }

    fn emit(&self, ev: CoreEvent) {
        let _ = self.events.send(ev);
    }

    fn toast(&self, msg: &str) {
        if std::env::var_os("FLOWY_TIMING").is_some() {
            eprintln!("[ölçüm] bildirim: {msg}");
        }
        self.emit(CoreEvent::Toast(msg.to_string()));
    }

    /// The queue's source, unless it is a local playlist that was deleted meanwhile: the player
    /// bar then offers "Beğenilenlere ekle", which is where the accept goes.
    fn live_source(&self) -> Option<QueueSource> {
        let source = self.queue.source()?;
        if let QueueSource::Playlist(key) = source
            && local_playlist_id(key).is_some()
            && !self.local_playlist_exists(key)
        {
            return None;
        }
        Some(source.clone())
    }

    /// Whether the local playlist of this queue key still exists. The answer is cached until
    /// a `LocalPlaylistChanged` command, so the store is read once, not on every emit.
    fn local_playlist_exists(&self, key: &str) -> bool {
        let Some(id) = local_playlist_id(key) else {
            return true;
        };
        let mut cache = self.local_source.borrow_mut();
        if let Some((cached, exists)) = cache.as_ref()
            && cached == key
        {
            return *exists;
        }
        match self.store.playlists() {
            Ok(lists) => {
                let exists = lists.iter().any(|list| list.id == id);
                *cache = Some((key.to_string(), exists));
                exists
            }
            // Unreadable store: keep the source rather than drop it, and ask again next time.
            Err(_) => true,
        }
    }

    /// Brings `playback_gen` up to date with the current track (a new track = a new
    /// generation) and returns it.
    fn sync_playback_gen(&self) -> u64 {
        let key = self.queue.current().map(track_key);
        let mut last = self.playback_gen_key.borrow_mut();
        if *last != key {
            *last = key;
            self.playback_gen.fetch_add(1, AtomicOrdering::SeqCst);
        }
        self.playback_gen.load(AtomicOrdering::SeqCst)
    }

    fn emit_now_playing(&self) {
        self.sync_playback_gen();
        self.emit(CoreEvent::NowPlaying(NowPlaying {
            track: self.queue.current().cloned(),
            state: self.state,
            repeat: self.queue.repeat(),
            shuffle: self.queue.shuffle(),
            volume: self.volume,
            liked: self.liked,
            private_session: self.private_session,
            source: self.live_source(),
            recommended: self.queue.current_recommended(),
            smart: self.queue.smart_active(),
            smart_status: self.rec_status,
        }));
    }

    fn emit_queue(&mut self) {
        self.queue_revision = self.queue_revision.wrapping_add(1);
        self.emit(CoreEvent::QueueChanged {
            tracks: self.queue.upcoming(),
            manual: self.queue.manual_len(),
            revision: self.queue_revision,
            recommended: self.queue.upcoming_recommended(),
            shared_context: self.queue.shared_context(),
        });
    }

    // ---- commands -------------------------------------------------------------------------

    /// Replaces the queue context and starts the start track. Does not touch the sleep-timer
    /// latch: only a user command (see `on_command`) clears it.
    fn playable_context(&self, tracks: Vec<Track>, start: usize) -> Option<(Vec<Track>, usize)> {
        if start >= tracks.len() {
            return None;
        }
        let adjusted = tracks[..start]
            .iter()
            .filter(|t| !self.is_blocked(t))
            .count();
        let playable: Vec<_> = tracks.into_iter().filter(|t| !self.is_blocked(t)).collect();
        (adjusted < playable.len()).then_some((playable, adjusted))
    }

    fn is_blocked(&self, track: &Track) -> bool {
        !self.blocked_tracks.is_empty() && self.blocked_tracks.contains(&track_key(track))
    }

    fn play_context(&mut self, tracks: Vec<Track>, start: usize, source: QueueSource) {
        let recency = std::mem::take(&mut self.pending_recency);
        let meta = self.pending_meta.take();
        if start >= tracks.len() {
            return;
        }
        // Tracks of artists the user blocked ("Bu sanatçıyı çalma") are skipped everywhere,
        // the start track included: a blocked start moves on to the next allowed track. An
        // explicit single-track pick is `PlayTrack`, not this.
        let hidden = self.hidden_set();
        let artist_blocked = artist_hidden(&tracks[start], &hidden);
        let song_blocked = self.is_blocked(&tracks[start]);
        let (tracks, start) = Self::without_hidden_artists(tracks, start, &hidden);
        if tracks.is_empty() {
            self.toast("Çalınacak şarkı yok: sanatçılar engelli");
            return;
        }
        let Some((tracks, start)) = self.playable_context(tracks, start) else {
            self.toast("Sırada çalınabilir şarkı yok");
            return;
        };
        // Only describe the user's original selection. A radio result has no clicked row.
        if !matches!(source, QueueSource::Radio) {
            if artist_blocked {
                self.toast("Bu sanatçı engelli, sıradakine geçildi");
            } else if song_blocked {
                self.toast("Bu şarkı çalma engeli listesinde; sıradakine geçildi");
            }
        }
        // The user chose something new: a running preview is not restored.
        self.restored_awaiting_play = false;
        self.preview = None;
        self.finish_listen(EndedReason::Skipped);
        self.radio_epoch += 1;
        // A new play context starts with a clean slate: a file that was missing before may be
        // back, and the new list must not inherit the old list's failures.
        self.failed_local.clear();
        self.note_source_played(&source, meta);
        self.set_context_shuffled(tracks, start, source, recency);
        self.skips = 0;
        self.enter_current(true);
    }

    /// A context was accepted: its album, artist or list is the latest played one, whoever
    /// started it (the app, the car, the agent). Nothing is kept in a private session.
    fn note_source_played(
        &mut self,
        source: &QueueSource,
        meta: Option<(QueueSource, String, String, String)>,
    ) {
        let Some((kind, key)) = source.played_key() else {
            return;
        };
        if self.private_session {
            return;
        }
        let (title, subtitle, art) = match meta {
            Some((of, title, subtitle, art)) if of == *source => (title, subtitle, art),
            _ => Default::default(),
        };
        if let Err(e) = self
            .store
            .touch_played_source(kind, &key, &title, &subtitle, &art)
        {
            eprintln!("[uyarı] flowy-core: çalınan kaynak yazılamadı: {e:#}");
            return;
        }
        self.emit(CoreEvent::SourcePlayed(source.clone()));
    }

    /// Replaces the queue context. A saved shuffle mode is on from launch without a
    /// `SetShuffle`, so the recently played keys are refreshed here before the order is built.
    fn set_context_shuffled(
        &mut self,
        tracks: Vec<Track>,
        start: usize,
        source: QueueSource,
        recency: HashMap<String, f32>,
    ) {
        if self.queue.shuffle() {
            let recent = self.recent_keys();
            self.queue.set_recent(&recent);
        }
        self.queue
            .set_context_with_recency(tracks, start, source, recency);
        self.smart_context_changed();
    }

    fn on_command(&mut self, cmd: AppCommand) {
        // A guarded command is judged here, on the player thread, right before it is applied;
        // the rest of the bookkeeping below then sees the inner command like any other.
        if let AppCommand::Guarded { cmd, guard } = cmd {
            let current = self.sync_playback_gen();
            if (guard.0)(current) {
                self.on_command(*cmd);
            }
            return;
        }
        if self.shared_tune() && cmd.is_tune_control() {
            self.toast("Birlikte dinlerken hız ve ton değiştirilemez");
            self.emit_audio_settings();
            return;
        }
        if self.shared_playback
            && matches!(
                cmd,
                AppCommand::PlayContext { .. }
                    | AppCommand::PlayTrack(_)
                    | AppCommand::StartRadio(_)
                    | AppCommand::Preview(_)
                    | AppCommand::RestoreQueue { .. }
                    | AppCommand::PlayHandoff { .. }
                    | AppCommand::EndSharedPlayback
            )
        {
            self.shared_playback = false;
            self.refresh_session_tune();
        }
        if matches!(
            cmd,
            AppCommand::PlayContext { .. }
                | AppCommand::PlayTrack(_)
                | AppCommand::PlayTrackAt { .. }
                | AppCommand::PlaySharedContext { .. }
                | AppCommand::PlayHandoff { .. }
                | AppCommand::Next
                | AppCommand::Prev
                | AppCommand::TogglePlay
                | AppCommand::Play
                | AppCommand::StartRadio(_)
                | AppCommand::Preview(_)
        ) {
            // The user plays again: the sleep-timer stop no longer applies.
            self.sleep_stopped = false;
        }
        match cmd {
            // Already unwrapped at the top of `on_command`.
            AppCommand::Guarded { cmd, .. } => self.on_command(*cmd),
            AppCommand::PlayContext {
                tracks,
                start,
                source,
            } => self.play_context(tracks, start, source),
            AppCommand::PlayRecency(recency) => self.pending_recency = recency,
            AppCommand::PlayedMeta {
                source,
                title,
                subtitle,
                art_url,
            } => self.pending_meta = Some((source, title, subtitle, art_url)),
            AppCommand::PlayTrack(t)
            | AppCommand::AddNext(t)
            | AppCommand::AddLast(t)
            | AppCommand::Preview(t)
                if self.is_blocked(&t) =>
            {
                self.toast("Bu şarkı çalma engeli listesinde")
            }
            AppCommand::PlayTrack(t) => self.play_single(t, 0, true),
            AppCommand::PlayTrackAt { track, ms, playing } => {
                self.prepare_play_context();
                self.shared_playback = true;
                self.queue
                    .set_shared_context(vec![track], 0, QueueSource::Single, None);
                self.queue.set_smart(false);
                self.smart_reset();
                self.enter_current_at(true, playing, ms);
            }
            AppCommand::PlaySharedContext {
                tracks,
                start,
                source,
                seed,
                ms,
                playing,
            } => {
                if start < tracks.len() {
                    self.prepare_play_context();
                    self.shared_playback = true;
                    self.queue.set_shared_context(tracks, start, source, seed);
                    // Another listener's choice: counts for no source here.
                    self.queue.restore_from_source(&[]);
                    self.queue.set_smart(false);
                    self.smart_reset();
                    self.enter_current_at(true, playing, ms);
                }
            }
            AppCommand::PlayHandoff {
                tracks,
                start,
                ms,
                playing,
                repeat,
                accepted,
            } => {
                let ok = self.play_handoff(tracks, start, ms, playing, repeat, accepted.as_ref());
                if let Some(ack) = accepted {
                    (ack.done)(ok);
                }
            }
            AppCommand::SnapshotHandoff(reply) => {
                // A preview shows another queue than the one it plays: nothing is handed over.
                let snap = if self.private_session || self.private_play || self.preview.is_some() {
                    None
                } else {
                    self.snapshot_queue()
                        .map(|queue| crate::state::HandoffSnapshot {
                            queue,
                            playing: self.state == PlaybackState::Playing,
                            repeat: self.queue.repeat(),
                            start_gen: self.track_gen,
                            private_epoch: self.private_epoch,
                        })
                };
                let _ = reply.send(snap);
            }
            AppCommand::HandoffStillAllowed {
                private_epoch,
                reply,
            } => {
                let _ = reply.send(
                    !self.private_session
                        && !self.private_play
                        && self.private_epoch == private_epoch,
                );
            }
            AppCommand::PauseIfHandedOff {
                start_gen,
                private_epoch,
            } => {
                if self.track_gen == start_gen
                    && self.private_epoch == private_epoch
                    && !self.private_session
                    && !self.private_play
                {
                    self.on_command(AppCommand::Pause);
                }
            }
            AppCommand::SetHosting(on) => {
                if self.hosting != on {
                    self.hosting = on;
                    self.refresh_session_tune();
                }
            }
            AppCommand::EndSharedPlayback => {}
            AppCommand::AddGuestSuggestion { session, track } => {
                let id = track.id.clone();
                let added = track.provider == "ytmusic"
                    && crate::is_video_id(&id)
                    && !self.is_blocked(&track)
                    && !artist_hidden(&track, &self.hidden_set())
                    && !self
                        .queue
                        .current()
                        .into_iter()
                        .chain(self.queue.upcoming().iter())
                        .any(|item| item.provider == track.provider && item.id == id);
                if added {
                    self.queue.add_last(*track);
                }
                self.emit(CoreEvent::GuestSuggestionResult { session, id, added });
                if added {
                    self.queue_mutated();
                }
            }
            AppCommand::SyncTrack { key, ms, playing } => {
                if self
                    .queue
                    .current()
                    .is_some_and(|track| track_key(track) == key)
                {
                    if let Some(ms) = ms {
                        self.seek(ms);
                    }
                    if (playing && self.state != PlaybackState::Playing)
                        || (!playing && self.state == PlaybackState::Playing)
                    {
                        self.on_command(AppCommand::TogglePlay);
                    }
                }
            }
            AppCommand::AddNext(t) => {
                let before = self.queue.clone();
                self.queue.add_next(t);
                self.record_queue_edit(before);
                self.queue_mutated();
            }
            AppCommand::AddLast(t) => {
                let before = self.queue.clone();
                self.queue.add_last(t);
                self.record_queue_edit(before);
                self.queue_mutated();
            }
            AppCommand::AddNextMany(tracks) => {
                let tracks = Self::without_hidden_artists(tracks, 0, &self.hidden_set()).0;
                if !tracks.is_empty() {
                    let before = self.queue.clone();
                    self.queue.add_next_many(tracks);
                    self.record_queue_edit(before);
                    self.queue_mutated();
                }
            }
            AppCommand::AddLastMany(tracks) => {
                let tracks = Self::without_hidden_artists(tracks, 0, &self.hidden_set()).0;
                if !tracks.is_empty() {
                    let before = self.queue.clone();
                    self.queue.add_last_many(tracks);
                    self.record_queue_edit(before);
                    self.queue_mutated();
                }
            }
            AppCommand::AddAt {
                revision,
                gap,
                tracks,
            } => {
                let tracks = Self::without_hidden_artists(tracks, 0, &self.hidden_set()).0;
                if !tracks.is_empty() {
                    let gap = if revision == self.queue_revision {
                        gap
                    } else {
                        self.queue.manual_len()
                    };
                    let before = self.queue.clone();
                    self.queue.add_at(gap, tracks);
                    self.record_queue_edit(before);
                    self.queue_mutated();
                }
            }
            AppCommand::Next => {
                self.finish_listen(EndedReason::Skipped);
                self.skips = 0;
                self.advance();
            }
            AppCommand::Prev => {
                // "The start of the song" is the trimmed start.
                let start = self.trim_start();
                // Inside a cut intro nothing of the song has been played yet.
                let played = self.position_ms.saturating_sub(start);
                if prev_restarts_track(played) {
                    self.seek(start);
                } else if self.queue.prev().is_some() {
                    self.finish_listen(EndedReason::Skipped);
                    self.skips = 0;
                    self.enter_current(true);
                } else {
                    self.seek(start);
                }
            }
            AppCommand::Play => self.request_playing(true),
            AppCommand::Pause => self.request_playing(false),
            AppCommand::TogglePlay => self.toggle_play(),
            AppCommand::Seek(ms) => self.seek(ms),
            AppCommand::SetSongTrimStartNow => self.set_song_trim_boundary(true),
            AppCommand::SetSongTrimEndNow => self.set_song_trim_boundary(false),
            AppCommand::ListenToSongTrim => self.listen_to_song_trim(),
            AppCommand::ResetSongTrim => self.reset_song_trim(),
            AppCommand::SetDuck(f) => {
                self.duck = f.clamp(0.0, 1.0);
                self.sink
                    .send(PlayerCommand::SetVolume(self.volume * self.duck));
            }
            AppCommand::AnalyzeChords(t) => self.analyze_chords(t),
            AppCommand::ComputePeaks(t) => self.compute_peaks(t),
            AppCommand::FinishPeaksFile(on) => self.peaks_urgent = on,
            AppCommand::SetVolume(v) => {
                self.volume = v.clamp(0.0, 1.0);
                self.sink
                    .send(PlayerCommand::SetVolume(self.volume * self.duck));
                self.emit_now_playing();
            }
            AppCommand::SetRepeat(r) => {
                self.queue.set_repeat(r);
                self.emit_now_playing();
                self.queue_mutated();
            }
            AppCommand::SetShuffle(on) => {
                // Plain shuffle keeps a chosen smart mode; shuffle off ends it too.
                let mode = ShuffleMode::from_flags(on, self.smart_pref);
                self.set_shuffle_mode(mode);
            }
            AppCommand::SetShuffleMode(mode) => self.set_shuffle_mode(mode),
            AppCommand::LocalPlaylistChanged => {
                // Deleted or renamed in the app: the next emit reads the store again.
                *self.local_source.get_mut() = None;
                self.emit_now_playing();
            }
            AppCommand::CycleShuffle { smart_allowed } => {
                // Decided here, on the core's own state, so quick clicks never repeat a step.
                let next = self.shuffle_mode().next(smart_allowed);
                self.set_shuffle_mode(next);
            }
            AppCommand::AcceptRecommendation { revision, index } => {
                self.accept_recommendation(revision, index);
            }
            AppCommand::AcceptCurrentRecommendation { revision, track } => {
                self.accept_current_recommendation(revision, track);
            }
            AppCommand::RejectRecommendation(t) => self.reject_recommendation(t),
            AppCommand::RejectCurrentRecommendation { revision, track } => {
                self.reject_current_recommendation(revision, track);
            }
            AppCommand::SetCrossfadeMs(ms) => {
                self.crossfade_ms = ms;
                self.sink.send(PlayerCommand::SetCrossfadeMs(ms));
            }
            AppCommand::SetBeatMatch(on) => {
                self.ax.beat_match = on;
                self.sink.send(PlayerCommand::SetBeatMatch(on));
                self.persist_setting(flowy_store::keys::AUDIO_BEAT_MATCH, &on);
                self.send_album_hint();
                self.refresh_beat_cue();
                self.emit_audio_settings();
            }
            AppCommand::SetBeatQuiet(on) => self.beat_quiet = on,
            AppCommand::SetNormalize(on) => self.sink.send(PlayerCommand::SetNormalize(on)),
            AppCommand::StartRadio(seed) if artist_hidden(&seed, &self.hidden_set()) => {
                self.toast("Bu sanatçı engelli: radyo başlatılmadı");
            }
            AppCommand::StartRadio(seed) => {
                self.restored_awaiting_play = false;
                self.preview = None;
                self.start_radio(seed, false)
            }
            AppCommand::Preview(t) => {
                self.queue_edit_undo.clear();
                self.queue_edit_redo.clear();
                self.queue_undos.clear();
                if self.preview.is_none() {
                    self.preview = Some(PreviewSnapshot {
                        queue: self.queue.clone(),
                        position_ms: self.snapshot_position(),
                        restored_awaiting_play: self.restored_awaiting_play,
                        private_play: self.private_play,
                    });
                }
                // The preview itself plays; the restored queue stays unplayed (see `end_preview`).
                self.restored_awaiting_play = false;
                self.finish_listen(EndedReason::Skipped);
                self.radio_epoch += 1;
                self.failed_local.clear();
                self.queue.set_context(vec![t], 0, QueueSource::Single);
                self.smart_context_changed();
                self.skips = 0;
                self.enter_current(true);
            }
            AppCommand::EndPreview => self.end_preview(),
            AppCommand::RestoreQueue {
                tracks,
                start,
                source,
                position_ms,
                from_source,
            } => self.restore_queue(tracks, start, source, position_ms, from_source),
            AppCommand::SnapshotQueue(reply) => {
                let _ = reply.send(self.snapshot_queue());
            }
            AppCommand::SetPreload(mode) => {
                if self.preload_mode != mode {
                    self.preload_mode = mode;
                    self.clear_preload();
                    self.request_preload();
                }
            }
            AppCommand::ClearStats(reply) => {
                // The running listen started before the clear: it is not recorded.
                self.listen = None;
                let ok = self.store.clear_listen_events().is_ok();
                let _ = reply.send(ok);
            }
            AppCommand::ToggleLike(t) => self.toggle_like(t),
            AppCommand::RefreshLiked => self.refresh_liked(),
            AppCommand::SetPrivateSession(on) => {
                if self.private_session != on {
                    self.private_session = on;
                    // Requests in flight, resolved streams kept for later and files being
                    // filled belong to the old session: none of them leaves metadata now.
                    self.private_epoch += 1;
                    self.private_epoch_pub
                        .store(self.private_epoch, AtomicOrdering::SeqCst);
                    self.cache_meta.clear();
                    self.memo.clear();
                    self.resolved_ahead = Default::default();
                    self.preload_epoch += 1;
                    self.rec_private_recent.clear();
                    self.rec_rejected_private.clear();
                    if on {
                        if self.preview.is_none()
                            && let Some(track) = self.queue.current()
                        {
                            self.rec_private_recent.insert(track_key(track), now_unix());
                        }
                        if self.queue.smart_active() {
                            self.smart_reset();
                            if self.queue.remove_recommended() > 0 {
                                self.release_unplayed();
                                self.queue_mutated();
                            }
                            self.smart_refill();
                        }
                    }
                }
                if on {
                    self.private_play = true;
                    if let Some(s) = &mut self.listen {
                        s.private = true;
                    }
                }
                self.emit_now_playing();
            }
            AppCommand::SetSleepTimer(t) => self.set_sleep(t),
            AppCommand::SetSleepFadeSecs(secs) => {
                self.sleep_fade_secs = clamp_fade_secs(secs);
                if self
                    .store
                    .set(flowy_store::keys::SLEEP_FADE_SECS, &self.sleep_fade_secs)
                    .is_err()
                {
                    self.toast("Ses ayarı kaydedilemedi");
                }
                self.emit_audio_settings();
            }
            AppCommand::SetEqEnabled(on) => {
                self.eq.enabled = on;
                self.apply_eq();
            }
            AppCommand::SetEqPreset(id) => {
                if let Some(user) = self.ax.presets.find_by_settings_id(&id) {
                    self.eq = EqSettings {
                        enabled: true,
                        preset: user.settings_id(),
                        preamp_db: user.curve().preamp_db,
                        gains_db: user.curve().gains_db,
                        custom: self.eq.custom,
                    };
                    self.apply_eq();
                } else if let Some(eq) = self.eq.select(&id) {
                    self.eq = eq;
                    self.apply_eq();
                }
            }
            AppCommand::SaveEqPreset(name) => self.save_eq_preset(&name),
            AppCommand::RenameEqPreset { id, name } => {
                match self.ax.presets.rename(&id, &name) {
                    Ok(()) => self.persist_presets(),
                    Err(e) => self.toast(preset_error_text(e)),
                }
                self.emit_audio_settings();
            }
            AppCommand::DeleteEqPreset(id) => {
                let selected = self
                    .ax
                    .presets
                    .find(&id)
                    .is_some_and(|p| p.settings_id() == self.eq.preset);
                let deleted = self.ax.presets.delete(&id).is_ok();
                if deleted {
                    self.persist_presets();
                    // Per-device curves must not keep pointing at a removed (or later reused) id.
                    self.ax.devices.forget_preset(&format!("user:{id}"));
                    self.persist_device_eqs();
                }
                if deleted && selected {
                    // The curve stays as the user's own ("Özel") one.
                    let enabled = self.eq.enabled;
                    self.eq = EqSettings::custom(self.eq.curve());
                    self.eq.enabled = enabled;
                    self.apply_eq();
                } else {
                    self.emit_audio_settings();
                }
            }
            AppCommand::SetEqPerDevice(on) => {
                self.ax.eq_per_device = on;
                if on {
                    let key = self.ax.device_key();
                    self.ax.devices.adopt(&self.eq, &key);
                }
                self.persist_setting(flowy_store::keys::AUDIO_EQ_PER_DEVICE, &on);
                self.persist_device_eqs();
                self.emit_audio_settings();
            }
            AppCommand::SetCrossfeed(level) => {
                self.ax.crossfeed = level;
                self.sink.send(PlayerCommand::SetCrossfeed(level));
                self.persist_setting(flowy_store::keys::AUDIO_CROSSFEED, &level.index());
                self.emit_audio_settings();
            }
            AppCommand::SetSmartTransitions(on) => {
                self.ax.smart_transitions = on;
                self.sink.send(PlayerCommand::SetSmartTransitions(on));
                self.persist_setting(flowy_store::keys::AUDIO_SMART_TRANSITIONS, &on);
                self.emit_audio_settings();
            }
            AppCommand::SetSpeed(v) => {
                let v = flowy_audio::snap_speed(v);
                // A slider drag repeats the same step many times: nothing to do then.
                if v != self.ax.tune.speed {
                    self.edit_tune(flowy_audio::Tune {
                        speed: v,
                        ..self.ax.tune
                    });
                }
            }
            AppCommand::SetPitch(v) => {
                let v = flowy_audio::snap_pitch(v);
                if v != self.ax.tune.pitch_semitones {
                    self.edit_tune(flowy_audio::Tune {
                        pitch_semitones: v,
                        ..self.ax.tune
                    });
                }
            }
            AppCommand::SetPreservePitch(on) => {
                if on != self.ax.tune.preserve_pitch {
                    self.edit_tune(flowy_audio::Tune {
                        preserve_pitch: on,
                        ..self.ax.tune
                    });
                }
            }
            AppCommand::SetEffect(kind) => {
                if kind != self.ax.effect.kind {
                    self.ax.effect.kind = kind;
                    if self.ax.effect.amount == 0.0 {
                        self.ax.effect.amount = flowy_audio::EFFECT_AMOUNT_DEFAULT;
                    }
                    self.apply_effect();
                    self.emit_audio_settings();
                }
            }
            AppCommand::SetEffectAmount(v) => {
                let v = crate::audio_extras::snap_effect_amount(v);
                if v != self.ax.effect.amount {
                    self.ax.effect.amount = v;
                    self.apply_effect();
                    self.emit_audio_settings();
                }
            }
            AppCommand::ApplyTunePreset(preset) => {
                let (tune, effect) = preset.values();
                self.ax.effect = effect;
                self.apply_effect();
                self.edit_tune(tune);
            }
            AppCommand::ResetTune => {
                if !self.ax.effect.is_off() {
                    self.ax.effect = flowy_audio::Effect::default();
                    self.apply_effect();
                }
                // Everything back to normal: the song's own values go too.
                self.set_song_tune(false);
                self.edit_tune(flowy_audio::Tune::default());
            }
            AppCommand::SetSongTune(on) => {
                self.set_song_tune(on);
                self.apply_tune();
            }
            AppCommand::SetRememberTune(on) => {
                self.ax.remember_tune = on;
                self.persist_setting(flowy_store::keys::AUDIO_REMEMBER_TUNE, &on);
                if on {
                    self.persist_setting(flowy_store::keys::AUDIO_TUNE, &self.ax.song.general);
                    self.persist_setting(flowy_store::keys::AUDIO_EFFECT, &self.ax.effect);
                } else {
                    let _ = self.store.remove_settings(&[
                        flowy_store::keys::AUDIO_TUNE,
                        flowy_store::keys::AUDIO_EFFECT,
                    ]);
                }
                self.emit_audio_settings();
            }
            AppCommand::SetLoopA => {
                if self.queue.current().is_some() {
                    self.ax.loop_ab.set_a(self.position_ms);
                    self.apply_loop();
                }
            }
            AppCommand::SetLoopB => {
                if self.queue.current().is_some() {
                    if !self.ax.loop_ab.set_b(self.position_ms) {
                        self.toast("B noktası A'dan en az yarım saniye sonra olmalı");
                    }
                    self.apply_loop();
                }
            }
            AppCommand::ClearLoop => {
                self.ax.loop_ab.clear();
                self.apply_loop();
            }
            AppCommand::ResetEq => {
                self.eq = EqSettings::default();
                self.apply_eq();
            }
            AppCommand::SetEqBand { band, gain_db } => {
                if band < EQ_BANDS {
                    let mut curve = self.eq.curve();
                    curve.gains_db[band] = gain_db;
                    self.set_custom_curve(curve);
                }
            }
            AppCommand::SetEqPreamp(db) => {
                let mut curve = self.eq.curve();
                curve.preamp_db = db;
                self.set_custom_curve(curve);
            }
            AppCommand::SetOutputDevice(device) => {
                let previous = self.ax.device_key();
                self.ax.output_device.clone_from(&device);
                self.sink.send(PlayerCommand::SetOutputDevice(device));
                let key = self.ax.device_key();
                self.send_headphone_eq();
                if self.ax.eq_per_device
                    && let Some(next) = self.ax.devices.switch(&self.eq, &key)
                {
                    self.eq = next;
                    self.apply_eq();
                } else if previous != key {
                    self.emit_audio_settings();
                }
            }
            AppCommand::SelectHeadphoneProfile(profile) => self.select_headphone_profile(profile),
            AppCommand::ImportHeadphoneEq { device, text } => {
                if device != self.ax.device_key() {
                    self.toast("Ses çıkışı değişti. Dosyayı yeniden seç.");
                } else {
                    match flowy_audio::parse_parametric_eq_txt(&text) {
                        Ok(params) => {
                            self.select_headphone_profile(flowy_audio::HeadphoneProfile {
                                id: "ParametricEQ.txt".into(),
                                product: "ParametricEQ.txt".into(),
                                params,
                                ..Default::default()
                            })
                        }
                        Err(_) => {
                            self.toast("Dosyada geçerli bir ParametricEQ.txt profili bulunamadı.")
                        }
                    }
                }
            }
            AppCommand::SetHeadphoneEqEnabled(on) => {
                if self
                    .ax
                    .devices
                    .headphones
                    .set_enabled(&self.ax.device_key(), on)
                {
                    self.apply_headphone_eq();
                }
            }
            AppCommand::RemoveHeadphoneProfile => {
                if self.ax.devices.headphones.clear(&self.ax.device_key()) {
                    self.apply_headphone_eq();
                }
            }
            AppCommand::ReloadAudioSettings => {
                self.eq_save_at = None;
                self.eq = EqSettings::default();
                self.sleep_fade_secs = SLEEP_FADE_DEFAULT_SECS;
                self.skip_silence = false;
                // The session's device, speed/pitch, effect and loop survive a settings reload.
                let device = self.ax.output_device.take();
                self.ax = AudioExtras {
                    output_device: device,
                    tune: self.ax.tune,
                    song: self.ax.song,
                    effect: self.ax.effect,
                    loop_ab: self.ax.loop_ab,
                    ..AudioExtras::default()
                };
                self.restore_audio_settings();
                self.send_headphone_eq();
                // An import may have replaced the songs' own values too.
                self.refresh_session_tune();
                // The engine always gets the full state: a flat curve and "off" are values too.
                self.sink
                    .send(PlayerCommand::SetCrossfeed(self.ax.crossfeed));
                self.sink.send(PlayerCommand::SetSmartTransitions(
                    self.ax.smart_transitions,
                ));
                self.sink
                    .send(PlayerCommand::SetBeatMatch(self.ax.beat_match));
                self.send_album_hint();
                self.sink.send(PlayerCommand::SetEffect(self.ax.effect));
                self.sink
                    .send(PlayerCommand::SetEqualizer(self.eq.params()));
                self.sink
                    .send(PlayerCommand::SetSkipSilence(self.skip_silence));
            }
            AppCommand::SetSkipSilence(on) => {
                self.skip_silence = on;
                self.sink.send(PlayerCommand::SetSkipSilence(on));
                if self
                    .store
                    .set(flowy_store::keys::AUDIO_SKIP_SILENCE, &on)
                    .is_err()
                {
                    self.toast("Ses ayarı kaydedilemedi");
                }
                self.emit_audio_settings();
            }
            AppCommand::RequestAudioSettings => self.emit_audio_settings(),
            AppCommand::QueueEditHistory { redo } => {
                self.apply_queue_edit_history(redo);
            }
            AppCommand::RemoveUpcoming(i) => {
                let before = self.queue.clone();
                self.queue.remove_upcoming(i);
                self.record_queue_edit(before);
                self.release_unplayed();
                self.queue_mutated();
            }
            AppCommand::MoveUpcoming(from, to) => {
                let before = self.queue.clone();
                self.queue.move_upcoming(from, to);
                self.record_queue_edit(before);
                self.queue_mutated();
            }
            AppCommand::RemoveUpcomingGroup {
                op_id,
                revision,
                indices,
            } => {
                let items = if revision == self.queue_revision {
                    self.queue.describe_removal(&indices)
                } else {
                    Vec::new()
                };
                if items.is_empty() {
                    self.emit(CoreEvent::QueueRemoveRejected { op_id });
                } else {
                    let before = self.queue.clone();
                    self.queue.remove_upcoming_group(&indices);
                    self.record_queue_edit(before);
                    self.release_unplayed();
                    self.queue_mutated();
                    self.queue_undos
                        .push_back((op_id, self.queue.revision(), items.clone()));
                    while self.queue_undos.len() > MAX_QUEUE_UNDOS {
                        self.queue_undos.pop_front();
                    }
                    self.emit(CoreEvent::QueueRemoved {
                        op_id,
                        count: items.len(),
                    });
                }
            }
            AppCommand::RestoreUpcomingGroup { op_id } => {
                if let Some(at) = self.queue_undos.iter().position(|u| u.0 == op_id)
                    && let Some((_, after, items)) = self.queue_undos.remove(at)
                {
                    // Single use; only valid while nothing at all changed since the removal.
                    if self.queue.undo_removal(&items, after) {
                        self.queue_mutated();
                    } else {
                        self.emit(CoreEvent::QueueRemoveRejected { op_id });
                    }
                }
            }
            AppCommand::MoveUpcomingGroup {
                revision,
                indices,
                from,
                to,
            } => {
                if revision == self.queue_revision {
                    let before = self.queue.clone();
                    self.queue.move_upcoming_group(&indices, from, to);
                    self.record_queue_edit(before);
                    self.queue_mutated();
                }
            }
            AppCommand::ClearManual => {
                let before = self.queue.clone();
                self.queue.clear_manual();
                self.record_queue_edit(before);
                self.release_unplayed();
                self.queue_mutated();
            }
            AppCommand::ClearUpcoming => {
                let before = self.queue.clone();
                self.queue.clear_upcoming();
                self.record_queue_edit(before);
                self.release_unplayed();
                self.queue_mutated();
            }
            AppCommand::DropHiddenArtistTracks => {
                if !self.shared_playback {
                    self.drop_hidden_artist_tracks();
                }
            }
            AppCommand::DownloadTrack(t) => self.with_downloads(|d| d.download_track(&t)),
            AppCommand::DownloadCollection {
                kind,
                id,
                title,
                tracks,
            } => self.with_downloads(|d| d.download_collection(kind, &id, &title, &tracks)),
            AppCommand::RemoveDownload(t) => self.with_downloads(|d| d.remove(&t)),
            AppCommand::ClearAutoDownloads => self.with_downloads(|d| d.clear_automatic()),
            AppCommand::ReconcileAutoDownloads => self.with_downloads(|d| d.reconcile()),
            AppCommand::SyncCollectionDownload {
                kind,
                id,
                tracks,
                complete,
            } => self.with_downloads(|d| d.sync_collection(kind, &id, &tracks, complete)),
            AppCommand::RefreshStreamQuality => self.refresh_stream_quality(),
            AppCommand::RemoveCollectionDownload { kind, id } => {
                self.with_downloads(|d| d.remove_collection(kind, &id))
            }
            AppCommand::PauseDownloads(t) => self.with_downloads(|d| d.pause(t.as_ref())),
            AppCommand::ResumeDownloads(t) => self.with_downloads(|d| d.resume(t.as_ref())),
            AppCommand::CancelDownload(t) => self.with_downloads(|d| d.cancel(&t)),
            AppCommand::HoldDownloads(on) => {
                // Silent: game mode must not raise a toast when downloads are unavailable.
                if let Some(d) = &self.downloads {
                    d.hold(on);
                }
            }
            AppCommand::EnforceCacheLimit => {
                if let Some(m) = &self.media {
                    m.enforce_limit();
                }
                self.emit(CoreEvent::OfflineReadyChanged);
            }
            AppCommand::ClearCache => {
                if let Some(m) = &self.media {
                    m.clear();
                }
                self.emit(CoreEvent::OfflineReadyChanged);
            }
            AppCommand::UpdateCacheAndReport { clear, reply } => {
                if let Some(m) = &self.media {
                    if clear {
                        m.clear();
                    } else {
                        m.enforce_limit();
                    }
                }
                self.emit(CoreEvent::OfflineReadyChanged);
                let _ = reply.send(self.store.audio_cache_usage().cached_bytes);
            }
            AppCommand::SetAutoRadio(on) => self.auto_radio = on,
            AppCommand::SetSponsorBlock(on) => self.set_sponsorblock(on),
            AppCommand::AlternativeChanged(track) => self.alternative_changed(track),
            AppCommand::TrackDetails { track, reply } => {
                let _ = reply.send(self.track_details(&track));
            }
            AppCommand::TrackBlockChanged { track, blocked } => {
                let key = track_key(&track);
                if !blocked {
                    self.blocked_tracks.remove(&key);
                    return;
                }
                self.blocked_tracks.insert(key.clone());
                if self.shared_playback {
                    return;
                }
                self.rec_pool.retain(|t| track_key(t) != key);
                // A removed row group holding this track must not bring it back on "Geri al".
                let dropped: Vec<u64> = self
                    .queue_undos
                    .iter()
                    .filter(|u| u.2.iter().any(|i| track_key(&i.track) == key))
                    .map(|u| u.0)
                    .collect();
                self.queue_undos.retain(|u| !dropped.contains(&u.0));
                for op_id in dropped {
                    self.emit(CoreEvent::QueueRemoveRejected { op_id });
                }
                if let Some(snap) = &mut self.preview
                    && snap.queue.prune_track(&key)
                {
                    snap.queue.clear_current();
                    snap.queue.skip();
                    snap.position_ms = 0;
                    snap.private_play = false;
                }
                let current_blocked = self.queue.prune_track(&key);
                let audible = self
                    .heard_successor
                    .or(self.incoming)
                    .and_then(|id| self.preload_track(id))
                    .is_some_and(|track| track_key(track) == key);
                if current_blocked {
                    self.radio_epoch += 1;
                    let autoplay = self.state == PlaybackState::Playing;
                    self.sink.send(PlayerCommand::Stop);
                    self.finish_listen(EndedReason::Skipped);
                    self.reset_preload();
                    self.queue.clear_current();
                    if self.queue.skip().is_some() {
                        self.enter_current_with(true, autoplay);
                    } else {
                        self.track_gen += 1;
                        self.load_gen += 1;
                        self.stream_pending();
                        self.pending_play = false;
                        self.paused_resolve = false;
                        self.state = PlaybackState::Stopped;
                        self.clear_desired();
                        self.emit_now_playing();
                    }
                } else if audible {
                    self.sink.send(PlayerCommand::Stop);
                    self.stream_pending();
                    self.load_gen += 1;
                    self.reset_preload();
                    if let Some(track) = self.queue.current().cloned() {
                        self.start_load(
                            track,
                            self.position_ms,
                            self.state == PlaybackState::Playing,
                        );
                    }
                }
                self.queue_mutated();
            }
            // Handled by the run loop.
            AppCommand::Shutdown => {}
        }
    }

    fn with_downloads(&self, f: impl FnOnce(&DownloadManager)) {
        match &self.downloads {
            Some(d) => f(d),
            None => self.toast("İndirme şu an kullanılamıyor"),
        }
    }

    fn snapshot_position(&self) -> u64 {
        self.pending_seek.map_or(self.position_ms, |(_, ms)| ms)
    }

    fn seek(&mut self, ms: u64) {
        if self.queue.current().is_none() {
            return;
        }
        self.from_start = false;
        // A segment the user seeks into is not skipped again during this play.
        self.skipper.note_manual_seek(ms);
        self.seek_engine(ms);
    }

    fn seek_engine(&mut self, ms: u64) {
        self.seek_id += 1;
        self.pending_seek = Some((self.seek_id, ms));
        if self.failed_at_ms.is_some() {
            // Nothing is loaded that could answer: the next Play starts here.
            self.failed_at_ms = Some(ms);
            self.position_ms = ms;
            #[cfg(target_os = "linux")]
            self.emit(CoreEvent::Seeked { ms });
        }
        if self.near_end_seen {
            self.near_end_seen = false;
            self.clear_preload();
        }
        if self.engine_ready {
            self.sink.send(PlayerCommand::SeekTracked {
                ms,
                id: self.seek_id,
                load: self.cur_load,
            });
        }
    }

    /// Restores the queue saved by the first `Preview`, paused at the saved position.
    fn end_preview(&mut self) {
        let Some(snap) = self.preview.take() else {
            return;
        };
        // The preview listen is private: nothing is recorded.
        self.finish_listen(EndedReason::Skipped);
        self.radio_epoch += 1;
        self.skips = 0;
        self.sink.send(PlayerCommand::Stop);
        self.queue_undos.clear();
        let floor = self.queue.next_entry_id();
        self.queue_edit_undo.clear();
        self.queue_edit_redo.clear();
        self.queue = snap.queue;
        self.queue.raise_entry_id_floor(floor);
        self.smart_reset();
        self.restored_awaiting_play = snap.restored_awaiting_play;
        let Some(track) = self.queue.current().cloned() else {
            self.listen = None;
            self.track_gen += 1;
            self.load_gen += 1;
            self.preload_epoch += 1;
            self.reset_preload();
            self.stream_pending();
            self.position_ms = 0;
            self.pending_seek = None;
            self.state = PlaybackState::Stopped;
            self.clear_desired();
            self.emit_now_playing();
            self.emit_queue();
            self.sync_trim_view();
            self.emit(CoreEvent::Lyrics(None));
            return;
        };
        self.enter_current(false);
        if snap.private_play {
            self.private_play = true;
            if let Some(s) = &mut self.listen {
                s.private = true;
            }
        }
        // A saved position inside a segment is where the user left off: not skipped.
        if snap.position_ms > 0 {
            self.from_start = false;
            self.skipper.note_manual_seek(snap.position_ms);
        }
        // A paused load at the saved position follows; until the engine confirms it, its
        // events still belong to the preview.
        self.stream_pending();
        self.position_ms = snap.position_ms;
        self.last_pos = snap.position_ms;
        self.last_active = PlaybackState::Paused;
        self.state = PlaybackState::Paused;
        self.emit_now_playing();
        self.emit(CoreEvent::Position {
            ms: snap.position_ms,
            duration_ms: self.duration_ms,
        });
        self.start_load(track, snap.position_ms, false);
    }

    fn restore_queue(
        &mut self,
        tracks: Vec<Track>,
        start: usize,
        source: QueueSource,
        position_ms: u64,
        from_source: Vec<bool>,
    ) {
        if start >= tracks.len() || self.queue.current().is_some() || self.preview.is_some() {
            return;
        }
        let position_ms = if self.is_blocked(&tracks[start]) {
            0
        } else {
            position_ms
        };
        // The marks stay row for row with the tracks that are left.
        let from_source: Vec<bool> = if from_source.len() == tracks.len() {
            tracks
                .iter()
                .zip(from_source)
                .filter(|(t, _)| !self.is_blocked(t))
                .map(|(_, own)| own)
                .collect()
        } else {
            Vec::new()
        };
        let Some((tracks, start)) = self.playable_context(tracks, start) else {
            return;
        };
        // The saved tracks are already in play order: build the context unshuffled, then
        // switch the saved shuffle mode back on without ordering them again.
        let shuffle = self.queue.shuffle();
        self.queue.set_shuffle_flag(false);
        self.failed_local.clear();
        self.queue.set_context(tracks, start, source);
        self.queue.restore_from_source(&from_source);
        self.queue.set_shuffle_flag(shuffle);
        self.smart_context_changed();
        let Some(track) = self.queue.current().cloned() else {
            return;
        };
        let position_ms = match track.duration_ms {
            Some(d) if position_ms >= d => 0,
            _ => position_ms,
        };
        self.skips = 0;
        self.radio_epoch += 1;
        self.restored_awaiting_play = true;
        self.enter_current(false);
        if position_ms > 0 {
            self.from_start = false;
            self.skipper.note_manual_seek(position_ms);
        }
        // Like `end_preview`: a paused load at the saved position follows.
        self.stream_pending();
        self.position_ms = position_ms;
        self.last_pos = position_ms;
        self.last_active = PlaybackState::Paused;
        self.state = PlaybackState::Paused;
        self.emit_now_playing();
        self.emit(CoreEvent::Position {
            ms: position_ms,
            duration_ms: self.duration_ms,
        });
        self.start_load(track, position_ms, false);
    }

    // ---- smart shuffle ----------------------------------------------------------------

    /// Loads the saved shuffle mode at launch (an empty queue: only the flags are set, no
    /// order exists yet) and tells the UI, so the button shows it before anything plays.
    fn restore_shuffle_mode(&mut self) {
        use flowy_store::keys;
        let Some(index) = self.store.get::<u8>(keys::SHUFFLE_MODE) else {
            return;
        };
        let mut mode = ShuffleMode::from_index(i32::from(index));
        // The settings page may have switched the smart step off since.
        if mode.smart() && !self.store.get::<bool>(keys::SMART_SHUFFLE).unwrap_or(true) {
            mode = ShuffleMode::Shuffle;
        }
        self.smart_pref = mode.smart();
        self.queue.set_shuffle_flag(mode.shuffle());
        self.queue.set_smart(self.smart_pref && mode.shuffle());
        self.emit_now_playing();
    }

    /// The mode the shuffle button shows now.
    fn shuffle_mode(&self) -> ShuffleMode {
        ShuffleMode::from_flags(self.queue.shuffle(), self.smart_pref)
    }

    /// Remembers the mode for the next launch (only when it changed).
    fn save_shuffle_mode(&mut self, mode: ShuffleMode) {
        use flowy_store::keys;
        let index = mode.index() as u8;
        if self.store.get::<u8>(keys::SHUFFLE_MODE) == Some(index) {
            return;
        }
        if self.store.set(keys::SHUFFLE_MODE, &index).is_err() {
            self.toast("Karıştırma kipi kaydedilemedi");
        }
    }

    /// The shuffle button: off, shuffle or smart shuffle, in any queue context.
    fn set_shuffle_mode(&mut self, mode: ShuffleMode) {
        self.smart_pref = mode.smart();
        self.save_shuffle_mode(mode);
        let revision = self.queue.revision();
        if self.queue.shuffle() != mode.shuffle() {
            let recent = self.recent_keys();
            self.queue.set_shuffle(mode.shuffle(), &recent);
        }
        // Turning smart shuffle off removes the recommendations that have not played yet.
        self.queue.set_smart(mode.smart());
        self.smart_reset();
        if self.queue.revision() != revision {
            self.queue_mutated();
        }
        self.smart_refill();
        self.sync_smart_status();
        self.emit_now_playing();
    }

    fn recent_keys(&self) -> HashSet<String> {
        if self.private_session {
            return HashSet::new();
        }
        self.store
            .played_since(now_unix() - RECENT_WINDOW_SECS)
            .unwrap_or_default()
    }

    /// A new queue context: smart shuffle stays as the user chose it.
    fn smart_context_changed(&mut self) {
        self.queue
            .set_smart(self.smart_pref && self.queue.shuffle());
        self.smart_reset();
    }

    /// Forgets pending batches and unplaced recommendations (the seen set stays for the session).
    fn smart_reset(&mut self) {
        self.rec_epoch += 1;
        // A fetch in flight keeps counting as in flight until its (now stale) answer arrives:
        // clicking around never stacks provider requests. The retry pause and the minimum
        // interval stay as well.
        self.rec_failed = false;
        self.rec_pool.clear();
        self.rec_status = SmartStatus::Idle;
        self.release_unplayed();
    }

    /// Placed recommendations that left the queue unplayed may be suggested again. The played
    /// ones are not in `rec_placed` any more and stay seen for the session.
    fn release_unplayed(&mut self) {
        let queue = &self.queue;
        let released: Vec<String> = self
            .rec_placed
            .iter()
            .filter(|key| !queue.holds_track(key))
            .cloned()
            .collect();
        for key in released {
            self.untrack_placed(&key);
            self.rec_seen.remove(&key);
        }
    }

    /// Remembers a placed recommendation until it plays, is rejected or is adopted. The set is
    /// bounded: when full, unplayed ones that left the queue are released first, then the
    /// oldest entry is forgotten (it stays in `rec_seen`, so it is never suggested twice).
    fn track_placed(&mut self, key: String) {
        if self.rec_placed.contains(&key) {
            return;
        }
        if self.rec_placed.len() >= REC_PLACED_MAX {
            self.release_unplayed();
            while self.rec_placed.len() >= REC_PLACED_MAX {
                self.rec_placed.pop_front();
            }
        }
        self.rec_placed.push_back(key);
    }

    fn untrack_placed(&mut self, key: &str) {
        self.rec_placed.retain(|k| k != key);
    }

    /// Recomputes the inline hint; returns whether it changed.
    fn sync_smart_status(&mut self) -> bool {
        let status = smart_status(
            self.queue.smart_active(),
            self.rec_inflight,
            self.known_offline(),
            self.queue.pending_recommendations(),
            self.rec_failed,
        );
        let changed = status != self.rec_status;
        self.rec_status = status;
        changed
    }

    /// Places pooled recommendations into the queue and, when the pool runs low, asks the
    /// radio (off-thread, never blocking) for a new batch seeded by the playing context.
    fn smart_refill(&mut self) {
        if !self.queue.smart_active() || self.preview.is_some() {
            return;
        }
        if self.place_pooled() {
            self.queue_mutated();
        }
        self.smart_fetch();
        if self.sync_smart_status() {
            self.emit_now_playing();
        }
    }

    /// Moves pooled recommendations into the queue. Only the ones that actually land are
    /// marked as seen; the rest wait in the pool and stay usable.
    fn place_pooled(&mut self) -> bool {
        let before = self.queue.recommendation_keys();
        if self.queue.place_recommendations(&mut self.rec_pool) == 0 {
            return false;
        }
        for key in self.queue.recommendation_keys() {
            if !before.contains(&key) {
                self.track_placed(key.clone());
                self.note_rec_seen(key);
            }
        }
        true
    }

    fn smart_fetch(&mut self) {
        // Pool tracks that cannot be placed now (or repeat an artist) must not hold the pool's
        // room: they are dropped before the supply and size checks below.
        self.queue.retain_placeable(&mut self.rec_pool);
        if self.queue.placeable_count(&self.rec_pool) >= POOL_LOW
            || self.rec_pool.len() >= POOL_MAX
            || self.rec_inflight
        {
            return;
        }
        if self.known_offline() {
            return;
        }
        let now = Instant::now();
        let gate = self.rec_retry_at.max(self.rec_not_before);
        if let Some(t) = gate.filter(|t| now < *t) {
            self.rec_wake_at = Some(t);
            return;
        }
        let (all, all_current) = self.queue.smart_context();
        // Local tracks have no online radio: they are dropped BEFORE sampling, so the seeds
        // come from the online tracks of a mixed queue (the anchor keeps its place).
        let current = all
            .iter()
            .take(all_current)
            .filter(|t| !is_local(t))
            .count();
        let context: Vec<&Track> = all.into_iter().filter(|t| !is_local(t)).collect();
        // The playlist's own play counts steer the seeds; no other taste data does.
        let plays = self.store.play_counts().unwrap_or_default();
        let seeds: Vec<_> = pick_seeds(&context, current, self.rec_round, SEEDS_PER_BATCH, &plays)
            .into_iter()
            .map(|track| track.id.clone())
            .collect();
        if seeds.is_empty() {
            return;
        }
        self.rec_not_before = Some(now + SMART_MIN_INTERVAL);
        self.rec_round += 1;
        self.rec_inflight = true;
        let epoch = self.rec_epoch;
        let meta = self.meta.clone();
        let tx = self.internal_tx.clone();
        tokio::spawn(async move {
            // All seeds are asked at once: a slow or silent one costs one timeout, not one
            // per seed, and the answers keep the seed order.
            let handles: Vec<_> = seeds
                .into_iter()
                .map(|id| {
                    let meta = meta.clone();
                    tokio::spawn(guarded(async move {
                        with_timeout(RADIO_TIMEOUT, meta.radio_anonymous(&id)).await
                    }))
                })
                .collect();
            let mut answers = Vec::new();
            for h in handles {
                answers.push(h.await.unwrap_or_else(|_| {
                    Err(ProviderError::new(
                        ErrorKind::Other,
                        "sağlayıcı isteği iptal edildi",
                    ))
                }));
            }
            let _ = tx.send(Internal::Recommendations { epoch, answers });
        });
    }

    fn on_recommendations(&mut self, epoch: u64, answers: Vec<ProviderResult<Vec<Track>>>) {
        // The single fetch in flight has answered (also when its context is gone).
        self.rec_inflight = false;
        if epoch != self.rec_epoch {
            self.smart_refill();
            return;
        }
        if !self.queue.smart_active() {
            return;
        }
        let asked = answers.len();
        let batches: Vec<Vec<Track>> = answers.into_iter().filter_map(Result::ok).collect();
        let context = self.queue.context_keys();
        let mut blocked = self.store.blocked_recommendations().unwrap_or_default();
        blocked.extend(self.rec_rejected_private.iter().cloned());
        let since = now_unix() - RECENT_WINDOW_SECS;
        let recent = if self.private_session {
            self.rec_private_recent.retain(|_, played| *played >= since);
            self.rec_private_recent.keys().cloned().collect()
        } else {
            self.store.played_since(since).unwrap_or_default()
        };
        let hidden = self.hidden_set();
        if self.rec_seen.len() > REC_SEEN_MAX {
            self.rec_seen.clear();
        }
        let (playlist, _) = self.queue.smart_context();
        // Pooled tracks that cannot be placed now (same artist too close) give their room back.
        self.queue.retain_placeable(&mut self.rec_pool);
        let room = POOL_MAX.saturating_sub(self.rec_pool.len());
        let pooled: HashSet<String> = self.rec_pool.iter().map(track_key).collect();
        let fresh = select_recommendations(
            &playlist,
            &batches,
            asked,
            &[
                &context,
                &blocked,
                &recent,
                &self.rec_seen,
                &pooled,
                &self.blocked_tracks,
            ],
            &hidden,
            room,
            &self.store.play_counts().unwrap_or_default(),
        );
        self.rec_pool.extend(fresh);
        let placed = self.place_pooled();
        if placed {
            self.queue_mutated();
        }
        // Nothing placed and nothing placeable waiting (empty, or only blocked-artist tracks,
        // which would come back unchanged): a quiet fallback to plain shuffle (a hint) and a
        // pause before the next radio request.
        self.rec_failed = !placed && self.queue.placeable_count(&self.rec_pool) == 0;
        self.rec_retry_at = self.rec_failed.then(|| Instant::now() + SMART_RETRY);
        self.sync_smart_status();
        self.emit_now_playing();
    }

    fn accept_recommendation(&mut self, revision: u64, index: usize) {
        let Some(t) = (revision == self.queue_revision)
            .then(|| self.queue.upcoming_recommendation(index).cloned())
            .flatten()
        else {
            // Kuyruk tık anında değişmiş: yanlış satıra işlem yapma, kullanıcıya haber ver.
            self.toast("Kuyruk değişti, tekrar dene");
            return;
        };
        self.accept_recommendation_track(t);
    }

    /// Hidden artists as an [`artist_hidden`] set (id key and name key of each).
    fn hidden_set(&self) -> HashSet<String> {
        hidden_artist_set(&self.store.hidden_artists().unwrap_or_default())
    }

    /// Drops the tracks of hidden artists from a batch, whatever its length. `start` is the
    /// index the batch is meant to begin at; the returned index is the first allowed track at
    /// or after it (wrapping to the front when only earlier ones are left).
    fn without_hidden_artists(
        tracks: Vec<Track>,
        start: usize,
        hidden: &HashSet<String>,
    ) -> (Vec<Track>, usize) {
        if hidden.is_empty() {
            return (tracks, start);
        }
        let mut new_start = None;
        let mut out = Vec::with_capacity(tracks.len());
        for (i, t) in tracks.into_iter().enumerate() {
            if artist_hidden(&t, hidden) {
                continue;
            }
            if i >= start && new_start.is_none() {
                new_start = Some(out.len());
            }
            out.push(t);
        }
        (out, new_start.unwrap_or(0))
    }

    /// "Bu sanatçıyı çalma" took effect: upcoming tracks and pooled recommendations by hidden
    /// artists leave the queue.
    fn drop_hidden_artist_tracks(&mut self) {
        let hidden = self.hidden_set();
        if hidden.is_empty() {
            return;
        }
        self.rec_pool.retain(|t| !artist_hidden(t, &hidden));
        // Upcoming, already played and history entries all go: Repeat All / Repeat One must not
        // bring a blocked artist back. The playing track finishes once.
        if self.queue.purge_where(|t| artist_hidden(t, &hidden)) > 0 {
            self.queue_mutated();
        }
    }

    /// The player bar's accept: only for the track and queue state the user saw.
    fn accept_current_recommendation(&mut self, revision: u64, t: Track) {
        if !self.current_is_recommendation(&t) {
            // Already adopted (double click) or no longer playing: nothing to do.
            return;
        }
        if revision != self.queue_revision {
            self.toast("Kuyruk değişti, tekrar dene");
            return;
        }
        self.accept_recommendation_track(t);
    }

    fn current_is_recommendation(&self, t: &Track) -> bool {
        self.queue.current_recommended()
            && self
                .queue
                .current()
                .is_some_and(|current| track_key(current) == track_key(t))
    }

    /// Remembers a suggested track for this session; the set is bounded.
    fn note_rec_seen(&mut self, key: String) {
        if self.rec_seen.len() >= REC_SEEN_MAX {
            self.rec_seen.clear();
        }
        self.rec_seen.insert(key);
    }

    fn accept_recommendation_track(&mut self, t: Track) {
        let key = track_key(&t);
        let playlist = match self.queue.source().cloned() {
            Some(QueueSource::Playlist(playlist_key)) => {
                let Some(id) = local_playlist_id(&playlist_key) else {
                    return self.accept_recommendation_as_like(&t, &key);
                };
                let playlists = match self.store.playlists() {
                    Ok(playlists) => playlists,
                    Err(_) => {
                        self.toast("Liste bilgisi okunamadı");
                        return;
                    }
                };
                playlists
                    .into_iter()
                    .find(|playlist| playlist.id == id)
                    .map(|playlist| (playlist_key, id, playlist.name))
            }
            _ => None,
        };
        let Some((playlist_key, id, name)) = playlist else {
            return self.accept_recommendation_as_like(&t, &key);
        };
        if self
            .store
            .add_to_playlist(id, std::slice::from_ref(&t))
            .is_err()
        {
            self.toast("Listeye eklenemedi");
            return;
        }
        self.queue.adopt_recommended(&key);
        self.rec_pool.retain(|p| track_key(p) != key);
        self.untrack_placed(&key);
        self.note_rec_seen(key);
        self.toast(&format!("{name} listesine eklendi"));
        self.emit(CoreEvent::PlaylistChanged {
            playlist: playlist_key,
        });
        self.emit_now_playing();
        self.queue_mutated();
    }

    fn accept_recommendation_as_like(&mut self, t: &Track, key: &str) {
        if self.store.like(t).is_err() {
            self.toast("Beğeni kaydedilemedi");
            return;
        }
        self.queue.adopt_recommended(key);
        self.rec_pool.retain(|p| track_key(p) != key);
        self.untrack_placed(key);
        self.note_rec_seen(key.to_string());
        if self
            .queue
            .current()
            .is_some_and(|current| track_key(current) == key)
        {
            self.liked = true;
        }
        self.toast("Beğenilen şarkılara eklendi");
        self.emit(CoreEvent::LikedChanged {
            key: key.to_string(),
            liked: true,
        });
        self.emit_now_playing();
        self.queue_mutated();
    }

    /// The player bar's reject: only for the track and queue state the user saw.
    fn reject_current_recommendation(&mut self, revision: u64, t: Track) {
        if !self.current_is_recommendation(&t) {
            return;
        }
        if revision != self.queue_revision {
            self.toast("Kuyruk değişti, tekrar dene");
            return;
        }
        self.reject_recommendation(t);
    }

    /// "Bunu önerme". When the rejected track is the one playing it is skipped first (a skip
    /// in the listening history), then blocked and removed, and playback advances once; it
    /// never comes back through Prev, Repeat One or a wrapped order.
    fn reject_recommendation(&mut self, t: Track) {
        let key = track_key(&t);
        let playing = self.current_is_recommendation(&t);
        if playing {
            self.sleep_stopped = false;
            self.finish_listen(EndedReason::Skipped);
            self.skips = 0;
        }
        if self.private_session {
            // Kept in memory only: nothing about a private session reaches the disk.
            if !self.rec_rejected_private.contains(&key) {
                if self.rec_rejected_private.len() >= REC_BLOCKED_MAX {
                    self.rec_rejected_private.pop_front();
                }
                self.rec_rejected_private.push_back(key.clone());
            }
            self.toast("Bu öneri bu gizli oturumda gösterilmeyecek");
        } else if let Err(e) = self.store.block_recommendation_track(&t) {
            eprintln!("[uyarı] flowy-core: öneri engeli kaydedilemedi: {e:#}");
            self.toast("Öneri engeli kaydedilemedi");
        } else {
            self.emit(CoreEvent::RecommendationRejected(t));
        }
        self.note_rec_seen(key.clone());
        self.untrack_placed(&key);
        self.rec_pool.retain(|p| track_key(p) != key);
        self.queue.remove_recommended_key(&key);
        if playing {
            let advanced = self.advance();
            self.queue.forget_rejected(&key);
            if !advanced {
                // Nothing follows: the rejected track must not come back through Play.
                self.queue.clear_current();
            }
            self.emit_now_playing();
        }
        self.queue_mutated();
        self.smart_refill();
    }

    fn start_radio(&mut self, seed: Track, automatic: bool) {
        // A local track has no online radio (its id is no provider id).
        if is_local(&seed) {
            if !automatic {
                self.toast("Yerel şarkılar için radyo yok");
            }
            return;
        }
        self.radio_epoch += 1;
        let epoch = self.radio_epoch;
        let meta = self.meta.clone();
        let tx = self.internal_tx.clone();
        tokio::spawn(async move {
            let id = seed.id.clone();
            let result =
                guarded(async move { with_timeout(RADIO_TIMEOUT, meta.radio(&id)).await }).await;
            let _ = tx.send(Internal::Radio {
                epoch,
                seed,
                automatic,
                result,
            });
        });
    }

    fn refresh_liked(&mut self) {
        let Some(t) = self.queue.current().cloned() else {
            return;
        };
        let Ok(now) = self.store.is_liked(&t.provider, &t.id) else {
            return;
        };
        if now != self.liked {
            self.liked = now;
            self.emit_now_playing();
        }
        self.emit(CoreEvent::LikedChanged {
            key: track_key(&t),
            liked: now,
        });
    }

    fn toggle_like(&mut self, t: Track) {
        let liked = match self.store.is_liked(&t.provider, &t.id) {
            Ok(l) => l,
            Err(_) => {
                self.toast("Beğeni durumu okunamadı");
                return;
            }
        };
        let res = if liked {
            self.store.unlike(&t.provider, &t.id)
        } else {
            self.store.like(&t)
        };
        if res.is_err() {
            self.toast("Beğeni kaydedilemedi");
            return;
        }
        let key = track_key(&t);
        let now = !liked;
        if self.queue.current().map(track_key).as_deref() == Some(key.as_str()) {
            self.liked = now;
            self.emit_now_playing();
        }
        self.emit(CoreEvent::LikedChanged { key, liked: now });
        self.with_downloads(|d| d.reconcile());
    }

    // ---- audio settings -------------------------------------------------------------------

    /// Loads the persisted audio settings and sends the non-default ones to the engine.
    fn restore_audio_settings(&mut self) {
        use flowy_store::keys;
        if let Some(eq) = self.store.get::<EqSettings>(keys::AUDIO_EQ) {
            self.eq = eq.sanitized();
        }
        if let Some(secs) = self.store.get::<u32>(keys::SLEEP_FADE_SECS) {
            self.sleep_fade_secs = clamp_fade_secs(secs);
        }
        self.skip_silence = self
            .store
            .get::<bool>(keys::AUDIO_SKIP_SILENCE)
            .unwrap_or(false);
        self.ax.eq_per_device = self
            .store
            .get::<bool>(keys::AUDIO_EQ_PER_DEVICE)
            .unwrap_or(false);
        if let Some(book) = self
            .store
            .get::<flowy_audio::DeviceEqs>(keys::AUDIO_EQ_DEVICES)
        {
            self.ax.devices = book.sanitized();
        }
        if let Some(list) = self
            .store
            .get::<flowy_audio::UserPresets>(keys::AUDIO_EQ_PRESETS)
        {
            self.ax.presets = list.sanitized();
        }
        self.ax.crossfeed = flowy_audio::CrossfeedLevel::from_index(
            self.store.get::<i64>(keys::AUDIO_CROSSFEED).unwrap_or(0),
        );
        self.ax.smart_transitions = self
            .store
            .get::<bool>(keys::AUDIO_SMART_TRANSITIONS)
            .unwrap_or(false);
        self.ax.beat_match = self
            .store
            .get::<bool>(keys::AUDIO_BEAT_MATCH)
            .unwrap_or(false);
        self.ax.remember_tune = self
            .store
            .get::<bool>(keys::AUDIO_REMEMBER_TUNE)
            .unwrap_or(false);
        if self.ax.remember_tune
            && let Some(tune) = self.store.get::<flowy_audio::Tune>(keys::AUDIO_TUNE)
        {
            self.ax.song.general = tune.sanitized();
            if !self.ax.song.remembered {
                self.ax.tune = self.ax.song.general;
            }
        }
        if self.ax.remember_tune
            && let Some(effect) = self.store.get::<flowy_audio::Effect>(keys::AUDIO_EFFECT)
        {
            self.ax.effect = effect.sanitized();
        }
        // An imported "per device" switch has no owner yet: the live curve belongs to the
        // current device (otherwise the first device change would wipe it).
        if self.ax.eq_per_device && self.ax.devices.owner.is_none() {
            let key = self.ax.device_key();
            self.ax.devices.adopt(&self.eq, &key);
        }
        // Nothing but non-defaults goes to the engine at start.
        if self.ax.crossfeed != flowy_audio::CrossfeedLevel::Off {
            self.sink
                .send(PlayerCommand::SetCrossfeed(self.ax.crossfeed));
        }
        if self.ax.smart_transitions {
            self.sink.send(PlayerCommand::SetSmartTransitions(true));
        }
        if self.ax.beat_match {
            self.sink.send(PlayerCommand::SetBeatMatch(true));
        }
        if !self.ax.tune.is_identity() {
            self.send_tune();
        }
        if !self.ax.effect.is_off() {
            self.sink.send(PlayerCommand::SetEffect(self.ax.effect));
        }
        let params = self.eq.params();
        if !params.is_flat() {
            self.sink.send(PlayerCommand::SetEqualizer(params));
        }
        if self.skip_silence {
            self.sink.send(PlayerCommand::SetSkipSilence(true));
        }
    }

    fn persist_setting<T: serde::Serialize>(&self, key: &str, value: &T) {
        if self.store.set(key, value).is_err() {
            self.toast("Ses ayarı kaydedilemedi");
        }
    }

    fn persist_presets(&self) {
        self.persist_setting(flowy_store::keys::AUDIO_EQ_PRESETS, &self.ax.presets);
    }

    fn persist_device_eqs(&self) {
        self.persist_setting(flowy_store::keys::AUDIO_EQ_DEVICES, &self.ax.devices);
    }

    /// Effect changed: tell the engine, remember when asked (the caller tells the UI).
    fn apply_effect(&mut self) {
        self.sink.send(PlayerCommand::SetEffect(self.ax.effect));
        if self.ax.remember_tune {
            self.persist_setting(flowy_store::keys::AUDIO_EFFECT, &self.ax.effect);
        }
    }

    fn send_tune(&mut self) {
        self.engine_tuned |= !self.ax.tune.is_identity();
        self.sink.send(tune_command(&self.ax.tune));
    }

    fn shared_tune(&self) -> bool {
        self.shared_playback || self.hosting
    }

    /// What a stored trim means for a song of `duration_ms`: `None` when it is broken, cuts
    /// nothing or leaves less than [`MIN_TRIMMED_MS`].
    fn valid_song_trim(
        trim: flowy_store::SongTrim,
        duration_ms: u64,
    ) -> Option<flowy_store::SongTrim> {
        let end_ms = match trim.end_ms {
            // Metadata durations are rounded: a little past them is still "to the end".
            Some(end) if end > duration_ms.saturating_add(2_000) => return None,
            end => end.filter(|end| *end < duration_ms),
        };
        let left = end_ms.unwrap_or(duration_ms).checked_sub(trim.start_ms)?;
        (left >= MIN_TRIMMED_MS && (trim.start_ms > 0 || end_ms.is_some())).then_some(
            flowy_store::SongTrim {
                start_ms: trim.start_ms,
                end_ms,
            },
        )
    }

    /// The duration of `track`: what the engine reports for the current one.
    fn trim_duration(&self, track: &Track) -> Option<u64> {
        let heard = self
            .queue
            .current()
            .is_some_and(|current| track_key(current) == track_key(track))
            .then_some(self.duration_ms)
            .flatten();
        // A length heard before beats the metadata a new play starts with.
        self.trim_lengths
            .get(&track_key(track))
            .copied()
            .or(heard)
            .or(track.duration_ms)
            .filter(|d| *d > 0)
    }

    /// The chosen other recording that plays instead of `track`, if one does (a downloaded
    /// copy of the original wins over it).
    fn playing_alternative(&self, track: &Track) -> Option<flowy_store::Alternative> {
        let alt = self.store.alternative(&track.provider, &track.id)?;
        let downloaded_original = self
            .media
            .as_ref()
            .and_then(|m| m.lookup(track))
            .is_some_and(|hit| {
                self.store
                    .audio_cache_get(&hit.key.stem())
                    .is_some_and(|r| r.pinned)
            });
        (!downloaded_original).then_some(alt)
    }

    /// What a trim is bound to: another recording has another timeline.
    fn recording_of(&self, track: &Track) -> String {
        self.playing_alternative(track)
            .map_or_else(String::new, |a| format!("{}:{}", a.provider, a.id))
    }

    /// The saved trim of `track`, whether or not it applies right now.
    fn saved_song_trim(&self, track: &Track) -> Option<flowy_store::SongTrim> {
        let trim = self
            .store
            .song_trim(&track.provider, &track.id, &self.recording_of(track))
            .ok()
            .flatten()?;
        Self::valid_song_trim(trim, self.trim_duration(track)?)
    }

    /// The trim `track` plays with: none in a shared session.
    fn song_trim_for(&self, track: &Track) -> Option<flowy_store::SongTrim> {
        if self.shared_tune() {
            return None;
        }
        self.saved_song_trim(track)
    }

    fn current_trim(&self) -> Option<flowy_store::SongTrim> {
        self.queue
            .current()
            .and_then(|track| self.song_trim_for(track))
    }

    fn trim_start(&self) -> u64 {
        self.current_trim().map_or(0, |t| t.start_ms)
    }

    /// Where the current pass of the track ends: the trimmed end while playback is before it
    /// (and no A-B loop reaches beyond it), else the duration.
    fn end_ms(&self) -> Option<u64> {
        self.current_trim()
            .and_then(|t| t.end_ms)
            .filter(|end| {
                self.position_ms <= *end && self.ax.loop_ab.range().is_none_or(|(_, b)| b < *end)
            })
            .or(self.duration_ms)
    }

    /// Tells the engine the end cut of the current stream; `force` also says "none".
    fn send_trim(&self, force: bool) {
        let end_ms = self.current_trim().and_then(|t| t.end_ms);
        if force || end_ms.is_some() {
            self.sink.send(PlayerCommand::SetTrim {
                load: self.cur_load,
                end_ms,
            });
        }
    }

    fn send_next_trim(&mut self, id: u64, track: &Track) {
        let trim = self.song_trim_for(track);
        if trim.is_some() || self.next_trimmed == id {
            self.next_trimmed = id;
            self.sink.send(PlayerCommand::SetNextTrim {
                id,
                start_ms: trim.map_or(0, |t| t.start_ms),
                end_ms: trim.and_then(|t| t.end_ms),
            });
        }
    }

    fn refresh_next_song_trim(&mut self) {
        if let Some(id) = self.engine_next()
            && let Some(track) = self.preload_track(id).cloned()
        {
            self.send_next_trim(id, &track);
        }
    }

    /// The UI hears of the trim only when it changes (most songs have none).
    fn sync_trim_view(&self) {
        if self.trim_shown.get() != (self.current_trim(), !self.shared_tune()) {
            self.emit_audio_settings();
        }
    }

    fn set_song_trim_boundary(&mut self, start: bool) {
        let Some(track) = self.queue.current().cloned() else {
            return;
        };
        if self.shared_tune() {
            return;
        }
        let Some(duration) = self.trim_duration(&track) else {
            self.toast("Şarkının süresi bilinmediği için kırpma ayarlanamıyor");
            return;
        };
        let at = self.snapshot_position().min(duration);
        let mut trim = self.current_trim().unwrap_or_default();
        if start {
            trim.start_ms = at;
        } else {
            // At the very end there is nothing to cut.
            trim.end_ms = (at.saturating_add(500) < duration).then_some(at);
        }
        let empty = trim.start_ms == 0 && trim.end_ms.is_none();
        if !empty && Self::valid_song_trim(trim, duration).is_none() {
            self.toast("Kırpmada en az 10 saniye müzik kalmalı");
            return;
        }
        let recording = self.recording_of(&track);
        let saved = if empty {
            self.store
                .forget_song_trim(&track.provider, &track.id, &recording)
        } else {
            self.store
                .set_song_trim(&track.provider, &track.id, &recording, trim)
        };
        if saved.is_err() {
            self.toast("Şarkı kırpması kaydedilemedi");
            return;
        }
        self.song_trim_changed();
    }

    fn reset_song_trim(&mut self) {
        let Some(track) = self.queue.current() else {
            return;
        };
        if self.shared_tune() {
            return;
        }
        if self
            .store
            .forget_song_trim(&track.provider, &track.id, &self.recording_of(track))
            .is_err()
        {
            self.toast("Şarkı kırpması sıfırlanamadı");
            return;
        }
        self.song_trim_changed();
    }

    /// Keeps the listen's measure in step with the trim (`trim_shown` is current here).
    fn note_trim_length(&mut self) {
        let duration = self.duration_ms;
        let length = self
            .trim_shown
            .get()
            .0
            .and_then(|t| t.end_ms.or(duration)?.checked_sub(t.start_ms));
        if let Some(current) = self.queue.current()
            && let Some(l) = &mut self.listen
            && track_key(&l.track) == track_key(current)
        {
            l.length_ms = length;
        }
    }

    fn shown_trim_end(&self) -> Option<u64> {
        self.trim_shown.get().0.and_then(|t| t.end_ms)
    }

    /// A moved end cut makes what was prepared for the old end stale: the engine asks again
    /// near the new one. A crossfade that already runs is left alone.
    fn rearm_near_end(&mut self, end_before: Option<u64>) {
        if end_before != self.current_trim().and_then(|t| t.end_ms)
            && self.near_end_seen
            && self.incoming.is_none()
        {
            self.near_end_seen = false;
            self.clear_preload();
        }
    }

    /// The engine reported a duration metadata did not have or had wrong. A play that began
    /// at the start of the song (and has hardly been heard) moves to where the trim, judged
    /// against the real length, says: to the trimmed start, or back to 0 when it no longer fits.
    fn trim_duration_learned(&mut self) {
        if !self.from_start || self.listened_ms >= 5_000 || self.pending_seek.is_some() {
            return;
        }
        let wanted = self.trim_start();
        if wanted != self.applied_start && (wanted == 0 || self.position_ms < wanted) {
            self.applied_start = wanted;
            self.seek_engine(wanted);
        }
    }

    /// Keeps the real length of a trimmed song for its later plays.
    fn remember_trim_length(&mut self) {
        if let Some(track) = self.queue.current()
            && let Some(d) = self.duration_ms
            && matches!(
                self.store
                    .song_trim(&track.provider, &track.id, &self.recording_of(track)),
                Ok(Some(_))
            )
        {
            self.trim_lengths.insert(track_key(track), d);
        }
    }

    fn song_trim_changed(&mut self) {
        let end_before = self.shown_trim_end();
        self.send_trim(true);
        self.rearm_near_end(end_before);
        // The same song may be preloaded again (repeat).
        if let Some(id) = self.engine_next() {
            self.next_trimmed = id;
        }
        self.refresh_next_song_trim();
        // An end-of-track fade was timed for the old end; the next position arms it again.
        if self.sleep.is_end_of_track() {
            self.cancel_sleep_fade();
        }
        self.emit_audio_settings();
        self.note_trim_length();
        self.refresh_beat_cue();
    }

    fn listen_to_song_trim(&mut self) {
        if let Some(trim) = self.current_trim() {
            self.seek(trim.start_ms);
            self.request_playing(true);
        }
    }

    fn begin_song_tune(&mut self, track: Option<&Track>) {
        let stored = track.and_then(|t| self.stored_tune(t));
        self.ax.begin_song(stored);
        if self.shared_tune() {
            self.ax.tune = flowy_audio::Tune::default();
        }
    }

    /// Re-read the active song without persisting a session override or an imported value.
    fn refresh_session_tune(&mut self) {
        let track = self.queue.current().cloned();
        // Read first: clearing the A-B loop already tells the UI the new end.
        let end_before = self.shown_trim_end();
        self.begin_song_tune(track.as_ref());
        if self.shared_tune() && !self.ax.loop_ab.is_empty() {
            self.ax.loop_ab.clear();
            self.apply_loop();
        }
        // Entering or leaving a session takes the trim off or puts it back.
        if track
            .as_ref()
            .is_some_and(|t| self.saved_song_trim(t).is_some())
        {
            self.send_trim(true);
            self.rearm_near_end(end_before);
        }
        if let Some(id) = self.engine_next()
            && self
                .preload_track(id)
                .is_some_and(|t| self.saved_song_trim(t).is_some())
        {
            self.next_trimmed = id;
        }
        self.refresh_next_song_trim();
        self.update_playback_tune();
        self.emit_audio_settings();
        self.note_trim_length();
        self.refresh_beat_cue();
    }

    /// A shared session uses normal speed and pitch. An import preview uses the general values.
    fn stored_tune(&self, track: &Track) -> Option<flowy_audio::Tune> {
        if self.shared_tune() || self.preview.is_some() {
            return None;
        }
        let t = self.store.song_tune(&track.provider, &track.id).ok()??;
        Some(
            flowy_audio::Tune {
                speed: t.speed,
                pitch_semitones: t.pitch_semitones,
                preserve_pitch: t.preserve_pitch,
            }
            .sanitized(),
        )
    }

    /// Tells the engine what preload `id` plays with, unless it is what the engine would use
    /// anyway (the current track's values) and nothing else was said before.
    fn send_next_tune(&mut self, id: u64, track: &Track) {
        let stored = self.stored_tune(track);
        let tune = if self.shared_tune() {
            flowy_audio::Tune::default()
        } else {
            stored.unwrap_or(self.ax.song.general)
        };
        if stored.is_some() || tune != self.ax.tune || self.next_tuned == id {
            self.next_tuned = id;
            self.engine_tuned = true;
            self.sink.send(PlayerCommand::SetNextTune { id, tune });
        }
    }

    /// The user moved speed or pitch: the song's own values change, or the general ones.
    fn edit_tune(&mut self, tune: flowy_audio::Tune) {
        if self.queue.current().is_none() {
            self.ax.song.remembered = false;
        }
        self.ax.edit_tune(tune);
        if self.ax.song.remembered {
            self.save_song_tune();
        }
        self.apply_tune();
    }

    fn save_song_tune(&self) -> bool {
        let Some(track) = self.queue.current() else {
            return false;
        };
        let t = self.ax.tune;
        let saved = self.store.set_song_tune(
            &track.provider,
            &track.id,
            flowy_store::SongTune {
                speed: t.speed,
                pitch_semitones: t.pitch_semitones,
                preserve_pitch: t.preserve_pitch,
            },
        );
        if saved.is_err() {
            self.toast("Bu şarkının hızı kaydedilemedi");
        }
        saved.is_ok()
    }

    /// Remembers or forgets the playing song's values (the caller applies the result).
    fn set_song_tune(&mut self, on: bool) {
        if self.shared_tune() || self.preview.is_some() || on == self.ax.song.remembered {
            return;
        }
        if on {
            if self.save_song_tune() {
                self.ax.remember_song();
            }
        } else if let Some(track) = self.queue.current() {
            if self
                .store
                .forget_song_tune(&track.provider, &track.id)
                .is_err()
            {
                self.toast("Bu şarkının hızı unutulamadı");
                return;
            }
            self.ax.forget_song();
        }
    }

    /// Speed/pitch changed: tell the engine, remember when asked, tell the UI.
    fn apply_tune(&mut self) {
        self.update_playback_tune();
        if self.ax.remember_tune {
            self.persist_setting(flowy_store::keys::AUDIO_TUNE, &self.ax.song.general);
        }
        self.emit_audio_settings();
    }

    fn update_playback_tune(&mut self) {
        // Pin the successor before SetTune can propagate the current song's values to it.
        if let Some(id) = self.engine_next()
            && let Some(track) = self.preload_track(id).cloned()
        {
            self.send_next_tune(id, &track);
        }
        self.send_tune();
        // Listened time counts media seconds: the weight changes from now on.
        let now = (self.clock)();
        if let Some(s) = &mut self.listen {
            s.acc.set_speed(self.ax.tune.speed, now);
        }
        // A running end-of-track fade is wall-clock: re-position it for the new speed.
        if let SleepState::EndOfTrack {
            fade_total_ms: Some(total),
        } = self.sleep
            && let Some(end) = self.end_ms().filter(|d| *d > 0)
        {
            let left = self.wall_ms(end.saturating_sub(self.position_ms));
            if left > 0 {
                self.send_eot_fade(left.min(total), total);
            }
        }
    }

    fn apply_loop(&mut self) {
        let range = self.ax.loop_ab.range();
        self.sink.send(PlayerCommand::SetLoop(range));
        if range.is_some() {
            if self.sleep.is_end_of_track() {
                self.toast("Döngü açıkken “parça sonunda durdur” çalışmaz");
            }
        } else if self.ax.loop_ab.is_empty() {
            // Loop cleared: a segment around the current spot must not fire right away.
            self.skipper.note_manual_seek(self.position_ms);
        }
        self.emit_audio_settings();
    }

    fn save_eq_preset(&mut self, name: &str) {
        match self.ax.presets.save(name, self.eq.curve()) {
            Ok(id) => {
                self.persist_presets();
                if let Some(preset) = self.ax.presets.find(&id) {
                    self.eq = EqSettings {
                        enabled: true,
                        preset: preset.settings_id(),
                        preamp_db: preset.curve().preamp_db,
                        gains_db: preset.curve().gains_db,
                        custom: self.eq.custom,
                    };
                }
                self.apply_eq();
            }
            Err(e) => {
                self.toast(preset_error_text(e));
                self.emit_audio_settings();
            }
        }
    }

    fn audio_settings(&self) -> AudioSettings {
        let headphone_device = self.ax.device_key();
        let trim = (self.current_trim(), !self.shared_tune());
        self.trim_shown.set(trim);
        AudioSettings {
            eq: self.eq.clone(),
            headphone: self
                .ax
                .devices
                .headphones
                .get(&headphone_device)
                .cloned()
                .unwrap_or_default(),
            headphone_device,
            skip_silence: self.skip_silence,
            sleep_fade_secs: self.sleep_fade_secs,
            eq_per_device: self.ax.eq_per_device,
            eq_user_presets: self.ax.presets.0.clone(),
            crossfeed: self.ax.crossfeed,
            smart_transitions: self.ax.smart_transitions,
            beat_match: self.ax.beat_match,
            tune: self.ax.tune,
            song_tune: self.ax.song.remembered,
            effect: self.ax.effect,
            remember_tune: self.ax.remember_tune,
            loop_a_ms: self.ax.loop_ab.a_ms,
            loop_b_ms: self.ax.loop_ab.b_ms,
            song_trim: trim.0,
            song_trim_allowed: trim.1,
        }
    }

    fn emit_audio_settings(&self) {
        self.emit(CoreEvent::AudioSettings(self.audio_settings()));
    }

    fn headphone_params(&self) -> Option<&flowy_audio::ParametricParams> {
        self.ax
            .devices
            .headphones
            .active_params(&self.ax.device_key())
    }

    fn send_headphone_eq(&self) {
        let profile = self
            .headphone_params()
            .and_then(flowy_audio::FixedProfile::from_params);
        self.sink.send(PlayerCommand::SetHeadphoneEq(profile));
    }

    fn select_headphone_profile(&mut self, profile: flowy_audio::HeadphoneProfile) {
        if self
            .ax
            .devices
            .headphones
            .select(&self.ax.device_key(), profile)
        {
            self.apply_headphone_eq();
        } else {
            self.toast("Bu kulaklık profili uygulanamadı.");
        }
    }

    fn apply_headphone_eq(&self) {
        self.persist_device_eqs();
        self.send_headphone_eq();
        self.emit_audio_settings();
    }

    /// A manual tweak: the curve becomes the user's own ("Özel") and is enabled.
    fn set_custom_curve(&mut self, curve: EqParams) {
        self.eq = EqSettings::custom(curve);
        self.apply_eq();
    }

    /// Sends the equalizer to the engine, tells the UI and schedules a save (one write
    /// per burst of changes).
    fn apply_eq(&mut self) {
        self.eq = std::mem::take(&mut self.eq).sanitized();
        self.sink
            .send(PlayerCommand::SetEqualizer(self.eq.params()));
        if self.eq_save_at.is_none() {
            self.eq_save_at = Some(tokio::time::Instant::now() + EQ_SAVE_DELAY);
        }
        self.emit_audio_settings();
    }

    /// Writes a pending equalizer change (single record: curve and custom curve together).
    fn save_eq(&mut self) {
        if self.eq_save_at.take().is_none() {
            return;
        }
        if self
            .store
            .set(flowy_store::keys::AUDIO_EQ, &self.eq)
            .is_err()
        {
            self.toast("Ekolayzer ayarı kaydedilemedi");
        }
        if self.ax.eq_per_device {
            self.ax.devices.remember(&self.eq);
            self.persist_device_eqs();
        }
    }

    // ---- sleep timer ----------------------------------------------------------------------

    fn sleep_fade(&self) -> Duration {
        Duration::from_secs(self.sleep_fade_secs as u64)
    }

    fn fade_ms(&self) -> u64 {
        self.sleep_fade().as_millis() as u64
    }

    /// Announces the sleep timer: its kind and whether the countdown runs, then the remaining
    /// time (the last event, so listeners reading only `SleepTimerChanged` keep working).
    fn emit_sleep(&self, remaining: Option<u64>) {
        let end_of_track = self.sleep.is_end_of_track();
        let running = matches!(self.sleep, SleepState::At { since: Some(_), .. });
        self.emit(CoreEvent::SleepTimerMode {
            end_of_track,
            running,
        });
        self.emit(CoreEvent::SleepTimerChanged(remaining));
    }

    /// The sleep countdown runs only while audio is actually playing.
    fn sync_sleep(&mut self) {
        let running = self.state == PlaybackState::Playing && !self.buffering;
        if self.sleep.set_running(running, tokio::time::Instant::now()) {
            // Let the UI re-anchor its countdown (it stands still while paused).
            let rem = self.sleep.remaining_ms();
            self.emit_sleep(rem);
        }
    }

    /// Ends a running sleep fade (the engine restores the volume).
    fn cancel_sleep_fade(&mut self) {
        if self.sleep.is_fading() {
            self.sink.send(PlayerCommand::CancelFade);
        }
        match &mut self.sleep {
            SleepState::At { fading, .. } => *fading = false,
            SleepState::EndOfTrack { fade_total_ms } => *fade_total_ms = None,
            SleepState::Off => {}
        }
    }

    /// Leaves the timer off: undoes the end-of-track engine mode if it was set.
    fn clear_sleep(&mut self) {
        if self.sleep.is_end_of_track() {
            self.sink.send(PlayerCommand::SetStopAfterCurrent(false));
        }
        self.sleep = SleepState::Off;
    }

    fn set_sleep(&mut self, t: Option<SleepTimer>) {
        self.cancel_sleep_fade();
        let was_eot = self.sleep.is_end_of_track();
        let next = SleepState::from_timer(t);
        if was_eot && !next.is_end_of_track() {
            self.sink.send(PlayerCommand::SetStopAfterCurrent(false));
        }
        self.sleep = next;
        if was_eot
            && !self.sleep.is_end_of_track()
            && self.near_end_seen
            && self.engine_next().is_none()
        {
            // The preload dropped for the timer is needed again (a fresh request: results of
            // earlier ones are stale).
            self.request_preload();
        }
        match self.sleep {
            SleepState::Off => self.emit_sleep(None),
            SleepState::At { .. } => {
                self.sync_sleep();
                let rem = self.sleep.remaining_ms();
                self.emit_sleep(rem)
            }
            SleepState::EndOfTrack { .. } => {
                if !was_eot {
                    // The engine drops its next track and answers `PreloadFailed`, unless that
                    // track is already crossfading in: then the timer applies to it (see
                    // `on_track_ended`). Preload results still in flight are stale.
                    self.sink.send(PlayerCommand::SetStopAfterCurrent(true));
                    self.preload_epoch += 1;
                    self.preload_targets = Default::default();
                }
                let left = self
                    .end_ms()
                    .filter(|d| *d > 0)
                    .map(|d| d.saturating_sub(self.position_ms))
                    .unwrap_or(0);
                self.emit_sleep(Some(left));
                // Already inside the fade window: start now.
                self.end_of_track_fade(self.position_ms, self.position_ms, false);
            }
        }
    }

    /// The fade start or the (safety) deadline of a minutes timer was reached.
    fn on_sleep_wake(&mut self) {
        let now = tokio::time::Instant::now();
        if let SleepState::At {
            left,
            since,
            fading: false,
        } = self.sleep
            && let Some(rem) = self.sleep.remaining(now)
            && !rem.is_zero()
        {
            let left_ms = rem.as_millis().min(u32::MAX as u128) as u32;
            let total_ms = (self.fade_ms() as u32).max(left_ms);
            self.sink.send(PlayerCommand::FadeOut {
                left_ms,
                total_ms,
                pause_when_done: true,
            });
            self.sleep = SleepState::At {
                left,
                since,
                fading: true,
            };
            return;
        }
        self.on_sleep_fired();
    }

    /// Stops playback for the sleep timer (the fade has reached silence).
    fn on_sleep_fired(&mut self) {
        let fading = self.sleep.is_fading();
        self.clear_sleep();
        self.sink.send(PlayerCommand::Pause);
        if fading {
            // Paused at silence; the next Play fades back in.
            self.sink.send(PlayerCommand::CancelFade);
        }
        // A stream still being resolved must not start playing afterwards.
        self.sleep_stopped = true;
        self.emit_sleep(None);
    }

    /// End-of-track timer: fade out over the last seconds of the track, as heard. `prev` is
    /// the previous position; `jumped` (a new seek generation), a step back or a large step
    /// means a seek, and the fade is re-positioned.
    fn end_of_track_fade(&mut self, prev: u64, ms: u64, jumped: bool) {
        let SleepState::EndOfTrack { fade_total_ms } = self.sleep else {
            return;
        };
        if self.engine_next().is_some() {
            // The engine still holds a next track: either its `PreloadDropped` answer to the
            // timer is on the way (it re-arms this), or that track is crossfading in and the
            // timer applies to it instead.
            return;
        }
        let Some(end) = self.end_ms().filter(|d| *d > 0) else {
            return;
        };
        let left = self.wall_ms(end.saturating_sub(ms));
        // Positions arrive every ~100 ms: a larger step is a jump too.
        let seeked = jumped || ms < prev || ms - prev > SEEK_JUMP_MS;
        match fade_total_ms {
            None => {
                let fade_ms = self.fade_ms();
                if left > 0 && left <= fade_ms && self.state == PlaybackState::Playing {
                    // Armed inside the window (`prev == ms`): fade over what is left, no jump.
                    // Otherwise the curve is the full fade, positioned at `left`.
                    let total = if prev == ms { left } else { fade_ms };
                    self.send_eot_fade(left, total);
                }
            }
            Some(total) => {
                if seeked {
                    if left > 0 && left <= total {
                        self.send_eot_fade(left, total);
                    } else if left > total {
                        // Seeked back out of the fade window.
                        self.cancel_sleep_fade();
                    }
                }
            }
        }
    }

    /// Media milliseconds as the listener's clock counts them (the fade runs on wall time).
    fn wall_ms(&self, media_ms: u64) -> u64 {
        (media_ms as f64 / f64::from(self.ax.tune.speed.max(0.1))) as u64
    }

    fn send_eot_fade(&mut self, left: u64, total: u64) {
        self.sink.send(PlayerCommand::FadeOut {
            left_ms: left.min(u32::MAX as u64) as u32,
            total_ms: total.min(u32::MAX as u64) as u32,
            pause_when_done: false,
        });
        self.sleep = SleepState::EndOfTrack {
            fade_total_ms: Some(total),
        };
    }

    // ---- track flow -----------------------------------------------------------------------

    /// Skips to the next queue track and loads it (stops at the end of the queue). Returns
    /// whether there was a next track.
    fn advance(&mut self) -> bool {
        // Manual skips (and unplayable-track skips) ignore Repeat One.
        match self.queue.skip() {
            Some(_) => {
                self.enter_current(true);
                true
            }
            None => {
                self.sink.send(PlayerCommand::Stop);
                self.reset_preload();
                self.state = PlaybackState::Stopped;
                self.clear_desired();
                self.emit_now_playing();
                false
            }
        }
    }

    /// The engine holds no stream of the current track (yet): its events are ignored until a
    /// `Load` of this track is acknowledged.
    fn stream_pending(&mut self) {
        self.engine_ready = false;
        self.cur_load = 0;
    }

    /// Whether an engine event tagged `id` is about the current track's stream. Nothing is
    /// current while the stream is still pending (`cur_load` 0), and an id of 0 matches nothing.
    fn is_current_stream(&self, id: u64) -> bool {
        id != 0 && id == self.cur_load
    }

    /// A failure of stream `id`, which is not the current track's: a preload that already took
    /// over in the mixer (gapless or crossfade) but is not heard yet. It is that track's
    /// failure, never the heard one's. Anything else is a late echo and changes nothing.
    fn on_successor_failure(&mut self, id: u64) {
        let Some(track) = self.preload_track(id).cloned() else {
            return;
        };
        self.forget_preload(id);
        self.preloads.retain(|p| p.0 != id);
        self.preload_targets[0] = None;
        // Its resolved URL may be the dead one: the transition resolves it afresh.
        let key = track_key(&track);
        for slot in self.resolved_ahead.iter_mut() {
            if slot.as_ref().is_some_and(|(k, _)| *k == key) {
                *slot = None;
            }
        }
        self.memo.remove(&key);
        if is_local(&track) {
            self.failed_local.insert(key);
        }
        // The engine stopped on the failure; the heard track's tail is still queued.
        if self.last_active == PlaybackState::Playing {
            self.sink.send(PlayerCommand::Play);
        }
    }

    /// The queue's current track just became the playing one: reset per-track state, announce
    /// it, fetch lyrics, and (if `load`) resolve and load its stream.
    fn enter_current(&mut self, load: bool) {
        self.enter_current_with(load, true);
    }

    /// Whether playback is (or is about to be) on, counting a request the engine has not
    /// confirmed yet.
    fn effective_playing(&mut self) -> bool {
        if self
            .desired_at
            .is_some_and(|at| at.elapsed() > Duration::from_secs(15))
        {
            self.desired_playing = None;
        }
        self.desired_playing
            .unwrap_or(self.state == PlaybackState::Playing)
    }

    fn set_desired(&mut self, want: bool) {
        self.desired_playing = Some(want);
        self.desired_at = Some(Instant::now());
    }

    fn clear_desired(&mut self) {
        self.desired_playing = None;
        self.desired_at = None;
    }

    /// Idempotent Play (`want`) / Pause: acts only when the *desired* state changes and sends
    /// the explicit engine command, so Play, Pause, Play in quick succession ends playing even
    /// while the engine's confirmations are delayed. A repeated Play while a stopped track is
    /// still resolving does not start a second load.
    fn request_playing(&mut self, want: bool) {
        if self.effective_playing() == want {
            return;
        }
        if self.paused_resolve {
            // No Load has reached the engine yet: the local toggle path remembers the request.
            self.toggle_by_state();
            return;
        }
        match self.state {
            PlaybackState::Stopped => {
                if want && self.queue.current().is_some() {
                    self.restored_awaiting_play = false;
                    self.skips = 0;
                    self.enter_current_at(true, true, self.failed_at_ms.unwrap_or(0));
                    self.set_desired(true);
                } else if !want && self.desired_playing == Some(true) {
                    // Autoplay is still resolving: the tap cancels it (the load arrives paused);
                    // the next toggle plays again.
                    self.autoplay_cancelled = true;
                    self.set_desired(false);
                    self.emit_now_playing();
                }
            }
            PlaybackState::Playing | PlaybackState::Paused => {
                if want {
                    self.restored_awaiting_play = false;
                    self.sink.send(PlayerCommand::Play);
                } else {
                    self.sink.send(PlayerCommand::Pause);
                }
                self.set_desired(want);
            }
        }
    }

    /// `TogglePlay`: toggles the desired state when one is pending, else acts on the current
    /// state (desktop behaviour for a single toggle is unchanged).
    fn toggle_play(&mut self) {
        if self.desired_playing.is_some() {
            let now = self.effective_playing();
            // `effective_playing` may have expired the desire.
            if self.desired_playing.is_some() {
                self.request_playing(!now);
                return;
            }
        }
        self.toggle_by_state();
    }

    fn toggle_by_state(&mut self) {
        match self.state {
            PlaybackState::Playing if self.paused_resolve => {
                self.pending_play = false;
                self.state = PlaybackState::Paused;
                self.emit_now_playing();
            }
            PlaybackState::Paused if self.paused_resolve => {
                self.restored_awaiting_play = false;
                self.pending_play = true;
                self.state = PlaybackState::Playing;
                self.emit_now_playing();
            }
            PlaybackState::Playing => {
                self.sink.send(PlayerCommand::Pause);
                self.set_desired(false);
            }
            PlaybackState::Paused => {
                self.restored_awaiting_play = false;
                self.sink.send(PlayerCommand::Play);
                self.set_desired(true);
            }
            PlaybackState::Stopped => {
                if self.queue.current().is_some() {
                    self.restored_awaiting_play = false;
                    // A manual retry starts a fresh run of skips.
                    self.skips = 0;
                    self.enter_current_at(true, true, self.failed_at_ms.unwrap_or(0));
                    self.set_desired(true);
                }
            }
        }
    }

    fn enter_current_with(&mut self, load: bool, autoplay: bool) {
        self.enter_current_at(load, autoplay, 0);
    }

    fn play_single(&mut self, track: Track, ms: u64, playing: bool) {
        self.prepare_play_context();
        self.queue.set_context(vec![track], 0, QueueSource::Single);
        self.smart_context_changed();
        self.enter_current_at(true, playing, ms);
    }

    /// "Bu cihazda devam et": the handed queue in its order, the start track at `ms`. Blocked
    /// songs and hidden artists are skipped like in any context (the start moves on, and then
    /// starts from the beginning). Returns whether a queue was taken (false: nothing playable).
    fn play_handoff(
        &mut self,
        tracks: Vec<Track>,
        start: usize,
        ms: u64,
        playing: bool,
        repeat: RepeatMode,
        ack: Option<&crate::state::HandoffAck>,
    ) -> bool {
        if start >= tracks.len() {
            return false;
        }
        let hidden = self.hidden_set();
        let start_key = track_key(&tracks[start]);
        let (tracks, start) = Self::without_hidden_artists(tracks, start, &hidden);
        let Some((tracks, start)) = self.playable_context(tracks, start) else {
            self.toast("Sırada çalınabilir şarkı yok");
            return false;
        };
        // The position only belongs to the track the other device was playing.
        let ms = if track_key(&tracks[start]) == start_key {
            ms
        } else {
            0
        };
        // Everything above only prepared (store reads); this is the last decision before the
        // queue changes: permission, deadline and the sender's patience in one step.
        if ack.is_some_and(|a| !(a.commit)()) {
            return false;
        }
        self.prepare_play_context();
        // The handed queue is already in the other device's play order: shuffle goes off
        // before the context is built so nothing reorders it.
        self.queue.set_shuffle_flag(false);
        self.queue
            .set_shared_context(tracks, start, QueueSource::Single, None);
        self.queue.restore_from_source(&[]);
        self.queue.set_repeat(repeat);
        self.queue.set_smart(false);
        self.smart_reset();
        self.enter_current_at(true, playing, ms);
        true
    }

    fn prepare_play_context(&mut self) {
        self.restored_awaiting_play = false;
        self.preview = None;
        self.finish_listen(EndedReason::Skipped);
        self.radio_epoch += 1;
        self.skips = 0;
        self.failed_local.clear();
    }

    fn enter_current_at(&mut self, load: bool, autoplay: bool, start_ms: u64) {
        let Some(track) = self.queue.current().cloned() else {
            return;
        };
        if self.queue.current_recommended() {
            // Played now: no longer "placed but unplayed", so a context switch keeps it seen.
            self.untrack_placed(&track_key(&track));
        }
        if self.private_session && self.preview.is_none() {
            self.rec_private_recent
                .insert(track_key(&track), now_unix());
        }
        self.paused_resolve = false;
        self.pending_play = false;
        self.clear_desired();
        // Normally already flushed with a precise reason by the caller.
        self.finish_listen(EndedReason::Skipped);
        self.cur_taste_off = self.current_taste_off();
        // An end-of-track fade belongs to the track that is being left.
        if self.sleep.is_end_of_track() {
            self.cancel_sleep_fade();
        }
        self.listen = Some(ListenSession {
            track: track.clone(),
            started_at_ms: flowy_store::unix_now_ms(),
            utc_offset_min: flowy_store::local_utc_offset_min(),
            acc: ListenAccumulator::default(),
            // Previews (playlist import) never reach the listening statistics.
            private: self.private_session || self.preview.is_some(),
            audible: false,
            taste_off: self.cur_taste_off,
            length_ms: None,
            source: self
                .queue
                .current_from_source()
                .then(|| self.queue.source().and_then(QueueSource::played_key))
                .flatten(),
        });
        let shown = (self.ax.tune, self.ax.song.remembered);
        self.begin_song_tune(Some(&track));
        // The engine already plays a track that took over (`load` false) with these values; a
        // slider moved around the hand-over is settled here. A load sends them itself.
        if !load && self.engine_tuned {
            self.send_tune();
        }
        if shown != (self.ax.tune, self.ax.song.remembered) {
            self.emit_audio_settings();
        }
        if let Some(l) = &mut self.listen {
            l.acc.set_speed(self.ax.tune.speed, 0);
        }
        self.track_gen += 1;
        self.load_gen += 1;
        if !self.ax.loop_ab.is_empty() {
            self.ax.loop_ab.clear();
            self.sink.send(PlayerCommand::SetLoop(None));
            self.emit_audio_settings();
        }
        self.pending_seek = None;
        self.last_pos = 0;
        self.listened_ms = 0;
        self.recorded = false;
        self.private_play = self.private_session;
        self.duration_ms = track.duration_ms;
        self.from_start = start_ms == 0;
        let trimmed = if self.from_start {
            self.trim_start()
        } else {
            0
        };
        let start_ms = start_ms.max(trimmed);
        self.applied_start = trimmed;
        // Never the previous song's place, also before the engine first reports one.
        self.position_ms = start_ms;
        if trimmed > 0 {
            self.last_pos = trimmed;
        }
        self.near_end_seen = false;
        self.reset_preload();
        self.preload_epoch += 1;
        self.preload_targets = Default::default();
        let autoplay = autoplay && !self.restored_awaiting_play;
        self.autoplay_cancelled = false;
        if autoplay {
            // Autoplay is a pending play request: a later toggle while it resolves cancels it.
            self.set_desired(true);
        }
        self.last_active = if autoplay {
            PlaybackState::Playing
        } else {
            self.state = PlaybackState::Paused;
            PlaybackState::Paused
        };
        self.liked = self
            .store
            .is_liked(&track.provider, &track.id)
            .unwrap_or(false);
        self.emit_now_playing();
        self.emit_queue();
        self.sync_trim_view();
        self.note_trim_length();
        self.emit(CoreEvent::Lyrics(None));
        self.spawn_lyrics(track.clone());
        self.sponsorblock_start(&track, start_ms);
        let preload_disk = self.preload_disk.take();
        self.disk_load = preload_disk.filter(|(k, _)| !load && *k == track_key(&track));
        self.engine_ready = !load;
        // No stream of the new current track exists yet (a take-over sets its id right after).
        self.cur_load = 0;
        self.deferred_seek = None;
        self.expiries = 0;
        self.failed_at_ms = None;
        self.played_since_expiry = 0;
        self.ttfa = Some((Instant::now(), "önyüklü"));
        if load {
            self.start_load(track, start_ms, autoplay);
        }
        self.smart_refill();
    }

    fn refresh_stream_quality(&mut self) {
        let quality = crate::network::stream_quality(&self.store);
        if self.last_stream_quality != quality {
            self.last_stream_quality = quality;
            self.memo.clear();
            self.clear_preload();
        }
    }

    fn take_resolved(&mut self, track: &Track) -> Option<AudioStream> {
        let key = track_key(track);
        self.resolved_ahead
            .iter_mut()
            .find(|entry| entry.as_ref().is_some_and(|(k, _)| *k == key))
            .and_then(Option::take)
            .map(|(_, stream)| stream)
            .filter(|stream| stream.expires_at.is_none_or(|t| t > now_unix()))
            .filter(|stream| self.audio_src.stream_usable(stream))
    }

    /// Sends the engine a load (through the cache entry `key` if any). A seek made while the
    /// track was resolving wins over `start_ms`, and a restored queue never starts by itself.
    fn dispatch_load(
        &mut self,
        stream: AudioStream,
        key: Option<CacheKey>,
        start_ms: u64,
        autoplay: bool,
    ) {
        if let Some(current) = self.queue.current() {
            let key = track_key(current);
            let from_cache = self.disk_load.as_ref().is_some_and(|(k, _)| *k == key);
            let info = crate::stream_info::StreamInfo::new(key, &stream, from_cache);
            self.remember_stream(info.clone());
            self.emit(CoreEvent::StreamInfo(info));
        }
        if let Some(track) = self.queue.current().cloned() {
            self.note_cached_stream(&track, &stream, key.as_ref());
        }
        self.failed_at_ms = None;
        // The load reaches the engine now: a later Play goes straight to it.
        self.paused_resolve = false;
        // A Load empties the engine's next slot (without an answer): forget its preloads.
        self.reset_preload();
        self.preload_targets = Default::default();
        // A start from the beginning is the trimmed start; a seek is the listener's own.
        let start_ms = if start_ms == 0 && self.pending_seek.is_none() {
            self.from_start = true;
            self.applied_start = self.trim_start();
            self.applied_start
        } else {
            start_ms
        };
        let start_ms = self.pending_seek.map_or(start_ms, |(_, ms)| ms);
        // After the sleep timer stopped playback nothing starts by itself (also loads that
        // need no resolve: disk cache, memoized or resolved-ahead streams).
        let autoplay = autoplay && !self.restored_awaiting_play && !self.sleep_stopped;
        // A fresh generation id, never reused: until the engine acknowledges exactly this id,
        // nothing it says belongs to the track being loaded. Load ids count down from the top
        // of the range and preload ids up from 1, so the two never meet (a preload that took
        // over becomes the current stream under its own id).
        let load = self.load_seq;
        self.load_seq -= 1;
        self.stream_pending();
        self.cur_load = load;
        if self.engine_tuned || !self.ax.tune.is_identity() {
            self.send_tune();
        }
        match key {
            Some(key) => self.sink.send(PlayerCommand::LoadCached {
                stream,
                key,
                start_ms,
                autoplay,
                id: load,
            }),
            None => self.sink.send(PlayerCommand::Load {
                stream,
                start_ms,
                autoplay,
                id: load,
            }),
        }
        // After the load: the engine forgets the old cut there.
        self.send_trim(false);
        if let Some((id, ms)) = self.pending_seek {
            self.sink.send(PlayerCommand::SeekTracked { ms, id, load });
        }
    }

    /// Loads `track`: straight from a complete cache file (no network at all), else with a
    /// still-valid memoized stream URL, else after resolving one.
    fn start_load(&mut self, track: Track, start_ms: u64, autoplay: bool) {
        self.refresh_stream_quality();
        if let Some(m) = self.media.clone()
            && let Some(hit) = m.lookup(&track)
        {
            self.ttfa = Some((Instant::now(), "disk"));
            m.touch(&hit.key);
            self.disk_load = Some((track_key(&track), hit.key.clone()));
            self.dispatch_load(hit.stream(), Some(hit.key), start_ms, autoplay);
            return;
        }
        self.disk_load = None;
        if let Some(stream) = self
            .take_resolved(&track)
            .or_else(|| self.memo_take(&track))
        {
            self.ttfa = Some((Instant::now(), "ağ, önceden çözülmüş"));
            let origin = self.private_epoch;
            self.send_load(&track, stream, start_ms, autoplay, origin);
            return;
        }
        // Known to be offline: go straight to the next cached track instead of waiting for
        // a resolve that cannot work.
        if self.known_offline() && !is_local(&track) && self.skip_to_cached(autoplay) {
            return;
        }
        self.ttfa = Some((Instant::now(), "ağ"));
        self.spawn_resolve(track, start_ms, autoplay);
    }

    /// A resolve failed for lack of connection within the last [`OFFLINE_RECHECK`].
    fn known_offline(&self) -> bool {
        self.offline_since
            .borrow()
            .is_some_and(|t| t.elapsed() < OFFLINE_RECHECK)
    }

    /// Short while offline is known; the full timeout again after [`OFFLINE_RECHECK`], so a
    /// slow but working connection is not mistaken for none for long.
    fn resolve_timeout(&self) -> Duration {
        if self.known_offline() {
            OFFLINE_RESOLVE_TIMEOUT
        } else {
            RESOLVE_TIMEOUT
        }
    }

    fn set_online(&mut self) {
        self.offline_since.send_replace(None);
        self.offline_notified = false;
        self.reset_unclear();
        self.sync_offline();
    }

    /// Tells the UI when offline mode starts or ends (dims tracks that are not downloaded).
    fn sync_offline(&mut self) {
        let offline = self.known_offline();
        if offline != self.offline_reported {
            self.offline_reported = offline;
            self.emit(CoreEvent::OfflineChanged(offline));
        }
    }

    fn reset_unclear(&mut self) {
        self.unclear_failures = 0;
        self.unclear_since = None;
        self.unclear_tracks.clear();
    }

    /// Records a failed resolve: a network error means offline at once; a timeout or an
    /// internal error (rustypipe panics when offline) only when it happens twice in a row, so
    /// one bad track does not hide the others for a minute.
    ///
    /// The count covers two different tracks within [`OFFLINE_RECHECK`]; any other kind of
    /// error (the provider answered) starts it over.
    fn note_resolve_failure(&mut self, kind: ErrorKind, track: &Track) {
        self.record_resolve_failure(kind, track);
        self.sync_offline();
    }

    fn record_resolve_failure(&mut self, kind: ErrorKind, track: &Track) {
        match kind {
            ErrorKind::Network => {
                self.offline_since.send_replace(Some(Instant::now()));
            }
            ErrorKind::Timeout | ErrorKind::Internal => {
                if self
                    .unclear_since
                    .is_some_and(|t| t.elapsed() >= OFFLINE_RECHECK)
                {
                    self.reset_unclear();
                }
                let key = track_key(track);
                if self.unclear_tracks.contains(&key) {
                    return;
                }
                self.unclear_tracks.push(key);
                self.unclear_since.get_or_insert_with(Instant::now);
                self.unclear_failures += 1;
                if self.unclear_failures >= 2 {
                    self.offline_since.send_replace(Some(Instant::now()));
                }
            }
            _ => self.reset_unclear(),
        }
    }

    /// Cache key of a resolved stream when played tracks are cached. `origin` is the
    /// `private_epoch` the stream was requested under.
    fn cache_key(&mut self, track: &Track, stream: &AudioStream, origin: u64) -> Option<CacheKey> {
        if is_local(track) {
            return None; // a local file is read in place, never copied into the cache
        }
        let m = self.media.as_ref().filter(|m| m.enabled())?;
        let key = CacheKey::new(&track.provider, &track.id, &format_of(&stream.url));
        // A corrupt file that is still open would be read again: play without the cache.
        if !m.usable(&key.stem()) {
            return None;
        }
        // The metadata behind the "Çevrimdışı hazır" list is history like any other: a private
        // session or a preview leaves none, nor does a request started in one. It is written
        // when the file is complete (it goes with the cached file when that is deleted).
        if !self.private_session
            && !self.private_play
            && self.preview.is_none()
            && origin == self.private_epoch
        {
            if m.lookup(track).is_some() {
                let _ = self.store.remember_cache_track(track);
            } else {
                if self.cache_meta.len() >= CACHE_META_PENDING {
                    self.cache_meta.clear();
                }
                self.cache_meta
                    .insert((track.provider.clone(), track.id.clone()), track.clone());
            }
        }
        Some(key)
    }

    fn send_load(
        &mut self,
        track: &Track,
        stream: AudioStream,
        start_ms: u64,
        autoplay: bool,
        origin: u64,
    ) {
        let key = self.cache_key(track, &stream, origin);
        self.dispatch_load(stream, key, start_ms, autoplay);
    }

    fn send_preload(&mut self, track: &Track, stream: AudioStream) {
        let key = self.cache_key(track, &stream, self.private_epoch);
        self.send_preload_cmd(track, stream, key);
    }

    /// Puts `track` into the engine's next slot under a fresh id (never reused).
    fn send_preload_cmd(&mut self, track: &Track, stream: AudioStream, key: Option<CacheKey>) {
        self.preload_seq += 1;
        let id = self.preload_seq;
        self.note_cached_stream(track, &stream, key.as_ref());
        match key {
            Some(key) => self
                .sink
                .send(PlayerCommand::PreloadCached { stream, key, id }),
            None => self.sink.send(PlayerCommand::Preload { stream, id }),
        }
        // Consecutive tracks of one album hand over gaplessly (smart or beat-matched
        // transitions).
        if (self.ax.smart_transitions || self.ax.beat_match)
            && let Some(current) = self.queue.current()
            && same_album(current, track)
        {
            self.sink.send(PlayerCommand::PreloadHint {
                id,
                same_album: true,
            });
        }
        self.preload_slot = Some(id);
        self.preloads.push((id, track.clone()));
        self.bind_preload_entry(id, track);
        self.send_next_tune(id, track);
        self.send_next_trim(id, track);
        self.send_beat_cue(id, track);
    }

    fn memo_fresh(stream: &AudioStream, at: Instant) -> bool {
        match stream.expires_at {
            Some(exp) => exp - now_unix() > MEMO_MARGIN_SECS,
            None => at.elapsed() < MEMO_UNDATED,
        }
    }

    /// A memoized, still-valid stream of `track` (used once).
    fn memo_take(&mut self, track: &Track) -> Option<AudioStream> {
        let (stream, at) = self.memo.remove(&track_key(track))?;
        (Self::memo_fresh(&stream, at) && self.audio_src.stream_usable(&stream)).then_some(stream)
    }

    fn memo_put(&mut self, track: &Track, stream: AudioStream) {
        self.memo.retain(|_, (s, at)| Self::memo_fresh(s, *at));
        if self.memo.len() >= MEMO_MAX
            && let Some(oldest) = self
                .memo
                .iter()
                .min_by_key(|(_, (_, at))| *at)
                .map(|(k, _)| k.clone())
        {
            self.memo.remove(&oldest);
        }
        self.memo.insert(track_key(track), (stream, Instant::now()));
    }

    /// Once the current track plays steadily, resolves the next track(s) and fetches their
    /// first chunk into the cache (also warming the connection to their host).
    fn maybe_prefetch(&mut self, ms: u64) {
        let Some(media) = self.media.clone() else {
            return;
        };
        if self.prefetched_gen == self.track_gen
            || ms < PREFETCH_AFTER_MS
            || self.buffering
            || self.state != PlaybackState::Playing
            || self.sleep.is_end_of_track()
            // "URL only" (the "Pil dostu" preset) means no audio bytes ahead of time.
            || self.preload_mode == PreloadMode::UrlOnly
        {
            return;
        }
        self.refresh_stream_quality();
        self.prefetched_gen = self.track_gen;
        let count = media.prefetch_mode().count();
        let current = self.queue.current().map(track_key);
        let upcoming: Vec<Track> = self
            .queue
            .upcoming()
            .into_iter()
            .filter(|t| Some(track_key(t)) != current)
            .take(count)
            .collect();
        let offline = self.known_offline();
        let timeout = self.resolve_timeout();
        for t in upcoming {
            // A local file needs no look-ahead (nothing to resolve or fetch).
            if is_local(&t) || media.lookup(&t).is_some() || offline {
                continue;
            }
            if let Some((s, at)) = self.memo.get(&track_key(&t))
                && Self::memo_fresh(s, *at)
                && self.audio_src.stream_usable(s)
            {
                let stream = s.clone();
                let key = self.cache_key(&t, &stream, self.private_epoch);
                self.sink.send(PlayerCommand::Prefetch { stream, key });
                continue;
            }
            let src = self.audio_src.clone();
            let tx = self.internal_tx.clone();
            let generation = self.track_gen;
            let alt_epoch = self.alt_epoch;
            let private_epoch = self.private_epoch;
            tokio::spawn(async move {
                let t2 = t.clone();
                let result =
                    guarded(async move { with_timeout(timeout, src.resolve_streams(&t2)).await })
                        .await;
                let _ = tx.send(Internal::Prefetched {
                    generation,
                    alt_epoch,
                    private_epoch,
                    track: t,
                    result,
                });
            });
        }
    }

    /// Offline: skips ahead to the next track that is fully cached. False if there is none.
    /// `autoplay` false: the skip comes from a paused load; the cached track loads paused.
    fn skip_to_cached(&mut self, autoplay: bool) -> bool {
        let Some(media) = self.media.clone() else {
            return false;
        };
        let mut probe = self.queue.clone();
        let limit = probe.manual_len() + probe.cycle_len();
        let mut found = false;
        for _ in 0..limit {
            match probe.skip() {
                Some(t)
                    if (is_local(&t) && !self.failed_local.contains(&track_key(&t)))
                        || (!is_local(&t) && media.lookup(&t).is_some()) =>
                {
                    found = true;
                    break;
                }
                Some(_) => {}
                None => break,
            }
        }
        if !found {
            return false;
        }
        self.finish_listen(EndedReason::Error);
        if !self.offline_notified {
            self.offline_notified = true;
            self.toast(OFFLINE_SKIP_MESSAGE);
        }
        self.queue = probe;
        self.enter_current_with(true, autoplay);
        true
    }

    fn spawn_resolve(&mut self, track: Track, start_ms: u64, autoplay: bool) {
        self.paused_resolve = !autoplay;
        self.pending_play = false;
        let src = self.audio_src.clone();
        let tx = self.internal_tx.clone();
        let epoch = self.load_gen;
        let private_epoch = self.private_epoch;
        let timeout = self.resolve_timeout();
        tokio::spawn(async move {
            let t2 = track.clone();
            let result =
                guarded(async move { with_timeout(timeout, src.resolve_streams(&t2)).await }).await;
            let _ = tx.send(Internal::Resolved {
                epoch,
                private_epoch,
                track,
                start_ms,
                autoplay,
                result,
            });
        });
    }

    /// The "other recording" choice of `track` changed. Streams resolved or cached for the old
    /// recording are dropped; the playing track continues from the same spot on the new one.
    fn alternative_changed(&mut self, track: Track) {
        self.alt_epoch += 1;
        self.prefetched_gen = u64::MAX;
        self.known_streams.retain(|s| s.key != track_key(&track));
        let key = track_key(&track);
        self.memo.remove(&key);
        self.trim_lengths.remove(&key);
        self.forget_beats(&track);
        for slot in self.resolved_ahead.iter_mut() {
            if slot.as_ref().is_some_and(|(k, _)| *k == key) {
                *slot = None;
            }
        }
        let mut kept_download = false;
        if let Some(m) = self.media.clone()
            && let Some(hit) = m.lookup(&track)
        {
            // A downloaded (pinned) file stays: it is the recording the user saved.
            if self
                .store
                .audio_cache_get(&hit.key.stem())
                .is_some_and(|r| r.pinned)
            {
                kept_download = true;
            } else {
                m.invalidate(&track.provider, &track.id, &hit.key.stem());
            }
        }
        if kept_download {
            self.toast("Bu şarkı indirilmiş: yeni kayıt, indirme kaldırılınca çalar");
        }
        let is_current = self
            .queue
            .current()
            .is_some_and(|c| track_key(c) == key && !kept_download);
        if is_current {
            let mut at_ms = self.snapshot_position();
            // A shorter recording must not start past its own end.
            if let Some(d) = self
                .store
                .alternative(&track.provider, &track.id)
                .and_then(|a| a.duration_ms)
                && at_ms + 2_000 >= d
            {
                at_ms = 0;
            }
            // A stopped or paused session stays silent; only a playing one carries on.
            let autoplay = self.state == PlaybackState::Playing;
            self.load_gen += 1;
            self.clear_preload();
            self.stream_pending();
            self.reset_preload();
            self.near_end_seen = false;
            self.last_pos = at_ms;
            self.position_ms = at_ms;
            self.from_start = at_ms == 0;
            self.applied_start = 0;
            // The old recording's length says nothing about this one.
            self.duration_ms = self
                .playing_alternative(&track)
                .and_then(|a| a.duration_ms)
                .or(track.duration_ms);
            self.sync_trim_view();
            self.note_trim_length();
            self.paused_resolve = !autoplay || self.restored_awaiting_play;
            self.disk_load = None;
            // Another recording has another timeline: its A-B points and skip segments
            // belong to the old one.
            if !self.ax.loop_ab.is_empty() {
                self.ax.loop_ab.clear();
                self.sink.send(PlayerCommand::SetLoop(None));
                self.emit_audio_settings();
            }
            self.sponsorblock_start(&track, at_ms);
            self.spawn_resolve(track, at_ms, autoplay);
        } else {
            // A preload of this track in the engine's next slot used the old recording.
            self.clear_preload();
            self.request_preload();
        }
    }

    /// Facts for the details panel: only local state, never the network.
    fn track_details(&self, track: &Track) -> crate::stream_info::TrackDetails {
        use crate::stream_info::{CacheDetails, TrackDetails, read_mp4_audio};
        let key = track_key(track);
        let row = self.store.audio_cache_find(&track.provider, &track.id);
        let audio = row.as_ref().and_then(|r| {
            let media = self.media.as_ref()?;
            let ck = CacheKey::new(&r.provider, &r.track_id, &r.format);
            read_mp4_audio(&media.complete_file(&ck))
        });
        TrackDetails {
            stream: self
                .known_streams
                .iter()
                .rev()
                .find(|s| s.key == key)
                .cloned(),
            cache: row.map(|r| CacheDetails {
                bytes: r.bytes,
                pinned: r.pinned,
                itag: r.format,
                loudness_db: r.loudness_db,
            }),
            audio,
            alternative: self.store.alternative(&track.provider, &track.id),
            import: self.store.import_match(&track.provider, &track.id),
            key,
        }
    }

    fn spawn_lyrics(&self, track: Track) {
        let epoch = self.track_gen;
        let key = track_key(&track);
        // Disk cache first (also the only source offline): a cached "not found" counts too.
        if let Some(cached) = crate::lyrics_cache::load(&self.store, &track) {
            let _ = self.internal_tx.send(Internal::Lyrics {
                epoch,
                key: key.clone(),
                lyrics: cached.clone(),
            });
            if let Some(first) = cached
                && !first.has_words()
                && !self.known_offline()
                && !crate::lyrics_cache::words_checked(&self.store, &track)
            {
                let Some(target_epoch) = reserve_lyrics_work(&self.lyrics_inflight, &key, epoch)
                else {
                    return;
                };
                let p = self.lyrics.clone();
                let tx = self.internal_tx.clone();
                let store = self.store.clone();
                let playback_gen = self.playback_gen.clone();
                let play_gen = playback_gen.load(AtomicOrdering::SeqCst);
                let offline_since = self.offline_since.subscribe();
                let inflight = self.lyrics_inflight.clone();
                let task_key = key.clone();
                tokio::spawn(async move {
                    if playback_gen.load(AtomicOrdering::SeqCst) == play_gen
                        && !known_offline_from(&offline_since)
                    {
                        enrich_lyrics(
                            p,
                            store,
                            tx,
                            target_epoch.clone(),
                            task_key.clone(),
                            track,
                            first,
                        )
                        .await;
                    }
                    finish_lyrics_work(&inflight, &task_key, &target_epoch);
                });
            }
            return;
        }
        if self.known_offline() {
            let _ = self.internal_tx.send(Internal::Lyrics {
                epoch,
                key,
                lyrics: None,
            });
            return;
        }
        let Some(target_epoch) = reserve_lyrics_work(&self.lyrics_inflight, &key, epoch) else {
            return;
        };
        let p = self.lyrics.clone();
        let tx = self.internal_tx.clone();
        let store = self.store.clone();
        let playback_gen = self.playback_gen.clone();
        let play_gen = playback_gen.load(AtomicOrdering::SeqCst);
        let offline_since = self.offline_since.subscribe();
        let inflight = self.lyrics_inflight.clone();
        let task_key = key.clone();
        tokio::spawn(async move {
            let done_inflight = inflight.clone();
            let done_key = task_key.clone();
            let done_epoch = target_epoch.clone();
            async move {
                let fetched = guarded({
                    let p = p.clone();
                    let track = track.clone();
                    async move { with_timeout(LYRICS_TIMEOUT, p.lyrics_checked(&track)).await }
                })
                .await;
                // A failed fetch (timeout, network, provider panic) is never cached.
                let lyrics = match fetched {
                    Ok((found, conclusive)) => {
                        // "None" after a partly failed lookup is not remembered (a source may have
                        // had the lyrics but was unreachable).
                        if found.is_some() || conclusive {
                            crate::lyrics_cache::save(&store, &track, found.as_ref());
                        }
                        found
                    }
                    Err(_) => None,
                };
                let _ = tx.send(Internal::Lyrics {
                    epoch: target_epoch.load(AtomicOrdering::SeqCst),
                    key: task_key.clone(),
                    lyrics: lyrics.clone(),
                });
                let Some(first) = lyrics else {
                    return;
                };
                if first.has_words()
                    || playback_gen.load(AtomicOrdering::SeqCst) != play_gen
                    || crate::lyrics_cache::words_checked(&store, &track)
                    || known_offline_from(&offline_since)
                {
                    return;
                }
                enrich_lyrics(
                    p,
                    store,
                    tx,
                    target_epoch.clone(),
                    task_key.clone(),
                    track,
                    first,
                )
                .await;
            }
            .await;
            finish_lyrics_work(&done_inflight, &done_key, &done_epoch);
        });
    }

    fn snapshot_queue(&self) -> Option<crate::state::QueueSnapshot> {
        let (queue, position_ms, private_play) = match &self.preview {
            Some(snap) => (&snap.queue, snap.position_ms, snap.private_play),
            None => (&self.queue, self.snapshot_position(), self.private_play),
        };
        let mut current = queue.current()?.clone();
        // A file opened from disk has no duration until the engine reads it: keep it so the
        // restored song shows its length before it plays.
        if self.preview.is_none()
            && current.provider == crate::local::LOCAL_PROVIDER
            && current.duration_ms.is_none()
        {
            current.duration_ms = self.duration_ms.filter(|d| *d > 0);
        }
        let mut tracks = vec![current];
        let (current_own, upcoming_own) = queue.from_source_flags();
        let mut from_source = vec![current_own];
        // Smart-shuffle recommendations are not saved: they are not part of the playlist.
        let flags = queue.upcoming_recommended();
        for ((t, rec), own) in queue.upcoming().into_iter().zip(flags).zip(upcoming_own) {
            if !rec {
                tracks.push(t);
                from_source.push(own);
            }
        }
        // Gizli çalınmış parçanın konumu saklanmaz; yeniden açılışta baştan normal çalma olur.
        let position_ms = if self.private_session || private_play {
            0
        } else {
            position_ms
        };
        Some(crate::state::QueueSnapshot {
            tracks,
            source: queue.source().cloned().unwrap_or(QueueSource::Single),
            position_ms,
            from_source,
        })
    }

    /// Drops the preload requests in flight and asks the engine to empty its preload slots.
    /// The id records (`preload_slot`, `incoming`) change only when the engine answers with
    /// the matching id (`PreloadDropped`): a track already crossfading in is kept by the
    /// engine and still plays next.
    fn clear_preload(&mut self) {
        self.preload_epoch += 1;
        self.preload_targets = Default::default();
        self.resolved_ahead = Default::default();
        // The disk marker of a committed (crossfading) track stays valid.
        let incoming = self
            .incoming
            .and_then(|id| self.preload_track(id))
            .map(track_key);
        if incoming.is_none() || self.preload_disk.as_ref().map(|d| &d.0) != incoming.as_ref() {
            self.preload_disk = None;
        }
        self.sink.send(PlayerCommand::ClearPreload);
    }

    fn request_preload(&mut self) {
        self.refresh_stream_quality();
        // A track crossfading in is never replaced.
        if !self.near_end_seen
            || self.restored_awaiting_play
            || self.sleep.is_end_of_track()
            || self.incoming.is_some()
        {
            return;
        }
        let count = match self.preload_mode {
            PreloadMode::Off => 0,
            PreloadMode::UrlOnly | PreloadMode::FirstChunk => 1,
            PreloadMode::TwoTracks => 2,
        };
        for slot in 0..count {
            let Some(next) = self.queue.peek_ahead(slot) else {
                break;
            };
            let key = track_key(&next);
            if self.failed_local.contains(&key) {
                continue; // a failed local entry is not opened again by a preload
            }
            if self.preload_targets.iter().flatten().any(|k| *k == key) {
                continue;
            }
            if slot == 0
                && self
                    .preload_slot
                    .and_then(|id| self.preload_track(id))
                    .is_some_and(|t| track_key(t) == key)
            {
                // Already in the engine's next slot: one preload per track.
                self.preload_targets[slot] = Some(key);
                continue;
            }
            self.preload_targets[slot] = Some(key.clone());
            // A complete cache file needs no stream URL: only the engine's next slot uses it.
            if let Some(m) = self.media.clone()
                && let Some(hit) = m.lookup(&next)
            {
                if slot == 0 && self.preload_mode != PreloadMode::UrlOnly {
                    m.touch(&hit.key);
                    self.preload_disk = Some((key, hit.key.clone()));
                    self.send_preload_cmd(&next, hit.stream(), Some(hit.key));
                }
                continue;
            }
            if let Some(stream) = self.take_resolved(&next).or_else(|| self.memo_take(&next)) {
                self.preload_resolved(slot, &next, stream);
                continue;
            }
            if self.known_offline() && !is_local(&next) {
                continue; // TrackEnded then skips to the next cached track
            }
            let src = self.audio_src.clone();
            let tx = self.internal_tx.clone();
            let epoch = self.preload_epoch;
            let timeout = self.resolve_timeout();
            tokio::spawn(async move {
                let t2 = next.clone();
                let result =
                    guarded(async move { with_timeout(timeout, src.resolve_streams(&t2)).await })
                        .await;
                let _ = tx.send(Internal::Preload {
                    epoch,
                    slot,
                    track: next,
                    result,
                });
            });
        }
    }

    fn remember_stream(&mut self, info: crate::stream_info::StreamInfo) {
        self.known_streams.retain(|s| s.key != info.key);
        if self.known_streams.len() >= 16 {
            self.known_streams.remove(0);
        }
        self.known_streams.push(info);
    }

    fn preload_resolved(&mut self, slot: usize, track: &Track, stream: AudioStream) {
        let info = crate::stream_info::StreamInfo::new(track_key(track), &stream, false);
        self.remember_stream(info);
        if self.preload_mode != PreloadMode::UrlOnly {
            let cache = self.cache_key(track, &stream, self.private_epoch);
            if slot == 0 {
                self.send_preload(track, stream.clone());
            } else {
                let stream = stream.clone();
                self.sink.send(match cache {
                    Some(key) => PlayerCommand::PrimeCached { stream, key },
                    None => PlayerCommand::Prime { stream },
                });
            }
        }
        self.resolved_ahead[slot] = Some((track_key(track), stream));
    }

    /// Forgets every preload (new current track, Load, Stop or expiry reload).
    fn reset_preload(&mut self) {
        self.preloads.clear();
        self.preload_entries.clear();
        self.preload_slot = None;
        self.incoming = None;
        self.heard_successor = None;
    }

    /// The preload the engine will play after the current track, if any.
    fn engine_next(&self) -> Option<u64> {
        self.incoming.or(self.preload_slot)
    }

    fn preload_track(&self, id: u64) -> Option<&Track> {
        self.preloads.iter().find(|p| p.0 == id).map(|p| &p.1)
    }

    /// The engine no longer holds preload `id`; returns whether it was the one in use.
    fn forget_preload(&mut self, id: u64) -> bool {
        let mut hit = false;
        if self.preload_slot == Some(id) {
            self.preload_slot = None;
            hit = true;
        }
        if self.incoming == Some(id) {
            self.incoming = None;
            hit = true;
        }
        hit
    }

    /// Notes the queue row preload `id` stands for, when `track` is what plays next.
    fn bind_preload_entry(&mut self, id: u64, track: &Track) {
        let next = self.queue.peek_next();
        match self.queue.next_entry() {
            Some(entry)
                if next
                    .as_ref()
                    .is_some_and(|n| track_key(n) == track_key(track)) =>
            {
                self.preload_entries.insert(id, entry);
            }
            _ => {
                self.preload_entries.remove(&id);
            }
        }
    }

    /// Makes `t` (the track the engine moved on to) the queue's current track, even if the
    /// queue changed while it was crossfading in: its row `entry` is taken out of the upcoming
    /// list, or, when that row is gone, the first one with the same track.
    fn advance_to(&mut self, t: Track, entry: Option<u64>) {
        if entry.is_some_and(|e| self.queue.advance_to_entry(e)) {
            return;
        }
        let key = track_key(&t);
        if self.queue.peek_next().is_some_and(|n| track_key(&n) == key) {
            self.queue.next();
            return;
        }
        match self
            .queue
            .upcoming()
            .iter()
            .position(|u| track_key(u) == key)
        {
            Some(i) => self.queue.move_upcoming(i, 0),
            None => self.queue.add_next(t),
        }
        self.queue.skip();
    }

    /// The upcoming list changed: tell the UI and fix the engine's preload slot if needed.
    fn record_queue_edit(&mut self, before: Queue) {
        if before.revision() == self.queue.revision() {
            return;
        }
        if self.queue_edit_revision != before.revision() {
            self.queue_edit_undo.clear();
        }
        self.queue_edit_redo.clear();
        self.queue_edit_revision = self.queue.revision();
        self.queue_edit_undo.push((before, self.queue.clone()));
        if self.queue_edit_undo.len() > 32 {
            self.queue_edit_undo.remove(0);
        }
    }

    fn apply_queue_edit_history(&mut self, redo: bool) {
        if self.queue_edit_revision != self.queue.revision() {
            self.queue_edit_undo.clear();
            self.queue_edit_redo.clear();
            return;
        }
        let item = if redo {
            self.queue_edit_redo.pop()
        } else {
            self.queue_edit_undo.pop()
        };
        if let Some((before, after)) = item {
            self.queue
                .restore_edit(if redo { after.clone() } else { before.clone() });
            self.queue_edit_revision = self.queue.revision();
            if redo {
                self.queue_edit_undo.push((before, after));
            } else {
                self.queue_edit_redo.push((before, after));
            }
            self.queue_undos.clear();
            self.release_unplayed();
            self.queue_mutated();
        }
    }

    fn queue_mutated(&mut self) {
        self.emit_queue();
        if self.incoming.is_some() {
            // The crossfade has begun: that track plays next; the new order applies after it.
            return;
        }
        let held = self
            .preload_slot
            .and_then(|id| self.preload_track(id))
            .map(track_key);
        let slot0_stale =
            held.is_some() && held != self.queue.peek_ahead(0).as_ref().map(track_key);
        // The same track still plays next, maybe as another row (a copy queued by hand): the
        // preload now stands for that row.
        if !slot0_stale
            && let Some(id) = self.preload_slot
            && let Some(track) = self.preload_track(id).cloned()
        {
            self.bind_preload_entry(id, &track);
        }
        if slot0_stale
            || self.preload_targets.iter().enumerate().any(|(i, target)| {
                target.is_some() && *target != self.queue.peek_ahead(i).as_ref().map(track_key)
            })
        {
            // The engine's answer (`PreloadDropped`) empties `preload_slot`; a new preload
            // for the new next track replaces it right away.
            self.clear_preload();
        }
        self.request_preload();
    }

    fn on_unplayable(&mut self) {
        self.on_unplayable_with(true);
    }

    /// `autoplay` false: the failed load was a paused one (restored queue); the next track is
    /// loaded paused too, nothing starts playing by itself.
    fn on_unplayable_with(&mut self, autoplay: bool) {
        self.finish_listen(EndedReason::Error);
        self.skips += 1;
        if self.skips >= MAX_SKIPS {
            // One summary at the cap (the run's earlier skips stayed silent).
            self.toast("Çalınabilir şarkı bulunamadı");
            self.sink.send(PlayerCommand::Stop);
            self.stream_pending();
            self.state = PlaybackState::Stopped;
            self.clear_desired();
            self.emit_now_playing();
            return;
        }
        // Only the first skip of a run is announced.
        let reason = self.unplayable_reason.take();
        if self.skips == 1 {
            match reason {
                Some(r) => self.toast(&format!("{r}; sıradakine geçiliyor")),
                None => self.toast("Bu şarkı çalınamadı, sıradakine geçiliyor"),
            }
        }
        match self.skip_past_failed() {
            Some(_) => self.enter_current_with(true, autoplay),
            None => {
                self.sink.send(PlayerCommand::Stop);
                self.state = PlaybackState::Stopped;
                self.clear_desired();
                self.emit_now_playing();
            }
        }
    }

    /// Skips forward, passing over local entries that already failed in this context (a
    /// Repeat All queue must not come back to the same missing file). `None` at the end of the
    /// queue or when only failed entries are left.
    fn skip_past_failed(&mut self) -> Option<Track> {
        // Every entry of the queue exactly once, on a copy: with nothing playable the real
        // queue (and its history) is left untouched.
        let limit = self.queue.manual_len() + self.queue.cycle_len();
        let mut probe = self.queue.clone();
        for _ in 0..limit {
            let t = probe.skip()?;
            if !self.failed_local.contains(&track_key(&t)) {
                self.queue = probe;
                return Some(t);
            }
        }
        None
    }

    // ---- engine events --------------------------------------------------------------------

    fn on_player(&mut self, ev: PlayerEvent) {
        // Stream-tagged events are matched against generation ids before anything else.
        match &ev {
            PlayerEvent::LoadStarted { id } => {
                if self.is_current_stream(*id) {
                    self.engine_ready = true;
                }
                return;
            }
            PlayerEvent::StreamExpired { id, .. } | PlayerEvent::Error { id, .. }
                if !self.is_current_stream(*id) =>
            {
                self.on_successor_failure(*id);
                return;
            }
            _ => {}
        }
        if !self.engine_ready
            && matches!(
                ev,
                PlayerEvent::State(PlaybackState::Stopped)
                    | PlayerEvent::Position { .. }
                    | PlayerEvent::PositionAfterSeek { .. }
                    | PlayerEvent::NearEnd { .. }
                    | PlayerEvent::TakeOver { .. }
                    | PlayerEvent::TrackEnded
                    | PlayerEvent::StreamExpired { .. }
                    | PlayerEvent::Error { .. }
            )
        {
            return;
        }
        match ev {
            PlayerEvent::State(s) => {
                if self.desired_playing == Some(s == PlaybackState::Playing)
                    || s == PlaybackState::Stopped
                {
                    self.clear_desired();
                }
                self.state = s;
                if s != PlaybackState::Stopped {
                    self.last_active = s;
                }
                self.emit_now_playing();
            }
            PlayerEvent::Position {
                ms,
                duration_ms,
                seek_gen,
            } => self.on_position(ms, duration_ms, seek_gen),
            PlayerEvent::PositionAfterSeek {
                id,
                load,
                ms,
                duration_ms,
                seek_gen,
            } => {
                if load == self.cur_load
                    && self.pending_seek.is_some_and(|(pending, _)| pending == id)
                {
                    self.pending_seek = None;
                }
                self.on_position(ms, duration_ms, seek_gen);
                #[cfg(target_os = "linux")]
                if load == self.cur_load {
                    self.emit(CoreEvent::Seeked { ms });
                }
            }
            PlayerEvent::NearEnd { .. } => {
                self.near_end_seen = true;
                self.request_preload();
            }
            // Only a preload this core still holds counts; any other id (forgotten, replaced)
            // is recorded as "something unknown took over", never as the engine's next slot.
            PlayerEvent::TakeOver { id } => {
                self.heard_successor = Some(if self.preload_track(id).is_some() {
                    id
                } else {
                    0
                })
            }
            PlayerEvent::Loaded { id } => {
                // The file really opened: it is no longer a failed entry.
                if self.is_current_stream(id)
                    && let Some(c) = self.queue.current().filter(|t| is_local(t))
                {
                    self.failed_local.remove(&track_key(c));
                }
            }
            PlayerEvent::SeekDeferred { id, load } => {
                if self.is_current_stream(load)
                    && let Some((pending, ms)) = self.pending_seek
                    && pending == id
                    && let Some(c) = self.queue.current()
                {
                    self.deferred_seek = Some((ms, track_key(c)));
                }
            }
            // The device is the engine's own business (it retries); no track is at fault.
            PlayerEvent::DeviceError { .. } => {}
            PlayerEvent::TrackEnded => self.on_track_ended(),
            PlayerEvent::StreamExpired { at_ms, .. } => {
                let Some(track) = self.queue.current().cloned() else {
                    return;
                };
                self.memo.remove(&track_key(&track));
                self.load_gen += 1;
                self.clear_preload();
                self.stream_pending();
                self.reset_preload();
                self.near_end_seen = false;
                self.last_pos = at_ms;
                self.position_ms = at_ms;
                let autoplay = self.last_active != PlaybackState::Paused;
                self.paused_resolve = !autoplay || self.restored_awaiting_play;
                // A persistent 403/410 must not hammer the server: back off, then give up.
                let Some(&delay) = EXPIRY_BACKOFF.get(self.expiries) else {
                    let entered = self.track_gen;
                    self.on_unplayable();
                    // No other track to go on with: Play tries this spot again.
                    if entered == self.track_gen {
                        self.failed_at_ms = Some(at_ms);
                    }
                    return;
                };
                self.expiries += 1;
                self.played_since_expiry = 0;
                let tx = self.internal_tx.clone();
                let epoch = self.load_gen;
                tokio::spawn(async move {
                    tokio::time::sleep(delay).await;
                    let _ = tx.send(Internal::RetryResolve {
                        epoch,
                        track,
                        at_ms,
                        autoplay,
                    });
                });
            }
            PlayerEvent::Error { message: msg, .. } => {
                // A complete cache file that fails to open or decode is corrupt: drop it and
                // fetch the track again instead of skipping it on every play. A device error
                // says nothing about the file.
                if let Some((k, key)) = self.disk_load.take()
                    && let Some(track) = self.queue.current().cloned()
                    && track_key(&track) == k
                    && let Some(m) = self.media.clone()
                {
                    // Only a corrupt file is dropped; an unreadable one stays on disk.
                    let io_error = msg.starts_with(IO_ERROR_PREFIX);
                    m.playback_failed(&key.provider, &key.track_id, &key.stem(), io_error);
                    self.load_gen += 1;
                    self.stream_pending();
                    let at = self.position_ms;
                    self.start_load(track, at, true);
                    return;
                }
                // A chosen other recording that resolved but will not play is dropped for
                // good, so the track cannot fail the same way on every play.
                if let Some(track) = self.queue.current().cloned()
                    && self.store.alternative(&track.provider, &track.id).is_some()
                {
                    let _ = self.store.clear_alternative(&track.provider, &track.id);
                    self.alt_epoch += 1;
                    self.memo.remove(&track_key(&track));
                    self.trim_lengths.remove(&track_key(&track));
                    self.forget_beats(&track);
                    self.toast("Seçilen kayıt çalınamadı, varsayılana dönüldü");
                    self.load_gen += 1;
                    self.stream_pending();
                    let at = self.position_ms;
                    self.start_load(track, at, true);
                    return;
                }
                // The engine stopped on this track; skip it like an unplayable one.
                if self.queue.current().is_some() {
                    if self.queue.current().is_some_and(is_local) {
                        if let Some(c) = self.queue.current() {
                            self.failed_local.insert(track_key(c));
                        }
                        self.unplayable_reason = Some(format!("Yerel dosya çalınamadı: {msg}"));
                    }
                    self.on_unplayable();
                }
            }
            // Matched against the generation ids above.
            PlayerEvent::LoadStarted { .. } => {}
            PlayerEvent::CrossfadeStarted { id } => {
                if self.preload_track(id).is_some() {
                    self.incoming = Some(id);
                    if self.preload_slot == Some(id) {
                        self.preload_slot = None;
                    }
                }
            }
            PlayerEvent::PreloadFailed { id, reason } => {
                // The current track is fine; TrackEnded loads the next track normally. Echoes
                // of older preloads are stale and change nothing.
                // A local file the engine could not open (deleted since it was resolved) is
                // failed for this pass: the transition does not open it again. The engine's own
                // refusals (crossfade running, stop timer) say nothing about the file.
                if let Some(track) = self.preload_track(id).cloned()
                    && is_local(&track)
                    && !flowy_audio::is_policy_refusal(&reason)
                {
                    self.failed_local.insert(track_key(&track));
                    self.preloads.retain(|p| p.0 != id);
                }
                self.forget_preload(id);
                // End-of-track timer: the engine dropped the next track, the fade may start.
                self.end_of_track_fade(self.position_ms, self.position_ms, false);
            }
            PlayerEvent::PreloadDropped { id } => {
                // Dropped by the engine (timer, seek, `ClearPreload`), not broken: preload it
                // again when it is still wanted (e.g. the timer was cancelled before this
                // answer came, or the preload preset changed).
                let hit = self.forget_preload(id);
                if hit {
                    self.preload_targets[0] = None;
                }
                if hit
                    && !self.sleep.is_end_of_track()
                    && self.near_end_seen
                    && self.engine_next().is_none()
                {
                    self.request_preload();
                }
                self.end_of_track_fade(self.position_ms, self.position_ms, false);
            }
            PlayerEvent::Buffering(on) => self.buffering = on,
            PlayerEvent::DeviceChanged => {}
            PlayerEvent::FillCacheFailed { url } => {
                if self.fill_sent.as_ref() == Some(&url) {
                    self.fill_sent = None;
                    self.fill_failed = Some((url, Instant::now() + FILL_AGAIN));
                }
            }
            // A report about another stream is late: the session it was for is over.
            PlayerEvent::PlayingSpeed { id, .. } if !self.is_current_stream(id) => {}
            PlayerEvent::PlayingSpeed { milli, .. } => {
                // Listened time counts media seconds.
                let now = (self.clock)();
                if let Some(s) = &mut self.listen {
                    s.acc.set_speed(milli as f32 / 1000.0, now);
                }
            }
            PlayerEvent::DeviceFallback => {
                self.toast("Seçili ses aygıtı açılamadı; Windows varsayılan çıkışı kullanılıyor");
            }
            PlayerEvent::FadeFinished => {
                // The minutes fade reached silence and the engine paused: the timer is done.
                if self.sleep.is_minutes() && self.sleep.is_fading() {
                    self.on_sleep_fired();
                }
            }
        }
    }

    fn on_position(&mut self, ms: u64, duration_ms: Option<u64>, seek_gen: u64) {
        let prev = self.position_ms;
        let jumped = seek_gen != self.seek_gen;
        self.seek_gen = seek_gen;
        // Real playback progress ends a run of failed tracks.
        self.skips = 0;
        if ms >= self.last_pos && ms - self.last_pos <= MAX_LISTEN_STEP_MS {
            self.listened_ms += ms - self.last_pos;
            self.played_since_expiry += ms - self.last_pos;
            if self.played_since_expiry >= EXPIRY_RESET_MS {
                self.expiries = 0;
            }
        }
        self.last_pos = ms;
        self.position_ms = ms;
        if duration_ms.is_some() && duration_ms != self.duration_ms {
            self.duration_ms = duration_ms;
            self.remember_trim_length();
            self.send_trim(false);
            self.sync_trim_view();
            self.note_trim_length();
            self.trim_duration_learned();
        }
        self.maybe_record();
        if let Some((at, source)) = self.ttfa.take()
            && std::env::var_os("FLOWY_TIMING").is_some()
        {
            eprintln!(
                "[ölçüm] ilk sese kadar {} ms ({source})",
                at.elapsed().as_millis()
            );
        }
        self.maybe_prefetch(ms);
        if self
            .media
            .as_ref()
            .is_some_and(|m| m.audio_cache().take_disk_full())
            && self
                .disk_full_notice
                .is_none_or(|t| t.elapsed() >= DISK_FULL_NOTICE_EVERY)
        {
            self.disk_full_notice = Some(Instant::now());
            self.toast("Disk dolu: çalınan şarkılar önbelleğe alınamıyor");
        }
        self.end_of_track_fade(prev, ms, jumped);
        self.emit(CoreEvent::Position {
            ms,
            duration_ms: self.duration_ms,
        });
        self.sponsorblock_check(ms);
    }

    /// Whether SponsorBlock may act on the current track: enabled, a YouTube Music track,
    /// and not a session that follows someone else's playback.
    fn sponsorblock_applies(&self) -> bool {
        self.sponsorblock
            && !self.shared_playback
            && self.preview.is_none()
            && !self.sb_video.is_empty()
            && self
                .queue
                .current()
                .is_some_and(|t| t.provider == SEGMENT_PROVIDER)
    }

    /// The id of the recording that actually plays `track` (segments are timed against it):
    /// the chosen alternative, unless a downloaded copy of the original plays instead. Empty
    /// when that recording is not a YouTube Music one.
    fn segment_video_id(&self, track: &Track) -> String {
        if track.provider != SEGMENT_PROVIDER {
            return String::new(); // SponsorBlock knows YouTube video ids only
        }
        match self.playing_alternative(track) {
            Some(a) if a.provider == SEGMENT_PROVIDER => a.id,
            Some(_) => String::new(),
            None => track.id.clone(),
        }
    }

    /// A new current track: reset the skip state and look up its segments.
    fn sponsorblock_start(&mut self, track: &Track, start_ms: u64) {
        self.skipper.reset();
        self.sb_video = self.segment_video_id(track);
        if start_ms > 0 {
            // Starting inside a segment (restored position) counts as a manual position.
            self.skipper.note_manual_seek(start_ms);
        }
        self.sponsorblock_fetch(track);
    }

    /// Segments from the cache, or one request for the track that is current now.
    fn sponsorblock_fetch(&mut self, track: &Track) {
        if !self.sponsorblock_applies() {
            return;
        }
        let _ = track;
        if let Some(cached) = self.segment_cache.get(&self.sb_video) {
            self.skipper.set_segments(cached.clone());
            return;
        }
        if self.known_offline() {
            return;
        }
        let source = self.segment_source.clone();
        let tx = self.internal_tx.clone();
        let epoch = self.track_gen;
        let video_id = self.sb_video.clone();
        tokio::spawn(async move {
            let id = video_id.clone();
            let result = match tokio::time::timeout(SEGMENT_TIMEOUT, source.segments(&id)).await {
                Ok(r) => r,
                Err(_) => Err("zaman aşımı".to_string()),
            };
            let _ = tx.send(Internal::Segments {
                epoch,
                video_id,
                result,
            });
        });
    }

    fn on_segments(&mut self, epoch: u64, video_id: String, result: Result<Vec<Segment>, String>) {
        // The track changed (or the setting was turned off) while the request was out.
        if epoch != self.track_gen || !self.sponsorblock_applies() || self.sb_video != video_id {
            return;
        }
        match result {
            Ok(segments) => {
                if !self.segment_cache.contains_key(&video_id)
                    && self.segment_cache.len() >= SEGMENT_CACHE_MAX
                    && let Some(old) = self.segment_order.pop_front()
                {
                    self.segment_cache.remove(&old);
                }
                if self
                    .segment_cache
                    .insert(video_id.clone(), segments.clone())
                    .is_none()
                {
                    self.segment_order.push_back(video_id);
                }
                self.skipper.set_segments(segments);
            }
            Err(e) => eprintln!("[uyarı] flowy-core: SponsorBlock bölümleri alınamadı: {e}"),
        }
    }

    fn set_sponsorblock(&mut self, on: bool) {
        if self.sponsorblock == on {
            return;
        }
        self.sponsorblock = on;
        if on {
            if let Some(track) = self.queue.current().cloned() {
                self.sponsorblock_fetch(&track);
            }
        } else {
            self.skipper.clear_segments();
        }
    }

    /// Skips the SponsorBlock segment playback just entered, if any.
    fn sponsorblock_check(&mut self, ms: u64) {
        // A seek in flight: the position may still be the old one.
        if !self.sponsorblock_applies()
            || self.pending_seek.is_some()
            || !self.skipper.has_segments()
        {
            return;
        }
        // An A-B loop is the user's explicit choice of range: segments do not cut into it
        // (a skip would silently end the loop, and a wrap would replay segments unevenly).
        if self.ax.loop_ab.range().is_some() {
            return;
        }
        // The track is ending into a preloaded successor (gapless or crossfade): position
        // events may already be the successor's, so the current track's segments must not
        // act on them, and a committed crossfade is never interrupted. Known cost: a segment
        // that starts inside the NearEnd window while a successor is preloaded is not skipped.
        if self.incoming.is_some() || (self.near_end_seen && self.preload_slot.is_some()) {
            return;
        }
        let decision = match self.skipper.on_position(ms, self.duration_ms) {
            // A segment that reaches past the trimmed end ends the song, like an outro.
            Decision::SeekTo(to)
                if self
                    .current_trim()
                    .and_then(|t| t.end_ms)
                    .is_some_and(|end| ms < end && to >= end) =>
            {
                Decision::NextTrack
            }
            decision => decision,
        };
        match decision {
            Decision::Nothing => {}
            Decision::SeekTo(to) => {
                self.seek_engine(to);
                self.toast("Müzik dışı bölüm atlandı");
            }
            // "Stop after this track" is active: the track reaches its natural end, which
            // stops playback as usual (cutting in here would desync the engine).
            Decision::NextTrack if self.sleep.is_end_of_track() => {}
            Decision::NextTrack => {
                self.toast("Müzik dışı bölüm atlandı");
                // The rest was a non-music outro: the track counts as completed when at least
                // half of the music before it (the position) was really heard.
                let now = (self.clock)();
                let heard = self.listen.as_ref().map_or(0, |l| l.acc.total(now));
                let reason = if heard.saturating_mul(2) >= ms.saturating_sub(self.trim_start()) {
                    EndedReason::Completed
                } else {
                    EndedReason::Skipped
                };
                self.finish_listen(reason);
                self.skips = 0;
                self.advance();
            }
        }
    }

    /// Updates the listened-time accumulator from the current playback state.
    fn sync_listen(&mut self) {
        let running = self.state == PlaybackState::Playing && !self.buffering && self.engine_ready;
        let now = (self.clock)();
        if let Some(s) = &mut self.listen {
            if running && !s.audible {
                // The listen starts when it is first heard, not when the track became
                // current (it may sit paused for hours, e.g. after an end-of-track timer).
                s.audible = true;
                s.started_at_ms = flowy_store::unix_now_ms();
                s.utc_offset_min = flowy_store::local_utc_offset_min();
            }
            s.acc.set_running(running, now);
        }
    }

    /// Ends the current listen instance and records it (unless private, disabled or too
    /// short). Idempotent: a second call finds no session.
    fn finish_listen(&mut self, reason: EndedReason) {
        let Some(s) = self.listen.take() else {
            return;
        };
        if s.private || self.private_session {
            return;
        }
        let duration = s.track.duration_ms.or(self.duration_ms);
        let listened = s.listened_ms((self.clock)(), duration);
        if listened < flowy_store::MIN_LISTEN_MS {
            return;
        }
        let length = s.length_ms.or(duration);
        let mut ev = ListenEvent::from_track(
            &s.track,
            listened,
            s.started_at_ms,
            reason,
            s.utc_offset_min,
        );
        ev.duration_ms = length;
        let counted = ev.counts();
        let prepared_at = Instant::now();
        let target = (counted && !is_local(&s.track))
            .then(|| {
                crate::listen::counter_target(
                    self.private_session,
                    self.known_offline(),
                    self.store.counter_enabled(),
                    &s.track.artists,
                    &s.track.id,
                )
            })
            .flatten();
        // Synchronous like the other store writes; this runs on the core thread, not the UI's.
        if counted
            && self.store.stats_enabled()
            && let Some((kind, key)) = &s.source
            && let Err(e) = self.store.count_source_play(kind, key)
        {
            eprintln!("[uyarı] flowy-core: dinlenme sayılamadı: {e:#}");
        }
        if matches!(self.store.record_listen_with(ev, s.taste_off), Ok(true))
            && let Some((artist_id, track_id)) = target
        {
            self.emit(CoreEvent::ListenCounted {
                artist_id,
                track_id,
                prepared_at,
            });
        }
    }

    /// The playing track started from a local playlist that is kept out of the taste profile.
    fn current_taste_off(&self) -> bool {
        if !self.queue.current_from_context() {
            return false;
        }
        match self.queue.source() {
            Some(QueueSource::Playlist(key)) => {
                local_playlist_id(key).is_some_and(|id| self.store.playlist_taste_off(id))
            }
            _ => false,
        }
    }

    fn maybe_record(&mut self) {
        if self.recorded || self.private_session || self.private_play || self.preview.is_some() {
            return;
        }
        let length = self.listen.as_ref().and_then(|l| l.length_ms);
        if crate::listen::listen_complete(self.listened_ms, length.or(self.duration_ms)) {
            if let Some(t) = self.queue.current() {
                let _ = self
                    .store
                    .record_play_with(t, now_unix(), self.cur_taste_off);
                self.with_downloads(|d| d.reconcile());
            }
            self.recorded = true;
        }
    }

    /// Empties the engine's next slot after a hand-over left a preload there that the core no
    /// longer tracks (it would play although the queue may drop it).
    fn drop_stale_slot(&mut self, stale: Option<u64>) {
        if stale.is_some() {
            self.sink.send(PlayerCommand::ClearPreload);
        }
    }

    /// A seek that arrived while the take-over was pending is applied to the new current
    /// track only when it is the track the user sought in (otherwise it is dropped).
    fn reapply_deferred_seek(&mut self, deferred: Option<(u64, String)>) {
        if let Some((ms, key)) = deferred
            && self.queue.current().is_some_and(|c| track_key(c) == key)
        {
            self.seek_engine(ms);
        }
    }

    fn on_track_ended(&mut self) {
        self.finish_listen(EndedReason::Completed);
        // What the engine moved on to (gapless or crossfade), whatever the queue says now.
        // The engine names the track that took over at this end; without that (no hand-over
        // record) fall back to the engine's next slot.
        let successor = self.heard_successor.take().or_else(|| self.engine_next());
        // A different preload the engine still holds in its next slot (the old successor's own
        // successor): `enter_current` forgets it, so the engine is told to drop it.
        let stale_slot = self.preload_slot.filter(|id| Some(*id) != successor);
        // Read before `enter_current` forgets the preloads.
        let entry = successor.and_then(|id| self.preload_entries.get(&id).copied());
        let moved_on = successor
            .and_then(|id| self.preload_track(id))
            .filter(|t| !self.is_blocked(t))
            .cloned();
        let deferred = self.deferred_seek.take();
        if self.sleep.is_end_of_track() {
            let next = self.queue.peek_next();
            if let Some(t) = moved_on {
                // The timer was set during the crossfade into this track: the engine kept it
                // playing and the timer applies to its end instead.
                self.advance_to(t, entry);
                self.enter_current(false);
                self.cur_load = successor.unwrap_or(0);
                self.reapply_deferred_seek(deferred);
                self.drop_stale_slot(stale_slot);
                let left = self
                    .end_ms()
                    .map_or(0, |end| end.saturating_sub(self.position_ms));
                self.emit_sleep(Some(left));
                return;
            }
            let fading = self.sleep.is_fading();
            self.clear_sleep();
            self.sleep_stopped = true;
            self.sink.send(PlayerCommand::Pause);
            if fading {
                self.sink.send(PlayerCommand::CancelFade);
            }
            self.emit_sleep(None);
            // The next track becomes current but is not loaded (the engine dropped it and
            // stopped); Play loads it.
            if next.is_some() {
                self.queue.next();
                self.enter_current(false);
                self.state = PlaybackState::Stopped;
                self.clear_desired();
                self.emit_now_playing();
            }
            return;
        }
        if let Some(t) = moved_on {
            // A preloaded track is already playing in the engine (gapless or crossfade).
            self.advance_to(t, entry);
            self.enter_current(false);
            self.cur_load = successor.unwrap_or(0);
            self.reapply_deferred_seek(deferred);
            self.drop_stale_slot(stale_slot);
            return;
        }
        if self.queue.peek_next().is_none() {
            // End of the queue: the engine stops by itself (and forgot the loop).
            if !self.ax.loop_ab.is_empty() {
                self.ax.loop_ab.clear();
                self.emit_audio_settings();
            }
            self.state = PlaybackState::Stopped;
            self.clear_desired();
            self.emit_now_playing();
            if self.auto_radio
                && !self.shared_playback
                && !self.sleep_stopped
                && self.preview.is_none()
                && let Some(seed) = self.queue.current().cloned()
            {
                self.start_radio(seed, true);
            }
            return;
        }
        // Repeat One replays the same track (it ended fine); otherwise failed local entries
        // are passed over.
        if self.queue.repeat() == RepeatMode::One {
            // A failed local file is not reopened in a loop.
            if let Some(c) = self.queue.current()
                && self.failed_local.contains(&track_key(c))
            {
                self.toast("Yerel dosya çalınamadı; tekrar durduruldu");
                self.sink.send(PlayerCommand::Stop);
                self.reset_preload();
                self.state = PlaybackState::Stopped;
                self.clear_desired();
                self.emit_now_playing();
                return;
            }
            self.queue.next();
        } else if self.skip_past_failed().is_none() {
            self.sink.send(PlayerCommand::Stop);
            self.reset_preload();
            self.state = PlaybackState::Stopped;
            self.clear_desired();
            self.emit_now_playing();
            return;
        }
        self.enter_current(true);
    }

    // ---- async results --------------------------------------------------------------------

    fn on_internal(&mut self, i: Internal) {
        match i {
            Internal::Resolved {
                epoch,
                private_epoch,
                track,
                start_ms,
                autoplay,
                result,
            } => {
                if epoch != self.load_gen || self.is_blocked(&track) {
                    return;
                }
                // A local file says nothing about the network: it never marks the app online
                // or offline.
                let local = is_local(&track);
                if let Err(e) = &result
                    && !local
                {
                    self.note_resolve_failure(e.kind, &track);
                }
                if local && let Err(e) = &result {
                    // A missing or unreadable file is skipped once (no retry, no re-resolve).
                    self.unplayable_reason = Some(e.message.clone());
                    self.failed_local.insert(track_key(&track));
                }
                // A Play pressed while this paused load was resolving starts it now. After the
                // sleep timer stopped playback nothing starts by itself.
                let autoplay = ((autoplay && !self.autoplay_cancelled)
                    || std::mem::take(&mut self.pending_play))
                    && !self.restored_awaiting_play
                    && !self.sleep_stopped;
                self.paused_resolve = false;
                if self.autoplay_cancelled && !autoplay && self.state == PlaybackState::Stopped {
                    // The cancelled autoplay loads paused: show it as paused so the next
                    // toggle sends Play to the engine.
                    self.state = PlaybackState::Paused;
                    self.last_active = PlaybackState::Paused;
                    self.emit_now_playing();
                }
                match result {
                    Ok(streams) => match pick_stream(streams, &self.store) {
                        Some(stream) => {
                            if !local {
                                self.set_online();
                            }
                            self.send_load(&track, stream, start_ms, autoplay, private_epoch);
                        }
                        None => self.on_unplayable_with(autoplay),
                    },
                    // Offline (or the provider is unreachable): jump to the next track that
                    // plays from the disk cache instead of stopping or skipping one by one.
                    // `Internal` is ambiguous: rustypipe panics when offline, so it counts too.
                    Err(e)
                        if matches!(
                            e.kind,
                            ErrorKind::Network | ErrorKind::Timeout | ErrorKind::Internal
                        ) && self.skip_to_cached(autoplay) => {}
                    // A provider panic is treated like an unplayable track: skip (capped by
                    // MAX_SKIPS) instead of leaving the track paused with no duration.
                    Err(e)
                        if matches!(
                            e.kind,
                            ErrorKind::NotFound | ErrorKind::Unavailable | ErrorKind::Internal
                        ) =>
                    {
                        self.on_unplayable_with(autoplay)
                    }
                    Err(_) => {
                        // A failed re-resolve after stream expiry ends a partly heard track.
                        self.finish_listen(EndedReason::Error);
                        // Do not leave the previous track playing under the new title; the new
                        // track stays selected so Play retries.
                        self.sink.send(PlayerCommand::Stop);
                        self.stream_pending();
                        self.state = PlaybackState::Stopped;
                        self.failed_at_ms = Some(self.snapshot_position());
                        self.clear_desired();
                        self.emit_now_playing();
                        self.toast("Şarkı yüklenemedi, bağlantını kontrol et");
                    }
                }
            }
            Internal::Preload {
                epoch,
                slot,
                track,
                result,
            } => {
                let key = track_key(&track);
                // The engine's next slot (0) already holds this track, or a track is
                // crossfading in (committed): nothing to send for it.
                let held = self
                    .preload_slot
                    .and_then(|id| self.preload_track(id))
                    .map(track_key);
                if epoch != self.preload_epoch
                    || self.preload_mode == PreloadMode::Off
                    || self.sleep.is_end_of_track()
                    || (slot == 0
                        && (self.incoming.is_some() || held.as_deref() == Some(key.as_str())))
                    || self
                        .queue
                        .peek_ahead(slot)
                        .as_ref()
                        .map(track_key)
                        .as_deref()
                        != Some(key.as_str())
                {
                    return;
                }
                if let Err(e) = &result
                    && !is_local(&track)
                {
                    self.note_resolve_failure(e.kind, &track);
                }
                if result.is_err() && is_local(&track) {
                    // Carried to the transition: the failed entry is not opened again.
                    self.failed_local.insert(track_key(&track));
                }
                if let Ok(streams) = result
                    && let Some(stream) = pick_stream(streams, &self.store)
                {
                    if !is_local(&track) {
                        self.set_online();
                    }
                    self.preload_resolved(slot, &track, stream);
                }
            }
            Internal::Prefetched {
                generation,
                alt_epoch,
                private_epoch,
                track,
                result,
            } => {
                // Resolved under an older "other recording" choice: never cache it.
                if generation != self.track_gen || alt_epoch != self.alt_epoch {
                    return;
                }
                if let Err(e) = &result {
                    self.note_resolve_failure(e.kind, &track);
                }
                if let Ok(streams) = result
                    && let Some(stream) = pick_stream(streams, &self.store)
                {
                    self.set_online();
                    if self.preload_mode == PreloadMode::UrlOnly {
                        // The mode changed while the URL was resolving: keep the URL, skip the bytes.
                        self.memo_put(&track, stream);
                        return;
                    }
                    let key = self.cache_key(&track, &stream, private_epoch);
                    self.memo_put(&track, stream.clone());
                    self.sink.send(PlayerCommand::Prefetch { stream, key });
                }
            }
            Internal::CacheComplete { provider, track_id } => {
                self.beat_seen = None;
                self.beat_failed.remove(&format!("{provider}:{track_id}"));
                // The file is complete: now (and only now) its metadata is remembered.
                if let Some(t) = self
                    .cache_meta
                    .remove(&(provider.clone(), track_id.clone()))
                {
                    let _ = self.store.remember_cache_track(&t);
                }
                self.emit(CoreEvent::OfflineReadyChanged);
                if let Some(t) = self
                    .chords_waiting
                    .clone()
                    .filter(|t| t.provider == provider && t.id == track_id)
                {
                    self.analyze_chords(Some(t));
                }
                if let Some(t) = self
                    .peaks_waiting
                    .clone()
                    .filter(|t| t.provider == provider && t.id == track_id)
                {
                    self.compute_peaks(Some(t));
                }
            }
            Internal::BeatsDone { generation, beats } => self.on_beats_done(generation, beats),
            Internal::Segments {
                epoch,
                video_id,
                result,
            } => self.on_segments(epoch, video_id, result),
            Internal::Lyrics { epoch, key, lyrics } => {
                let same_track = self
                    .queue
                    .current()
                    .is_some_and(|track| track_key(track) == key);
                if epoch == self.track_gen || same_track {
                    self.emit(CoreEvent::Lyrics(lyrics));
                }
            }
            Internal::RetryResolve {
                epoch,
                track,
                at_ms,
                autoplay,
            } => {
                // Dropped if the user changed track (or another load started) in the meantime.
                if epoch == self.load_gen {
                    let pending_play = self.pending_play;
                    self.spawn_resolve(track, at_ms, autoplay && !self.restored_awaiting_play);
                    self.pending_play = pending_play;
                }
            }
            Internal::Radio {
                epoch,
                seed,
                automatic,
                result,
            } => match result {
                _ if epoch != self.radio_epoch
                    || (automatic
                        && (!self.auto_radio
                            || self.shared_playback
                            || self.sleep_stopped
                            || self.state != PlaybackState::Stopped)) => {}
                Ok(mut tracks) if !tracks.is_empty() => {
                    let seed_key = track_key(&seed);
                    // Artists the user blocked ("Bu sanatçıyı çalma") never come out of a radio;
                    // the seed itself is the user's own choice and stays (it is not added to an
                    // automatic continuation, which only plays what has not been heard yet).
                    let hidden = self.hidden_set();
                    tracks.retain(|t| track_key(t) != seed_key && !artist_hidden(t, &hidden));
                    // "Bunu önerme" and snoozed songs stay out of radios too.
                    let mut rejected = self.store.blocked_recommendations().unwrap_or_default();
                    rejected.extend(self.rec_rejected_private.iter().cloned());
                    tracks.retain(|t| !rejected.contains(&track_key(t)));
                    if automatic {
                        let played = self.queue.context_keys();
                        tracks.retain(|track| !played.contains(&track_key(track)));
                    } else {
                        tracks.insert(0, seed);
                    }
                    if tracks.is_empty() {
                        return;
                    }
                    // A late result is not a user action: the sleep-timer stop stays in force for
                    // the whole call (the latch is never lifted, even for a fully cached seed).
                    self.play_context(tracks, 0, QueueSource::Radio);
                }
                _ => self.toast("Radyo başlatılamadı"),
            },
            Internal::Recommendations { epoch, answers } => self.on_recommendations(epoch, answers),
        }
    }
}

async fn enrich_lyrics(
    p: Arc<dyn LyricsProvider>,
    store: Store,
    tx: UnboundedSender<Internal>,
    target_epoch: Arc<AtomicU64>,
    key: String,
    track: Track,
    first: Lyrics,
) {
    let enriched = guarded({
        let track = track.clone();
        async move { with_timeout(LYRICS_WORDS_TIMEOUT, p.word_timed(&track, &first)).await }
    })
    .await;
    match enriched {
        Ok(Some(lyrics)) => {
            crate::lyrics_cache::save(&store, &track, Some(&lyrics));
            let _ = tx.send(Internal::Lyrics {
                epoch: target_epoch.load(AtomicOrdering::SeqCst),
                key,
                lyrics: Some(lyrics),
            });
        }
        Ok(None) => {
            crate::lyrics_cache::mark_no_words(&store, &track);
        }
        Err(_) => {}
    }
}

fn reserve_lyrics_work(
    inflight: &Mutex<HashMap<String, Arc<AtomicU64>>>,
    key: &str,
    epoch: u64,
) -> Option<Arc<AtomicU64>> {
    let mut jobs = inflight.lock().unwrap();
    if let Some(target_epoch) = jobs.get(key) {
        target_epoch.store(epoch, AtomicOrdering::SeqCst);
        return None;
    }
    let target_epoch = Arc::new(AtomicU64::new(epoch));
    jobs.insert(key.to_owned(), target_epoch.clone());
    Some(target_epoch)
}

fn finish_lyrics_work(
    inflight: &Mutex<HashMap<String, Arc<AtomicU64>>>,
    key: &str,
    target_epoch: &Arc<AtomicU64>,
) {
    let mut jobs = inflight.lock().unwrap();
    if jobs
        .get(key)
        .is_some_and(|active| Arc::ptr_eq(active, target_epoch))
    {
        jobs.remove(key);
    }
}

fn known_offline_from(offline_since: &watch::Receiver<Option<Instant>>) -> bool {
    offline_since
        .borrow()
        .is_some_and(|at| at.elapsed() < OFFLINE_RECHECK)
}

#[cfg(test)]
mod play_request_tests {
    use super::{AppCommand, steers_playback};

    #[test]
    fn a_new_choice_outdates_a_pending_one_but_queue_additions_do_not() {
        assert!(steers_playback(&AppCommand::Next));
        assert!(steers_playback(&AppCommand::Pause));
        assert!(!steers_playback(&AppCommand::AddLastMany(Vec::new())));
        assert!(!steers_playback(&AppCommand::AddNextMany(Vec::new())));
        assert!(!steers_playback(&AppCommand::SetShuffle(true)));
        assert!(!steers_playback(&AppCommand::SetVolume(0.5)));
    }
}

#[cfg(test)]
mod prev_rule_tests {
    use super::prev_restarts_track;

    #[test]
    fn previous_goes_back_up_to_three_seconds_then_restarts() {
        assert!(!prev_restarts_track(0));
        assert!(!prev_restarts_track(1_100));
        assert!(!prev_restarts_track(3_000));
        assert!(prev_restarts_track(3_001));
        assert!(prev_restarts_track(120_000));
    }
}
