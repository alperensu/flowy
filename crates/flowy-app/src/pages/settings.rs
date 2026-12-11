//! Ayarlar sayfası: anahtarlar ve saf yardımcılar.

use std::path::Path;

use flowy_core::SleepTimer;

/// `u32` milisaniye, 0..=12000.
pub const CROSSFADE_KEY: &str = "player.crossfade_ms";
/// `bool`, varsayılan kapalı (çekirdekte ses düzeyi eşitleme isteğe bağlı).
pub const NORMALIZE_KEY: &str = "player.normalize";

pub const CROSSFADE_MAX_MS: u32 = 12_000;

/// Kaydırıcı değeri (saniye, 0..12) → tam saniyeye yuvarlanmış milisaniye.
pub fn crossfade_ms(seconds: f32) -> u32 {
    (seconds.clamp(0.0, 12.0).round() as u32 * 1000).min(CROSSFADE_MAX_MS)
}

pub fn crossfade_label(ms: u32) -> String {
    if ms == 0 {
        "Kapalı".into()
    } else {
        format!("{} sn", ms / 1000)
    }
}

/// Uyku zamanlayıcısı seçenekleri (arayüzdeki sıra): Kapalı, 15, 30, 45, 60 dk, şarkı bitince.
pub fn sleep_option(i: i32) -> Option<SleepTimer> {
    match i {
        1 => Some(SleepTimer::Minutes(15)),
        2 => Some(SleepTimer::Minutes(30)),
        3 => Some(SleepTimer::Minutes(45)),
        4 => Some(SleepTimer::Minutes(60)),
        5 => Some(SleepTimer::EndOfTrack),
        _ => None,
    }
}

/// Zemin efekti seçimi: 0 Kapalı, 1 Mica, 2 Acrylic.
pub fn backdrop_value(i: i32) -> &'static str {
    match i {
        1 => "mica",
        2 => "acrylic",
        _ => "none",
    }
}

pub fn backdrop_index(s: &str) -> i32 {
    match s {
        "mica" => 1,
        "acrylic" => 2,
        _ => 0,
    }
}

/// "0 B", "12,4 MB" (Türkçe ondalık virgül).
pub fn format_bytes(b: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut v = b as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{b} B")
    } else {
        format!("{v:.1} {}", UNITS[u]).replace('.', ",")
    }
}

/// Klasördeki dosyaların toplam boyutu (alt klasörler dahil; okunamayanlar atlanır).
pub fn dir_size(dir: &Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return 0;
    };
    rd.flatten()
        .map(|e| match e.metadata() {
            Ok(m) if m.is_dir() => dir_size(&e.path()),
            Ok(m) => m.len(),
            Err(_) => 0,
        })
        .sum()
}

/// Klasördeki dosyaları siler (klasör kalır). Silinen bayt sayısı.
pub fn clear_dir(dir: &Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut freed = 0;
    for e in rd.flatten() {
        let Ok(m) = e.metadata() else { continue };
        if m.is_file() && std::fs::remove_file(e.path()).is_ok() {
            freed += m.len();
        }
    }
    freed
}
