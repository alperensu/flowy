//! Yerel, deterministik ve telifsiz ses üzerinde akor ve zamanlama ölçümü.

use std::f32::consts::TAU;

use flowy_chords::analyze;

const RATE: u32 = 44_100;
const PITCHES: [&str; 12] = [
    "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
];

#[derive(Clone, Copy)]
struct Event {
    root: i32,
    suffix: &'static str,
    intervals: &'static [i32],
    bass: i32,
    ms: u64,
}

impl Event {
    fn label(self, transpose: i32) -> String {
        if self.intervals.is_empty() {
            return "N.C.".into();
        }
        let pitch = |step: i32| PITCHES[(self.root + transpose + step).rem_euclid(12) as usize];
        let mut name = format!("{}{}", pitch(0), self.suffix);
        if self.bass != 0 {
            name.push('/');
            name.push_str(pitch(self.bass));
        }
        name
    }
}

const MAJ: &[i32] = &[0, 4, 7];
const MIN: &[i32] = &[0, 3, 7];
const DOM: &[i32] = &[0, 4, 7, 10];
const M7: &[i32] = &[0, 3, 7, 10];
const MAJ7: &[i32] = &[0, 4, 7, 11];

const fn e(
    root: i32,
    suffix: &'static str,
    intervals: &'static [i32],
    bass: i32,
    ms: u64,
) -> Event {
    Event {
        root,
        suffix,
        intervals,
        bass,
        ms,
    }
}

const PROGRESSIONS: &[&[Event]] = &[
    &[
        e(0, "", MAJ, 0, 1035),
        e(2, "7", DOM, 0, 540),
        e(7, "", MAJ, 0, 885),
        e(0, "", MAJ, 4, 730),
        e(5, "", MAJ, 0, 820),
        e(5, "m", MIN, 0, 615),
        e(0, "", MAJ, 0, 1075),
    ],
    &[
        e(9, "m7", M7, 0, 935),
        e(2, "m7", M7, 0, 1005),
        e(7, "sus4", &[0, 5, 7], 0, 585),
        e(7, "7", DOM, 0, 720),
        e(0, "maj7", MAJ7, 0, 1115),
        e(4, "7", DOM, 0, 710),
        e(9, "m", MIN, 0, 915),
    ],
    &[
        e(0, "", &[], 0, 540),
        e(0, "sus2", &[0, 2, 7], 0, 940),
        e(0, "", MAJ, 0, 820),
        e(1, "dim", &[0, 3, 6], 0, 580),
        e(2, "m", MIN, 7, 860),
        e(11, "m7b5", &[0, 3, 6, 10], 0, 900),
        e(7, "aug", &[0, 4, 8], 0, 710),
        e(0, "", MAJ, 0, 1105),
        e(0, "", &[], 0, 605),
    ],
];

fn render(events: &[Event], transpose: i32, cents: f32, guitar: bool) -> Vec<f32> {
    let mut pcm = Vec::new();
    let mut noise = 0x2107_63b5u32;
    for event in events {
        let count = (event.ms * u64::from(RATE) / 1000) as usize;
        if event.intervals.is_empty() {
            pcm.resize(pcm.len() + count, 0.0);
            continue;
        }
        let mut part = vec![0.0; count];
        let bass = 36 + (event.root + event.bass + transpose).rem_euclid(12);
        let upper = 55 + (event.root + transpose - 7).rem_euclid(12);
        let harmonics = if guitar {
            [1.0, 0.71, 0.44, 0.26, 0.17, 0.10]
        } else {
            [1.0, 0.39, 0.23, 0.12, 0.08, 0.04]
        };
        for (voice, midi) in std::iter::once(bass)
            .chain(event.intervals.iter().map(|step| upper + step))
            .enumerate()
        {
            let delay = if guitar { voice * 210 } else { voice * 38 };
            let gain = if voice == 0 {
                0.19
            } else {
                0.13 - 0.012 * voice as f32
            };
            let hz = 440.0 * 2.0f32.powf((midi as f32 - 69.0 + cents / 100.0) / 12.0);
            for (i, sample) in part.iter_mut().enumerate().skip(delay) {
                let t = (i - delay) as f32 / RATE as f32;
                let decay = if guitar { 2.6 } else { 1.55 };
                let env = (t / 0.008).min(1.0)
                    * (-decay * t).exp()
                    * ((count - i) as f32 / 580.0).min(1.0);
                let phase = TAU * hz * t;
                let voice_sample: f32 = harmonics
                    .iter()
                    .enumerate()
                    .map(|(h, a)| a * (phase * (h + 1) as f32 + 0.43 * (voice + h) as f32).sin())
                    .sum();
                *sample += gain * env * voice_sample;
            }
        }
        for sample in &mut part {
            noise ^= noise << 13;
            noise ^= noise >> 17;
            noise ^= noise << 5;
            *sample += (noise as f32 / u32::MAX as f32 - 0.5) * 0.009;
        }
        pcm.extend(part);
    }
    pcm
}

#[test]
fn same_harmony_tracks_a_sustained_bass_change() {
    let events = [
        e(0, "", MAJ, 0, 955),
        e(0, "", MAJ, 4, 815),
        e(0, "", MAJ, 0, 940),
    ];
    let analysis = analyze(&render(&events, 0, 14.0, true), RATE);
    let names: Vec<_> = analysis.segments.iter().map(|s| s.chord.name()).collect();
    assert_eq!(names, ["C", "C/E", "C"]);
    assert!(analysis.segments[1].start_ms.abs_diff(955) <= 150);
    assert!(analysis.segments[2].start_ms.abs_diff(1770) <= 150);
}

#[derive(Default)]
struct Score {
    correct: usize,
    total: usize,
}

impl Score {
    fn add(&mut self, success: bool) {
        self.correct += usize::from(success);
        self.total += 1;
    }

    fn percent(&self) -> f64 {
        100.0 * self.correct as f64 / self.total as f64
    }
}

#[test]
fn synthetic_progression_accuracy() {
    let (mut triad, mut seventh, mut other) =
        (Score::default(), Score::default(), Score::default());
    let (mut inversion, mut boundaries) = (Score::default(), Score::default());
    let mut errors = Vec::new();
    let mut unexpected = 0;
    for (index, events) in PROGRESSIONS.iter().enumerate() {
        for (transpose, cents, guitar) in [(0, -30.0, false), (2, 0.0, true), (-3, 30.0, true)] {
            let pcm = render(events, transpose, cents, guitar);
            let analysis = analyze(&pcm, RATE);
            let actual: Vec<_> = analysis
                .segments
                .iter()
                .map(|s| (s.start_ms, s.chord.name()))
                .collect();
            let mut start = 0u64;
            let mut previous = None;
            let mut expected = Vec::new();
            for event in *events {
                let label = event.label(transpose);
                let end = start + event.ms;
                expected.push((start, label.clone()));
                // A 25 ms independent scoring grid includes transition regions.
                let score = match event.suffix {
                    "7" | "maj7" | "m7" | "m7b5" => &mut seventh,
                    "" | "m" if !event.intervals.is_empty() => &mut triad,
                    _ => &mut other,
                };
                let first = start + (12 + 25 - start % 25) % 25;
                for ms in (first..end).step_by(25) {
                    let got = analysis.segments[analysis.index_at(ms).unwrap()]
                        .chord
                        .name();
                    score.add(got.split('/').next() == label.split('/').next());
                    if event.bass != 0 {
                        inversion.add(got == label);
                    }
                }
                if let Some(prior) = previous {
                    let error = actual
                        .windows(2)
                        .filter(|pair| pair[0].1 == prior && pair[1].1 == label)
                        .map(|pair| pair[1].0.abs_diff(start))
                        .min();
                    boundaries.add(error.is_some_and(|ms| ms <= 150));
                    errors.extend(error);
                }
                previous = Some(label);
                start = end;
            }
            unexpected += actual
                .windows(2)
                .filter(|pair| {
                    !expected.windows(2).any(|want| {
                        pair[0].1 == want[0].1
                            && pair[1].1 == want[1].1
                            && pair[1].0.abs_diff(want[1].0) <= 150
                    })
                })
                .count();
            eprintln!("fixture {index}, {cents:+}c: {actual:?} (want {expected:?})");
        }
    }
    eprintln!(
        concat!(
            "triads {}/{} = {:.2}%; sevenths {}/{} = {:.2}%; other {}/{} = {:.2}%; ",
            "slash {}/{} = {:.2}%; boundaries {}/{} within 150 ms, {}/{} matched, ",
            "max {:?} ms, mean {:.1} ms, {} unmatched/out-of-tolerance predicted boundaries"
        ),
        triad.correct,
        triad.total,
        triad.percent(),
        seventh.correct,
        seventh.total,
        seventh.percent(),
        other.correct,
        other.total,
        other.percent(),
        inversion.correct,
        inversion.total,
        inversion.percent(),
        boundaries.correct,
        boundaries.total,
        errors.len(),
        boundaries.total,
        errors.iter().max(),
        errors.iter().sum::<u64>() as f64 / errors.len().max(1) as f64,
        unexpected,
    );
    // This same fixture can be copied to the baseline revision, whose vocabulary is smaller.
    if std::env::var_os("FLOWY_CHORD_BASELINE").is_none() {
        assert!(triad.percent() >= 90.0);
        assert!(seventh.percent() >= 75.0);
        assert!(inversion.percent() >= 90.0);
        assert_eq!(boundaries.correct, boundaries.total);
        assert_eq!(unexpected, 0);
    }
}
