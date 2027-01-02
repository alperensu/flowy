//! Çalma hızı/tonu, A-B döngü, aygıta göre ekolayzer, kayıtlı ekolayzer ayarları, crossfeed ve
//! akıllı geçişlerin çekirdek durumu. Saf mantık burada; kayıt ve motor komutları
//! `controller.rs` içindedir.

use flowy_audio::{
    CrossfeedLevel, DEFAULT_DEVICE_KEY, DeviceEqs, EFFECT_AMOUNT_DEFAULT, Effect, EffectKind, Tune,
    UserPresets,
};

/// En kısa A-B döngü (motorla aynı).
pub const MIN_LOOP_MS: u64 = 500;

/// A-B döngü noktaları (ms).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LoopAb {
    pub a_ms: Option<u64>,
    pub b_ms: Option<u64>,
}

impl LoopAb {
    /// Motora gidecek aralık: iki nokta var ve B, A'dan en az `MIN_LOOP_MS` sonra.
    pub fn range(&self) -> Option<(u64, u64)> {
        match (self.a_ms, self.b_ms) {
            (Some(a), Some(b)) if b >= a.saturating_add(MIN_LOOP_MS) => Some((a, b)),
            _ => None,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.a_ms.is_none() && self.b_ms.is_none()
    }

    /// A'yı `pos` yapar; B artık yeterince sonra değilse silinir.
    pub fn set_a(&mut self, pos: u64) {
        self.a_ms = Some(pos);
        if self
            .b_ms
            .is_some_and(|b| b < pos.saturating_add(MIN_LOOP_MS))
        {
            self.b_ms = None;
        }
    }

    /// B'yi `pos` yapar (A yoksa parçanın başı). A'dan en az `MIN_LOOP_MS` sonra değilse
    /// `false` döner ve hiçbir şey değişmez.
    pub fn set_b(&mut self, pos: u64) -> bool {
        let a = self.a_ms.unwrap_or(0);
        if pos < a.saturating_add(MIN_LOOP_MS) {
            return false;
        }
        self.a_ms = Some(a);
        self.b_ms = Some(pos);
        true
    }

    pub fn clear(&mut self) {
        *self = LoopAb::default();
    }
}

/// Tek dokunuşla hız, ton ve efekt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TunePreset {
    /// "Yavaş + reverb".
    Slowed,
    /// "Hızlı": ses de incelir (nightcore).
    Fast,
}

impl TunePreset {
    pub const ALL: [TunePreset; 2] = [TunePreset::Slowed, TunePreset::Fast];

    pub fn values(self) -> (Tune, Effect) {
        let (speed, kind) = match self {
            TunePreset::Slowed => (0.85, EffectKind::Reverb),
            TunePreset::Fast => (1.25, EffectKind::Off),
        };
        (
            Tune {
                speed,
                pitch_semitones: 0.0,
                preserve_pitch: false,
            },
            Effect {
                kind,
                amount: EFFECT_AMOUNT_DEFAULT,
            },
        )
    }

    /// Şu anki değerler bir kısayolunkiyle aynı mı.
    pub fn matching(tune: &Tune, effect: &Effect) -> Option<TunePreset> {
        Self::ALL.into_iter().find(|p| {
            let (t, e) = p.values();
            t == *tune && e.kind == effect.kind && (e.is_off() || e.amount == effect.amount)
        })
    }
}

/// Efekt gücü yüzde 5'lik adımlara oturur.
pub fn snap_effect_amount(v: f32) -> f32 {
    if v.is_finite() {
        (v.clamp(0.0, 1.0) * 20.0).round() / 20.0
    } else {
        EFFECT_AMOUNT_DEFAULT
    }
}

/// Çekirdeğin bu özelliklere ait durumu.
#[derive(Debug, Clone)]
pub struct AudioExtras {
    pub eq_per_device: bool,
    pub devices: DeviceEqs,
    pub presets: UserPresets,
    pub crossfeed: CrossfeedLevel,
    pub smart_transitions: bool,
    pub beat_match: bool,
    /// Çalan şarkının hızı ve tonu.
    pub tune: Tune,
    pub song: SongTuneState,
    pub effect: Effect,
    pub remember_tune: bool,
    pub loop_ab: LoopAb,
    /// Seçili çıkış aygıtı (`None`: sistem varsayılanı).
    pub output_device: Option<String>,
}

impl Default for AudioExtras {
    fn default() -> Self {
        AudioExtras {
            eq_per_device: false,
            devices: DeviceEqs::default(),
            presets: UserPresets::default(),
            crossfeed: CrossfeedLevel::Off,
            smart_transitions: false,
            beat_match: false,
            tune: Tune::default(),
            song: SongTuneState::default(),
            effect: Effect::default(),
            remember_tune: false,
            loop_ab: LoopAb::default(),
            output_device: None,
        }
    }
}

/// Genel hız/ton ile şarkıya özel hatırlanan değerin ilişkisi.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SongTuneState {
    /// Kendi değeri olmayan şarkıların hızı ve tonu.
    pub general: Tune,
    /// Çalan şarkı başladığında geçerli olan genel değer.
    at_start: Tune,
    /// Çalan şarkının kendi değeri var.
    pub remembered: bool,
}

impl AudioExtras {
    /// Yeni şarkı: kendi değeri varsa o, yoksa genel değer geçerli olur.
    pub fn begin_song(&mut self, stored: Option<Tune>) {
        self.song.at_start = self.song.general;
        self.song.remembered = stored.is_some();
        self.tune = stored.unwrap_or(self.song.general).sanitized();
    }

    /// Kullanıcı hızı ya da tonu değiştirdi: şarkının kendi değeri varsa yalnız o değişir.
    pub fn edit_tune(&mut self, tune: Tune) {
        self.tune = tune.sanitized();
        if !self.song.remembered {
            self.song.general = self.tune;
        }
    }

    /// "Bu şarkıda hatırla" açıldı: şu anki değer şarkınındır; bu şarkıda yapılan değişiklik
    /// genel değerden geri alınır.
    pub fn remember_song(&mut self) {
        self.song.remembered = true;
        self.song.general = self.song.at_start;
    }

    /// Şarkının değeri unutuldu: genel değere dönülür.
    pub fn forget_song(&mut self) {
        self.song.remembered = false;
        self.tune = self.song.general;
    }

    /// `devices` içindeki anahtar.
    pub fn device_key(&self) -> String {
        device_key(self.output_device.as_deref())
    }
}

pub fn device_key(device: Option<&str>) -> String {
    match device {
        Some(id) if !id.is_empty() => id.chars().take(256).collect(),
        _ => DEFAULT_DEVICE_KEY.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loop_points_follow_the_rules() {
        let mut l = LoopAb::default();
        assert!(l.is_empty() && l.range().is_none());
        l.set_a(10_000);
        assert_eq!(l.range(), None, "yalnız A");
        // B çok yakın: reddedilir.
        assert!(!l.set_b(10_200));
        assert_eq!(l.b_ms, None);
        assert!(l.set_b(25_000));
        assert_eq!(l.range(), Some((10_000, 25_000)));
        // A, B'nin ötesine taşınırsa B silinir; yakın değilse kalır.
        l.set_a(24_700);
        assert_eq!(l.b_ms, None);
        l.set_a(5_000);
        assert!(l.set_b(25_000));
        l.set_a(8_000);
        assert_eq!(l.range(), Some((8_000, 25_000)));
        // A yokken B parçanın başından döner.
        let mut l = LoopAb::default();
        assert!(l.set_b(4_000));
        assert_eq!(l.range(), Some((0, 4_000)));
        l.clear();
        assert!(l.is_empty());
    }

    #[test]
    fn resetting_ab_does_not_keep_a_previous_boundary() {
        let mut markers = LoopAb::default();
        markers.set_a(1000);
        assert!(markers.set_b(8000));
        markers.clear();
        assert!(markers.set_b(5000));
        assert_eq!(markers.range(), Some((0, 5000)));
    }

    #[test]
    fn a_song_keeps_its_own_speed_and_the_general_one_returns() {
        let speed = |v: f32| Tune {
            speed: v,
            ..Tune::default()
        };
        let mut a = AudioExtras::default();
        a.edit_tune(speed(1.25));
        a.begin_song(None);
        assert_eq!(a.tune, speed(1.25), "genel değer sonraki şarkıda sürer");
        // Bu şarkıda 0,8 yapıp hatırlat: genel değer şarkı başındakine döner.
        a.edit_tune(speed(0.8));
        a.remember_song();
        assert_eq!((a.tune, a.song.general), (speed(0.8), speed(1.25)));
        // Hatırlanırken yapılan değişiklik genel değere geçmez.
        a.edit_tune(speed(0.7));
        a.begin_song(None);
        assert_eq!(a.tune, speed(1.25));
        a.begin_song(Some(speed(0.7)));
        assert!(a.song.remembered && a.tune == speed(0.7));
        a.forget_song();
        assert_eq!(a.tune, speed(1.25));
        assert!(!a.song.remembered);
    }

    #[test]
    fn shortcuts_are_recognised_by_their_values() {
        for p in TunePreset::ALL {
            let (t, e) = p.values();
            assert_eq!(
                TunePreset::matching(&t.sanitized(), &e.sanitized()),
                Some(p)
            );
            assert_eq!(snap_effect_amount(e.amount), e.amount);
        }
        assert_eq!(
            TunePreset::matching(&Tune::default(), &Effect::default()),
            None
        );
        assert_eq!(snap_effect_amount(0.33), 0.35);
        assert_eq!(snap_effect_amount(f32::NAN), EFFECT_AMOUNT_DEFAULT);
    }

    #[test]
    fn device_keys_fall_back_to_the_default_output() {
        assert_eq!(device_key(None), DEFAULT_DEVICE_KEY);
        assert_eq!(device_key(Some("")), DEFAULT_DEVICE_KEY);
        assert_eq!(
            device_key(Some("{0.0.0.00000000}.abc")),
            "{0.0.0.00000000}.abc"
        );
    }
}
