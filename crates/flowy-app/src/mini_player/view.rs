//! Mini oynatıcıda ne yazılacağı: çalma durumundan ad satırı, ortak yuva ve şerit metni.
//! Pencere kapalıyken de beslenir (yalnız bellek), hesap yalnız pencere açıkken yapılır.

use flowy_audio::PlaybackState;

use crate::bridge::format_ms;
use crate::i18n::{t, tf};

/// Yuvadaki simge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Icon {
    #[default]
    None,
    Paused,
    Offline,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Slot {
    /// Normal ve büyük boydaki yuva.
    pub text: String,
    pub icon: Icon,
    pub lyric: bool,
    /// Şeritte sağdaki kısa metin.
    pub strip: String,
}

/// Çekirdekten gelen çalma durumu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Feed {
    pub key: String,
    /// Kapağı olan şarkı (görüntü henüz gelmemiş olabilir).
    pub has_art: bool,
    /// İnternetten çalınan şarkı: çevrimdışı uyarısı yalnız bunlarda anlamlıdır.
    pub remote: bool,
    pub state: PlaybackState,
    pub position_ms: u64,
    pub duration_ms: u64,
    /// Şarkı değişti, ses daha akmaya başlamadı.
    pub loading: bool,
    pub offline: bool,
    /// Şarkı bilgisayarda hazır (indirilmiş ya da önbellekte).
    pub on_disk: bool,
    pub lyric: Option<String>,
}

impl Default for Feed {
    fn default() -> Self {
        Feed {
            key: String::new(),
            has_art: false,
            remote: false,
            state: PlaybackState::Stopped,
            position_ms: 0,
            duration_ms: 0,
            loading: false,
            offline: false,
            on_disk: false,
            lyric: None,
        }
    }
}

impl Feed {
    /// NowPlaying olayı. Şarkı değiştiyse `true`.
    pub fn now_playing(&mut self, key: &str, state: PlaybackState) -> bool {
        let changed = self.key != key;
        if changed {
            *self = Feed {
                key: key.to_string(),
                offline: self.offline,
                loading: !key.is_empty() && state != PlaybackState::Paused,
                ..Feed::default()
            };
        } else if state == PlaybackState::Paused
            || (state == PlaybackState::Stopped && self.state == PlaybackState::Playing)
        {
            // Duraklatıldı ya da yükleme sonuçsuz kaldı.
            self.loading = false;
        }
        self.state = state;
        changed
    }

    pub fn position(&mut self, ms: u64, duration_ms: Option<u64>) {
        self.loading = false;
        self.position_ms = ms;
        if let Some(d) = duration_ms {
            self.duration_ms = d;
        }
    }

    pub fn has_track(&self) -> bool {
        !self.key.is_empty()
    }

    /// Yükleme sürerken de duraklat simgesi görünür (şarkı başlamak üzere).
    pub fn playing(&self) -> bool {
        self.has_track() && (self.state == PlaybackState::Playing || self.loading)
    }

    /// 0..1.
    pub fn progress(&self) -> f32 {
        if self.loading || self.duration_ms == 0 {
            return 0.0;
        }
        (self.position_ms as f64 / self.duration_ms as f64).clamp(0.0, 1.0) as f32
    }

    /// Dalgada gösterilen yerin (0..1) zamanı.
    pub fn at(&self, progress: f32) -> u64 {
        (self.duration_ms as f64 * f64::from(progress.clamp(0.0, 1.0))) as u64
    }

    /// "1:17 / 4:08"; süre bilinmiyorsa yalnız konum.
    pub fn time_at(&self, ms: u64) -> String {
        if self.duration_ms == 0 {
            return format_ms(ms).to_string();
        }
        format!("{} / {}", format_ms(ms), format_ms(self.duration_ms))
    }

    /// Öncelik: çevrimdışı ya da yükleniyor, duraklatıldı, söz, zaman.
    pub fn slot(&self, show_lyric: bool) -> Slot {
        if !self.has_track() {
            return Slot::default();
        }
        let now = format_ms(self.position_ms).to_string();
        let offline = self.offline && self.remote;
        if offline && self.playing() && (self.on_disk || !self.loading) {
            return Slot {
                text: t("Çevrimdışı, indirilenden çalıyor").to_string(),
                icon: Icon::Offline,
                strip: now,
                lyric: false,
            };
        }
        if offline && !self.on_disk {
            return Slot {
                text: t("Bağlantı yok, bu şarkı indirilmemiş").to_string(),
                icon: Icon::Offline,
                strip: now,
                lyric: false,
            };
        }
        if self.loading {
            let text = t("Yükleniyor").to_string();
            return Slot {
                strip: text.clone(),
                text,
                ..Slot::default()
            };
        }
        if !self.playing() {
            return Slot {
                text: tf("Duraklatıldı, {time}", &[("time", &now)]),
                icon: Icon::Paused,
                strip: now,
                lyric: false,
            };
        }
        match self.lyric.as_ref().filter(|_| show_lyric) {
            Some(line) => Slot {
                text: line.clone(),
                lyric: true,
                strip: now,
                icon: Icon::None,
            },
            None => Slot {
                text: self.time_at(self.position_ms),
                strip: now,
                ..Slot::default()
            },
        }
    }
}

/// Ses adımı: %5'in katlarına oturur.
pub fn nudge(volume: f32, direction: i32) -> f32 {
    let steps = (volume * 20.0 + if direction > 0 { 1e-3 } else { -1e-3 }) as f64;
    let next = if direction > 0 {
        steps.floor() + 1.0
    } else {
        steps.ceil() - 1.0
    };
    (next / 20.0).clamp(0.0, 1.0) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn playing() -> Feed {
        let mut f = Feed::default();
        f.now_playing("yt:a", PlaybackState::Playing);
        f.position(77_000, Some(248_000));
        f.remote = true;
        f
    }

    #[test]
    fn the_slot_follows_the_priority_order() {
        let mut f = playing();
        assert_eq!(f.slot(true).text, "1:17 / 4:08");
        assert_eq!(f.slot(true).strip, "1:17");
        f.lyric = Some("Belki bu gece dönerim".into());
        let s = f.slot(true);
        assert!(s.lyric && s.text == "Belki bu gece dönerim" && s.strip == "1:17");
        assert_eq!(f.slot(false).text, "1:17 / 4:08", "söz satırı kapalı");
        f.now_playing("yt:a", PlaybackState::Paused);
        assert_eq!(
            f.slot(true),
            Slot {
                text: "Duraklatıldı, 1:17".into(),
                icon: Icon::Paused,
                lyric: false,
                strip: "1:17".into(),
            }
        );
        f.offline = true;
        assert_eq!(f.slot(true).text, "Bağlantı yok, bu şarkı indirilmemiş");
        f.on_disk = true;
        assert_eq!(
            f.slot(true).icon,
            Icon::Paused,
            "indirilmiş şarkı yalnız duraklatılmış"
        );
        f.now_playing("yt:a", PlaybackState::Playing);
        assert_eq!(f.slot(true).text, "Çevrimdışı, indirilenden çalıyor");
        // Yerel dosyada internet gerekmez: uyarı yok.
        f.remote = false;
        assert!(f.slot(true).lyric);
    }

    #[test]
    fn loading_lasts_until_sound_arrives_or_fails() {
        let mut f = playing();
        assert!(f.now_playing("yt:b", PlaybackState::Playing));
        assert!(f.loading && f.playing());
        assert_eq!((f.position_ms, f.duration_ms, f.progress()), (0, 0, 0.0));
        assert_eq!(f.slot(true).text, "Yükleniyor");
        assert_eq!(f.slot(true).strip, "Yükleniyor");
        // Aynı şarkının yinelenen olayı (ses düzeyi değişti) yüklemeyi bitirmez.
        assert!(!f.now_playing("yt:b", PlaybackState::Playing));
        assert!(f.loading);
        f.position(0, Some(1000));
        assert!(!f.loading);
        // Çalınamadı.
        f.now_playing("yt:c", PlaybackState::Playing);
        f.now_playing("yt:c", PlaybackState::Stopped);
        assert!(!f.loading && !f.playing());
        // Duraklatılmış geri yüklenen kuyruk "yükleniyor" demez.
        f.now_playing("yt:d", PlaybackState::Paused);
        assert!(!f.loading);
    }

    #[test]
    fn nothing_playing_has_an_empty_slot() {
        let mut f = playing();
        assert!(f.now_playing("", PlaybackState::Stopped));
        assert_eq!(f.slot(true), Slot::default());
        assert!(!f.has_track() && !f.playing() && !f.loading);
        assert_eq!(f.progress(), 0.0);
    }

    #[test]
    fn unknown_duration_shows_only_the_position() {
        let mut f = playing();
        f.duration_ms = 0;
        assert_eq!(f.slot(false).text, "1:17");
        assert_eq!(f.progress(), 0.0);
    }

    #[test]
    fn volume_moves_in_even_steps() {
        let pct = |v: f32| (v * 100.0).round() as i32;
        assert_eq!(pct(nudge(0.62, 1)), 65);
        assert_eq!(pct(nudge(0.62, -1)), 60);
        assert_eq!(pct(nudge(0.65, 1)), 70);
        assert_eq!(pct(nudge(0.65, -1)), 60);
        assert_eq!(pct(nudge(1.0, 1)), 100);
        assert_eq!(pct(nudge(0.0, -1)), 0);
    }
}
