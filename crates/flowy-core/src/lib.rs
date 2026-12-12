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
pub use listen::ListenClock;
pub use personalize::{
    DEFAULT_STRENGTH, SEARCH_PERSONALIZE_DEFAULT, SEARCH_PERSONALIZE_KEY, is_exact_title_match,
    personalize_search, personalize_search_for_query, personalize_with_store,
};
pub use queue::{Queue, QueueSource, RemovedUpcoming, RepeatMode, describe_removal, track_key};
pub use shuffle::{shuffle_less_repetition, shuffle_spread};
pub use sleep::SleepTimer;
pub use state::{AppCommand, CoreEvent, NowPlaying, QueueSnapshot};
