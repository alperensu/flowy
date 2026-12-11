mod common;

use std::sync::Arc;

use common::{Behavior, fixture, fixture_named, serve, stream};
use flowy_audio::decoder::{DecodeError, TrackSource};
use flowy_audio::mixer::FrameSource;
use flowy_audio::range_reader::default_client;
use flowy_plugin_api::NoRewrite;
use std::time::{Duration, Instant};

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
    let t = std::time::Instant::now();
    loop {
        let n = s.read(&mut buf);
        all.extend_from_slice(&buf[..n]);
        if n == 0 {
            if s.finished() {
                return all;
            }
            assert!(
                t.elapsed() < std::time::Duration::from_secs(20),
                "decode stalled"
            );
            std::thread::sleep(std::time::Duration::from_millis(1));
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
    s.seek_ms(3000);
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

#[test]
fn queue_stays_bounded_over_a_long_track() {
    let body = fixture_named("tone_long_40s.m4a");
    let srv = serve(body.clone(), Behavior::Normal);
    let mut s = open(srv.url("/t.m4a"), body.len() as u64, 48_000, 2, 0).unwrap();
    let mut total = 0usize;
    let mut max_cap = 0usize;
    let mut sizes = [333usize, 1024, 77, 4096, 2050].iter().cycle();
    let t = Instant::now();
    while !s.finished() {
        let n = *sizes.next().unwrap() * 2;
        let mut buf = vec![0.0f32; n];
        let got = s.read(&mut buf);
        total += got;
        max_cap = max_cap.max(s.queue_capacity());
        if got == 0 {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(t.elapsed() < Duration::from_secs(60));
    }
    assert!(
        total / 2 > 40 * 48_000 - 5000,
        "decoded {} frames",
        total / 2
    );
    // 2 s of back-pressure (192k samples) plus one packet; the whole track would be 3.8M samples.
    assert!(max_cap < 400_000, "queue capacity grew to {max_cap}");
}

#[test]
fn fragmented_mp4_decodes_with_duration_and_seek() {
    let body = fixture_named("tone_44k_dash.m4a");
    let srv = serve(body.clone(), Behavior::Normal);
    let mut s = open(srv.url("/t.m4a"), body.len() as u64, 48_000, 2, 0).unwrap();
    let dur = s.duration_ms().expect("duration for fragmented mp4");
    assert!((4500..=5500).contains(&dur), "duration {dur}");
    let frames = read_all(&mut s, 2).len() / 2;
    assert!((frames as i64 - 240_000).abs() < 4000, "frames={frames}");
    s.seek_ms(3000);
    let after = read_all(&mut s, 2);
    let hz = tone_hz(&after, 2, 48_000);
    assert!(
        (after.len() / 2) as i64 > 80_000,
        "after seek frames {}",
        after.len() / 2
    );
    assert!((hz - 440.0).abs() < 5.0, "tone {hz}");
}

#[test]
fn reads_never_block_while_the_network_stalls() {
    let body = fixture_named("tone_long_40s.m4a");
    // The probe and the first read-ahead pass; everything later stalls for 4 s.
    let srv = serve(
        body.clone(),
        Behavior::StallAfter(1, Duration::from_secs(4)),
    );
    let mut s = open(srv.url("/t.m4a"), body.len() as u64, 48_000, 2, 36_000).unwrap();
    // Drain what is decodable, then the worker waits on the stalled chunk.
    let mut buf = vec![0.0f32; 4096];
    let mut idle = Instant::now();
    while idle.elapsed() < Duration::from_millis(500) {
        if s.read(&mut buf) > 0 {
            idle = Instant::now();
        } else {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    assert!(!s.finished(), "should be starved, not finished");
    let t = Instant::now();
    for _ in 0..200 {
        assert_eq!(s.read(&mut buf), 0);
        let _ = s.available();
    }
    s.seek_ms(1000);
    assert!(
        t.elapsed() < Duration::from_millis(50),
        "blocked for {:?}",
        t.elapsed()
    );
}

#[test]
fn malformed_mp4_boxes_do_not_overflow_or_loop() {
    use flowy_audio::decoder::mp4_duration_ms;
    // 64-bit largesize of u64::MAX.
    let mut huge = vec![0, 0, 0, 1];
    huge.extend_from_slice(b"free");
    huge.extend_from_slice(&u64::MAX.to_be_bytes());
    huge.extend_from_slice(&[0; 16]);
    assert_eq!(mp4_duration_ms(&huge), None);
    // Size 4 (smaller than a header) must not loop.
    let mut tiny = vec![0, 0, 0, 4];
    tiny.extend_from_slice(b"free");
    assert_eq!(mp4_duration_ms(&tiny), None);
    // sidx claiming 65535 references but truncated; moov with a huge child size.
    let mut sidx = vec![0, 0, 0, 40];
    sidx.extend_from_slice(b"sidx");
    sidx.extend_from_slice(&[0; 12]);
    sidx.extend_from_slice(&[0xff, 0xff, 0xff, 0xff]);
    sidx.extend_from_slice(&[0xff; 16]);
    assert_eq!(mp4_duration_ms(&sidx), None);
    let mut moov = vec![0, 0, 0, 24];
    moov.extend_from_slice(b"moov");
    moov.extend_from_slice(&[0xff, 0xff, 0xff, 0xff]);
    moov.extend_from_slice(b"mvex");
    moov.extend_from_slice(&[0; 8]);
    assert_eq!(mp4_duration_ms(&moov), None);
}
