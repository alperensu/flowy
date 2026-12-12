//! Flowy core: play queue, shuffle, playback controller and sleep timer.
//!
//! The UI talks to the core only through [`ControllerHandle`] and [`CoreEvent`].

mod controller;
mod listen;
mod personalize;
mod queue;
mod shuffle;
mod sleep;
mod state;

pub use controller::{AudioSink, Controller, ControllerHandle, PROVIDER_PANIC_MESSAGE};
pub use flowy_audio::{
    CUSTOM_PRESET_ID, CUSTOM_PRESET_NAME, EQ_BANDS, EQ_FREQUENCIES_HZ, EQ_PRESETS, EqParams,
    EqPreset, EqSettings, FLAT_PRESET_ID,
};
pub use listen::ListenClock;
pub use personalize::{
    DEFAULT_STRENGTH, SEARCH_PERSONALIZE_DEFAULT, SEARCH_PERSONALIZE_KEY, is_exact_title_match,
    personalize_search, personalize_search_for_query, personalize_with_store,
};
pub use queue::{Queue, QueueSource, RepeatMode, track_key};
pub use shuffle::{shuffle_less_repetition, shuffle_spread};
pub use sleep::{SLEEP_FADE_DEFAULT_SECS, SLEEP_FADE_MAX_SECS, SLEEP_FADE_MIN_SECS, SleepTimer};
pub use state::{AppCommand, AudioSettings, CoreEvent, NowPlaying};
