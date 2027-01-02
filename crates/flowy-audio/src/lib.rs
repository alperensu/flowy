//! Flowy audio engine: HTTP Range streaming, AAC decoding, crossfade mixing, equalizer and
//! cpal output.

pub mod beat;
pub mod cache;
pub mod crossfeed;
pub mod decoder;
pub mod effects;
pub mod engine;
pub mod eq;
pub mod eq_book;
pub mod fade;
pub mod gain;
pub mod local;
pub mod mixer;
pub mod output;
pub use output::{output_devices, read_level};
pub mod parametric;
pub mod pcm;
pub mod range_reader;
pub mod realtime;
pub mod silence;
pub mod spectrum;
pub mod stretch;
pub mod transition;
pub mod tuned;

pub use beat::{BeatGrid, SongBeats};
pub use cache::{AudioCache, CacheEntry, CacheKey, CacheListener, format_of};
pub use crossfeed::CrossfeedLevel;
pub use effects::{EFFECT_AMOUNT_DEFAULT, Effect, EffectKind};
pub use engine::{
    AudioEngine, AudioHandle, DEVICE_ERROR_PREFIX, EngineConfig, PlaybackState, PlayerCommand,
    PlayerEvent, is_policy_refusal,
};
pub use eq::{
    BAND_GAIN_MAX_DB, BAND_GAIN_MIN_DB, CUSTOM_PRESET_ID, CUSTOM_PRESET_NAME, EQ_BANDS,
    EQ_FREQUENCIES_HZ, EQ_PRESETS, EqParams, EqPreset, EqSettings, Equalizer, FLAT_PRESET_ID,
    PREAMP_MAX_DB, PREAMP_MIN_DB, find_preset,
};
pub use eq_book::{
    DEFAULT_DEVICE_KEY, DeviceEqs, DeviceHeadphoneEqs, HeadphoneEqSettings, HeadphoneProfile,
    MAX_PRESET_NAME_CHARS, MAX_USER_PRESETS, PresetError, USER_PRESET_PREFIX, UserEqPreset,
    UserPresets,
};
pub use flowy_plugin_api::{NoRewrite, UrlRewriter};
pub use parametric::{
    FilterKind, FixedProfile, MAX_PARAMETRIC_BANDS, MAX_PARAMETRIC_TXT_BYTES,
    MAX_PARAMETRIC_TXT_LINES, PARAMETRIC_FREQ_MAX_HZ, PARAMETRIC_FREQ_MIN_HZ,
    PARAMETRIC_GAIN_MAX_DB, PARAMETRIC_GAIN_MIN_DB, PARAMETRIC_PREAMP_MAX_DB,
    PARAMETRIC_PREAMP_MIN_DB, PARAMETRIC_Q_MAX, PARAMETRIC_Q_MIN, ParametricBand, ParametricEq,
    ParametricParams, ParametricParseError, parse_parametric_eq_txt,
};
pub use range_reader::{RangeError, RangeReader, shared_client};
pub use spectrum::{BARS as SPECTRUM_BARS, SpectrumShared};
pub use stretch::{
    PITCH_MAX, PITCH_MIN, SPEED_MAX, SPEED_MIN, SPEED_STEP, Tune, snap_pitch, snap_speed,
};
