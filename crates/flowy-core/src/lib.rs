//! Flowy core: play queue, shuffle, playback controller and sleep timer.
//!
//! The UI talks to the core only through [`ControllerHandle`] and [`CoreEvent`].

mod alternatives;
mod audio_extras;
mod beats;
mod chords;
mod controller;
mod disk;
mod downloads;
mod listen;
mod lists;
mod local;
#[cfg(target_os = "linux")]
pub use local::external_track;
pub mod lyrics_cache;
mod media;
pub mod network;
mod peaks;
mod personalize;
mod queue;
mod search_worker;
mod shuffle;
mod sleep;
mod smart;
mod state;
pub mod stream_info;

pub use alternatives::{
    Candidate, CandidateKind, MAX_CANDIDATES, OverrideAudio, rank_candidates, search_query,
};
pub use audio_extras::{AudioExtras, LoopAb, MIN_LOOP_MS, TunePreset, device_key};
pub use controller::{
    AUTO_RADIO_KEY, AudioSink, Controller, ControllerHandle, MediaOptions, OFFLINE_SKIP_MESSAGE,
    PROVIDER_PANIC_MESSAGE, SPONSORBLOCK_KEY,
};
pub use downloads::{CoverUrls, DOWNLOAD_CONCURRENCY, DownloadManager, MSG_DISK_FULL};
pub use flowy_audio::{
    CUSTOM_PRESET_ID, CUSTOM_PRESET_NAME, CrossfeedLevel, EQ_BANDS, EQ_FREQUENCIES_HZ, EQ_PRESETS,
    EqParams, EqPreset, EqSettings, FLAT_PRESET_ID, MAX_USER_PRESETS, Tune, UserEqPreset,
};
pub use flowy_store::{CollectionKind, DownloadCollection, DownloadRow, DownloadState};
pub use listen::{
    LISTEN_COMPLETE_MS, ListenClock, counter_target, is_channel_id, is_video_id, listen_complete,
};
pub use lists::{
    Cadence, Conditions, DISCOVERY_WEEKS_KEPT, DayPart, LISTS_ENABLED_KEY, ListContent, ListEngine,
    ListId, ListState, ListView, LocalNow, MAX_DAILY_MIXES, MIN_COUNTED_LISTENS, MIN_SONG_LISTENS,
    Postponed, RadioPool, RadioSettings, Refreshed, RoundOutcome, tune_radio,
};
pub use local::{
    LOCAL_PROVIDER, LibraryFiles, LocalFirstAudio, clear_lan_audio, clear_lan_audio_if,
    install_lan_audio, is_local,
};
pub use media::{CacheHit, DownloadQuality, MAX_IDLE_PARTIALS, MediaCache, PrefetchMode};
pub use peaks::{BUCKETS as PEAK_BUCKETS, PEAKS_VERSION, PeakBuilder};
pub use personalize::{
    Join, SEARCH_PERSONALIZE_DEFAULT, SEARCH_PERSONALIZE_KEY, first_kind, library_results,
    own_results, personalize_with_store, prepare_search, remember_opened, remember_song,
    search_ready,
};
pub use queue::{Queue, QueueSource, RemovedUpcoming, RepeatMode, SharedContext, track_key};
pub use search_worker::on_search_thread;
pub use shuffle::{
    NEWEST_BONUS, recency_ranks, shuffle_less_repetition, shuffle_spread, shuffle_weighted,
};
pub use sleep::{SLEEP_FADE_DEFAULT_SECS, SLEEP_FADE_MAX_SECS, SLEEP_FADE_MIN_SECS, SleepTimer};
pub use smart::{
    ShuffleMode, SmartStatus, artist_hidden, filter_recommendations, hidden_artist_set,
    local_playlist_id,
};
pub use state::{
    AppCommand, AudioSettings, ChordsState, CommandGuard, CoreEvent, DownloadUpdate, HandoffAck,
    HandoffSnapshot, NowPlaying, PreloadMode, QueueSnapshot,
};
