//! Akıllı geçişler: aynı albümün ardışık şarkıları arasında yumuşak geçiş yoktur (kesintisiz
//! geçilir), giden şarkı zaten kendiliğinden sönüyorsa yumuşak geçiş sönmenin başladığı
//! yerden başlar (süre kısalır).
//!
//! Burada yalnız saf kararlar bulunur; karıştırıcı (`mixer.rs`) bunları kullanır.

/// Düzey zarfı blok uzunluğu.
pub const BLOCK_MS: u32 = 100;
/// Sönmenin sayılması için en kısa süre.
const MIN_FADE_MS: u32 = 600;
/// Son düzey, gövdenin en çok bu oranında olmalı (−20 dB).
const END_RATIO: f32 = 0.1;
/// Sönmenin başlangıç eşiği: gövdenin −3 dB'si.
const SHOULDER: f32 = 0.7;
/// Zarf tabanı (−80 dBFS).
const FLOOR: f32 = 1.0e-4;

/// İki şarkı aynı albümde mi? Kimlik varsa kimlikle, yoksa (boş değil) adla karşılaştırır;
/// ikisinin de albümü yoksa `false`.
pub fn same_album(
    a: Option<(&str, &str)>, // (albüm kimliği, albüm adı)
    b: Option<(&str, &str)>,
) -> bool {
    let (Some((id_a, name_a)), Some((id_b, name_b))) = (a, b) else {
        return false;
    };
    if !id_a.is_empty() && !id_b.is_empty() {
        return id_a == id_b;
    }
    let (na, nb) = (name_a.trim(), name_b.trim());
    !na.is_empty() && na.to_lowercase() == nb.to_lowercase()
}

/// Aralıklı örneklerin blok başına RMS zarfı (`block_frames` kare = bir değer; sondaki eksik
/// blok atılır).
pub fn envelope(
    interleaved: impl Iterator<Item = f32>,
    channels: usize,
    block_frames: usize,
    out: &mut Vec<f32>,
) {
    out.clear();
    let ch = channels.max(1);
    let block_samples = block_frames.max(1) * ch;
    let (mut sum, mut n) = (0.0f64, 0usize);
    for s in interleaved {
        let s = if s.is_finite() { f64::from(s) } else { 0.0 };
        sum += s * s;
        n += 1;
        if n == block_samples {
            out.push((sum / n as f64).sqrt() as f32);
            sum = 0.0;
            n = 0;
        }
    }
}

/// Zarfta (bloklar, sondan biri son blok) giden şarkının doğal sönmesinin başladığı blok
/// dizini; sönme yoksa `None`.
///
/// Gövde düzeyi pencerenin ilk yarısının en yüksek (iki blok ortalamalı) zarfıdır. Sönmenin
/// başı, zarfın gövdenin −3 dB'sinin üstünde olduğu son bloğun hemen sonrasıdır; sonrasında
/// zarf bir daha −3 dB'yi aşmamalıdır. Sönme en az 600 ms sürmeli ve son düzey gövdenin
/// −20 dB altında olmalıdır (aksi halde şarkı alışılmış biçimde bitiyordur).
pub fn natural_fade_start(env: &[f32], block_ms: u32) -> Option<usize> {
    let m = env.len();
    if m < 3 {
        return None;
    }
    // İki blokluk kayan ortalama: tek bir vuruş sönmeyi bozmasın.
    let smooth: Vec<f32> = (0..m)
        .map(|i| (env[i.saturating_sub(1)] + env[i]) * 0.5)
        .collect();
    let body = smooth[..=m / 2].iter().copied().fold(0.0f32, f32::max);
    if body < FLOOR * 10.0 {
        return None;
    }
    let start = smooth
        .iter()
        .rposition(|v| *v > body * SHOULDER)
        .map_or(0, |last| last + 1);
    if start >= m {
        return None;
    }
    let len_ms = (m - start) as u32 * block_ms;
    if len_ms < MIN_FADE_MS {
        return None;
    }
    let end_level = env[m - 2..].iter().copied().fold(0.0f32, f32::max);
    if end_level.max(FLOOR) > body * END_RATIO {
        return None;
    }
    Some(start)
}

/// Yumuşak geçiş süresi (kare): ayarlanan `cf_frames` ile sönmenin kalan uzunluğundan küçüğü
/// (en az `cf_frames / 4` ve 400 ms'in küçüğü: çok kısa geçiş duyulmaz).
pub fn shortened_crossfade(
    cf_frames: u64,
    rate: u32,
    env_blocks: usize,
    fade_start_block: usize,
    block_frames: usize,
) -> u64 {
    let fade_blocks = env_blocks.saturating_sub(fade_start_block) as u64;
    let fade_frames = fade_blocks * block_frames as u64;
    let floor = (cf_frames / 4).min(u64::from(rate) * 4 / 10);
    fade_frames.clamp(floor, cf_frames)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_album_uses_ids_then_names() {
        assert!(same_album(Some(("a1", "X")), Some(("a1", "Y"))));
        assert!(!same_album(Some(("a1", "X")), Some(("a2", "X"))));
        assert!(same_album(
            Some(("", "Abbey Road")),
            Some(("", " abbey road "))
        ));
        assert!(!same_album(Some(("", "")), Some(("", ""))));
        assert!(!same_album(None, Some(("a1", "X"))));
        assert!(!same_album(None, None));
    }

    fn env_of(levels: &[f32]) -> Vec<f32> {
        levels.to_vec()
    }

    #[test]
    fn steady_levels_have_no_natural_fade() {
        assert_eq!(natural_fade_start(&env_of(&[0.3; 30]), BLOCK_MS), None);
        // Dalgalı ama sönmeyen gövde.
        let wavy: Vec<f32> = (0..30).map(|i| 0.25 + 0.05 * ((i % 3) as f32)).collect();
        assert_eq!(natural_fade_start(&wavy, BLOCK_MS), None);
    }

    #[test]
    fn a_trailing_decay_is_found_where_it_starts() {
        // 2 sn gövde (0,3), sonra 2 sn üstel sönme.
        let mut e = vec![0.3f32; 20];
        for i in 0..20 {
            e.push(0.3 * 0.78f32.powi(i + 1));
        }
        let k = natural_fade_start(&e, BLOCK_MS).expect("fade");
        assert!((18..=22).contains(&k), "{k}");
    }

    #[test]
    fn a_silent_tail_counts_as_a_fade_start() {
        let mut e = vec![0.2f32; 20];
        e.extend([0.0f32; 12]);
        let k = natural_fade_start(&e, BLOCK_MS).expect("silent tail");
        assert!((18..=22).contains(&k), "{k}");
    }

    #[test]
    fn a_short_dip_or_shallow_decline_is_not_a_fade() {
        // Yalnız 300 ms'lik düşüş.
        let mut e = vec![0.3f32; 28];
        e.extend([0.15, 0.05]);
        assert_eq!(natural_fade_start(&e, BLOCK_MS), None);
        // Uzun ama sığ azalma: son düzey gövdenin −20 dB'sine inmiyor.
        let shallow: Vec<f32> = (0..30).map(|i| 0.3 - 0.003 * i as f32).collect();
        assert_eq!(natural_fade_start(&shallow, BLOCK_MS), None);
    }

    #[test]
    fn the_crossfade_is_shortened_to_the_fade_never_lengthened() {
        let rate = 48_000u32;
        let block = (rate * BLOCK_MS / 1000) as usize;
        let cf = 6 * u64::from(rate);
        // 40 bloklu zarf (4 sn), sönme 25. bloktan: 15 blok = 1,5 sn.
        let short = shortened_crossfade(cf, rate, 40, 25, block);
        assert_eq!(short, 15 * block as u64);
        // Sönme tüm pencereyi kaplıyor ve uzun: ayarlanan süreyi aşmaz.
        let full = shortened_crossfade(cf, rate, 100, 0, block);
        assert_eq!(full, cf);
        // Çok kısa sönme: taban (cf/4 ile 400 ms'in küçüğü).
        let tiny = shortened_crossfade(cf, rate, 40, 39, block);
        assert_eq!(tiny, u64::from(rate) * 4 / 10);
    }

    #[test]
    fn envelope_is_block_rms() {
        let mut out = Vec::new();
        // 2 kanal, blok = 2 kare: [1,1,1,1] -> 1; [0,0,2,2] -> sqrt(2)
        envelope(
            [1.0f32, 1.0, 1.0, 1.0, 0.0, 0.0, 2.0, 2.0, 5.0].into_iter(),
            2,
            2,
            &mut out,
        );
        assert_eq!(out.len(), 2);
        assert!((out[0] - 1.0).abs() < 1e-6);
        assert!((out[1] - 2.0f32.sqrt()).abs() < 1e-5);
    }
}
