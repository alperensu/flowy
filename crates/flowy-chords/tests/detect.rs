//! Sentetik ses üzerinde uçtan uca tanıma testleri.

use std::f32::consts::PI;
use std::time::Instant;

use flowy_chords::{Chord, ChordAnalyzer, Mode, PitchClass, Quality, analyze};

/// MIDI notasından Hz.
fn hz(midi: f32) -> f32 {
    440.0 * 2f32.powf((midi - 69.0) / 12.0)
}

/// Notaların (MIDI) sinüs yığını; her nota 3 harmonikle (gerçek sese yakın).
fn tone(rate: u32, midis: &[f32], secs: f32, amp: f32) -> Vec<f32> {
    let n = (rate as f32 * secs) as usize;
    (0..n)
        .map(|i| {
            let t = i as f32 / rate as f32;
            let mut s = 0.0;
            for &m in midis {
                for (h, a) in [(1.0, 1.0), (2.0, 0.5), (3.0, 0.3)] {
                    s += a * (2.0 * PI * hz(m) * h * t).sin();
                }
            }
            s * amp / (midis.len() as f32 * 1.8)
        })
        .collect()
}

fn triad(root: i32, minor: bool) -> Vec<f32> {
    // Kök 3. oktavda (C3 = 48), üçlü ve beşli yukarıda.
    let base = 48.0 + root as f32;
    vec![base, base + if minor { 15.0 } else { 16.0 }, base + 19.0]
}

fn chord(root: i32, q: Quality) -> Chord {
    Chord::new(PitchClass::new(root), q)
}

#[test]
fn detects_simple_progression() {
    let rate = 44_100;
    let mut pcm = Vec::new();
    // C - Am - F - G, her biri 2 sn.
    for (root, minor) in [(0, false), (9, true), (5, false), (7, false)] {
        pcm.extend(tone(rate, &triad(root, minor), 2.0, 0.6));
    }
    let a = analyze(&pcm, rate);
    let got: Vec<String> = a.segments.iter().map(|s| s.chord.name()).collect();
    assert_eq!(got, ["C", "Am", "F", "G"], "{:?}", a.segments);
    // Sınırlar ~2 sn aralıklı (±0,4 sn).
    for (i, s) in a.segments.iter().enumerate() {
        let want = i as u64 * 2000;
        assert!(s.start_ms.abs_diff(want) < 400, "{i}: {}", s.start_ms);
    }
    assert_eq!(a.segments[0].start_ms, 0);
    assert_eq!(a.segments.last().unwrap().end_ms, a.duration_ms);
    assert!(a.duration_ms.abs_diff(8000) < 5);
}

#[test]
fn detects_all_24_chords_at_48k() {
    let rate = 48_000;
    for root in 0..12 {
        for minor in [false, true] {
            let pcm = tone(rate, &triad(root, minor), 3.0, 0.5);
            let a = analyze(&pcm, rate);
            let q = if minor { Quality::Min } else { Quality::Maj };
            assert_eq!(a.segments.len(), 1, "{root} {minor}: {:?}", a.segments);
            assert_eq!(a.segments[0].chord, chord(root, q), "{root} {minor}");
        }
    }
}

#[test]
fn detects_c_major_key() {
    let rate = 22_050;
    let mut pcm = Vec::new();
    for (root, minor) in [
        (0, false),
        (5, false),
        (0, false),
        (7, false),
        (0, false),
        (9, true),
        (5, false),
        (7, false),
        (0, false),
        (0, false),
    ] {
        pcm.extend(tone(rate, &triad(root, minor), 1.5, 0.5));
    }
    let k = analyze(&pcm, rate).key.expect("ton");
    assert_eq!((k.tonic.index(), k.mode), (0, Mode::Major));
}

#[test]
fn detects_a_minor_key() {
    let rate = 44_100;
    let mut pcm = Vec::new();
    for (root, minor) in [
        (9, true),
        (2, true),
        (4, false),
        (9, true),
        (5, false),
        (4, false),
        (9, true),
    ] {
        pcm.extend(tone(rate, &triad(root, minor), 1.5, 0.5));
    }
    let a = analyze(&pcm, rate);
    let k = a.key.expect("ton");
    assert_eq!((k.tonic.index(), k.mode), (9, Mode::Minor));
    assert_eq!(k.name_tr(), "A minör");
}

#[test]
fn silence_is_no_chord() {
    let rate = 44_100;
    let a = analyze(&vec![0.0; rate as usize * 3], rate);
    assert_eq!(a.segments.len(), 1);
    assert!(a.segments[0].chord.is_none());
    assert!(a.key.is_none());

    // Akor - sessizlik - akor: ortada N bölümü.
    let mut pcm = tone(rate, &triad(0, false), 2.0, 0.5);
    pcm.extend(vec![0.0; rate as usize * 2]);
    pcm.extend(tone(rate, &triad(7, false), 2.0, 0.5));
    let a = analyze(&pcm, rate);
    let names: Vec<String> = a.segments.iter().map(|s| s.chord.name()).collect();
    assert_eq!(names, ["C", "N.C.", "G"], "{:?}", a.segments);
}

#[test]
fn short_blips_are_absorbed() {
    // 0,3 sn'lik farklı akor (min 0,5 sn altı) komşuya katılır.
    let rate = 44_100;
    let mut pcm = tone(rate, &triad(0, false), 3.0, 0.5);
    pcm.extend(tone(rate, &triad(2, true), 0.3, 0.5));
    pcm.extend(tone(rate, &triad(0, false), 3.0, 0.5));
    let a = analyze(&pcm, rate);
    assert_eq!(a.segments.len(), 1, "{:?}", a.segments);
    assert_eq!(a.segments[0].chord, chord(0, Quality::Maj));
}

#[test]
fn every_segment_lasts_at_least_half_a_second() {
    let rate = 44_100;
    let mut pcm = Vec::new();
    // Hızlı değişen akorlar: 0,6 sn'lik her biri korunur, hiçbiri 0,5 sn altına inmez.
    for i in 0..10 {
        pcm.extend(tone(rate, &triad((i * 7) % 12, i % 2 == 0), 0.6, 0.5));
    }
    let a = analyze(&pcm, rate);
    for s in &a.segments[..a.segments.len() - 1] {
        assert!(s.end_ms - s.start_ms >= 500, "{s:?}");
    }
}

#[test]
fn streaming_matches_one_shot() {
    let rate = 44_100;
    let pcm = tone(rate, &triad(4, true), 4.0, 0.5);
    let whole = analyze(&pcm, rate);
    let mut st = ChordAnalyzer::new(rate);
    for c in pcm.chunks(1234) {
        st.push(c);
    }
    assert_eq!(st.finish(), whole);
}

/// 4 dakikalık sentetik parçanın çözümleme süresi (yalnız `--release`, elle çalıştırılır):
/// `cargo test -p flowy-chords --release -- --ignored --nocapture`
#[test]
#[ignore]
fn bench_four_minutes() {
    let rate = 44_100;
    let mut pcm = Vec::new();
    let chords = [(0, false), (9, true), (5, false), (7, false)];
    for i in 0..120 {
        let (r, m) = chords[i % 4];
        pcm.extend(tone(rate, &triad(r, m), 2.0, 0.5));
    }
    assert_eq!(pcm.len(), rate as usize * 240);
    let t = Instant::now();
    let a = analyze(&pcm, rate);
    let el = t.elapsed();
    eprintln!(
        "4 dk @44,1 kHz: {el:?} ({} bölüm, ton {:?})",
        a.segments.len(),
        a.key
    );
    assert!(a.segments.len() >= 100);
    assert!(el.as_secs_f64() < 1.5, "çok yavaş: {el:?}");
}
