//! Yerel dosya girdisi: üretilmiş WAV, MP3 ve FLAC dosyaları normal kaynak yolundan
//! (`TrackSource`) çözülür ve aranır. Ses aygıtı gerekmez.

use std::collections::HashMap;
use std::fs::File;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use flowy_audio::decoder::{DecodeError, SourceOptions, TrackSource};
use flowy_audio::local::{self, LocalFile, LocalFiles, LocalOpenError};
use flowy_audio::mixer::FrameSource;
use flowy_plugin_api::NoRewrite;

// ---- fixture generators -------------------------------------------------------------------

/// 440 Hz sinüs, 16 bit PCM WAV.
fn wav_16(rate: u32, channels: u16, secs: f32) -> Vec<u8> {
    let frames = (rate as f32 * secs) as usize;
    let mut data = Vec::new();
    for i in 0..frames {
        let v =
            ((i as f32 / rate as f32 * 440.0 * std::f32::consts::TAU).sin() * 0.4 * 32767.0) as i16;
        for _ in 0..channels {
            data.extend(v.to_le_bytes());
        }
    }
    riff(rate, channels, 16, 1, &data)
}

/// 440 Hz sinüs, 24 bit PCM WAV.
fn wav_24(rate: u32, channels: u16, secs: f32) -> Vec<u8> {
    let frames = (rate as f32 * secs) as usize;
    let mut data = Vec::new();
    for i in 0..frames {
        let v = ((i as f32 / rate as f32 * 440.0 * std::f32::consts::TAU).sin() * 0.4 * 8_388_607.0)
            as i32;
        for _ in 0..channels {
            data.extend(&v.to_le_bytes()[..3]);
        }
    }
    riff(rate, channels, 24, 1, &data)
}

fn riff(rate: u32, channels: u16, bits: u16, format: u16, data: &[u8]) -> Vec<u8> {
    let block = channels * bits / 8;
    let mut v = Vec::new();
    v.extend(b"RIFF");
    v.extend((36 + data.len() as u32).to_le_bytes());
    v.extend(b"WAVEfmt ");
    v.extend(16u32.to_le_bytes());
    v.extend(format.to_le_bytes());
    v.extend(channels.to_le_bytes());
    v.extend(rate.to_le_bytes());
    v.extend((rate * block as u32).to_le_bytes());
    v.extend(block.to_le_bytes());
    v.extend(bits.to_le_bytes());
    v.extend(b"data");
    v.extend((data.len() as u32).to_le_bytes());
    v.extend(data);
    v
}

/// Sessiz MPEG-1 Layer III, 44,1 kHz, 128 kb/s: kare başına 1152 örnek.
fn mp3_silent(frames: usize) -> Vec<u8> {
    let mut v = Vec::new();
    for _ in 0..frames {
        v.extend([0xFF, 0xFB, 0x90, 0x00]);
        v.extend(vec![0u8; 413]);
    }
    v
}

/// Başına büyük bir ID3v2.4 etiketi (kapak resmi büyüklüğünde dolgu) eklenmiş MP3.
fn with_id3v2(body: Vec<u8>, pad: usize) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend(b"ID3");
    v.extend([4, 0, 0]);
    // Eşzamanlı güvenli boyut.
    v.extend([
        ((pad >> 21) & 0x7F) as u8,
        ((pad >> 14) & 0x7F) as u8,
        ((pad >> 7) & 0x7F) as u8,
        (pad & 0x7F) as u8,
    ]);
    v.extend(vec![0u8; pad]);
    v.extend(body);
    v
}

fn crc8(data: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &b in data {
        crc ^= b;
        for _ in 0..8 {
            crc = if crc & 0x80 != 0 {
                (crc << 1) ^ 0x07
            } else {
                crc << 1
            };
        }
    }
    crc
}

fn crc16(data: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &b in data {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x8005
            } else {
                crc << 1
            };
        }
    }
    crc
}

/// 440 Hz sinüs, 16 bit, 44,1 kHz stereo FLAC (yalnız "verbatim" alt kareler; kodlayıcı yok).
fn flac_tone(secs: f32) -> Vec<u8> {
    const RATE: u32 = 44_100;
    const BLOCK: usize = 1152;
    let total = (RATE as f32 * secs) as usize;
    let mut out = Vec::new();
    out.extend(b"fLaC");
    out.extend([0x80, 0, 0, 34]);
    out.extend((BLOCK as u16).to_be_bytes());
    out.extend((BLOCK as u16).to_be_bytes());
    out.extend([0, 0, 0, 0, 0, 0]);
    let packed: u64 = ((RATE as u64) << 44) | (1u64 << 41) | (15u64 << 36) | total as u64;
    out.extend(packed.to_be_bytes());
    out.extend([0u8; 16]);
    let (mut n, mut frame_no) = (0usize, 0u8);
    while n < total {
        let len = BLOCK.min(total - n);
        let mut f = vec![0xFF, 0xF8];
        let (bs_code, tail): (u8, Option<u16>) = if len == BLOCK {
            (0b0011, None)
        } else {
            (0b0111, Some((len - 1) as u16))
        };
        f.push((bs_code << 4) | 0b1001);
        f.push(0b0001_1000); // L/R bağımsız, 16 bit
        assert!(frame_no < 128, "tek baytlık çerçeve numarası");
        f.push(frame_no);
        if let Some(t) = tail {
            f.extend(t.to_be_bytes());
        }
        f.push(crc8(&f));
        for _ch in 0..2 {
            f.push(0x02); // verbatim alt kare
            for i in 0..len {
                let t = (n + i) as f32 / RATE as f32;
                let s = ((t * 440.0 * std::f32::consts::TAU).sin() * 0.4 * 32767.0) as i16;
                f.extend(s.to_be_bytes());
            }
        }
        f.extend(crc16(&f).to_be_bytes());
        out.extend(f);
        n += len;
        frame_no += 1;
    }
    out
}

// ---- test file source ----------------------------------------------------------------------

#[derive(Default)]
struct DirFiles {
    files: Mutex<HashMap<String, (PathBuf, String)>>,
    dir: Option<tempfile::TempDir>,
}

impl DirFiles {
    fn new() -> Self {
        Self {
            files: Mutex::default(),
            dir: Some(tempfile::tempdir().unwrap()),
        }
    }
    fn add(&self, id: &str, name: &str, bytes: &[u8]) {
        let path = self.dir.as_ref().unwrap().path().join(name);
        std::fs::write(&path, bytes).unwrap();
        let ext = name.rsplit('.').next().unwrap_or("").to_string();
        self.files
            .lock()
            .unwrap()
            .insert(id.to_string(), (path, ext));
    }
    fn remove_file(&self, id: &str) {
        let (path, _) = self.files.lock().unwrap().get(id).unwrap().clone();
        std::fs::remove_file(path).unwrap();
    }
}

impl LocalFiles for DirFiles {
    fn open(&self, id: &str) -> Result<LocalFile, LocalOpenError> {
        let (path, ext) = self
            .files
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or_else(|| LocalOpenError::Missing("kayıtlı değil".into()))?;
        let file = File::open(&path).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => LocalOpenError::Missing("dosya yok".into()),
            _ => LocalOpenError::Failed(e.to_string()),
        })?;
        let len = file.metadata().unwrap().len();
        Ok(LocalFile {
            file,
            len,
            ext: Some(ext),
        })
    }
}

fn open(
    files: &Arc<DirFiles>,
    id: &str,
    rate: u32,
    ch: usize,
    start: u64,
) -> Result<TrackSource, DecodeError> {
    TrackSource::open_local(
        files.clone(),
        id,
        (rate, ch),
        start,
        SourceOptions::default(),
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

fn tone_hz(samples: &[f32], ch: usize, rate: u32) -> f64 {
    let left: Vec<f32> = samples.iter().step_by(ch).copied().collect();
    let margin = rate as usize / 4;
    let mid = &left[margin..left.len() - margin];
    let crossings = mid
        .windows(2)
        .filter(|w| (w[0] < 0.0) != (w[1] < 0.0))
        .count();
    crossings as f64 / 2.0 / (mid.len() as f64 / rate as f64)
}

fn peak(samples: &[f32]) -> f32 {
    samples.iter().fold(0.0, |m, v| m.max(v.abs()))
}

// ---- tests ---------------------------------------------------------------------------------

#[test]
fn wav_16_bit_decodes_resamples_and_keeps_pitch() {
    let files = Arc::new(DirFiles::new());
    files.add("w", "a.wav", &wav_16(44_100, 2, 2.0));
    let mut s = open(&files, "w", 48_000, 2, 0).unwrap();
    assert!((1990..=2010).contains(&s.duration_ms().unwrap()));
    let samples = read_all(&mut s, 2);
    assert!(
        (samples.len() as i64 / 2 - 96_000).abs() < 3000,
        "frames={}",
        samples.len() / 2
    );
    let hz = tone_hz(&samples, 2, 48_000);
    assert!((hz - 440.0).abs() < 4.0, "tone {hz} Hz");
    assert!((0.3..0.45).contains(&peak(&samples)));
}

#[test]
fn wav_seek_lands_on_the_position_and_playback_continues() {
    let files = Arc::new(DirFiles::new());
    files.add("w", "a.wav", &wav_16(44_100, 2, 3.0));
    let mut s = open(&files, "w", 44_100, 2, 0).unwrap();
    let mut buf = vec![0.0f32; 2048];
    s.read(&mut buf);
    s.seek_ms(2000);
    assert_eq!(s.position_ms(), 2000);
    let samples = read_all(&mut s, 2);
    let frames = samples.len() / 2;
    assert!((frames as i64 - 44_100).abs() < 2500, "frames={frames}");
    let hz = tone_hz(&samples, 2, 44_100);
    assert!((hz - 440.0).abs() < 4.0, "tone {hz} Hz");
    // Başlangıç konumu açılışta da uygulanır.
    let s2 = open(&files, "w", 44_100, 2, 1500).unwrap();
    assert_eq!(s2.position_ms(), 1500);
}

#[test]
fn wav_24_bit_96k_mono_and_high_rate_are_supported() {
    let files = Arc::new(DirFiles::new());
    files.add("hi", "hi.wav", &wav_24(96_000, 1, 1.0));
    let mut s = open(&files, "hi", 48_000, 2, 0).unwrap();
    let samples = read_all(&mut s, 2);
    assert!(
        (samples.len() as i64 / 2 - 48_000).abs() < 3000,
        "frames={}",
        samples.len() / 2
    );
    let hz = tone_hz(&samples, 2, 48_000);
    assert!((hz - 440.0).abs() < 4.0, "tone {hz} Hz");
    assert!((0.3..0.45).contains(&peak(&samples)), "peak");
}

#[test]
fn flac_decodes_and_seeks() {
    let files = Arc::new(DirFiles::new());
    files.add("f", "a.flac", &flac_tone(2.5));
    let mut s = open(&files, "f", 44_100, 2, 0).unwrap();
    assert!((2450..=2550).contains(&s.duration_ms().unwrap()));
    let samples = read_all(&mut s, 2);
    assert!(
        (samples.len() as i64 / 2 - 110_250).abs() < 2500,
        "frames={}",
        samples.len() / 2
    );
    let hz = tone_hz(&samples, 2, 44_100);
    assert!((hz - 440.0).abs() < 4.0, "tone {hz} Hz");
    assert!((0.3..0.45).contains(&peak(&samples)));

    let mut s = open(&files, "f", 44_100, 2, 0).unwrap();
    let mut buf = vec![0.0f32; 2048];
    s.read(&mut buf);
    s.seek_ms(1500);
    assert_eq!(s.position_ms(), 1500);
    let frames = read_all(&mut s, 2).len() / 2;
    assert!((frames as i64 - 44_100).abs() < 2500, "frames={frames}");
}

#[test]
fn mp3_decodes_and_seeks_also_behind_a_large_id3v2_tag() {
    let files = Arc::new(DirFiles::new());
    let body = mp3_silent(100); // ~2,6 s
    files.add("m", "plain.mp3", &body);
    files.add("t", "tagged.mp3", &with_id3v2(body.clone(), 200_000));
    for id in ["m", "t"] {
        let mut s = open(&files, id, 44_100, 2, 0).unwrap();
        let samples = read_all(&mut s, 2);
        let frames = samples.len() / 2;
        assert!(
            (frames as i64 - 115_200).abs() < 4700,
            "{id}: frames={frames}"
        );
        let mut s = open(&files, id, 44_100, 2, 0).unwrap();
        let mut buf = vec![0.0f32; 2048];
        s.read(&mut buf);
        s.seek_ms(1500);
        let pos = s.position_ms();
        assert!(pos.abs_diff(1500) < 60, "{id}: position {pos}");
        let frames = read_all(&mut s, 2).len() / 2;
        assert!(
            (frames as i64 - 49_000).abs() < 4700,
            "{id}: frames after seek={frames}"
        );
    }
}

#[test]
fn content_decides_the_format_not_the_extension() {
    let files = Arc::new(DirFiles::new());
    // WAV içeriği, yanlış uzantı.
    files.add("x", "mislabeled.mp3", &wav_16(44_100, 2, 1.0));
    let mut s = open(&files, "x", 44_100, 2, 0).unwrap();
    let frames = read_all(&mut s, 2).len() / 2;
    assert!((frames as i64 - 44_100).abs() < 2500, "frames={frames}");
}

#[test]
fn garbage_and_missing_files_fail_cleanly() {
    let files = Arc::new(DirFiles::new());
    files.add("junk", "junk.flac", &[7u8; 5000]);
    files.add("gone", "gone.wav", &wav_16(44_100, 2, 0.5));
    files.remove_file("gone");
    assert!(open(&files, "junk", 44_100, 2, 0).is_err());
    assert!(open(&files, "gone", 44_100, 2, 0).is_err());
    assert!(open(&files, "unknown", 44_100, 2, 0).is_err());
}

#[test]
fn engine_path_routes_local_urls_through_the_installed_files() {
    let files = Arc::new(DirFiles::new());
    files.add("route-1", "a.wav", &wav_16(44_100, 2, 1.0));
    local::install(files.clone());
    let stream = local::stream_for("route-1", 1, Some("wav"));
    let mut s = TrackSource::open_with(
        flowy_audio::shared_client(),
        stream,
        Arc::new(NoRewrite),
        44_100,
        2,
        0,
        SourceOptions::default(),
    )
    .expect("local stream opens without any network");
    let frames = read_all(&mut s, 2).len() / 2;
    assert!((frames as i64 - 44_100).abs() < 2500, "frames={frames}");
}

// ---- gerçek kodlayıcı çıktısı (ffmpeg ile üretilmiş, küçük 440 Hz sinüs dosyaları) ----------

fn real_fixture(name: &str) -> Vec<u8> {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/local")
        .join(name);
    std::fs::read(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

/// Açar, tam çözer, perdeyi doğrular; ardından arar ve kalan süreyi doğrular.
fn check_real(name: &str, rate: u32, ch: usize, dur_ms: u64) {
    let files = Arc::new(DirFiles::new());
    files.add("r", name, &real_fixture(name));
    let mut s = open(&files, "r", rate, 2, 0).unwrap_or_else(|e| panic!("{name}: {e}"));
    let d = s
        .duration_ms()
        .unwrap_or_else(|| panic!("{name}: süre yok"));
    assert!(d.abs_diff(dur_ms) < 120, "{name}: süre {d}");
    let samples = read_all(&mut s, 2);
    let frames = (samples.len() / 2) as i64;
    let want = (rate as u64 * dur_ms / 1000) as i64;
    assert!(
        (frames - want).abs() < (rate as i64) / 10,
        "{name}: kare {frames} / {want}"
    );
    let hz = tone_hz(&samples, 2, rate);
    assert!((hz - 440.0).abs() < 6.0, "{name}: perde {hz} Hz");
    assert!(peak(&samples) > 0.03, "{name}: sessiz");
    let _ = ch;

    let mut s = open(&files, "r", rate, 2, 0).unwrap();
    let mut buf = vec![0.0f32; 2048];
    s.read(&mut buf);
    s.seek_ms(1500);
    assert!(s.position_ms().abs_diff(1500) < 80, "{name}: konum");
    let rest = read_all(&mut s, 2);
    let frames = (rest.len() / 2) as i64;
    let want = (rate as u64 * (dur_ms - 1500) / 1000) as i64;
    assert!(
        (frames - want).abs() < (rate as i64) / 8,
        "{name}: aramadan sonra kare {frames} / {want}"
    );
    let hz = tone_hz(&rest, 2, rate);
    assert!(
        (hz - 440.0).abs() < 8.0,
        "{name}: aramadan sonra perde {hz} Hz"
    );
}

#[test]
fn real_mp3_decodes_and_seeks() {
    check_real("tone.mp3", 44_100, 2, 2500);
}

#[test]
fn real_flac_decodes_and_seeks() {
    check_real("tone.flac", 44_100, 2, 2500);
}

#[test]
fn real_ogg_vorbis_decodes_and_seeks() {
    check_real("tone.ogg", 44_100, 2, 2500);
}

#[test]
fn real_opus_decodes_and_seeks() {
    check_real("tone.opus", 48_000, 2, 2500);
}

#[test]
fn real_alac_in_m4a_decodes_and_seeks() {
    check_real("tone_alac.m4a", 22_050, 1, 2500);
}

#[test]
fn real_aac_in_m4a_decodes_and_seeks() {
    check_real("tone_aac.m4a", 44_100, 2, 2500);
}

// ---- inceleme düzeltmeleri -------------------------------------------------------------------

struct PanicFiles;

impl LocalFiles for PanicFiles {
    fn open(&self, _id: &str) -> Result<LocalFile, LocalOpenError> {
        panic!("açıcı çöktü");
    }
}

#[test]
fn a_panic_while_opening_is_a_load_failure_not_a_lost_result() {
    let r = TrackSource::open_local(
        Arc::new(PanicFiles),
        "x",
        (44_100, 2),
        5_000,
        SourceOptions::default(),
    );
    assert!(r.is_err());
}

#[test]
fn truncated_and_malformed_files_with_a_nonzero_start_fail_or_play_without_panicking() {
    let files = Arc::new(DirFiles::new());
    let mp3 = real_fixture("tone.mp3");
    let flac = real_fixture("tone.flac");
    let opus = real_fixture("tone.opus");
    files.add("m", "t.mp3", &mp3[..mp3.len() / 3]);
    files.add("f", "t.flac", &flac[..flac.len() / 5]);
    files.add("o", "t.opus", &opus[..opus.len() / 4]);
    let mut mangled = flac.clone();
    for b in mangled.iter_mut().skip(200).step_by(7) {
        *b ^= 0x5A;
    }
    files.add("x", "m.flac", &mangled);
    for id in ["m", "f", "o", "x"] {
        // Sonuç Ok ya da Err olabilir; önemli olan dönmesi (panik/asılma yok).
        if let Ok(mut s) = open(&files, id, 44_100, 2, 1_500) {
            let _ = read_all(&mut s, 2);
        }
    }
}

/// `a` içindeki `b` dizisinin en iyi örnek kaymasını döndürür (|fark| en küçük).
fn best_lag(reference: &[f32], probe: &[f32], max_lag: i64) -> i64 {
    let n = probe.len().min(2000);
    let mut best = (f32::MAX, 0i64);
    for lag in -max_lag..=max_lag {
        let mut err = 0.0f32;
        for (i, &p) in probe.iter().enumerate().take(n) {
            let j = i as i64 + lag;
            if j < 0 || j as usize >= reference.len() {
                err += 1.0;
                continue;
            }
            err += (p - reference[j as usize]).abs();
        }
        if err < best.0 {
            best = (err, lag);
        }
    }
    best.1
}

#[test]
fn opus_pre_skip_applies_only_at_the_real_stream_start() {
    let files = Arc::new(DirFiles::new());
    files.add("o", "tone.opus", &real_fixture("tone.opus"));
    let mut s = open(&files, "o", 48_000, 2, 0).unwrap();
    let full = read_all(&mut s, 2);
    let left_full: Vec<f32> = full.iter().step_by(2).copied().collect();
    // Kayıtlı konumdan taze açılış: örnek hizası sürekli çözümle aynı olmalı.
    let mut s = open(&files, "o", 48_000, 2, 1_000).unwrap();
    let part = read_all(&mut s, 2);
    let left_part: Vec<f32> = part.iter().step_by(2).copied().collect();
    let skip = 48_000usize; // 1000 ms
    let skip_samples = &left_part[4800..];
    let lag = best_lag(&left_full[skip + 4800 - 400..], skip_samples, 400) - 400;
    assert!(lag.abs() <= 3, "sürekli çözümle örnek kayması {lag}");
}

#[test]
fn opus_seek_after_the_end_lands_where_a_continuous_decode_is() {
    let files = Arc::new(DirFiles::new());
    files.add("o", "tone.opus", &real_fixture("tone.opus"));
    let mut s = open(&files, "o", 48_000, 2, 0).unwrap();
    let full = read_all(&mut s, 2);
    let left_full: Vec<f32> = full.iter().step_by(2).copied().collect();
    // The stream ran to its end; a seek back into it must land on the same samples as
    // continuous playback (the pre-skip is trimmed once per decode start, never twice).
    s.seek_ms(1_000);
    let again = read_all(&mut s, 2);
    let left_again: Vec<f32> = again.iter().step_by(2).copied().collect();
    assert!(
        left_again.len() > 4800 + 400,
        "seek sonrası ses geldi: {}",
        left_again.len()
    );
    let lag = best_lag(
        &left_full[48_000 + 4_800 - 400..],
        &left_again[4_800..],
        400,
    ) - 400;
    assert!(lag.abs() <= 3, "EOF sonrası seek kayması {lag}");
    // And back to the very start: identical to the first decode, sample for sample.
    s.seek_ms(0);
    let start = read_all(&mut s, 2);
    let n = start.len().min(full.len()).min(9_600);
    let lag0 = best_lag(&full[..n], &start[..n], 200);
    assert_eq!(lag0, 0, "başa seek, ilk çözümle aynı örnekler");
}

#[test]
fn opus_first_samples_are_the_same_whether_opened_at_zero_or_sought_to_zero() {
    let files = Arc::new(DirFiles::new());
    files.add("o", "tone.opus", &real_fixture("tone.opus"));
    let mut fresh = open(&files, "o", 48_000, 2, 0).unwrap();
    let a = read_all(&mut fresh, 2);
    let mut sought = open(&files, "o", 48_000, 2, 0).unwrap();
    sought.seek_ms(0);
    let b = read_all(&mut sought, 2);
    let n = a.len().min(b.len());
    assert!(n > 48_000, "yeterli örnek: {n}");
    assert!(
        a.len().abs_diff(b.len()) <= 4,
        "aynı uzunluk (çift kırpma yok): {} / {}",
        a.len(),
        b.len()
    );
    assert_eq!(best_lag(&a[..9_600], &b[..9_600], 200), 0);
}

#[test]
fn opus_fresh_open_at_a_position_and_a_seek_to_it_land_on_the_same_sample() {
    let files = Arc::new(DirFiles::new());
    files.add("o", "tone.opus", &real_fixture("tone.opus"));
    let mut fresh = open(&files, "o", 48_000, 2, 1_000).unwrap();
    let a = read_all(&mut fresh, 2);
    let mut sought = open(&files, "o", 48_000, 2, 0).unwrap();
    sought.seek_ms(1_000);
    let b = read_all(&mut sought, 2);
    let la: Vec<f32> = a.iter().step_by(2).copied().collect();
    let lb: Vec<f32> = b.iter().step_by(2).copied().collect();
    assert!(la.len() > 5_000 && lb.len() > 5_000);
    let lag = best_lag(&la[400..], &lb[400..], 200);
    assert!(lag.abs() <= 3, "taze açılış ile seek farkı {lag} örnek");
}
