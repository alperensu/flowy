mod common;

use std::sync::Arc;

use common::{Behavior, fixture, serve, stream};
use flowy_audio::decoder::{DecodeError, TrackSource};
use flowy_audio::mixer::FrameSource;
use flowy_audio::range_reader::default_client;
use flowy_plugin_api::NoRewrite;

fn open(
    url: String,
    len: u64,
    rate: u32,
    ch: usize,
    start: u64,
) -> Result<TrackSource, DecodeError> {
    TrackSource::open(
        default_client(),
        stream(url, Some(len)),
        Arc::new(NoRewrite),
        rate,
        ch,
        start,
        false,
    )
}

fn read_all(s: &mut TrackSource, ch: usize) -> Vec<f32> {
    let mut all = Vec::new();
    let mut buf = vec![0.0f32; 1024 * ch];
    loop {
        let n = s.read(&mut buf);
        all.extend_from_slice(&buf[..n]);
        if n < buf.len() {
            return all;
        }
    }
}

/// Estimated tone frequency in Hz from the zero crossings of the left channel, ignoring the first
/// and last half second (encoder priming/padding is noisy).
fn tone_hz(samples: &[f32], ch: usize, rate: u32) -> f64 {
    let left: Vec<f32> = samples.iter().step_by(ch).copied().collect();
    let margin = rate as usize / 2;
    let mid = &left[margin..left.len() - margin];
    let crossings = mid
        .windows(2)
        .filter(|w| (w[0] < 0.0) != (w[1] < 0.0))
        .count();
    crossings as f64 / 2.0 / (mid.len() as f64 / rate as f64)
}

#[test]
fn decodes_and_resamples_44k_to_48k() {
    let body = fixture();
    let srv = serve(body.clone(), Behavior::Normal);
    let mut s = open(srv.url("/t.m4a"), body.len() as u64, 48_000, 2, 0).unwrap();
    let dur = s.duration_ms().unwrap();
    assert!((4900..=5100).contains(&dur), "duration {dur}");

    let samples = read_all(&mut s, 2);
    let frames = samples.len() / 2;
    assert!((frames as i64 - 240_000).abs() < 3500, "frames={frames}");
    // The 440 Hz pitch must survive the resampling.
    let hz = tone_hz(&samples, 2, 48_000);
    assert!((hz - 440.0).abs() < 3.0, "tone {hz} Hz");
    let peak = samples.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    assert!((0.33..0.40).contains(&peak), "peak {peak}");
    assert!(s.position_ms() >= 4900);
}

#[test]
fn passthrough_when_rates_match_and_mono_downmix() {
    let body = fixture();
    let srv = serve(body.clone(), Behavior::Normal);
    let mut s = open(srv.url("/t.m4a"), body.len() as u64, 44_100, 1, 0).unwrap();
    let samples = read_all(&mut s, 1);
    assert!(
        (samples.len() as i64 - 220_500).abs() < 3000,
        "len={}",
        samples.len()
    );
}

#[test]
fn seek_lands_on_requested_position() {
    let body = fixture();
    let srv = serve(body.clone(), Behavior::Normal);
    let mut s = open(srv.url("/t.m4a"), body.len() as u64, 48_000, 2, 0).unwrap();
    let mut buf = vec![0.0f32; 2048];
    s.read(&mut buf);
    s.seek_ms(3000).unwrap();
    assert_eq!(s.position_ms(), 3000);
    let samples = read_all(&mut s, 2);
    let frames = samples.len() / 2;
    assert!(
        (frames as i64 - 96_000).abs() < 3000,
        "frames after seek={frames}"
    );
    let hz = tone_hz(&samples, 2, 48_000);
    assert!((hz - 440.0).abs() < 4.0, "tone {hz} Hz");
}

#[test]
fn starting_offset_is_applied_on_open() {
    let body = fixture();
    let srv = serve(body.clone(), Behavior::Normal);
    let mut s = open(srv.url("/t.m4a"), body.len() as u64, 48_000, 2, 2000).unwrap();
    assert_eq!(s.position_ms(), 2000);
    let frames = read_all(&mut s, 2).len() / 2;
    assert!((frames as i64 - 144_000).abs() < 3000, "frames={frames}");
}

#[test]
fn expired_url_surfaces_as_expired() {
    let srv = serve(Vec::new(), Behavior::Forbidden);
    let r = open(srv.url("/t.m4a"), 100_000, 48_000, 2, 0);
    assert!(matches!(r, Err(DecodeError::Expired)), "{:?}", r.err());
}

#[test]
fn normalization_attenuates_loud_tracks() {
    let body = fixture();
    let srv = serve(body.clone(), Behavior::Normal);
    let mut st = stream(srv.url("/t.m4a"), Some(body.len() as u64));
    st.loudness_db = Some(6.0);
    let mut s = TrackSource::open(
        default_client(),
        st,
        Arc::new(NoRewrite),
        44_100,
        2,
        0,
        true,
    )
    .unwrap();
    let peak = read_all(&mut s, 2)
        .iter()
        .fold(0.0f32, |m, v| m.max(v.abs()));
    assert!((0.17..0.20).contains(&peak), "peak {peak}"); // ~0.363 * 0.501
}
