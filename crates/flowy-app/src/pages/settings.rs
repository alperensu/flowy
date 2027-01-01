//! Ayarlar sayfası: anahtarlar ve saf yardımcılar.

use std::path::Path;

use flowy_audio::PlaybackState;
use flowy_core::{QueueSource, SleepTimer};
use flowy_store::Store;
use slint::ComponentHandle;

use crate::i18n::{t, tf};
use crate::prefs::{
    CoverBackground, ImageCacheSize, PerfSettings, Preset, accent_fixed, accent_index,
    text_scale_index, volume_step_index,
};
use crate::{AppWindow, Settings, SettingsState, keys};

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
        t("Kapalı").into()
    } else {
        tf("{n} sn", &[("n", &(ms / 1000))])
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

/// Ses ön getirme seçimi (arayüzdeki sıra): 0 Kapalı, 1 Sıradaki, 2 Sıradaki iki.
pub fn prefetch_value(i: i32) -> &'static str {
    match i {
        0 => "off",
        2 => "next2",
        _ => "next",
    }
}

/// Kayıtlı `cache.prefetch` değerinin arayüz sırası; yok ya da bilinmiyorsa "Sıradaki".
pub fn prefetch_index(stored: Option<&str>) -> i32 {
    match stored {
        Some("off") => 0,
        Some("next2") => 2,
        _ => 1,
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

/// Şimdi çalan panelinin en az ve en çok genişliği.
pub const PANEL_MIN_W: u32 = 280;
pub const PANEL_MAX_W: u32 = 420;

pub fn clamp_panel_width(w: u32) -> u32 {
    w.clamp(PANEL_MIN_W, PANEL_MAX_W)
}

pub const SIDEBAR_WIDTH: &str = "ui.sidebar_width";
pub const LIBRARY_DENSITY: &str = "ui.library_density";

pub fn clamp_sidebar_width(w: u32) -> u32 {
    match w {
        0..=199 => 72,
        200..=500 => w.clamp(280, 420),
        _ => 584,
    }
}

pub fn library_density(n: u32) -> u32 {
    n.min(3)
}

/// Kayıtlı görünüm, hareket ve ses tercihleri (açılışta ve "Ayarları sıfırla"dan sonra okunur).
#[derive(Debug, Clone, PartialEq)]
pub struct UiPrefs {
    pub perf: PerfSettings,
    pub(crate) display: crate::display_prefs::DisplayPrefs,
    pub follow_system: bool,
    pub accent: String,
    pub text_scale: u32,
    pub compact: bool,
    pub cover_round: u8,
    pub sidebar_artists: bool,
    pub pause_on_mute: bool,
    /// 0 yok, 1 seviye, 2 spektrum.
    pub visualizer: i32,
    pub volume_step: u32,
    pub restore_queue: bool,
    pub time_mode: u8,
    pub smart_shuffle: bool,
    pub playlist_resume: bool,
    pub show_smart_playlists: bool,
    pub automatic_lists: bool,
    pub spotify_listeners: bool,
    pub track_ratings: bool,
    pub waveform: bool,
    /// Sağdaki "Şimdi çalan" paneli açık mı ve genişliği (mantıksal piksel).
    pub now_panel_open: bool,
    pub now_panel_width: u32,
    pub sidebar_width: u32,
    pub library_density: u32,
    pub library_density_chosen: bool,
    pub chords_panel: bool,
    pub chords_instrument: i32,
    pub lyric_reading: bool,
}

/// Kayıt yoksa Klasik düz zeminle başlar. Eski "Dengeli" düğmesi Mica zemin
/// değişmediği için anahtarı yazmıyordu; onun izi varsa Mica korunur.
pub fn stored_backdrop(st: &Store) -> String {
    st.get::<String>(keys::BACKDROP).unwrap_or_else(|| {
        if picked_old_balanced(st) {
            "mica".to_string()
        } else {
            backdrop_value(PerfSettings::default().backdrop).to_string()
        }
    })
}

/// Hazır ayar düğmesi beş alt ayarı birlikte yazar; saydamlık ve bulanık
/// kapakla zeminsiz bir kayıt yalnız eski "Dengeli" seçiminden kalır.
fn picked_old_balanced(st: &Store) -> bool {
    let has = |key| st.get::<serde_json::Value>(key).is_some();
    st.get::<bool>(keys::TRANSPARENCY) == Some(true)
        && st.get::<bool>(keys::COVER_BACKGROUND) == Some(true)
        && has(keys::MOTION_LEVEL)
        && has(keys::IMAGE_CACHE)
        && has(keys::PRELOAD)
}

pub fn load_ui_prefs(st: &Store) -> UiPrefs {
    let d = PerfSettings::default();
    let preload = st.get::<serde_json::Value>(keys::PRELOAD);
    let mut perf = PerfSettings {
        motion: st.get::<u8>(keys::MOTION_LEVEL).unwrap_or(d.motion).min(3),
        transparency: st.get(keys::TRANSPARENCY).unwrap_or(d.transparency),
        backdrop: backdrop_index(&stored_backdrop(st)),
        cover_background: match st.get::<serde_json::Value>(keys::COVER_BACKGROUND) {
            Some(serde_json::Value::Bool(true)) => CoverBackground::Blur,
            Some(serde_json::Value::Bool(false)) => CoverBackground::Off,
            Some(serde_json::Value::String(v)) if v == "flat" => CoverBackground::Flat,
            _ => d.cover_background,
        },
        image_cache: ImageCacheSize::parse(
            &st.get::<String>(keys::IMAGE_CACHE).unwrap_or_default(),
        ),
        preload: d.preload,
    };
    perf.preload = match preload.as_ref() {
        Some(serde_json::Value::Bool(false)) => Preset::detect(&perf) == Preset::Battery,
        Some(serde_json::Value::String(value)) => value != "off",
        _ => d.preload,
    };
    UiPrefs {
        perf,
        display: crate::display_prefs::DisplayPrefs::load(st),
        follow_system: st.get(keys::MOTION_FOLLOW_SYSTEM).unwrap_or(true),
        accent: st
            .get::<String>(keys::ACCENT)
            .unwrap_or_else(|| "cover".into()),
        text_scale: crate::prefs::text_scale_pct(text_scale_index(
            st.get(keys::TEXT_SCALE).unwrap_or(100),
        )),
        compact: st.get(keys::COMPACT).unwrap_or(false),
        cover_round: st.get::<u8>(keys::COVER_ROUND).unwrap_or(1).min(2),
        sidebar_artists: st.get(keys::SIDEBAR_ARTISTS).unwrap_or(true),
        pause_on_mute: st.get(keys::PAUSE_ON_MUTE).unwrap_or(false),
        visualizer: st.get::<i64>(keys::VISUALIZER).unwrap_or(1).clamp(0, 2) as i32,
        volume_step: crate::prefs::volume_step_pct(volume_step_index(
            st.get(keys::VOLUME_STEP).unwrap_or(5),
        )),
        restore_queue: st.get(keys::RESTORE_QUEUE).unwrap_or(true),
        time_mode: st.get::<u8>(keys::TIME_MODE).unwrap_or(0).min(2),
        smart_shuffle: st.get(keys::SMART_SHUFFLE).unwrap_or(true),
        playlist_resume: st.get(keys::PLAYLIST_RESUME).unwrap_or(true),
        show_smart_playlists: st.get(keys::SHOW_SMART_PLAYLISTS).unwrap_or(false),
        automatic_lists: st.get(flowy_core::LISTS_ENABLED_KEY).unwrap_or(true),
        spotify_listeners: st.get(keys::SPOTIFY_LISTENERS).unwrap_or(true),
        track_ratings: st.get(keys::TRACK_RATINGS).unwrap_or(false),
        waveform: st.get(keys::WAVEFORM).unwrap_or(false),
        now_panel_open: st.get(keys::NOW_PANEL_OPEN).unwrap_or(false),
        now_panel_width: clamp_panel_width(st.get::<u32>(keys::NOW_PANEL_WIDTH).unwrap_or(360)),
        sidebar_width: clamp_sidebar_width(st.get(SIDEBAR_WIDTH).unwrap_or(280)),
        library_density: library_density(st.get(LIBRARY_DENSITY).unwrap_or(3)),
        library_density_chosen: st.get::<u32>(LIBRARY_DENSITY).is_some(),
        chords_panel: st.get(keys::CHORDS_PANEL).unwrap_or(false),
        chords_instrument: i32::from(st.get::<u8>(keys::CHORDS_INSTRUMENT).unwrap_or(0).min(2)),
        lyric_reading: st.get(keys::LYRIC_READING).unwrap_or(false),
    }
}

/// Kayıtlı ve etkin hareket seviyesini arayüze ve Rust zamanlayıcılarına yazar.
pub fn apply_motion(ui: &AppWindow, stored: u8, follow_system: bool) {
    let system = crate::motion::system_animations();
    let light = ui.global::<Settings>().get_motion_capped();
    let level = if crate::game::ui_quiet() {
        crate::motion::LEVEL_OFF
    } else {
        crate::motion::effective_level(stored, follow_system, system, light)
    };
    ui.global::<Settings>().set_motion_level(i32::from(level));
    let s = ui.global::<SettingsState>();
    s.set_motion_level(i32::from(stored));
    s.set_motion_system(follow_system);
    s.set_system_animations(system);
}

/// Tercihleri Slint global'lerine yazar (`Settings` görünür değerler, `SettingsState` denetimler).
/// Pencere zemini ve hafif mod burada değişmez: yalnız açılışta uygulanır.
pub fn apply_ui_prefs(ui: &AppWindow, p: &UiPrefs) {
    p.display.apply(ui);
    apply_motion(ui, p.perf.motion, p.follow_system);
    let g = ui.global::<Settings>();
    g.set_transparency(p.perf.transparency);
    g.set_cover_blur(p.perf.cover_background == CoverBackground::Blur);
    g.set_text_scale(p.text_scale as f32 / 100.0);
    g.set_compact(p.compact);
    g.set_cover_round(i32::from(p.cover_round));
    g.set_volume_step(p.volume_step as f32 / 100.0);
    let s = ui.global::<SettingsState>();
    s.set_backdrop(p.perf.backdrop);
    s.set_cover_bg(p.perf.cover_background as i32);
    s.set_image_cache(p.perf.image_cache.index());
    s.set_preload(p.perf.preload);
    s.set_accent(accent_index(&p.accent));
    s.set_text_scale(text_scale_index(p.text_scale));
    s.set_cover_round(i32::from(p.cover_round));
    s.set_sidebar_artists(p.sidebar_artists);
    s.set_pause_on_mute(p.pause_on_mute);
    s.set_visualizer(p.visualizer);
    s.set_volume_step(volume_step_index(p.volume_step));
    s.set_restore_queue(p.restore_queue);
    s.set_time_mode(i32::from(p.time_mode));
    s.set_smart_shuffle(p.smart_shuffle);
    s.set_playlist_resume(p.playlist_resume);
    s.set_show_smart_playlists(p.show_smart_playlists);
    s.set_automatic_lists(p.automatic_lists);
    s.set_spotify_listeners(p.spotify_listeners);
    s.set_ratings(p.track_ratings);
    s.set_waveform(p.waveform);
    let a = ui.global::<crate::AppState>();
    a.set_panel_width(p.now_panel_width as f32);
    a.set_sidebar_width(p.sidebar_width as f32);
    let l = ui.global::<crate::LibraryState>();
    l.set_density(p.library_density as i32);
    l.set_density_chosen(p.library_density_chosen);
    a.set_panel_open(p.now_panel_open);
    s.set_chords_panel(p.chords_panel);
    s.set_chords_instrument(p.chords_instrument);
    let n = ui.global::<crate::NowState>();
    n.set_chords_enabled(p.chords_panel);
    n.set_chord_instrument(p.chords_instrument);
    n.set_reading_on(p.lyric_reading);
    s.set_preset(Preset::detect(&p.perf).index());
}

/// Arayüzdeki denetimlerden hazır ayarın alt ayarları.
pub fn perf_from_ui(ui: &AppWindow) -> PerfSettings {
    let s = ui.global::<SettingsState>();
    PerfSettings {
        motion: s.get_motion_level().clamp(0, 3) as u8,
        transparency: ui.global::<Settings>().get_transparency(),
        backdrop: s.get_backdrop(),
        cover_background: CoverBackground::from_index(s.get_cover_bg()),
        image_cache: ImageCacheSize::from_index(s.get_image_cache()),
        preload: s.get_preload(),
    }
}

/// Bir alt ayar değişti: hazır ayar seçimi yeniden türetilir ("Özel"e kendiliğinden geçer).
pub fn shell_prefs(p: &UiPrefs, light: bool) -> crate::bridge::ShellPrefs {
    crate::bridge::ShellPrefs {
        background_px: p.perf.effective(light).background_px(),
        accent_fixed: accent_fixed(&p.accent),
        pause_on_mute: p.pause_on_mute,
    }
}

/// Detay sayfasındaki büyük "Çal" düğmesinin yapacağı iş.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayAll {
    /// Sayfanın kaynağı zaten çalıyor ya da duraklatılmış: duraklat/sürdür.
    Toggle,
    /// Baştan çal (başka kaynak, kaynak yok ya da kuyruk bitmiş).
    Start,
}

/// Kaynak kimliği yalnız sayfa türleri için anlamlıdır: iki ayrı arama ya da iki ayrı tek
/// şarkı "aynı kaynak" sayılmaz.
pub fn play_all_action(
    page: Option<&QueueSource>,
    now: Option<&QueueSource>,
    state: PlaybackState,
) -> PlayAll {
    let identity = matches!(
        page,
        Some(
            QueueSource::Album(_)
                | QueueSource::Playlist(_)
                | QueueSource::Automatic(_)
                | QueueSource::Artist(_)
                | QueueSource::Liked
        )
    );
    // Durmuş kuyrukta (liste bitti) "devam" son şarkıyı baştan çalardı: baştan başlat.
    if identity && page == now && state != PlaybackState::Stopped {
        PlayAll::Toggle
    } else {
        PlayAll::Start
    }
}

/// Kuyruk kaynağının kalıcı biçimi (son kuyruğu geri yüklemek için).
pub fn source_to_string(s: &QueueSource) -> String {
    match s {
        QueueSource::Album(id) => format!("album:{id}"),
        QueueSource::Playlist(id) => format!("playlist:{id}"),
        QueueSource::Automatic(id) => id.clone(),
        QueueSource::Artist(id) => format!("artist:{id}"),
        QueueSource::Liked => "liked".into(),
        QueueSource::History => "history".into(),
        QueueSource::Search => "search".into(),
        QueueSource::Radio => "radio".into(),
        QueueSource::Single => "single".into(),
    }
}

pub fn source_from_string(s: &str) -> QueueSource {
    match s.split_once(':') {
        Some(("album", id)) => QueueSource::Album(id.into()),
        Some(("playlist", id)) if !id.starts_with(super::automatic::PREFIX) => {
            QueueSource::Playlist(id.into())
        }
        Some(("automatic", _)) if super::automatic::Route::parse(s).is_some() => {
            QueueSource::Automatic(s.into())
        }
        Some(("artist", id)) => QueueSource::Artist(id.into()),
        _ => match s {
            "liked" => QueueSource::Liked,
            "history" => QueueSource::History,
            "search" => QueueSource::Search,
            "radio" => QueueSource::Radio,
            _ => QueueSource::Single,
        },
    }
}

/// Android supplies the platform network query during startup.
pub fn install_metered_query(query: Box<dyn Fn() -> bool + Send + Sync>) {
    flowy_core::network::install_metered_query(query);
}

/// Android reports that the network changed: waiting downloads look again at once.
pub fn network_changed() {
    flowy_core::network::notify_changed();
}

/// Android reports that a working connection is back: a search it cut off goes on by itself.
pub fn network_back() {
    super::controller::post_pages(|p| p.search_network_back());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn play_all_toggles_only_for_the_playing_page_source() {
        let al = QueueSource::Album("a".into());
        let other = QueueSource::Album("b".into());
        use PlaybackState::*;
        assert_eq!(
            play_all_action(Some(&al), Some(&al), Playing),
            PlayAll::Toggle
        );
        assert_eq!(
            play_all_action(Some(&al), Some(&al), Paused),
            PlayAll::Toggle
        );
        // Kuyruk bitmiş: baştan.
        assert_eq!(
            play_all_action(Some(&al), Some(&al), Stopped),
            PlayAll::Start
        );
        assert_eq!(
            play_all_action(Some(&al), Some(&other), Playing),
            PlayAll::Start
        );
        assert_eq!(play_all_action(Some(&al), None, Playing), PlayAll::Start);
        assert_eq!(play_all_action(None, None, Playing), PlayAll::Start);
        let liked = QueueSource::Liked;
        assert_eq!(
            play_all_action(Some(&liked), Some(&liked), Paused),
            PlayAll::Toggle
        );
        let pl = QueueSource::Playlist("local:3".into());
        assert_eq!(
            play_all_action(Some(&pl), Some(&pl), Playing),
            PlayAll::Toggle
        );
        // Arama ve tek şarkı kimlik değildir.
        let s = QueueSource::Search;
        assert_eq!(play_all_action(Some(&s), Some(&s), Playing), PlayAll::Start);
        let one = QueueSource::Single;
        assert_eq!(
            play_all_action(Some(&one), Some(&one), Playing),
            PlayAll::Start
        );
    }

    #[test]
    fn fresh_install_is_balanced_and_presets_detect_from_store() {
        let st = Store::open_in_memory().unwrap();
        let p = load_ui_prefs(&st);
        assert_eq!(p.perf, PerfSettings::default());
        assert_eq!(Preset::detect(&p.perf), Preset::Balanced);
        assert_eq!(stored_backdrop(&st), "none");
        assert!(p.follow_system && p.restore_queue && !p.pause_on_mute);
        assert!(!p.chords_panel && p.chords_instrument == 0);
        assert!(p.automatic_lists);
        st.set(flowy_core::LISTS_ENABLED_KEY, &false).unwrap();
        assert!(!load_ui_prefs(&st).automatic_lists);
        assert_eq!(
            (p.text_scale, p.volume_step, p.accent.as_str()),
            (100, 5, "cover")
        );

        // Pil dostu değerleri yazılınca o hazır ayar okunur; biri değişince "Özel".
        let b = Preset::Battery.values().unwrap();
        st.set(keys::MOTION_LEVEL, &b.motion).unwrap();
        st.set(keys::TRANSPARENCY, &b.transparency).unwrap();
        st.set(keys::BACKDROP, &backdrop_value(b.backdrop)).unwrap();
        st.set(keys::COVER_BACKGROUND, &b.cover_background.stored())
            .unwrap();
        st.set(keys::IMAGE_CACHE, &b.image_cache.as_str()).unwrap();
        st.set(keys::PRELOAD, &b.preload).unwrap();
        assert_eq!(Preset::detect(&load_ui_prefs(&st).perf), Preset::Battery);
        st.set(keys::MOTION_LEVEL, &1u8).unwrap();
        assert_eq!(Preset::detect(&load_ui_prefs(&st).perf), Preset::Custom);

        // Sıfırlama varsayılanlara döndürür.
        st.remove_settings(keys::RESETTABLE).unwrap();
        assert_eq!(load_ui_prefs(&st).perf, PerfSettings::default());
    }

    #[test]
    fn cover_background_preserves_saved_choices() {
        let st = Store::open_in_memory().unwrap();
        assert_eq!(
            load_ui_prefs(&st).perf.cover_background,
            CoverBackground::Flat
        );
        st.set(keys::TRANSPARENCY, &true).unwrap();
        st.set(keys::BACKDROP, &"mica").unwrap();
        for mode in [
            CoverBackground::Blur,
            CoverBackground::Off,
            CoverBackground::Flat,
        ] {
            st.set(keys::COVER_BACKGROUND, &mode.stored()).unwrap();
            let perf = load_ui_prefs(&st).perf;
            assert_eq!(perf.cover_background, mode);
            assert!(perf.transparency);
            assert_eq!(perf.backdrop, 1);
        }
    }

    #[test]
    fn old_balanced_pick_keeps_its_mica_backdrop() {
        let st = Store::open_in_memory().unwrap();
        st.set(keys::TRANSPARENCY, &true).unwrap();
        st.set(keys::COVER_BACKGROUND, &true).unwrap();
        // Tek tek açılan anahtarlar zemini seçmiş sayılmaz.
        assert_eq!(stored_backdrop(&st), "none");
        st.set(keys::MOTION_LEVEL, &2u8).unwrap();
        st.set(keys::IMAGE_CACHE, &"medium").unwrap();
        st.set(keys::PRELOAD, &"on").unwrap();
        assert_eq!(load_ui_prefs(&st).perf.backdrop, 1);
        st.set(keys::BACKDROP, &"none").unwrap();
        assert_eq!(load_ui_prefs(&st).perf.backdrop, 0);
    }

    #[test]
    fn waveform_and_panel_prefs_default_and_round_trip() {
        let st = Store::open_in_memory().unwrap();
        let p = load_ui_prefs(&st);
        // Dalga biçimi varsayılan kapalı, panel kapalı ve 360 px.
        assert!(!p.waveform);
        assert!(!p.now_panel_open);
        assert_eq!(p.now_panel_width, 360);
        st.set(keys::WAVEFORM, &true).unwrap();
        st.set(keys::NOW_PANEL_OPEN, &true).unwrap();
        st.set(keys::NOW_PANEL_WIDTH, &420u32).unwrap();
        let p = load_ui_prefs(&st);
        assert!(p.waveform && p.now_panel_open);
        assert_eq!(p.now_panel_width, 420);
        // Sınır dışı genişlik kırpılır.
        st.set(keys::NOW_PANEL_WIDTH, &9999u32).unwrap();
        assert_eq!(load_ui_prefs(&st).now_panel_width, PANEL_MAX_W);
        st.set(keys::NOW_PANEL_WIDTH, &10u32).unwrap();
        assert_eq!(load_ui_prefs(&st).now_panel_width, PANEL_MIN_W);
        // Sıfırlama üçünü de varsayılana döndürür.
        st.remove_settings(keys::RESETTABLE).unwrap();
        let p = load_ui_prefs(&st);
        assert!(!p.waveform && !p.now_panel_open && p.now_panel_width == 360);
    }

    #[test]
    fn desktop_header_gradient_contrast() {
        fn luminance(rgb: [f64; 3]) -> f64 {
            let [r, g, b] = rgb.map(|v| {
                let s = v / 255.0;
                if s <= 0.04045 {
                    s / 12.92
                } else {
                    ((s + 0.055) / 1.055).powf(2.4)
                }
            });
            0.2126 * r + 0.7152 * g + 0.0722 * b
        }
        for (ink, base, bg) in [
            ([242., 241., 238.], 0., [14., 15., 19.]),
            ([36., 37., 45.], 255., [244., 241., 235.]),
        ] {
            for c in [0., 255.] {
                for step in 0..=10 {
                    let t = f64::from(step) / 10.;
                    let mixed = 0.85 * base + 0.15 * c;
                    let l = luminance(bg.map(|v| v * t + mixed * (1. - t)));
                    let ink = luminance(ink);
                    assert!((l.max(ink) + 0.05) / (l.min(ink) + 0.05) >= 4.5);
                }
            }
        }
    }

    #[test]
    fn desktop_sidebar_and_density_round_trip() {
        let st = Store::open_in_memory().unwrap();
        for (input, expected) in [
            (0, 72),
            (199, 72),
            (200, 280),
            (350, 350),
            (490, 420),
            (510, 584),
        ] {
            st.set(SIDEBAR_WIDTH, &input).unwrap();
            assert_eq!(load_ui_prefs(&st).sidebar_width, expected);
        }
        for n in 0..=5 {
            st.set(LIBRARY_DENSITY, &n).unwrap();
            assert_eq!(load_ui_prefs(&st).library_density, n.min(3));
        }
    }

    #[test]
    fn out_of_range_values_are_clamped() {
        let st = Store::open_in_memory().unwrap();
        st.set(keys::MOTION_LEVEL, &9u8).unwrap();
        st.set(keys::TEXT_SCALE, &333u32).unwrap();
        st.set(keys::COVER_ROUND, &7u8).unwrap();
        st.set(keys::VOLUME_STEP, &0u32).unwrap();
        let p = load_ui_prefs(&st);
        assert_eq!(p.perf.motion, 3);
        assert_eq!(p.text_scale, 100);
        assert_eq!(p.cover_round, 2);
        assert_eq!(p.volume_step, 5);
    }

    #[test]
    fn prefetch_mode_round_trips_with_the_stored_value() {
        for (i, v) in [(0, "off"), (1, "next"), (2, "next2")] {
            assert_eq!(prefetch_value(i), v);
            assert_eq!(prefetch_index(Some(v)), i);
        }
        // Yok ya da bilinmeyen değer çekirdeğin varsayılanıdır: "Sıradaki".
        assert_eq!(prefetch_index(None), 1);
        assert_eq!(prefetch_index(Some("??")), 1);
        assert_eq!(prefetch_value(-3), "next");
        assert_eq!(prefetch_value(9), "next");
    }

    #[test]
    fn prefetch_and_sleep_fade_settings_survive_the_store() {
        let st = Store::open_in_memory().unwrap();
        for mode in 0..=2 {
            st.set(flowy_store::CACHE_PREFETCH_KEY, &prefetch_value(mode))
                .unwrap();
            let read = st.get::<String>(flowy_store::CACHE_PREFETCH_KEY);
            assert_eq!(prefetch_index(read.as_deref()), mode);
            // Çekirdek de aynı değeri okur.
            assert_eq!(
                flowy_core::PrefetchMode::parse(prefetch_value(mode)).count(),
                mode as usize
            );
        }
        st.set(flowy_store::keys::SLEEP_FADE_SECS, &27u32).unwrap();
        assert_eq!(st.get::<u32>(flowy_store::keys::SLEEP_FADE_SECS), Some(27));
    }

    #[test]
    fn source_strings_round_trip() {
        for s in [
            QueueSource::Album("x:y".into()),
            QueueSource::Playlist("local:4".into()),
            QueueSource::Automatic("automatic:weekly_discovery".into()),
            QueueSource::Artist("UC1".into()),
            QueueSource::Liked,
            QueueSource::History,
            QueueSource::Search,
            QueueSource::Radio,
            QueueSource::Single,
        ] {
            assert_eq!(source_from_string(&source_to_string(&s)), s);
        }
        assert_eq!(source_from_string("??"), QueueSource::Single);
    }
}
