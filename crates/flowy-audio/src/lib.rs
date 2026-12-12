//! Flowy audio engine: HTTP Range streaming, AAC decoding, crossfade mixing, equalizer and
//! cpal output.

pub mod cache;
pub mod decoder;
pub mod engine;
pub mod eq;
pub mod fade;
pub mod gain;
pub mod mixer;
pub mod output;
pub use output::{output_devices, read_level};
pub mod pcm;
pub mod range_reader;
pub mod realtime;
pub mod silence;

pub use cache::{AudioCache, CacheEntry, CacheKey, CacheListener, format_of};
pub use engine::{
    AudioEngine, AudioHandle, DEVICE_ERROR_PREFIX, EngineConfig, PlaybackState, PlayerCommand,
    PlayerEvent,
};
pub use eq::{
    BAND_GAIN_MAX_DB, BAND_GAIN_MIN_DB, CUSTOM_PRESET_ID, CUSTOM_PRESET_NAME, EQ_BANDS,
    EQ_FREQUENCIES_HZ, EQ_PRESETS, EqParams, EqPreset, EqSettings, Equalizer, FLAT_PRESET_ID,
    PREAMP_MAX_DB, PREAMP_MIN_DB, find_preset,
};
pub use flowy_plugin_api::{NoRewrite, UrlRewriter};
pub use range_reader::{RangeError, RangeReader, shared_client};
