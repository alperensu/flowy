//! Performans hazır ayarları, görünüm tercihleri ve ayar araması: saf eşlemeler (test edilir).
//!
//! Hazır ayar ayrıca saklanmaz: kayıtlı alt ayarlardan türetilir. Bir alt ayar hazır ayarın
//! değerinden ayrılınca seçim kendiliğinden "Özel"e geçer, geri dönünce yine eşleşir.

use crate::i18n::{mark, t, tf};

/// Görsel önbellek boyutu: disk sınırı (açılışta uygulanır) ve arayüzün çözülmüş kapak
/// önbelleği (hemen uygulanır).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ImageCacheSize {
    Small,
    #[default]
    Medium,
    Large,
}

impl ImageCacheSize {
    pub fn parse(s: &str) -> ImageCacheSize {
        match s {
            "small" => ImageCacheSize::Small,
            "large" => ImageCacheSize::Large,
            _ => ImageCacheSize::Medium,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ImageCacheSize::Small => "small",
            ImageCacheSize::Medium => "medium",
            ImageCacheSize::Large => "large",
        }
    }

    pub fn index(self) -> i32 {
        match self {
            ImageCacheSize::Small => 0,
            ImageCacheSize::Medium => 1,
            ImageCacheSize::Large => 2,
        }
    }

    pub fn from_index(i: i32) -> ImageCacheSize {
        match i {
            0 => ImageCacheSize::Small,
            2 => ImageCacheSize::Large,
            _ => ImageCacheSize::Medium,
        }
    }

    /// Disk önbelleği sınırı (bayt).
    pub fn disk_bytes(self) -> u64 {
        const MB: u64 = 1024 * 1024;
        match self {
            ImageCacheSize::Small => 64 * MB,
            ImageCacheSize::Medium => 300 * MB,
            ImageCacheSize::Large => 1024 * MB,
        }
    }

    /// Arayüzde tutulan çözülmüş kapakların sınırı (bayt).
    pub fn ui_bytes(self) -> usize {
        const MB: usize = 1024 * 1024;
        match self {
            ImageCacheSize::Small => 2 * MB,
            ImageCacheSize::Medium => 4 * MB,
            ImageCacheSize::Large => 12 * MB,
        }
    }
}

/// Eski kayıtlar iki değerliydi. Düz pano yalnız Klasik'te kullanılır.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoverBackground {
    Off,
    Flat,
    Blur,
}

impl CoverBackground {
    pub fn from_index(i: i32) -> Self {
        match i {
            0 => Self::Off,
            2 => Self::Blur,
            _ => Self::Flat,
        }
    }

    pub fn stored(self) -> serde_json::Value {
        match self {
            Self::Off => false.into(),
            Self::Flat => "flat".into(),
            Self::Blur => true.into(),
        }
    }
}

/// Hazır ayarların yazdığı alt ayarlar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PerfSettings {
    /// Kayıtlı hareket seviyesi (0..=3).
    pub motion: u8,
    /// Cam bulanıklığı.
    pub transparency: bool,
    /// Pencere zemini: 0 Kapalı, 1 Mica, 2 Acrylic (`pages::settings::backdrop_value`).
    pub backdrop: i32,
    pub cover_background: CoverBackground,
    pub image_cache: ImageCacheSize,
    /// Şarkı sonuna yaklaşınca sıradakinin akış adresini önceden çözme.
    pub preload: bool,
}

impl Default for PerfSettings {
    /// Hiç ayar yokken (ilk açılış): "Dengeli".
    fn default() -> PerfSettings {
        PerfSettings {
            motion: 2,
            transparency: false,
            backdrop: 0,
            cover_background: CoverBackground::Flat,
            image_cache: ImageCacheSize::Medium,
            preload: true,
        }
    }
}

impl PerfSettings {
    /// Yazılım çizimi (hafif mod) etkinken hazır ayardan bağımsız geçerli değerler: hareket
    /// kapalı (süren animasyon yok), cam bulanıklığı, pencere zemini ve kapak zemini kapalı.
    /// Kayıtlı tercihler değişmez; yalnız etkin değerler buradan okunur.
    pub fn effective(self, light: bool) -> PerfSettings {
        if !light {
            return self;
        }
        PerfSettings {
            motion: 0,
            transparency: false,
            backdrop: 0,
            cover_background: CoverBackground::Off,
            ..self
        }
    }

    /// Oyun modu kısıtları uygulanırken etkin değerler: hareket kapalı. Kayıtlı değerler
    /// (ve hazır ayar algılaması) değişmez.
    pub fn effective_in_game(self, light: bool, game: bool) -> PerfSettings {
        let e = self.effective(light);
        if game {
            PerfSettings { motion: 0, ..e }
        } else {
            e
        }
    }

    /// Çekirdeğe gönderilecek ön yükleme: kullanıcının seçimi, oyun sırasında en çok
    /// "yalnız adres" (`game::preload_cap`).
    pub fn effective_preload_mode(&self, game: bool) -> flowy_core::PreloadMode {
        crate::game::preload_cap(self.preload_mode(), game)
    }

    pub fn preload_mode(&self) -> flowy_core::PreloadMode {
        use flowy_core::PreloadMode;
        if !self.preload {
            return PreloadMode::Off;
        }
        match Preset::detect(self) {
            Preset::Battery => PreloadMode::UrlOnly,
            Preset::Smooth => PreloadMode::TwoTracks,
            Preset::Balanced | Preset::Custom => PreloadMode::FirstChunk,
        }
    }

    pub fn background_px(&self) -> Option<u32> {
        (self.cover_background == CoverBackground::Blur).then(|| {
            if Preset::detect(self) == Preset::Balanced {
                320
            } else {
                640
            }
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preset {
    Battery,
    Balanced,
    Smooth,
    Custom,
}

impl Preset {
    /// Arayüzdeki kart sırası.
    pub fn index(self) -> i32 {
        match self {
            Preset::Battery => 0,
            Preset::Balanced => 1,
            Preset::Smooth => 2,
            Preset::Custom => 3,
        }
    }

    pub fn from_index(i: i32) -> Preset {
        match i {
            0 => Preset::Battery,
            1 => Preset::Balanced,
            2 => Preset::Smooth,
            _ => Preset::Custom,
        }
    }

    /// Hazır ayarın yazdığı değerler; "Özel" hiçbir şey yazmaz.
    pub fn values(self) -> Option<PerfSettings> {
        match self {
            Preset::Battery => Some(PerfSettings {
                motion: 0,
                transparency: false,
                backdrop: 0,
                cover_background: CoverBackground::Off,
                image_cache: ImageCacheSize::Small,
                preload: true,
            }),
            Preset::Balanced => Some(PerfSettings::default()),
            Preset::Smooth => Some(PerfSettings {
                motion: 3,
                transparency: true,
                backdrop: 2,
                cover_background: CoverBackground::Blur,
                image_cache: ImageCacheSize::Large,
                preload: true,
            }),
            Preset::Custom => None,
        }
    }

    /// Kayıtlı alt ayarlarla eşleşen hazır ayar; hiçbiri değilse "Özel".
    pub fn detect(s: &PerfSettings) -> Preset {
        [Preset::Battery, Preset::Balanced, Preset::Smooth]
            .into_iter()
            .find(|p| p.values().as_ref() == Some(s))
            .unwrap_or(Preset::Custom)
    }
}

/// Kartlardaki bellek ipucu: ölçülmüş çalışma kümesi (MB), yuvarlanmış.
/// Ölçüm 12 Aralık 2026 (dalga 2): sürüm yapısı, taze veri klasörü, 1440x900 istemci alanı,
/// üç turun ortancası; boşta Ana sayfa 25 sn, çalarken 40 sn sonra. Özel'in
/// değeri seçimlere bağlı olduğu için ipucu yok. Dengeli, düzeltme turu 2'de (320 px bulanık
/// zemin, ilk parça ön yüklemesi) aynı yöntemle yeniden ölçüldü.
pub const PRESET_MEMORY_MB: [Option<(u32, u32)>; 4] =
    [Some((108, 118)), Some((129, 144)), Some((130, 149)), None];

/// Kartta gösterilen bellek ipucu metni; ölçüm yoksa boş.
pub fn preset_memory_hint(preset: Preset) -> String {
    match PRESET_MEMORY_MB[preset.index() as usize] {
        Some((idle, playing)) => tf(
            "Bellek: boşta ~{idle} MB, çalarken ~{playing} MB",
            &[("idle", &idle), ("playing", &playing)],
        ),
        None => String::new(),
    }
}

/// Hazır vurgu renkleri (sıra arayüzdeki sırayla aynı). 0 = kapaktan. Ayarda sıra değil renk
/// saklanır; araya renk eklemek kayıtlı seçimi değiştirmez.
pub const ACCENT_PALETTE: [(u8, u8, u8); 7] = [
    (0xFF, 0x8A, 0x72), // mercan (varsayılan vurgu)
    (0xE6, 0xB9, 0x80), // kehribar
    (0xE8, 0x9A, 0x8C), // soluk mercan
    (0xD7, 0x9C, 0xC4), // gül
    (0xA8, 0xA6, 0xEE), // lavanta
    (0x86, 0xBF, 0xE0), // gök
    (0x8F, 0xCB, 0xA6), // adaçayı
];

/// Vurgu ayarı: `"cover"` ya da `"#rrggbb"`. Arayüz indeksi: 0 kapaktan, 1.. hazır renk.
pub fn accent_index(s: &str) -> i32 {
    ACCENT_PALETTE
        .iter()
        .position(|c| accent_value(c) == s.to_ascii_lowercase())
        .map(|i| i as i32 + 1)
        .unwrap_or(0)
}

pub fn accent_setting(i: i32) -> String {
    match usize::try_from(i - 1)
        .ok()
        .and_then(|i| ACCENT_PALETTE.get(i))
    {
        Some(c) => accent_value(c),
        None => "cover".into(),
    }
}

/// Sabit vurgu rengi; kapaktan alınıyorsa `None`.
pub fn accent_fixed(s: &str) -> Option<(u8, u8, u8)> {
    usize::try_from(accent_index(s) - 1)
        .ok()
        .and_then(|i| ACCENT_PALETTE.get(i).copied())
}

fn accent_value(c: &(u8, u8, u8)) -> String {
    format!("#{:02x}{:02x}{:02x}", c.0, c.1, c.2)
}

/// Yazı boyutu ölçeği (yüzde) seçenekleri.
pub const TEXT_SCALES: [u32; 4] = [90, 100, 110, 120];

pub fn text_scale_index(pct: u32) -> i32 {
    TEXT_SCALES
        .iter()
        .position(|&p| p == pct)
        .map(|i| i as i32)
        .unwrap_or(1)
}

pub fn text_scale_pct(i: i32) -> u32 {
    usize::try_from(i)
        .ok()
        .and_then(|i| TEXT_SCALES.get(i).copied())
        .unwrap_or(100)
}

/// Ses adımı (yüzde) seçenekleri: ok tuşlarıyla ses kaydırıcısı.
pub const VOLUME_STEPS: [u32; 3] = [2, 5, 10];

pub fn volume_step_index(pct: u32) -> i32 {
    VOLUME_STEPS
        .iter()
        .position(|&p| p == pct)
        .map(|i| i as i32)
        .unwrap_or(1)
}

pub fn volume_step_pct(i: i32) -> u32 {
    usize::try_from(i)
        .ok()
        .and_then(|i| VOLUME_STEPS.get(i).copied())
        .unwrap_or(5)
}

// --- Ayar araması ---

/// Ayrıntılı ayar kategorileri (sol liste sırası).
pub const CATEGORIES: [&str; 16] = [
    mark("Görünüm"),
    mark("Hareket"),
    mark("Oynatma"),
    mark("Ses"),
    mark("Önbellek"),
    mark("İndirmeler"),
    mark("Gizlilik"),
    mark("Güncellemeler"),
    mark("Gelişmiş"),
    mark("Sistem"),
    mark("Bağlantılar"),
    mark("Performans"),
    mark("Sözler"),
    mark("Kitaplık"),
    mark("Cihazlar"),
    mark("Hakkında"),
];

/// Aranabilir ayar: kimlik (arayüzdeki satırla aynı), kategori, ad ve ek anahtar sözcükler.
pub struct SettingEntry {
    pub id: &'static str,
    pub category: usize,
    pub label: &'static str,
    pub keywords: &'static str,
}

const fn e(
    id: &'static str,
    category: usize,
    label: &'static str,
    keywords: &'static str,
) -> SettingEntry {
    SettingEntry {
        id,
        category,
        label,
        keywords,
    }
}

/// Arayüzdeki her ayar satırı burada bir kez geçer (`settings.slint` aynı kimlikleri kullanır).
pub const ENTRIES: &[SettingEntry] = &[
    e("language", 0, "Dil", "language locales sistem otomatik"),
    e(
        "animations-master",
        0,
        "Animasyonlar",
        "Uygulamadaki hareket efektlerini aç veya kapat. animasyon hareket",
    ),
    e(
        "animations-style",
        0,
        "Animasyon stili",
        "Jöle, sade veya kapalı. Windows ve performans ayarları hareketi sınırlayabilir. animasyon hareket",
    ),
    e(
        "animations-speed",
        0,
        "Animasyon hızı",
        "%75 ile %150 arasında ayarlanır. animasyon hareket",
    ),
    e(
        "animations-drag",
        0,
        "Sürükleme kartı",
        "Kart, hedef vurgusu ve açılan bırakma aralığı. animasyon hareket",
    ),
    e(
        "animations-song",
        0,
        "Şarkı değişimi",
        "Kapak, şarkı adı ve sanatçı değişirken. animasyon hareket",
    ),
    e(
        "animations-buttons",
        0,
        "Düğmeler",
        "Basış ve oynat/duraklat geçişi. animasyon hareket",
    ),
    e(
        "animations-likes",
        0,
        "Beğeni",
        "Kalbin büyümesi ve yalpalaması. animasyon hareket",
    ),
    e(
        "animations-controls",
        0,
        "Anahtarlar ve kaydırıcılar",
        "Anahtar ve kaydırıcı tutamaklarının hareketi. animasyon hareket",
    ),
    e(
        "animations-cards",
        0,
        "Kartlar",
        "İmleç üstündeyken yükselme ve eğilme. animasyon hareket",
    ),
    e(
        "animations-menus",
        0,
        "Menüler ve pencereler",
        "Menülerin ve iletişim kutularının açılışı ve kapanışı. animasyon hareket",
    ),
    e(
        "animations-toasts",
        0,
        "Bildirimler",
        "Kısa bildirimlerin ekrana gelişi. animasyon hareket",
    ),
    e(
        "animations-panels",
        0,
        "Paneller",
        "Kuyruk ve sözler panellerinin açılması. animasyon hareket",
    ),
    e(
        "animations-pages",
        0,
        "Sayfa geçişleri",
        "Sayfalar ve sekmeler arasındaki geçiş. animasyon hareket",
    ),
    e(
        "animations-sidebar",
        0,
        "Kenar çubuğu",
        "Kenar çubuğunun açılıp daralması. animasyon hareket",
    ),
    e(
        "animations-snow",
        0,
        "Kar",
        "Yılbaşında çalar çubuğunda kar. animasyon hareket",
    ),
    e(
        "animations-holiday",
        0,
        "Bayram parıltısı",
        "Millî bayramlarda kenar çubuğu logosunda parıltı. animasyon hareket",
    ),
    e(
        "animations-list",
        0,
        "Liste girişleri",
        "Satırlar ve kartlar kısa aralıklarla yükselerek belirir. animasyon hareket kademeli",
    ),
    e(
        "animations-background",
        0,
        "Arka plan renk akışı",
        "Kapaklar arasında arka plan ışığı ve renkleri yumuşakça değişir. animasyon hareket canlılığı",
    ),
    e(
        "animations-pulse",
        0,
        "Ritim nabzı",
        "Kapak ve arka plan müziğin şiddetiyle atar. animasyon hareket nabız vuruş ritim seviye",
    ),
    e(
        "animations-lyrics",
        0,
        "Söz vurgusu",
        "Öne çıkan söz satırı yumuşakça büyür. animasyon hareket senkron sözler",
    ),
    e(
        "theme-kind",
        0,
        "Tema düzeni",
        "Yerleşim, renkler ve yazı tipi birlikte değişir. plakçı klasik simsiyah siyah flowfy flowtube",
    ),
    e(
        "screen-light",
        0,
        "Ekran ışığı",
        "Hi-Fi ekranının ve listelerin rengi. yeşil kehribar buz mavisi kırmızı",
    ),
    e(
        "sinema-background",
        0,
        "Arka plan görseli",
        "Seçtiğin görsel Sinema zemininde kullanılır.",
    ),
    e("setup", 0, "Kurulumu yeniden aç", "ilk kurulum başlangıç"),
    e(
        "theme-mode",
        0,
        "Tema",
        "Koyu, açık veya Windows uygulama temasını izle.",
    ),
    e(
        "seasonal-effects",
        0,
        "Özel gün efektleri",
        "Yılbaşında çalar çubuğunda kar, millî bayramlarda logoda hafif bir parıltı.",
    ),
    e(
        "transition-style",
        1,
        "Sayfa geçişi stili",
        "Sayfalar arasında geçiş biçimi.",
    ),
    e(
        "lyrics-default",
        12,
        "Sözler varsayılan açık",
        "Şimdi Çalıyor açıldığında sözler sütununu göster.",
    ),
    e(
        "lyric-size",
        12,
        "Sözlerin yazı boyutu",
        "Panel ve tam ekran sözlerinin yazı boyutu.",
    ),
    e(
        "blocked-tracks",
        6,
        "Çalma engeli listesi",
        "bir daha çalma engellenen şarkılar",
    ),
    e(
        "close-to-tray",
        9,
        "Kapatınca tepsiye küçült",
        "bildirim alanı pencere",
    ),
    e(
        "global-hotkeys",
        9,
        "Genel medya kısayolları",
        "klavye ctrl alt tuş",
    ),
    e(
        "startup",
        9,
        "Windows ile başlat",
        "başlangıç oturum açılış",
    ),
    e(
        "media-controls",
        9,
        "Windows medya denetimleri",
        "sistem oynatıcı",
    ),
    e(
        "auto-radio",
        2,
        "Liste bitince benzer şarkılarla devam et",
        "otomatik radyo",
    ),
    e(
        "audio-prefetch",
        4,
        "Sıradaki şarkıları önceden getir",
        "ses ön getirme prefetch sıradaki iki next2",
    ),
    e("audio-cache-limit", 4, "Ses önbelleği boyutu", "disk sınır"),
    e(
        "audio-cache-clear",
        4,
        "Ses önbelleğini temizle",
        "önbellek temizle sil",
    ),
    e("accent", 0, "Vurgu rengi", "renk tema kapak palet"),
    e("transparency", 0, "Saydamlık efektleri", "cam bulanık blur"),
    e(
        "backdrop",
        0,
        "Pencere zemini",
        "mica acrylic saydamlık türü",
    ),
    e(
        "preload",
        2,
        "Sıradaki şarkıyı önceden hazırla",
        "ön yükleme preload sonraki geçiş boşluk",
    ),
    e(
        "titlebar",
        0,
        "Üst bar",
        "başlık çubuğu pencere düğmeleri küçült büyüt kapat windows minimal macos mac nokta stil",
    ),
    e(
        "waveform",
        0,
        "Konum çubuğunda dalga biçimi",
        "dalga ses dalgası waveform ilerleme çubuğu zirve",
    ),
    e(
        "cover-bg",
        0,
        "Kapak arka planı",
        "zemin bulanıklık arka plan",
    ),
    e(
        "sidebar-artists",
        0,
        "Kenar çubuğunda son ve sık dinlenen sanatçıları göster",
        "sanatçı kitaplık kenar çubuğu otomatik sık son dinlenen takip",
    ),
    e(
        "show-smart-playlists",
        0,
        "Akıllı listeleri kitaplıkta göster",
        "akıllı listeler kitaplık ana sayfa playlist çalma listesi",
    ),
    e(
        "automatic-lists",
        0,
        "Otomatik listeler",
        "senin için haftalık keşif günün karışımı öneri geçmiş",
    ),
    e(
        "text-scale",
        0,
        "Yazı boyutu",
        "ölçek büyüt küçült font yazı tipi",
    ),
    e("density", 0, "Yoğunluk", "sıkı rahat satır yükseklik"),
    e("cover-round", 0, "Kapak köşeleri", "yuvarlak köşe keskin"),
    e(
        "motion-level",
        1,
        "Hareket düzeyi",
        "animasyon hareket gösterişli sade kapalı",
    ),
    e(
        "motion-system",
        1,
        "Windows animasyon ayarını izle",
        "erişilebilirlik azalt sistem",
    ),
    e(
        "crossfade",
        2,
        "Geçiş (crossfade)",
        "yumuşak geçiş şarkı arası",
    ),
    e(
        "beat-match",
        2,
        "Vuruşa uyumlu geçiş",
        "geçiş crossfade vuruş tempo bpm dj uyum",
    ),
    e(
        "normalize",
        2,
        "Ses düzeyini eşitle",
        "normalleştir yükseklik",
    ),
    e(
        "restore-queue",
        2,
        "Açılışta son kuyruğu geri yükle",
        "kuyruk başlangıç devam",
    ),
    e(
        "smart-shuffle",
        2,
        "Akıllı karıştır",
        "karıştır öneri akıllı shuffle spotify keşfet tavsiye",
    ),
    e(
        "playlist-resume",
        2,
        "Listede kaldığın yeri hatırla",
        "kaldığın yerden devam et liste çalma listesi son şarkı hatırla",
    ),
    e("sleep", 2, "Uyku zamanlayıcısı", "zamanlayıcı dur uyku"),
    e(
        "sleep-fade",
        2,
        "Uyku zamanlayıcısı sönümleme süresi",
        "uyku zamanlayıcı fade sönümleme kısma ses azalt",
    ),
    e(
        "headphones",
        3,
        "Kulaklık düzeltmesi",
        "kulaklık profil ölçüm düzeltme opra oratory1990 parametricEQ",
    ),
    e(
        "eq-enabled",
        3,
        "Ekolayzer",
        "equalizer eq ses tonu bas tiz aç kapat",
    ),
    e(
        "eq-preset",
        3,
        "Ekolayzer hazır ayarı",
        "ekolayzer eq hazır ayar düz bas güçlendirme tiz vokal akustik elektronik rock pop klasik gece kulaklık özel",
    ),
    e(
        "eq-bands",
        3,
        "Ekolayzer bantları",
        "ekolayzer eq bant frekans hz desibel db kaydırıcı eğri",
    ),
    e(
        "eq-preamp",
        3,
        "Ön yükseltme",
        "ekolayzer eq preamp kazanç desibel db ses seviyesi",
    ),
    e(
        "eq-reset",
        3,
        "Ekolayzeri sıfırla",
        "ekolayzer eq sıfırla düz varsayılan",
    ),
    e(
        "skip-silence",
        3,
        "Sessizliği atla",
        "sessizlik boşluk başlangıç son şarkı kırp",
    ),
    e("volume-step", 3, "Ses adımı", "ses seviyesi ok tuşu klavye"),
    e(
        "pause-on-mute",
        3,
        "Sessize alınca duraklat",
        "sessiz mute duraklat",
    ),
    e(
        "eq-per-device",
        3,
        "Aygıta göre ekolayzer",
        "ekolayzer eq aygıt kulaklık hoparlör bluetooth ayrı eğri",
    ),
    e(
        "eq-saved",
        3,
        "Kayıtlı ayarlarım",
        "ekolayzer eq kaydet ayar yeniden adlandır sil kendi ayarım",
    ),
    e(
        "crossfeed",
        3,
        "Kulaklık crossfeed",
        "crossfeed kulaklık stereo bauer bs2b yorgunluk uzamsal",
    ),
    e(
        "smart-transitions",
        2,
        "Akıllı geçişler",
        "geçiş crossfade albüm boşluksuz gapless sönme akıllı",
    ),
    e(
        "remember-tune",
        3,
        "Hızı ve efekti hatırla",
        "hız ton tempo çalma hızı yarım ton hatırla efekt reverb yankı lo-fi nightcore",
    ),
    e(
        "visualizer",
        3,
        "Çalan şarkı göstergesi",
        "görselleştirici spektrum seviye çubuk fft ekolayzer ses analizi",
    ),
    e(
        "transfer-settings",
        8,
        "Ayarları taşı",
        "json ayarları içe aktar dışa aktar",
    ),
    e(
        "output-device",
        3,
        "Çıkış aygıtı",
        "ses hoparlör kulaklık varsayılan",
    ),
    e(
        "wifi-quality",
        3,
        "Wi-Fi'da kalite",
        "kalite bit hızı aac akış wifi kablosuz",
    ),
    e(
        "mobile-quality",
        3,
        "Mobil veride kalite",
        "kalite bit hızı aac akış mobil hücresel tarifeli veri",
    ),
    e(
        "image-cache",
        4,
        "Görsel önbellek boyutu",
        "önbellek disk bellek kapak",
    ),
    e(
        "cache-clear",
        4,
        "Görsel önbelleğini temizle",
        "önbellek temizle sil",
    ),
    e(
        "dl-quality",
        5,
        "İndirme kalitesi",
        "indirme kalite veri tasarrufu bit hızı çevrimdışı",
    ),
    e(
        "auto-frequent",
        5,
        "Sık çalınanları otomatik indir",
        "otomatik indirme sık çalınan çevrimdışı",
    ),
    e(
        "auto-liked",
        5,
        "Beğenilenleri otomatik indir",
        "otomatik indirme beğenilen çevrimdışı",
    ),
    e(
        "wifi-only",
        5,
        "Yalnız Wi-Fi'da indir",
        "indirme wifi mobil veri tarifeli kablosuz",
    ),
    e(
        "auto-quota",
        5,
        "Otomatik indirme sınırı",
        "otomatik indirme sınır kota depolama",
    ),
    e(
        "auto-clear",
        5,
        "Otomatik indirilenleri temizle",
        "otomatik indirme sil temizle",
    ),
    e(
        "dl-usage",
        5,
        "İndirilenlerin kapladığı yer",
        "indirme depolama disk boyut çevrimdışı",
    ),
    e(
        "dl-delete",
        5,
        "İndirilenleri sil",
        "indirme sil temizle çevrimdışı",
    ),
    e(
        "dl-folder",
        5,
        "İndirme klasörü",
        "indirme klasör konum aç çevrimdışı",
    ),
    e("private", 6, "Gizli oturum", "gizlilik özel oturum"),
    e(
        "personalize",
        6,
        "Aramayı kişiselleştir",
        "kişiselleştirme öneri",
    ),
    e(
        "counter",
        6,
        "Flowy dinlenme sayacına katkıda bulun",
        "sayaç dinlenme sanatçı kimliği gizlilik paylaş katkı",
    ),
    e(
        "crash-reports",
        6,
        "Çökme raporlarını gönder",
        "çökme donma hata rapor geliştirici gönder sor her zaman asla",
    ),
    e(
        "home-personalize",
        6,
        "Ana sayfayı dinleme geçmişime göre kişiselleştir",
        "ana sayfa öneri kişisel gizlilik geçmiş sanatçı istek",
    ),
    e(
        "home-generic",
        6,
        "Ana sayfada genel listeleri göster",
        "ana sayfa öneri yeni çıkan albümler türkiye listeleri bölge süzgeç kişisel",
    ),
    e(
        "home-hidden",
        6,
        "Gizlenen sanatçılar",
        "ana sayfa ilgilenmiyorum gizle engelle sanatçı öneri",
    ),
    e("history", 6, "Dinleme geçmişini temizle", "geçmiş sil"),
    e(
        "stats",
        6,
        "Dinleme istatistiklerini tut",
        "istatistik sayım",
    ),
    e("stats-clear", 6, "İstatistikleri temizle", "istatistik sil"),
    e(
        "update-version",
        7,
        "Yüklü sürüm",
        "güncelleme sürüm denetle",
    ),
    e("update-auto", 7, "Otomatik güncelle", "güncelleme otomatik"),
    e(
        "render",
        8,
        "Çizim",
        "donanım hızlandırma opengl hafif mod yazılım",
    ),
    e("data-folder", 8, "Veri klasörünü aç", "klasör dosya veri"),
    e("reset", 8, "Ayarları sıfırla", "sıfırla varsayılan"),
    e(
        "conn-discord",
        10,
        "Discord'da dinlediğimi göster",
        "discord etkinlik rich presence spotify gibi durum profil dinlediğim şarkı görünsün bağlantı",
    ),
    e(
        "conn-discord-together",
        10,
        "Discord'da birlikte dinlemeye izin ver",
        "discord arkadaş katıl dinleme oturumu paylaşım gizlilik",
    ),
    e(
        "conn-discord-paused",
        10,
        "Duraklatınca da göster",
        "discord etkinlik duraklat",
    ),
    e(
        "conn-discord-status",
        10,
        "Discord durumu",
        "discord bağlı açık değil etkinlik",
    ),
    e(
        "conn-discord-advanced",
        10,
        "Gelişmiş: kendi Discord uygulama kimliğin",
        "discord uygulama kimliği id application özel",
    ),
    e(
        "conn-lb",
        10,
        "ListenBrainz’e dinlediklerimi gönder",
        "listenbrainz scrobble dinleme bağlantı",
    ),
    e(
        "conn-lb-account",
        10,
        "ListenBrainz hesabı",
        "listenbrainz belirteç token bağla bağlantıyı kes",
    ),
    e(
        "conn-lf",
        10,
        "Last.fm’e dinlediklerimi gönder",
        "lastfm last.fm scrobble dinleme bağlantı",
    ),
    e(
        "conn-lf-account",
        10,
        "Last.fm hesabı",
        "lastfm last.fm api anahtarı gizli anahtar bağla bağlantıyı kes",
    ),
    e(
        "conn-sponsorblock",
        10,
        "Müzik dışı bölümleri atla (SponsorBlock)",
        "sponsorblock konuşma giriş bölüm atla youtube müzik videosu",
    ),
    e(
        "conn-mcp",
        10,
        "Yapay zekâ ajanlarına izin ver (MCP)",
        "mcp yapay zeka ajan claude cursor agent yapay zekâ bağlantı",
    ),
    e(
        "conn-mcp-config",
        10,
        "Ajan yapılandırması",
        "mcp yapılandırma json kopyala anahtarı yenile claude desktop cursor",
    ),
    e(
        "conn-private",
        10,
        "Gizli oturum (hiçbir şey gönderilmez)",
        "gizlilik özel oturum discord scrobble gönderme",
    ),
    e(
        "conn-spotify-listeners",
        10,
        "Spotify aylık dinleyici sayısını göster",
        "spotify aylık dinleyici sayısı sanatçı sayfa kitle bağlantı",
    ),
    e(
        "game-mode",
        11,
        "Oyun modu",
        "oyun game tam ekran performans kaynak otomatik her zaman açık kapalı durum algılandı",
    ),
    e(
        "game-downloads",
        11,
        "Oyun sırasında indirmeleri duraklat",
        "oyun indirme duraklat bekle",
    ),
    e(
        "game-list",
        11,
        "Oyun listesi",
        "oyun ekle exe program uygulama liste",
    ),
    e(
        "game-exclude",
        11,
        "Hariç tutulanlar",
        "oyun hariç tut dışla istisna exe liste",
    ),
    e(
        "chords-panel",
        12,
        "Enstrüman bölümü",
        "akor akorlar gitar ukulele piyano söz enstrüman tab kapo transpoze",
    ),
    e(
        "chords-instrument",
        12,
        "Varsayılan enstrüman",
        "akor gitar ukulele piyano diyagram",
    ),
    e(
        "lyric-reading",
        12,
        "Okunuşu göster",
        "okunuş telaffuz japonca korece çince romaji pinyin latin harf söz",
    ),
    e(
        "track-ratings",
        13,
        "Şarkı puanlarını göster",
        "puan yıldız derece not etiket kişisel kitaplık",
    ),
    e(
        "share-file-export",
        13,
        "Arkadaşa paylaşım dosyası",
        "arkadaşa gönder paylaş dosya flowy-share liste şarkı dışa aktar",
    ),
    e(
        "local-files",
        13,
        "Yerel dosyalar",
        "yerel müzik klasör ekle tara bilgisayar mp3 flac wav ogg opus m4a dosya kütüphane",
    ),
    e(
        "local-watch",
        13,
        "Klasörleri izle",
        "yerel müzik klasör izle değişiklik otomatik tara yeni dosya",
    ),
    e(
        "track-tags",
        13,
        "Etiketler",
        "etiket yeniden adlandır sil kitaplık şarkı",
    ),
    e(
        "personal-clear",
        13,
        "Puan, not ve etiketler",
        "puan not etiket sil temizle kişisel kitaplık",
    ),
    e(
        "lan-share",
        14,
        "Bu bilgisayarı paylaş",
        "cihazlar paylaş wifi ağ yerel müzik aç kapat telefon bilgisayar sunucu",
    ),
    e(
        "lan-network",
        14,
        "Hangi ağda paylaşılsın?",
        "cihazlar ağ adres ip wifi ethernet arayüz paylaşım",
    ),
    e(
        "lan-publish",
        14,
        "Neler paylaşılsın?",
        "cihazlar paylaş klasör liste beğeni yayın seç",
    ),
    e(
        "lan-accept",
        14,
        "Diğer cihazlar bu telefonda çalmayı yönetebilsin",
        "cihazlar uzaktan kumanda yönet çalma izin telefon duraklat ses",
    ),
    e(
        "lan-pair",
        14,
        "Cihaz ekle",
        "cihazlar eşleş karekod qr kod onay erişimi kaldır eşleşmiş cihaz",
    ),
    e(
        "lan-connect",
        14,
        "Başka bir bilgisayara bağlan",
        "cihazlar bağlan eşleş yapıştır metin diğer bilgisayar uzak",
    ),
    e(
        "lan-hosts",
        14,
        "Bağlı bilgisayarlar",
        "cihazlar bağlı bilgisayar yenile bağlantıyı kaldır cihazlarımdan",
    ),
    // Yalnız Android derlemesinde bir satırı vardır (`search` masaüstünde atlar).
    e(
        "android-update",
        15,
        "Güncellemeleri denetle",
        "güncelleme güncelle sürüm yeni denetle yükselt",
    ),
    e(
        "android-auto-update",
        15,
        "Otomatik denetle",
        "güncelleme otomatik denetle sürüm yeni",
    ),
    e("about", 15, "Flowy hakkında", "sürüm lisans hakkında"),
    e(
        "feedback",
        15,
        "Geri bildirim gönder",
        "geri bildirim puan yorum öneri hata şikayet",
    ),
];

/// Türkçe büyük/küçük harf ve aksan katlama: "İ/I/ı" → "i", "Ş" → "s" vb.
pub fn fold(s: &str) -> String {
    s.chars()
        .flat_map(|c| match c {
            'İ' | 'I' | 'ı' => vec!['i'],
            'Ş' | 'ş' => vec!['s'],
            'Ğ' | 'ğ' => vec!['g'],
            'Ü' | 'ü' => vec!['u'],
            'Ö' | 'ö' => vec!['o'],
            'Ç' | 'ç' => vec!['c'],
            'Â' | 'â' => vec!['a'],
            // "I" + birleşik üst nokta (U+0307) da "i" olsun: nokta atılır.
            '\u{0307}' => vec![],
            c => c.to_lowercase().collect(),
        })
        .collect()
}

/// Ayarın bu platformda görünüp görünmediği (aramada da sayfadaki kuralla aynı): Android'e
/// özgü satırlar ve ağ türüne göre ayarlar (`net-aware`: mobil veri kalitesi, yalnız Wi-Fi'da
/// indir) masaüstünde gizlidir.
pub fn shown_on_platform(id: &str, android: bool) -> bool {
    android || !(id.starts_with("android-") || matches!(id, "mobile-quality" | "wifi-only"))
}

/// Sorguyla eşleşen ayarlar (sırayla). Her sözcük ad ya da anahtar sözcüklerde geçmeli.
pub fn search(query: &str) -> Vec<&'static SettingEntry> {
    let words: Vec<String> = fold(query).split_whitespace().map(str::to_string).collect();
    if words.is_empty() {
        return Vec::new();
    }
    ENTRIES
        .iter()
        .filter(|e| shown_on_platform(e.id, cfg!(target_os = "android")))
        .filter(|e| {
            let kw = t(e.keywords);
            let hay = if kw == e.keywords {
                fold(&format!(
                    "{} {} {}",
                    t(e.label),
                    e.keywords,
                    t(CATEGORIES[e.category])
                ))
            } else {
                fold(&format!(
                    "{} {} {} {}",
                    t(e.label),
                    kw,
                    e.keywords,
                    t(CATEGORIES[e.category])
                ))
            };
            words.iter().all(|w| hay.contains(w.as_str()))
        })
        .collect()
}

/// Arayüze verilen eşleşme dizgesi: `|id|id|` (Slint'te `replace-all` ile denetlenir).
pub fn hits_string(hits: &[&SettingEntry]) -> String {
    let mut s = String::from("|");
    for h in hits {
        s.push_str(h.id);
        s.push('|');
    }
    s
}

#[cfg(test)]
mod tests {
    #[test]
    fn light_render_forces_effective_values_only() {
        let stored = PerfSettings {
            motion: 3,
            transparency: true,
            backdrop: 2,
            cover_background: CoverBackground::Blur,
            image_cache: ImageCacheSize::Large,
            preload: true,
        };
        let eff = stored.effective(true);
        assert_eq!(eff.motion, 0);
        assert!(!eff.transparency);
        assert_eq!(eff.backdrop, 0);
        assert!(eff.cover_background == CoverBackground::Off);
        assert_eq!(eff.background_px(), None);
        assert_eq!(eff.image_cache, ImageCacheSize::Large);
        assert!(eff.preload);
        // Kayıtlı değerler (kopya) bozulmaz; hafif mod kapalıyken aynen döner.
        assert_eq!(stored.motion, 3);
        assert_eq!(stored.effective(false), stored);
    }

    #[test]
    fn game_overrides_never_touch_stored_prefs() {
        use flowy_core::PreloadMode;
        let stored = Preset::Smooth.values().unwrap();
        let eff = stored.effective_in_game(false, true);
        assert_eq!(eff.motion, 0);
        // Görünüm ayarları ve hazır ayar algısı kayıtlı değerlerden gelir.
        assert_eq!(eff.backdrop, stored.backdrop);
        assert!(eff.transparency && eff.cover_background == CoverBackground::Blur);
        assert_eq!(stored.motion, 3);
        assert_eq!(Preset::detect(&stored), Preset::Smooth);
        assert_eq!(stored.effective_in_game(false, false), stored);
        assert_eq!(stored.effective_preload_mode(true), PreloadMode::UrlOnly);
        assert_eq!(stored.effective_preload_mode(false), PreloadMode::TwoTracks);
        assert_eq!(stored.preload_mode(), PreloadMode::TwoTracks);
        // Hafif mod ve oyun modu birlikte.
        let both = stored.effective_in_game(true, true);
        assert_eq!((both.motion, both.backdrop), (0, 0));
    }

    #[test]
    fn game_settings_are_searchable() {
        let ids = |q: &str| search(q).iter().map(|e| e.id).collect::<Vec<_>>();
        assert!(ids("oyun").contains(&"game-mode"));
        assert!(ids("OYUN MODU").contains(&"game-mode"));
        assert!(ids("indirmeleri duraklat").contains(&"game-downloads"));
        assert!(ids("oyun listesi").contains(&"game-list"));
        assert!(ids("kitaplık").contains(&"show-smart-playlists"));
        assert!(ids("hariç").contains(&"game-exclude"));
        assert!(ids("performans").contains(&"game-mode"));
        assert_eq!(CATEGORIES[11], "Performans");
        assert_eq!(CATEGORIES[13], "Kitaplık");
        assert_eq!(CATEGORIES[14], "Cihazlar");
        assert_eq!(CATEGORIES[15], "Hakkında");
        assert_eq!(CATEGORIES[9], "Sistem");
    }

    #[test]
    fn fold_drops_combining_dot_above() {
        assert_eq!(super::fold("I\u{0307}ptal"), "iptal");
        assert_eq!(super::fold("i\u{0307}"), "i");
    }

    use super::*;

    #[test]
    fn presets_round_trip() {
        for p in [Preset::Battery, Preset::Balanced, Preset::Smooth] {
            let v = p.values().unwrap();
            assert_eq!(Preset::detect(&v), p);
            assert_eq!(Preset::from_index(p.index()), p);
        }
        assert_eq!(Preset::Custom.values(), None);
        assert_eq!(Preset::from_index(3), Preset::Custom);
    }

    #[test]
    fn presets_differ_in_playback_cost() {
        use flowy_core::PreloadMode;
        let cost = |p: Preset| {
            let v = p.values().unwrap();
            (v.preload_mode(), v.background_px())
        };
        assert_eq!(cost(Preset::Battery), (PreloadMode::UrlOnly, None));
        assert_eq!(cost(Preset::Balanced), (PreloadMode::FirstChunk, None));
        assert_eq!(cost(Preset::Smooth), (PreloadMode::TwoTracks, Some(640)));
        let off = PerfSettings {
            preload: false,
            ..PerfSettings::default()
        };
        assert_eq!(off.preload_mode(), PreloadMode::Off);
    }

    #[test]
    fn preset_mapping() {
        let b = Preset::Battery.values().unwrap();
        assert_eq!(b.motion, 0);
        assert!(!b.transparency && b.cover_background == CoverBackground::Off);
        assert_eq!(b.backdrop, 0);
        assert_eq!(b.image_cache, ImageCacheSize::Small);
        let s = Preset::Smooth.values().unwrap();
        assert_eq!((s.motion, s.backdrop), (3, 2));
        assert_eq!(s.image_cache, ImageCacheSize::Large);
        // İlk açılış "Dengeli"dir.
        assert_eq!(Preset::detect(&PerfSettings::default()), Preset::Balanced);
    }

    #[test]
    fn changing_any_sub_setting_switches_to_custom() {
        let base = Preset::Balanced.values().unwrap();
        let variants = [
            PerfSettings { motion: 1, ..base },
            PerfSettings {
                transparency: true,
                ..base
            },
            PerfSettings {
                backdrop: 2,
                ..base
            },
            PerfSettings {
                cover_background: CoverBackground::Off,
                ..base
            },
            PerfSettings {
                image_cache: ImageCacheSize::Large,
                ..base
            },
            PerfSettings {
                preload: false,
                ..base
            },
        ];
        for v in variants {
            assert_eq!(Preset::detect(&v), Preset::Custom, "{v:?}");
        }
        // Geri alınınca yeniden eşleşir.
        assert_eq!(Preset::detect(&base), Preset::Balanced);
    }

    #[test]
    fn cache_sizes() {
        for s in [
            ImageCacheSize::Small,
            ImageCacheSize::Medium,
            ImageCacheSize::Large,
        ] {
            assert_eq!(ImageCacheSize::parse(s.as_str()), s);
            assert_eq!(ImageCacheSize::from_index(s.index()), s);
        }
        assert_eq!(ImageCacheSize::parse("?"), ImageCacheSize::Medium);
        assert!(ImageCacheSize::Small.disk_bytes() < ImageCacheSize::Medium.disk_bytes());
        assert_eq!(ImageCacheSize::Medium.ui_bytes(), 4 * 1024 * 1024);
    }

    #[test]
    fn accent_values() {
        assert_eq!(accent_index("cover"), 0);
        assert_eq!(accent_setting(0), "cover");
        assert_eq!(accent_setting(1), "#ff8a72");
        assert_eq!(accent_index("#FF8A72"), 1);
        assert_eq!(accent_fixed("#ff8a72"), Some((0xFF, 0x8A, 0x72)));
        assert_eq!(ACCENT_PALETTE[0], crate::images::DEFAULT_ACCENT);
        assert_eq!(
            <[u8; 3]>::from(crate::images::DEFAULT_ACCENT),
            crate::cards::color::BRAND
        );
        // Mercan eklenmeden önce kaydedilmiş seçimler aynı rengi vermeli.
        for (s, c) in [
            ("#e6b980", (0xE6, 0xB9, 0x80)),
            ("#e89a8c", (0xE8, 0x9A, 0x8C)),
            ("#d79cc4", (0xD7, 0x9C, 0xC4)),
            ("#a8a6ee", (0xA8, 0xA6, 0xEE)),
            ("#86bfe0", (0x86, 0xBF, 0xE0)),
            ("#8fcba6", (0x8F, 0xCB, 0xA6)),
        ] {
            assert_eq!(accent_fixed(s), Some(c));
            assert_eq!(accent_setting(accent_index(s)), s);
        }
        assert_eq!(accent_fixed("cover"), None);
        assert_eq!(accent_fixed("#123456"), None);
        assert_eq!(accent_setting(99), "cover");
    }

    #[test]
    fn scales_and_steps() {
        assert_eq!(text_scale_pct(text_scale_index(110)), 110);
        assert_eq!(text_scale_index(73), 1);
        assert_eq!(text_scale_pct(-1), 100);
        assert_eq!(volume_step_pct(volume_step_index(10)), 10);
        assert_eq!(volume_step_pct(9), 5);
    }

    #[test]
    fn network_type_settings_are_not_found_where_the_page_hides_them() {
        // The settings page shows them only where the network type is known (`net-aware`).
        for id in ["mobile-quality", "wifi-only", "android-update"] {
            assert!(!shown_on_platform(id, false), "{id} on desktop");
            assert!(shown_on_platform(id, true), "{id} on Android");
        }
        assert!(shown_on_platform("wifi-quality", false));
        if !cfg!(target_os = "android") {
            let ids: Vec<_> = search("mobil veri").iter().map(|e| e.id).collect();
            assert!(!ids.contains(&"mobile-quality"), "{ids:?}");
            let ids: Vec<_> = search("wi-fi").iter().map(|e| e.id).collect();
            assert!(!ids.contains(&"wifi-only"), "{ids:?}");
        }
    }

    #[test]
    fn search_folds_turkish() {
        let ids = |q: &str| search(q).iter().map(|e| e.id).collect::<Vec<_>>();
        assert!(ids("saydam").contains(&"transparency"));
        assert!(ids("SAYDAMLIK").contains(&"transparency"));
        assert!(ids("gecis").contains(&"crossfade"));
        assert!(ids("İstatistik").contains(&"stats"));
        assert!(ids("SAYAÇ").contains(&"counter"));
        assert!(ids("çökme").contains(&"crash-reports"));
        assert!(ids("animasyon").contains(&"motion-level"));
        assert!(ids("  ").is_empty());
        assert!(ids("yokboyleayar").is_empty());
        // Her sözcük eşleşmeli.
        let cache = ids("önbellek temizle");
        assert!(cache.contains(&"cache-clear") && cache.contains(&"audio-cache-clear"));
        assert!(ids("akor").contains(&"chords-panel"));
        assert!(ids("enstrüman").contains(&"chords-panel"));
        assert!(ids("gitar").contains(&"chords-instrument"));
    }

    #[test]
    fn audio_controls_are_searchable() {
        let ids = |q: &str| search(q).iter().map(|e| e.id).collect::<Vec<_>>();
        for id in [
            "headphones",
            "eq-enabled",
            "eq-preset",
            "eq-bands",
            "eq-preamp",
            "eq-reset",
            "skip-silence",
        ] {
            let entry = ENTRIES.iter().find(|e| e.id == id).expect(id);
            assert_eq!(entry.category, 3, "{id} Ses kategorisinde olmalı");
        }
        assert!(ids("ekolayzer").contains(&"eq-bands"));
        assert_eq!(ids("kulaklik duzeltmesi"), ["headphones"]);
        assert_eq!(ids("OPRA"), ["headphones"]);
        assert!(ids("EQ").contains(&"eq-enabled"));
        assert!(ids("bas güçlendirme").contains(&"eq-preset"));
        assert!(ids("desibel").contains(&"eq-preamp"));
        assert!(ids("sessizlik").contains(&"skip-silence"));
        assert!(ids("sessizligi atla").contains(&"skip-silence"));
    }

    /// Arayüzdeki her `shown("kimlik", kategori)` ve `eyebrow(kategori)` çağrısı, arama
    /// tablosundaki kategoriyle aynı numarayı taşır (kategori sırası değişince kayma olmaz).
    #[test]
    fn slint_category_numbers_match_the_search_table() {
        let mut checked = 0;
        for src in [
            include_str!("../ui/pages/settings.slint"),
            include_str!("../ui/pages/settings_connections.slint"),
            include_str!("../ui/pages/local_files.slint"),
            include_str!("../ui/pages/devices.slint"),
        ] {
            for part in src.split("SettingsState.shown(\"").skip(1) {
                let (id, rest) = part.split_once('"').expect("kimlik");
                let cat: usize = rest
                    .trim_start_matches([',', ' '])
                    .split(')')
                    .next()
                    .and_then(|n| n.trim().parse().ok())
                    .unwrap_or_else(|| panic!("{id}: kategori okunamadı"));
                let entry = ENTRIES.iter().find(|e| e.id == id).expect(id);
                assert_eq!(entry.category, cat, "{id}");
                checked += 1;
            }
        }
        assert!(checked > 60, "{checked}");
        // Kategori adları arayüzdeki `cats` listesiyle aynı sırada.
        let slint = include_str!("../ui/pages/settings.slint");
        let list = CATEGORIES.map(|c| format!("@tr(\"{c}\")")).join(", ");
        assert!(slint.contains(&format!("property <[string]> cats: [{list}];")));
    }

    #[test]
    fn entries_are_unique_and_categorised() {
        let mut seen = std::collections::HashSet::new();
        for e in ENTRIES {
            assert!(seen.insert(e.id), "yinelenen kimlik {}", e.id);
            assert!(e.category < CATEGORIES.len());
            assert!(!e.id.contains('|'));
        }
        assert_eq!(
            hits_string(&search("oturum")),
            "|startup|private|conn-discord-together|conn-private|"
        );
    }

    #[test]
    fn memory_hint_only_for_measured_presets() {
        assert!(preset_memory_hint(Preset::Battery).contains("MB"));
        assert!(preset_memory_hint(Preset::Smooth).contains("MB"));
        assert_eq!(preset_memory_hint(Preset::Custom), "");
    }
}
