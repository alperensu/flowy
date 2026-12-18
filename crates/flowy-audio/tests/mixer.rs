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
fn starved_next_during_crossfade_freezes_the_fade_and_keeps_current_playing() {
    let mut m: Mixer<Src> = Mixer::new(1000, 2);
    m.set_crossfade_ms(100);
    m.set_current(Some(Src::Const(Const::new(1.0, 300))));
    // Primed, but only 10 frames are decoded when the fade begins.
    m.set_next(Some(Src::Gated(Gated::new(1.0, 10, 300))));
    let mut out = vec![0.0f32; 2 * 250];
    let r = m.mix(&mut out);
    // No stall: the current track fills the whole buffer.
    assert_eq!(r.samples, 500);
    assert!(!r.starved);
    assert_eq!(r.ended, 0);
    assert!(out[..400].iter().all(|&s| s == 1.0));
    // The fade advanced only over the 10 frames the next track could supply.
    assert!(m.is_fading());
    assert_eq!(m.fade_elapsed_frames(), Some(10));
    // While frozen the outgoing track stays at its held gain: no dip, no zero-fill.
    let (held, _) = crossfade_gains(10, 100);
    assert!(
        out[2 * 210..]
            .iter()
            .all(|&s| (s - held).abs() < 1e-6 && s > 0.9)
    );
}

#[test]
fn fade_clock_does_not_advance_while_next_is_starved() {
    let mut m: Mixer<Src> = Mixer::new(1000, 2);
    m.set_crossfade_ms(100);
    m.set_current(Some(Src::Const(Const::new(1.0, 300))));
    m.set_next(Some(Src::Gated(Gated::new(1.0, 10, 300))));
    let mut out = vec![0.0f32; 2 * 220];
    m.mix(&mut out);
    assert_eq!(m.fade_elapsed_frames(), Some(10));
    let mut out = vec![0.0f32; 2 * 20];
    for _ in 0..3 {
        let r = m.mix(&mut out);
        assert_eq!(r.samples, 40);
        assert_eq!(m.fade_elapsed_frames(), Some(10), "clock frozen");
    }
    // PCM arrives: the fade resumes from where it stopped.
    if let Some(Src::Gated(g)) = m.next_mut() {
        g.ready = 300;
    }
    let mut out = vec![0.0f32; 2 * 5];
    m.mix(&mut out);
    assert_eq!(m.fade_elapsed_frames(), Some(15));
}

#[test]
fn gains_stay_continuous_through_a_starved_fade() {
    let mut m: Mixer<Src> = Mixer::new(1000, 2);
    m.set_crossfade_ms(100);
    m.set_current(Some(Src::Const(Const::new(1.0, 300))));
    // A silent next track: the output is exactly the outgoing gain.
    m.set_next(Some(Src::Gated(Gated::new(0.0, 10, 400))));
    let mut first = vec![0.0f32; 2 * 240];
    m.mix(&mut first);
    if let Some(Src::Gated(g)) = m.next_mut() {
        g.ready = 400;
    }
    let mut rest = vec![0.0f32; 2 * 70];
    let r = m.mix(&mut rest);
    assert_eq!(r.ended, 1);
    let left: Vec<f32> = first
        .iter()
        .chain(rest.iter())
        .step_by(2)
        .copied()
        .collect();
    // Up to the end of the current track (frame 300) the outgoing gain never jumps or dips.
    let cur_part = &left[..300];
    // 30 frames frozen, so the fade only reaches 70/100 when the current track ends.
    let (end_gain, _) = crossfade_gains(70, 100);
    assert!(
        cur_part.iter().all(|&g| g >= end_gain - 0.02),
        "no dip toward zero"
    );
    for w in cur_part.windows(2) {
        assert!(w[1] <= w[0] + 1e-6, "gain rose {} -> {}", w[0], w[1]);
        assert!((w[0] - w[1]).abs() < 0.02, "gain jump {} -> {}", w[0], w[1]);
    }
}

#[test]
fn primed_next_that_starves_at_the_boundary_still_takes_over() {
    let mut m: Mixer<Src> = Mixer::new(1000, 2);
    m.set_crossfade_ms(100);
    m.set_current(Some(Src::Const(Const::new(1.0, 300))));
    m.set_next(Some(Src::Gated(Gated::new(1.0, 10, 300))));
    let mut out = vec![0.0f32; 2 * 450];
    let r = m.mix(&mut out);
    // The current track plays to its end; the primed next one takes over and buffers. This is
    // ordinary buffering, not a preload failure.
    assert_eq!(r.samples, 600);
    assert_eq!(r.ended, 1);
    assert!(r.starved);
    assert!(!r.next_unprimed);
    assert!(m.current().is_some());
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

/// A fully decoded source that also reports a tail envelope (smart transitions).
struct Tailed {
    inner: Const,
    env: Option<Vec<f32>>,
}

impl FrameSource for Tailed {
    fn read(&mut self, out: &mut [f32]) -> usize {
        self.inner.read(out)
    }
    fn available(&self) -> usize {
        self.inner.available()
    }
    fn finished(&self) -> bool {
        self.inner.finished()
    }
    fn remaining_frames(&self) -> Option<u64> {
        self.inner.remaining_frames()
    }
    fn take_failure(&mut self) -> Option<SourceFailure> {
        None
    }
    fn tail_envelope(&self, _tail: usize, _block: usize, out: &mut Vec<f32>) -> bool {
        match &self.env {
            Some(e) => {
                out.clear();
                out.extend_from_slice(e);
                true
            }
            None => false,
        }
    }
}

fn tailed(value: f32, frames: u64, env: Option<Vec<f32>>) -> Tailed {
    Tailed {
        inner: Const::new(value, frames),
        env,
    }
}

/// 30 blocks of 100 frames at 1 kHz: 2 s of body, then a 1 s exponential fade.
fn fading_tail() -> Vec<f32> {
    let mut e = vec![0.5f32; 20];
    e.extend((1..=10).map(|i| 0.5 * 0.55f32.powi(i)));
    e
}

fn total_frames(m: &mut Mixer<Tailed>) -> usize {
    let mut total = 0;
    let mut out = vec![0.0f32; 2 * 500];
    for _ in 0..40 {
        let r = m.mix(&mut out);
        total += r.samples / 2;
        if r.samples == 0 {
            break;
        }
    }
    total
}

#[test]
fn same_album_hand_over_is_gapless_even_with_a_crossfade() {
    let mut m: Mixer<Const> = Mixer::new(1000, 2);
    m.set_crossfade_ms(100);
    m.set_smart(true);
    m.set_next_gapless(true);
    m.set_current(Some(Const::new(1.0, 300)));
    m.set_next(Some(Const::new(2.0, 300)));
    let mut out = vec![0.0f32; 2 * 700];
    let r = m.mix(&mut out);
    // No overlap: 300 + 300 frames, a clean switch from 1.0 to 2.0.
    assert_eq!(r.samples, 1200);
    assert_eq!(r.ended, 2, "both tracks end inside this call");
    assert!(out[..600].iter().all(|&s| s == 1.0));
    assert!(out[600..1200].iter().all(|&s| s == 2.0));
    assert!(!m.is_fading());
}

#[test]
fn different_albums_still_crossfade() {
    let mut m: Mixer<Const> = Mixer::new(1000, 2);
    m.set_crossfade_ms(100);
    m.set_smart(true);
    m.set_next_gapless(false);
    m.set_current(Some(Const::new(1.0, 300)));
    m.set_next(Some(Const::new(1.0, 300)));
    let mut out = vec![0.0f32; 2 * 700];
    let r = m.mix(&mut out);
    assert_eq!(r.samples, 1000, "300 + 300 - 100 overlap");
}

#[test]
fn a_natural_fade_out_shortens_the_crossfade() {
    // Set crossfade 2 s; the outgoing track fades over its last second.
    let build = |smart: bool, env: Option<Vec<f32>>| {
        let mut m: Mixer<Tailed> = Mixer::new(1000, 2);
        m.set_crossfade_ms(2_000);
        m.set_smart(smart);
        m.set_current(Some(tailed(1.0, 3_000, env)));
        m.set_next(Some(tailed(1.0, 3_000, None)));
        m
    };
    // Smart off: the full 2 s overlap.
    let mut m = build(false, Some(fading_tail()));
    assert_eq!(total_frames(&mut m), 4_000);
    // Smart on with the fade found: the overlap shrinks to about the fade (1 s ± 2 blocks).
    let mut m = build(true, Some(fading_tail()));
    let total = total_frames(&mut m);
    let overlap = 6_000 - total;
    assert!((800..=1_200).contains(&overlap), "overlap {overlap}");
    // The decision is visible while the outgoing track is still playing.
    let mut m = build(true, Some(fading_tail()));
    let mut out = vec![0.0f32; 2 * 600];
    m.mix(&mut out);
    let planned = m.planned_crossfade_frames().expect("plan");
    assert!((800..=1_200).contains(&(planned as usize)), "{planned}");
    // Smart on, no fade (steady tail) or no analysis available: the set length stays.
    let steady = vec![0.5f32; 30];
    let mut m = build(true, Some(steady));
    assert_eq!(total_frames(&mut m), 4_000);
    let mut m = build(true, None);
    assert_eq!(total_frames(&mut m), 4_000);
}
