//! Command and event types spoken between the UI and the core.

use flowy_audio::{EqSettings, PlaybackState};
use flowy_plugin_api::{Lyrics, Track};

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
    /// Asks for a `CoreEvent::AudioSettings` with the current values (send once at startup).
    RequestAudioSettings,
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
    /// Equalizer, skip-silence and sleep-fade settings; sent after every change and on
    /// `AppCommand::RequestAudioSettings`.
    AudioSettings(AudioSettings),
}

#[derive(Debug, Clone, PartialEq)]
pub struct AudioSettings {
    pub eq: EqSettings,
    pub skip_silence: bool,
    pub sleep_fade_secs: u32,
}
