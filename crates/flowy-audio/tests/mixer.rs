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

#[test]
fn crossfade_start_and_cancel_are_reported() {
    let mut m: Mixer<Const> = Mixer::new(1000, 2);
    m.set_crossfade_ms(100);
    m.set_current(Some(Const::new(1.0, 300)));
    m.set_next(Some(Const::new(5.0, 300)));
    // Nothing to cancel before the fade.
    assert!(!m.cancel_crossfade());
    assert!(m.has_next());
    let mut out = vec![0.0f32; 2 * 150];
    m.mix(&mut out);
    assert!(
        !m.take_crossfade_started(),
        "150 of 300 frames: no fade yet"
    );
    let mut out = vec![0.0f32; 2 * 100];
    m.mix(&mut out);
    assert!(m.is_fading());
    assert!(m.take_crossfade_started());
    assert!(!m.take_crossfade_started(), "reported once");
    // A seek cancels it: the incoming track is dropped and that is reported.
    assert!(m.cancel_crossfade());
    assert!(!m.has_next());
    assert!(!m.cancel_crossfade());
}
