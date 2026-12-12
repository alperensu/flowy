//! Skip-silence on a real decoded track, and the equalizer CPU cost (ignored timing test).

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{Behavior, fixture_named, serve, stream};
use flowy_audio::decoder::{SourceOptions, TrackSource};
use flowy_audio::mixer::FrameSource;
use flowy_audio::range_reader::default_client;
use flowy_audio::silence::SILENCE_THRESHOLD;
use flowy_audio::{EQ_PRESETS, EqParams, Equalizer, find_preset};
use flowy_plugin_api::NoRewrite;

/// 1 s silence, 2 s 440 Hz tone at −6 dBFS, 2 s silence (AAC, 44.1 kHz stereo).
const PADDED: &str = "tone_silence_padded.m4a";

fn open(skip_silence: bool, start_ms: u64) -> (TrackSource, common::TestServer) {
    let body = fixture_named(PADDED);
    let len = body.len() as u64;
    let srv = serve(body, Behavior::Normal);
    let s = TrackSource::open_with(
        default_client(),
        stream(srv.url("/a.m4a"), Some(len)),
        Arc::new(NoRewrite),
        44_100,
        2,
        start_ms,
        SourceOptions {
            normalize: false,
            skip_silence,
        },
    )
    .unwrap();
    (s, srv)
}

fn read_all(s: &mut TrackSource) -> Vec<f32> {
    let mut all = Vec::new();
    let mut buf = vec![0.0f32; 2048];
    let t = Instant::now();
    loop {
        let n = s.read(&mut buf);
        all.extend_from_slice(&buf[..n]);
        if n == 0 {
            if s.finished() {
                return all;
            }
            assert!(t.elapsed() < Duration::from_secs(20), "decode stalled");
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

fn secs(samples: &[f32]) -> f64 {
    samples.len() as f64 / 2.0 / 44_100.0
}

#[test]
fn without_skip_silence_the_padding_is_kept() {
    let (mut s, _srv) = open(false, 0);
    let all = read_all(&mut s);
    assert!((secs(&all) - 5.0).abs() < 0.1, "{}", secs(&all));
    assert!(all[..2000].iter().all(|x| x.abs() <= SILENCE_THRESHOLD));
}

#[test]
fn skip_silence_trims_the_start_and_the_end_only() {
    let (mut s, _srv) = open(true, 0);
    let all = read_all(&mut s);
    // Only the 2 s tone remains (AAC edges blur it by a few ms).
    assert!((secs(&all) - 2.0).abs() < 0.1, "{}", secs(&all));
    assert!(all[0].abs() > SILENCE_THRESHOLD || all[1].abs() > SILENCE_THRESHOLD);
    let last = &all[all.len() - 2..];
    assert!(last.iter().any(|x| x.abs() > SILENCE_THRESHOLD));
    // The skipped lead-in still counts in the position (lyrics stay in sync): ~3 s at the end.
    let pos = s.position_ms();
    assert!((2900..=3100).contains(&pos), "{pos}");
    // Trailing silence is reflected in the remaining length once decoding is done.
    assert_eq!(s.remaining_frames(), Some(0));
}

#[test]
fn skip_silence_does_not_trim_after_a_seek_into_the_track() {
    // Starting at 500 ms (inside the leading silence): nothing is trimmed at the start.
    let (mut s, _srv) = open(true, 500);
    let all = read_all(&mut s);
    assert!(all[..2000].iter().all(|x| x.abs() <= SILENCE_THRESHOLD));
    // The end is still trimmed: 0.5 s silence + 2 s tone.
    assert!((secs(&all) - 2.5).abs() < 0.1, "{}", secs(&all));
}

/// CPU cost of the equalizer. Run with
/// `cargo test --release -p flowy-audio --test audio_features -- --ignored --nocapture`.
#[test]
#[ignore = "timing measurement; run in release"]
fn eq_cpu_overhead() {
    let rate = 48_000u32;
    let ch = 2;
    let secs_audio = 60.0;
    let frames = (rate as f64 * secs_audio) as usize;
    let input: Vec<f32> = (0..frames * ch)
        .map(|i| ((i / ch) as f32 * 0.0577).sin() * 0.5)
        .collect();
    let run = |p: EqParams| {
        let mut eq = Equalizer::new(rate, ch);
        eq.set_params(p);
        let mut buf = input.clone();
        let t = Instant::now();
        for chunk in buf.chunks_mut(1024 * ch) {
            eq.process(chunk);
        }
        let el = t.elapsed().as_secs_f64();
        std::hint::black_box(&buf);
        el
    };
    let flat = run(EqParams::FLAT);
    let rock = find_preset("rock").unwrap();
    let mut all_bands = EqParams {
        preamp_db: rock.preamp_db,
        gains_db: rock.gains_db,
    };
    // Make sure every band is active.
    for g in &mut all_bands.gains_db {
        if *g == 0.0 {
            *g = 1.0;
        }
    }
    let active = run(all_bands);
    println!(
        "EQ CPU, {secs_audio} s of 48 kHz stereo: bypass {:.3} ms ({:.4}% of realtime), \
         10 bands + limiter {:.1} ms ({:.3}% of realtime, {:.0}x realtime)",
        flat * 1000.0,
        flat / secs_audio * 100.0,
        active * 1000.0,
        active / secs_audio * 100.0,
        secs_audio / active
    );
    assert!(active < secs_audio, "slower than realtime");
    assert!(!EQ_PRESETS.is_empty());
}
