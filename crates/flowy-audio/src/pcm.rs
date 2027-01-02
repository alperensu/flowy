//! Tam bir yerel ses dosyasını tek kanallı PCM olarak parça parça verir (analiz için; çalma
//! hattından ayrı, ağsız).

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::decoder::{DecodeError, TrackDecoder};

/// Dosyayı çözer; her paketin tek kanala indirilmiş örneklerini `on_chunk(örnekler, hız,
/// ilerleme 0..1)` ile verir. `cancel` kalkarsa ya da `on_chunk` `false` dönerse durur
/// (`Ok(false)`). Dosya sonuna varılırsa `Ok(true)`.
pub fn decode_mono(
    path: &Path,
    cancel: &AtomicBool,
    mut on_chunk: impl FnMut(&[f32], u32, f32) -> bool,
) -> Result<bool, DecodeError> {
    let mut dec = TrackDecoder::open_file(path)?;
    let total_ms = dec.duration_ms.filter(|&d| d > 0);
    let mut buf: Vec<f32> = Vec::new();
    let mut mono: Vec<f32> = Vec::new();
    let mut done_frames: u64 = 0;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Ok(false);
        }
        let Some((r, ch)) = dec.next_samples_unless(&mut buf, cancel)? else {
            return Ok(!cancel.load(Ordering::Relaxed));
        };
        mono.clear();
        let inv = 1.0 / ch as f32;
        mono.extend(buf.chunks_exact(ch).map(|f| f.iter().sum::<f32>() * inv));
        done_frames += mono.len() as u64;
        let progress = match total_ms {
            Some(t) => ((done_frames * 1000 / u64::from(r.max(1))) as f32 / t as f32).min(1.0),
            None => 0.0,
        };
        if !on_chunk(&mono, r, progress) {
            return Ok(false);
        }
    }
}
