//! Sentetik değerlendirme kümesi: akort sapması, yedili/karmaşık akorlar, geçici baskınlar,
//! çevrimler (slash), sus akorları ve sınır zamanlaması.

use std::f32::consts::TAU;
use std::time::Instant;

use flowy_chords::{Analysis, Chord, Mode, PitchClass, Quality, analyze};

const RATE: u32 = 44_100;

struct Lcg(u64);

impl Lcg {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_f32(&mut self) -> f32 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1);
        let bits = (self.0 >> 40) as u32;
        (bits as f32 / (1u32 << 24) as f32) * 2.0 - 1.0
    }
}

#[derive(Clone, Copy)]
struct Step {
    chord: Chord,
    secs: f32,
}

fn step(root: i32, quality: Quality, secs: f32) -> Step {
    Step {
        chord: Chord::new(PitchClass::new(root), quality),
        secs,
    }
}

fn slash(root: i32, quality: Quality, bass: i32, secs: f32) -> Step {
    Step {
        chord: Chord {
            root: PitchClass::new(root),
            quality,
            bass: Some(PitchClass::new(bass)),
        },
        secs,
    }
}

fn intervals(quality: Quality) -> &'static [i32] {
    match quality {
        Quality::Maj => &[0, 4, 7],
        Quality::Min => &[0, 3, 7],
        Quality::Dom7 => &[0, 4, 7, 10],
        Quality::Maj7 => &[0, 4, 7, 11],
        Quality::Min7 => &[0, 3, 7, 10],
        Quality::Dim => &[0, 3, 6],
        Quality::Aug => &[0, 4, 8],
        Quality::Sus2 => &[0, 2, 7],
        Quality::Sus4 => &[0, 5, 7],
        Quality::HalfDim7 => &[0, 3, 6, 10],
        Quality::None => &[],
    }
}

fn hz_tuned(midi: f32, cents: f32) -> f32 {
    440.0 * 2.0f32.powf((midi + cents / 100.0 - 69.0) / 12.0)
}

/// Piyano/gitar benzeri eklemeli sentez + ayrı bas hattı + hafif gürültü.
fn render_progression(rate: u32, steps: &[Step], cents: f32, noise_amp: f32) -> Vec<f32> {
    const BASS_HARMONICS: [(f32, f32); 4] = [(1.0, 1.0), (2.0, 0.50), (3.0, 0.25), (4.0, 0.12)];
    const UPPER_HARMONICS: [(f32, f32); 5] = [
        (1.0, 1.0),
        (2.0, 0.40),
        (3.0, 0.22),
        (4.0, 0.12),
        (5.0, 0.06),
    ];

    let mut rng = Lcg::new(0x5EED_C0DE_1234_5678);
    let mut pcm = Vec::new();
    for s in steps {
        let count = (rate as f32 * s.secs).round() as usize;
        if s.chord.is_none() {
            pcm.extend(std::iter::repeat_n(0.0f32, count));
            continue;
        }
        let bass_pc = s.chord.bass.unwrap_or(s.chord.root).index() as f32;
        let bass_hz = hz_tuned(36.0 + bass_pc, cents);
        let steps_iv = intervals(s.chord.quality);
        let upper_hz: Vec<f32> = steps_iv
            .iter()
            .map(|&iv| hz_tuned(60.0 + s.chord.root.index() as f32 + iv as f32, cents))
            .collect();
        let upper_gain = 0.28 * (3.0 / upper_hz.len().max(1) as f32);

        for i in 0..count {
            let t = i as f32 / rate as f32;
            let attack = (t / 0.012).min(1.0);
            let mut bass = 0.0f32;
            for (h, amp) in BASS_HARMONICS {
                let env = (-t * (0.55 + 0.25 * h)).exp();
                bass += amp * env * (TAU * bass_hz * h * t).sin();
            }
            let mut upper = 0.0f32;
            for &f0 in &upper_hz {
                for (h, amp) in UPPER_HARMONICS {
                    let env = (-t * (0.65 + 0.30 * h)).exp();
                    upper += amp * env * (TAU * f0 * h * t).sin();
                }
            }
            let noise = noise_amp * rng.next_f32();
            let sample = (attack * (0.28 * bass + upper_gain * upper) / 1.8) + noise;
            pcm.push(sample);
        }
    }
    pcm
}

struct Metrics {
    frame_accuracy: f64,
    mean_boundary_err_ms: f64,
    max_boundary_err_ms: u64,
}

fn evaluate(steps: &[Step], analysis: &Analysis, match_bass: bool) -> Metrics {
    let mut windows = Vec::with_capacity(steps.len());
    let mut cursor_ms = 0u64;
    for s in steps {
        let dur_ms = (s.secs * 1000.0).round() as u64;
        windows.push((cursor_ms, cursor_ms + dur_ms, s.chord));
        cursor_ms += dur_ms;
    }

    let mut matched = 0usize;
    let mut total = 0usize;
    let mut t = 25u64;
    while t < cursor_ms {
        let want = windows
            .iter()
            .find(|&&(a, b, _)| t >= a && t < b)
            .map_or(Chord::NONE, |&(_, _, c)| c);
        let got = analysis
            .index_at(t)
            .map_or(Chord::NONE, |idx| analysis.segments[idx].chord);
        let ok = if match_bass {
            got == want
        } else {
            got.root == want.root && got.quality == want.quality
        };
        if ok {
            matched += 1;
        }
        total += 1;
        t += 50;
    }

    let got_starts: Vec<u64> = analysis
        .segments
        .iter()
        .skip(1)
        .map(|s| s.start_ms)
        .collect();
    let mut err_sum = 0u64;
    let mut err_max = 0u64;
    let mut boundaries = 0usize;
    for pair in windows.windows(2) {
        if pair[0].2 == pair[1].2 {
            continue;
        }
        let want_ms = pair[1].0;
        let err = got_starts
            .iter()
            .map(|&ms| ms.abs_diff(want_ms))
            .min()
            .unwrap_or(cursor_ms);
        err_sum += err;
        err_max = err_max.max(err);
        boundaries += 1;
    }

    Metrics {
        frame_accuracy: if total > 0 {
            matched as f64 / total as f64
        } else {
            1.0
        },
        mean_boundary_err_ms: if boundaries > 0 {
            err_sum as f64 / boundaries as f64
        } else {
            0.0
        },
        max_boundary_err_ms: err_max,
    }
}

#[test]
fn triads_across_tunings_meet_accuracy_and_boundary_targets() {
    let pop_major = [
        step(0, Quality::Maj, 1.6),
        step(7, Quality::Maj, 1.6),
        step(9, Quality::Min, 1.6),
        step(5, Quality::Maj, 1.6),
        step(0, Quality::Maj, 1.6),
        step(7, Quality::Maj, 1.6),
        step(5, Quality::Maj, 1.6),
        step(0, Quality::Maj, 1.6),
    ];
    let minor_key = [
        step(9, Quality::Min, 1.6),
        step(2, Quality::Min, 1.6),
        step(4, Quality::Maj, 1.6),
        step(9, Quality::Min, 1.6),
        step(5, Quality::Maj, 1.6),
        step(0, Quality::Maj, 1.6),
        step(4, Quality::Maj, 1.6),
        step(9, Quality::Min, 1.6),
    ];
    let borrowed_iv = [
        step(0, Quality::Maj, 1.6),
        step(5, Quality::Maj, 1.6),
        step(5, Quality::Min, 1.6),
        step(0, Quality::Maj, 1.6),
        step(7, Quality::Maj, 1.6),
        step(0, Quality::Maj, 1.6),
    ];

    for (label, prog) in [
        ("pop_major", pop_major.as_slice()),
        ("minor_key", minor_key.as_slice()),
        ("borrowed_iv", borrowed_iv.as_slice()),
    ] {
        for cents in [-30.0f32, 0.0, 30.0] {
            let pcm = render_progression(RATE, prog, cents, 0.008);
            let analysis = analyze(&pcm, RATE);
            let m = evaluate(prog, &analysis, false);
            assert!(
                m.frame_accuracy >= 0.90,
                "{label} ({cents:+} sent): doğruluk {:.1}% < 90% ({:?})",
                m.frame_accuracy * 100.0,
                analysis.segments
            );
            assert!(
                m.mean_boundary_err_ms <= 150.0 && m.max_boundary_err_ms <= 150,
                "{label} ({cents:+} sent): sınır hatası ort={:.1} ms, azami={} ms",
                m.mean_boundary_err_ms,
                m.max_boundary_err_ms
            );
        }
    }
}

#[test]
fn sevenths_and_complex_chords_meet_accuracy_and_boundary_targets() {
    let jazz_major = [
        step(2, Quality::Min7, 1.8),
        step(7, Quality::Dom7, 1.8),
        step(0, Quality::Maj7, 1.8),
        step(9, Quality::Min7, 1.8),
        step(2, Quality::Min7, 1.8),
        step(7, Quality::Dom7, 1.8),
        step(0, Quality::Maj7, 1.8),
    ];
    let minor_turnaround = [
        step(9, Quality::Min7, 1.8),
        step(11, Quality::HalfDim7, 1.8),
        step(4, Quality::Dom7, 1.8),
        step(9, Quality::Min, 1.8),
        step(2, Quality::Min7, 1.8),
        step(7, Quality::Dom7, 1.8),
        step(0, Quality::Maj7, 1.8),
    ];
    let color_chords = [
        step(0, Quality::Maj, 1.8),
        step(0, Quality::Aug, 1.8),
        step(5, Quality::Maj, 1.8),
        step(6, Quality::Dim, 1.8),
        step(7, Quality::Dom7, 1.8),
        step(0, Quality::Maj, 1.8),
    ];

    for (label, prog) in [
        ("jazz_major", jazz_major.as_slice()),
        ("minor_turnaround", minor_turnaround.as_slice()),
        ("color_chords", color_chords.as_slice()),
    ] {
        for cents in [-30.0f32, 0.0, 30.0] {
            let pcm = render_progression(RATE, prog, cents, 0.008);
            let analysis = analyze(&pcm, RATE);
            let m = evaluate(prog, &analysis, false);
            assert!(
                m.frame_accuracy >= 0.75,
                "{label} ({cents:+} sent): doğruluk {:.1}% < 75% ({:?})",
                m.frame_accuracy * 100.0,
                analysis.segments
            );
            assert!(
                m.mean_boundary_err_ms <= 150.0 && m.max_boundary_err_ms <= 150,
                "{label} ({cents:+} sent): sınır hatası ort={:.1} ms, azami={} ms",
                m.mean_boundary_err_ms,
                m.max_boundary_err_ms
            );
        }
    }
}

#[test]
fn passing_secondary_dominants_and_diminished_chords_are_detected() {
    let sec_doms = [
        step(0, Quality::Maj, 2.0),
        step(4, Quality::Dom7, 1.2),
        step(9, Quality::Min, 2.0),
        step(9, Quality::Dom7, 1.2),
        step(2, Quality::Min, 2.0),
        step(2, Quality::Dom7, 1.2),
        step(7, Quality::Dom7, 1.6),
        step(0, Quality::Maj, 2.0),
    ];
    let pcm = render_progression(RATE, &sec_doms, 15.0, 0.008);
    let analysis = analyze(&pcm, RATE);
    let m = evaluate(&sec_doms, &analysis, false);
    assert!(
        m.frame_accuracy >= 0.85,
        "ikincil baskınlar {:.1}% ({:?})",
        m.frame_accuracy * 100.0,
        analysis.segments
    );
    assert!(m.max_boundary_err_ms <= 150, "{}", m.max_boundary_err_ms);
    let names: Vec<String> = analysis.segments.iter().map(|s| s.chord.name()).collect();
    for expected in ["E7", "A7", "D7", "G7"] {
        assert!(
            names.iter().any(|n| n == expected),
            "{expected} yok: {names:?}"
        );
    }

    let passing_dim = [
        step(0, Quality::Maj, 2.0),
        step(1, Quality::Dim, 1.2),
        step(2, Quality::Min, 2.0),
        step(7, Quality::Dom7, 1.6),
        step(0, Quality::Maj, 2.0),
        step(5, Quality::Min, 1.5),
        step(0, Quality::Maj, 2.0),
    ];
    let pcm = render_progression(RATE, &passing_dim, -15.0, 0.008);
    let analysis = analyze(&pcm, RATE);
    let m = evaluate(&passing_dim, &analysis, false);
    assert_eq!(
        analysis.key.map(|k| (k.tonic.index(), k.mode)),
        Some((0, Mode::Major))
    );
    assert!(
        m.frame_accuracy >= 0.85,
        "geçiş dim + iv {:.1}% ({:?})",
        m.frame_accuracy * 100.0,
        analysis.segments
    );
    assert!(m.max_boundary_err_ms <= 150, "{}", m.max_boundary_err_ms);
    let names: Vec<String> = analysis.segments.iter().map(|s| s.chord.name()).collect();
    for expected in ["C#dim", "Fm", "G7"] {
        assert!(
            names.iter().any(|n| n == expected),
            "{expected} yok: {names:?}"
        );
    }
}

#[test]
fn slash_chords_detect_root_quality_and_inversion_bass() {
    let walking = [
        step(0, Quality::Maj, 1.8),
        slash(0, Quality::Maj, 4, 1.8),
        step(5, Quality::Maj, 1.8),
        slash(7, Quality::Maj, 11, 1.8),
        step(9, Quality::Min, 1.8),
        slash(0, Quality::Maj, 7, 1.8),
        step(5, Quality::Maj, 1.8),
        step(7, Quality::Maj, 1.8),
        step(0, Quality::Maj, 1.8),
    ];
    let pcm = render_progression(RATE, &walking, 0.0, 0.008);
    let analysis = analyze(&pcm, RATE);
    let m = evaluate(&walking, &analysis, true);
    assert!(
        m.frame_accuracy >= 0.85,
        "çevrim doğruluğu {:.1}% ({:?})",
        m.frame_accuracy * 100.0,
        analysis.segments
    );
    assert!(m.max_boundary_err_ms <= 150, "{}", m.max_boundary_err_ms);
    let names: Vec<String> = analysis.segments.iter().map(|s| s.chord.name()).collect();
    for expected in ["C/E", "G/B", "C/G"] {
        assert!(
            names.iter().any(|n| n == expected),
            "{expected} yok: {names:?}"
        );
    }
}

#[test]
fn sus_chords_are_distinguished_from_triads_and_each_other() {
    let prog = [
        step(0, Quality::Sus4, 1.8),
        step(0, Quality::Maj, 1.8),
        step(2, Quality::Sus2, 1.8),
        step(2, Quality::Min, 1.8),
        step(7, Quality::Sus4, 1.8),
        step(7, Quality::Maj, 1.8),
        step(0, Quality::Maj, 1.8),
    ];
    for cents in [0.0f32, -25.0] {
        let pcm = render_progression(RATE, &prog, cents, 0.008);
        let analysis = analyze(&pcm, RATE);
        let m = evaluate(&prog, &analysis, false);
        assert!(
            m.frame_accuracy >= 0.85,
            "sus ({cents:+} sent): {:.1}% ({:?})",
            m.frame_accuracy * 100.0,
            analysis.segments
        );
        assert!(m.max_boundary_err_ms <= 150, "{}", m.max_boundary_err_ms);
        let names: Vec<String> = analysis.segments.iter().map(|s| s.chord.name()).collect();
        for expected in ["Csus4", "Dsus2", "Gsus4"] {
            assert!(
                names.iter().any(|n| n == expected),
                "{expected} yok ({cents:+} sent): {names:?}"
            );
        }
    }
}

#[test]
fn all_ten_qualities_detected_individually() {
    let qualities = [
        Quality::Maj,
        Quality::Min,
        Quality::Dom7,
        Quality::Maj7,
        Quality::Min7,
        Quality::Dim,
        Quality::Aug,
        Quality::Sus2,
        Quality::Sus4,
        Quality::HalfDim7,
    ];
    for root in [0, 7] {
        for quality in qualities {
            let prog = [step(root, quality, 2.2)];
            let pcm = render_progression(RATE, &prog, 0.0, 0.006);
            let analysis = analyze(&pcm, RATE);
            assert_eq!(
                analysis.segments.len(),
                1,
                "kök {root} {quality:?}: {:?}",
                analysis.segments
            );
            assert_eq!(
                analysis.segments[0].chord,
                Chord::new(PitchClass::new(root), quality),
                "kök {root} {quality:?}"
            );
        }
    }
}

#[test]
fn segment_start_timestamps_have_no_window_delay_bias() {
    let prog = [
        step(0, Quality::Maj, 2.0),
        step(7, Quality::Maj, 2.0),
        step(9, Quality::Min, 2.0),
        step(5, Quality::Maj, 2.0),
    ];
    let pcm = render_progression(RATE, &prog, 0.0, 0.005);
    let analysis = analyze(&pcm, RATE);
    assert_eq!(analysis.segments.len(), 4, "{:?}", analysis.segments);
    assert_eq!(analysis.segments[0].start_ms, 0);
    for (i, seg) in analysis.segments.iter().enumerate().skip(1) {
        let want_ms = i as u64 * 2000;
        let signed = seg.start_ms as i64 - want_ms as i64;
        assert!(
            signed.abs() <= 80,
            "sınır {i}: beklenen {want_ms} ms, bulunan {} ms (sapma {signed:+} ms)",
            seg.start_ms
        );
    }
}

/// 4 dakikalık karmaşık (yedili + çevrim + geçici baskın) sentetik parça ölçümü:
/// `cargo test -p flowy-chords --test eval --release -- --ignored --nocapture`
#[test]
#[ignore]
fn bench_four_minutes_extended() {
    let cycle = [
        step(0, Quality::Maj7, 2.0),
        step(4, Quality::Dom7, 2.0),
        step(9, Quality::Min7, 2.0),
        slash(0, Quality::Maj, 4, 2.0),
        step(5, Quality::Maj7, 2.0),
        step(2, Quality::Min7, 2.0),
        step(7, Quality::Dom7, 2.0),
        step(0, Quality::Maj, 2.0),
    ];
    let mut steps = Vec::with_capacity(120);
    for i in 0..120 {
        steps.push(cycle[i % cycle.len()]);
    }
    let pcm = render_progression(RATE, &steps, 20.0, 0.008);
    assert_eq!(pcm.len(), RATE as usize * 240);
    let started = Instant::now();
    let analysis = analyze(&pcm, RATE);
    let elapsed = started.elapsed();
    let m = evaluate(&steps, &analysis, true);
    eprintln!(
        "4 dk karmaşık @44,1 kHz: {elapsed:?} ({} bölüm, doğruluk {:.1}%, ort sınır {:.1} ms)",
        analysis.segments.len(),
        m.frame_accuracy * 100.0,
        m.mean_boundary_err_ms
    );
    assert!(m.frame_accuracy >= 0.85);
    assert!(m.mean_boundary_err_ms <= 150.0);
    assert!(elapsed.as_secs_f64() < 2.0, "çok yavaş: {elapsed:?}");
}
