//! How the tempo measurement does on synthesised band music (drums, bass, chords) at known
//! tempos. A report, not a pass/fail test of the rates: run with `--ignored --nocapture`.

use flowy_audio::beat::{BeatGrid, OnsetBuilder};

const RATE: u32 = 44_100;

struct Rng(u32);

impl Rng {
    /// -1..1
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        (self.0 as f32 / u32::MAX as f32) * 2.0 - 1.0
    }
}

#[derive(Clone, Copy)]
enum Style {
    Rock,
    House,
    HipHop,
    Ballad,
}

/// Adds `secs` of a voice `f(t)` starting at `at` seconds.
fn add(out: &mut [f32], at: f64, secs: f64, mut f: impl FnMut(f32) -> f32) {
    let from = (at.max(0.0) * f64::from(RATE)) as usize;
    let len = (secs * f64::from(RATE)) as usize;
    for (i, s) in out.iter_mut().skip(from).take(len).enumerate() {
        *s += f(i as f32 / RATE as f32);
    }
}

fn sine(hz: f32, t: f32) -> f32 {
    (std::f32::consts::TAU * hz * t).sin()
}

fn kick(out: &mut [f32], at: f64, v: f32) {
    add(out, at, 0.18, |t| {
        0.6 * v * sine(50.0 + 40.0 * (-t * 30.0).exp(), t) * (-t * 22.0).exp()
    });
}

fn snare(out: &mut [f32], at: f64, v: f32, r: &mut Rng) {
    add(out, at, 0.16, |t| {
        v * (0.25 * r.next() + 0.15 * sine(190.0, t)) * (-t * 28.0).exp()
    });
}

fn hat(out: &mut [f32], at: f64, v: f32, r: &mut Rng) {
    let mut before = 0.0;
    add(out, at, 0.05, |t| {
        let n = r.next();
        let high = n - before;
        before = n;
        0.07 * v * high * (-t * 90.0).exp()
    });
}

fn bass(out: &mut [f32], at: f64, secs: f64, hz: f32) {
    add(out, at, secs, |t| {
        let env = (t / 0.01).min(1.0) * (-t * 2.5).exp();
        0.22 * env * (sine(hz, t) + 0.3 * sine(2.0 * hz, t))
    });
}

fn chord(out: &mut [f32], at: f64, secs: f64, root: f32) {
    add(out, at, secs, |t| {
        let env = (t / 0.04).min(1.0) * ((secs as f32 - t) / 0.08).clamp(0.0, 1.0);
        let notes = [1.0f32, 1.26, 1.5];
        0.05 * env
            * notes
                .iter()
                .map(|n| sine(root * n, t) + 0.4 * sine(2.0 * root * n, t))
                .sum::<f32>()
    });
}

const ROOTS: [f32; 4] = [220.0, 174.6, 196.0, 164.8];

/// Plays bars of `style` from `from` to `until` seconds, on the beat at `from`.
fn band(out: &mut [f32], style: Style, bpm: f64, swing: bool, from: f64, until: f64, r: &mut Rng) {
    let beat = 60.0 / bpm;
    let mut bar = 0usize;
    let mut start = from;
    while start < until {
        let root = ROOTS[bar % 4];
        chord(out, start, 4.0 * beat, root);
        // Position in the bar, in eighths; a swung off-beat eighth falls at two thirds.
        for e in 0..8usize {
            let off = if swing { 2.0 / 3.0 } else { 0.5 };
            let human = f64::from(r.next()) * 0.005;
            let at = start + ((e / 2) as f64 + if e % 2 == 1 { off } else { 0.0 }) * beat + human;
            if at >= until {
                break;
            }
            let v = 1.0 + 0.2 * r.next();
            let (k, s, h, b) = match style {
                Style::Rock => (
                    e == 0 || e == 4 || e == 5,
                    e == 2 || e == 6,
                    true,
                    e % 2 == 0,
                ),
                Style::House => (e % 2 == 0, e == 2 || e == 6, e % 2 == 1, e % 2 == 1),
                Style::HipHop => (
                    e == 0 || e == 3 || e == 5,
                    e == 2 || e == 6,
                    true,
                    e == 0 || e == 3,
                ),
                Style::Ballad => (e == 0, e == 4, e % 2 == 0, e == 0 || e == 4),
            };
            if k {
                kick(out, at, v);
            }
            if s {
                snare(out, at, v, r);
            }
            if h {
                hat(out, at, if e % 2 == 0 { v } else { 0.6 * v }, r);
            }
            if b {
                bass(
                    out,
                    at,
                    beat * 0.9,
                    root / 4.0 * if e == 5 { 1.5 } else { 1.0 },
                );
            }
        }
        bar += 1;
        start += 4.0 * beat;
    }
}

fn noise_floor(out: &mut [f32], r: &mut Rng) {
    for s in out {
        *s = (*s + 0.004 * r.next()).clamp(-1.0, 1.0);
    }
}

#[derive(Default)]
struct Tally {
    right: u32,
    right_off_beat: u32,
    half: u32,
    double: u32,
    other: u32,
    refused: u32,
    /// A grid where none should be given.
    unwanted: u32,
}

/// The truth at one end of a piece: tempo and the time of one beat; `None` where there is no
/// beat.
type Truth = Option<(f64, f64)>;

fn judge(tally: &mut Tally, grid: Option<BeatGrid>, truth: Truth) -> String {
    let Some(g) = grid else {
        tally.refused += 1;
        return "refused".into();
    };
    let Some((bpm, beat_at)) = truth else {
        tally.unwanted += 1;
        return format!("UNWANTED {:.2}", g.bpm());
    };
    let near = |x: f64| (g.bpm() / (bpm * x) - 1.0).abs() < 0.01;
    // The grid's first beat after the true one, and its distance from the nearest true beat.
    let period = 60_000.0 / bpm;
    let off = |t: f64| {
        let d = (t - beat_at * 1000.0).rem_euclid(period);
        d.min(period - d)
    };
    let k = ((beat_at * 1000.0 - g.anchor_ms) / g.period_ms).ceil();
    let worst = (0..4)
        .map(|i| off(g.anchor_ms + (k + f64::from(i)) * g.period_ms))
        .fold(0.0, f64::max);
    let place = if worst < 60.0 { "on" } else { "off" };
    let kind = if near(1.0) {
        tally.right += 1;
        if worst >= 60.0 {
            tally.right_off_beat += 1;
        }
        "right"
    } else if near(0.5) {
        tally.half += 1;
        "half"
    } else if near(2.0) {
        tally.double += 1;
        "double"
    } else {
        tally.other += 1;
        "WRONG"
    };
    format!("{kind} {:.2} ({place} beat, {worst:.0} ms)", g.bpm())
}

fn measure(pcm: &[f32]) -> flowy_audio::SongBeats {
    let mut b = OnsetBuilder::default();
    for chunk in pcm.chunks(4096) {
        b.push(chunk, RATE);
    }
    b.finish()
}

#[test]
#[ignore = "report: run with --ignored --nocapture"]
fn synthesised_music_report() {
    const TEMPOS: [f64; 10] = [
        68.0, 80.0, 92.0, 100.0, 108.0, 118.0, 124.0, 132.0, 150.0, 172.0,
    ];
    let styles = [
        ("rock", Style::Rock),
        ("house", Style::House),
        ("hiphop", Style::HipHop),
        ("ballad", Style::Ballad),
    ];
    let mut tallies: Vec<(&str, Tally)> = ["straight", "swing", "slow intro", "tempo change"]
        .iter()
        .map(|n| (*n, Tally::default()))
        .collect();
    for (ti, &bpm) in TEMPOS.iter().enumerate() {
        for (si, (name, style)) in styles.iter().enumerate() {
            for (case, (label, tally)) in tallies.iter_mut().enumerate() {
                let mut r = Rng(1 + (ti * 97 + si * 13 + case) as u32);
                let secs = [40.0, 45.0, 60.0, 60.0][case];
                let mut pcm = vec![0.0f32; (secs * f64::from(RATE)) as usize];
                let first = 0.3 + 0.05 * si as f64;
                let (head, tail): (Truth, Truth) = match case {
                    0 | 1 => {
                        band(&mut pcm, *style, bpm, case == 1, first, secs, &mut r);
                        (Some((bpm, first)), Some((bpm, first)))
                    }
                    2 => {
                        // Held chords in free time, then the band.
                        for (i, at) in [0.0, 3.7, 8.9, 12.1].into_iter().enumerate() {
                            chord(&mut pcm, at, 5.0, ROOTS[i]);
                        }
                        let from = 16.0 + first;
                        band(&mut pcm, *style, bpm, false, from, secs, &mut r);
                        (None, Some((bpm, from)))
                    }
                    _ => {
                        let second = if bpm > 120.0 { bpm / 1.15 } else { bpm * 1.15 };
                        let bar = 240.0 / bpm;
                        let change = first + (30.0 / bar).round() * bar;
                        band(&mut pcm, *style, bpm, false, first, change, &mut r);
                        band(&mut pcm, *style, second, false, change, secs, &mut r);
                        (Some((bpm, first)), Some((second, change)))
                    }
                };
                noise_floor(&mut pcm, &mut r);
                let beats = measure(&pcm);
                // A tail grid is extrapolated to the end of the song: compare near the end.
                let late = |t: Truth| {
                    t.map(|(b, at)| {
                        let period = 60.0 / b;
                        (b, at + ((secs - 8.0 - at) / period).floor() * period)
                    })
                };
                let h = judge(tally, beats.head, head);
                let t = judge(tally, beats.tail, late(tail));
                println!("{label:12} {name:6} {bpm:5.0}: head {h}; tail {t}");
            }
        }
    }
    println!("\ncase         | right (off beat) | half | double | wrong | unwanted | refused");
    for (label, t) in &tallies {
        println!(
            "{label:12} | {:5} ({:2})       | {:4} | {:6} | {:5} | {:8} | {:7}",
            t.right, t.right_off_beat, t.half, t.double, t.other, t.unwanted, t.refused
        );
    }
}
