use flowy_audio::mixer::{FrameSource, Mixer, SourceFailure, crossfade_gains};

#[test]
fn crossfade_gains_are_equal_power() {
    assert_eq!(crossfade_gains(0, 1000), (1.0, 0.0));
    let (out, inn) = crossfade_gains(1000, 1000);
    assert!(out.abs() < 1e-6 && (inn - 1.0).abs() < 1e-6);
    let (out, inn) = crossfade_gains(500, 1000);
    assert!(
        (out - std::f32::consts::FRAC_1_SQRT_2).abs() < 0.001
            && (inn - std::f32::consts::FRAC_1_SQRT_2).abs() < 0.001
    );
    assert_eq!(crossfade_gains(10, 0), (0.0, 1.0));
}

/// Constant-valued stereo source of a fixed length (in frames).
struct Const {
    value: f32,
    left: u64,
    total: u64,
}

impl Const {
    fn new(value: f32, frames: u64) -> Self {
        Const {
            value,
            left: frames,
            total: frames,
        }
    }
}

impl FrameSource for Const {
    fn read(&mut self, out: &mut [f32]) -> usize {
        let frames = (out.len() as u64 / 2).min(self.left);
        for s in &mut out[..frames as usize * 2] {
            *s = self.value;
        }
        self.left -= frames;
        frames as usize * 2
    }
    fn available(&self) -> usize {
        self.left as usize * 2
    }
    fn finished(&self) -> bool {
        self.left == 0
    }
    fn remaining_frames(&self) -> Option<u64> {
        let _ = self.total;
        Some(self.left)
    }
    fn take_failure(&mut self) -> Option<SourceFailure> {
        None
    }
}

#[test]
fn gapless_when_crossfade_is_zero() {
    let mut m: Mixer<Const> = Mixer::new(1000, 2);
    m.set_current(Some(Const::new(1.0, 10)));
    m.set_next(Some(Const::new(2.0, 10)));
    let mut out = vec![0.0f32; 30]; // 15 frames
    let r = m.mix(&mut out);
    assert_eq!(r.samples, 30);
    assert_eq!(r.ended, 1);
    assert!(out[..20].iter().all(|&s| s == 1.0));
    assert!(out[20..].iter().all(|&s| s == 2.0), "no gap between tracks");
}

#[test]
fn idle_without_sources_and_ends_once() {
    let mut m: Mixer<Const> = Mixer::new(1000, 2);
    m.set_current(Some(Const::new(1.0, 4)));
    let mut out = vec![9.0f32; 16];
    let r = m.mix(&mut out);
    assert_eq!((r.samples, r.ended), (8, 1));
    let r = m.mix(&mut out);
    assert_eq!((r.samples, r.ended), (0, 0));
}

#[test]
fn crossfade_blends_with_equal_power() {
    let mut m: Mixer<Const> = Mixer::new(1000, 2);
    m.set_crossfade_ms(100); // 100 frames at 1 kHz
    m.set_current(Some(Const::new(1.0, 300)));
    m.set_next(Some(Const::new(1.0, 300)));
    let mut out = vec![0.0f32; 2 * 450];
    let r = m.mix(&mut out);
    assert_eq!(r.ended, 1);
    // First 200 frames: only the current track.
    assert!(out[..400].iter().all(|&s| s == 1.0));
    // Midpoint of the fade: cos + sin of 45 degrees = sqrt(2).
    let mid = out[2 * 250];
    assert!((mid - std::f32::consts::SQRT_2).abs() < 0.03, "mid={mid}");
    // Fade ends fully on the next track; total length = 300 + 300 - 100 overlap.
    assert_eq!(r.samples, 900);
    assert!((out[2 * 449] - 1.0).abs() < 1e-6);
}

#[test]
fn cancel_crossfade_drops_next() {
    let mut m: Mixer<Const> = Mixer::new(1000, 2);
    m.set_crossfade_ms(100);
    m.set_current(Some(Const::new(1.0, 300)));
    m.set_next(Some(Const::new(5.0, 300)));
    let mut out = vec![0.0f32; 2 * 250];
    m.mix(&mut out);
    m.cancel_crossfade();
    assert!(!m.has_next());
}

/// Stereo source whose decoded PCM arrives over time: only `ready` frames are readable now.
struct Gated {
    value: f32,
    ready: u64,
    left: u64,
}

impl Gated {
    fn new(value: f32, ready: u64, frames: u64) -> Self {
        Gated {
            value,
            ready,
            left: frames,
        }
    }
}

impl FrameSource for Gated {
    fn read(&mut self, out: &mut [f32]) -> usize {
        let frames = (out.len() as u64 / 2).min(self.ready).min(self.left);
        for s in &mut out[..frames as usize * 2] {
            *s = self.value;
        }
        self.ready -= frames;
        self.left -= frames;
        frames as usize * 2
    }
    fn available(&self) -> usize {
        self.ready.min(self.left) as usize * 2
    }
    fn finished(&self) -> bool {
        self.left == 0
    }
    fn remaining_frames(&self) -> Option<u64> {
        Some(self.left)
    }
    fn take_failure(&mut self) -> Option<SourceFailure> {
        None
    }
}

/// Either a fully decoded track or one that is still waiting for PCM.
enum Src {
    Const(Const),
    Gated(Gated),
}

impl FrameSource for Src {
    fn read(&mut self, out: &mut [f32]) -> usize {
        match self {
            Src::Const(s) => s.read(out),
            Src::Gated(s) => s.read(out),
        }
    }
    fn available(&self) -> usize {
        match self {
            Src::Const(s) => s.available(),
            Src::Gated(s) => s.available(),
        }
    }
    fn finished(&self) -> bool {
        match self {
            Src::Const(s) => s.finished(),
            Src::Gated(s) => s.finished(),
        }
    }
    fn remaining_frames(&self) -> Option<u64> {
        match self {
            Src::Const(s) => s.remaining_frames(),
            Src::Gated(s) => s.remaining_frames(),
        }
    }
    fn take_failure(&mut self) -> Option<SourceFailure> {
        None
    }
}

#[test]
fn empty_next_source_during_crossfade_does_not_stall_current() {
    let mut m: Mixer<Src> = Mixer::new(1000, 2);
    m.set_crossfade_ms(100);
    m.set_current(Some(Src::Const(Const::new(1.0, 300))));
    m.set_next(Some(Src::Gated(Gated::new(2.0, 0, 300))));
    let mut out = vec![0.0f32; 2 * 450];
    let r = m.mix(&mut out);
    // The current track plays out at full level; no fade into silence and no stall.
    assert!(!m.is_fading());
    assert_eq!(r.samples, 600);
    assert!(!r.starved);
    assert!(out[..600].iter().all(|&s| s == 1.0));
    // At the boundary the unprimed next is dropped and reported (the engine emits PreloadFailed).
    assert_eq!(r.ended, 1);
    assert!(r.next_unprimed);
    assert!(!m.has_next());
}

#[test]
fn crossfade_zero_does_not_hand_over_to_an_unprimed_next() {
    let mut m: Mixer<Src> = Mixer::new(1000, 2);
    m.set_current(Some(Src::Const(Const::new(1.0, 10))));
    m.set_next(Some(Src::Gated(Gated::new(2.0, 0, 10))));
    let mut out = vec![0.0f32; 30];
    let r = m.mix(&mut out);
    assert_eq!(r.samples, 20);
    assert_eq!(r.ended, 1);
    assert!(r.next_unprimed, "handover to silence must be reported");
    assert!(m.current().is_none() && !m.has_next());
    assert!(out[..20].iter().all(|&s| s == 1.0));
    // Nothing left to play: the next call stays idle instead of reading the dropped source.
    let r = m.mix(&mut out);
    assert_eq!((r.samples, r.ended, r.next_unprimed), (0, 0, false));
}

#[test]
fn crossfade_starts_once_the_next_source_is_primed() {
    let mut m: Mixer<Src> = Mixer::new(1000, 2);
    m.set_crossfade_ms(100);
    m.set_current(Some(Src::Const(Const::new(1.0, 300))));
    m.set_next(Some(Src::Gated(Gated::new(1.0, 0, 300))));
    let mut out = vec![0.0f32; 2 * 250];
    let r = m.mix(&mut out);
    assert_eq!(r.samples, 500);
    assert!(!m.is_fading(), "no fade while the next source is empty");
    if let Some(Src::Gated(g)) = m.next_mut() {
        g.ready = 300;
    }
    let mut out = vec![0.0f32; 2 * 100];
    let r = m.mix(&mut out);
    // The remaining 50 frames of the current track fade into the next one.
    assert_eq!(r.ended, 1);
    assert!(!r.next_unprimed);
    assert_eq!(r.samples, 200);
    assert!(m.current().is_some());
}

#[test]
fn starved_next_during_crossfade_does_not_stall_current() {
    let mut m: Mixer<Src> = Mixer::new(1000, 2);
    m.set_crossfade_ms(100);
    m.set_current(Some(Src::Const(Const::new(1.0, 300))));
    // Primed, but only 10 frames are decoded when the fade begins.
    m.set_next(Some(Src::Gated(Gated::new(1.0, 10, 300))));
    let mut out = vec![0.0f32; 2 * 450];
    let r = m.mix(&mut out);
    // The whole current track is mixed out; only then does the (starved) next track buffer.
    assert_eq!(r.samples, 600);
    assert_eq!(r.ended, 1);
    assert!(r.starved);
    assert!(out[..400].iter().all(|&s| s == 1.0));
}
