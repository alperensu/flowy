//! Flowy masaüstü uygulaması: Slint arayüz iskeleti, tema ve çekirdek köprüsü.

slint::include_modules!();

pub mod accent_tween;
pub mod account_edit;
#[cfg(target_os = "android")]
pub mod android_entry;
pub mod android_haptics;
pub mod android_media;
pub mod android_platform;
pub mod android_qr;
pub mod android_update;
pub mod android_update_record;
pub mod audio_ui;
pub mod auto_browse;
pub mod autoscroll;
pub mod backend;
pub mod bridge;
pub mod card_sheet;
pub mod cards;
pub mod connections;
pub mod diag;
pub mod display_prefs;
pub mod drag;
pub mod flowfy;
pub mod flowtube;
pub mod game;
pub mod handoff;
pub mod headphones;
pub mod hifi;
pub mod i18n;
pub mod images;
pub mod lan_live;
pub mod lan_service;
pub mod launch;
pub mod likes;
#[cfg(target_os = "linux")]
pub mod linux_desktop;
#[cfg(target_os = "linux")]
pub mod linux_secrets;
pub mod listen_together;
pub mod lyric_card;
pub mod mcp;
pub mod meta;
#[cfg(not(target_os = "android"))]
pub mod mini_player;
pub mod motion;
pub mod pages;
pub mod places;
pub mod plakci;
mod power;
pub mod prefs;
pub mod pulse;
pub mod queue_tools;
pub mod reports;
pub mod restart;
mod selection;
pub mod session_cover;
pub mod setup;
pub mod sinema;
pub mod sinema_background;
mod theme_fonts;
pub mod titlebar;
mod transfer;
pub mod update;
pub mod web_login;
pub mod window;
pub mod year_story;

/// Ayar anahtarları (`Store::get`/`set`).
pub mod keys {
    /// `"auto"` ya da desteklenen bir arayüz dili etiketi.
    pub const LANGUAGE: &str = "ui.language";
    /// `bool`: Skia software + saydamlık kapalı (yeniden başlatma ister).
    pub const LIGHT_MODE: &str = "ui.light_mode";
    /// `bool`: cam bulanıklığı.
    pub const TRANSPARENCY: &str = "ui.transparency";
    /// `"none" | "mica" | "acrylic"`.
    pub const BACKDROP: &str = "ui.backdrop";
    /// `f32` 0..1.
    pub const VOLUME: &str = "player.volume";
    /// `bool`: OpenGL bu makinede başlatılamadı; software çizim kalıcı olarak kullanılır.
    pub const GL_FAILED: &str = "ui.gl_failed";
    /// `bool` (varsayılan kapalı): pencereyi kapatınca tepsiye küçült.
    pub const CLOSE_TO_TRAY: &str = "ui.close_to_tray";
    /// `bool` (varsayılan açık): Windows medya oturumunu göster.
    pub const MEDIA_CONTROLS: &str = "ui.media_controls";
    /// `bool` (varsayılan kapalı): şarkı ve liste menülerinde "Arkadaşa gönder" (`.flowy-share`).
    pub const SHARE_FILE_EXPORT: &str = crate::pages::share_file::SETTING_KEY;
    /// `bool` (varsayılan kapalı): uygulama odakta değilken de çalışan genel kısayollar.
    pub const GLOBAL_HOTKEYS: &str = "ui.global_hotkeys";
    /// `bool`: "tepsiye küçültüldü" bildirimi bir kez gösterildi.
    pub const TRAY_NOTICE_SHOWN: &str = "ui.tray_notice_shown";
    /// `bool`: Spotify pano aktarımı önerisi kullanıcı tarafından kapatıldı.
    pub const SPOTIFY_IMPORT_DISMISSED: &str = "ui.spotify_import_dismissed";
    /// `window::WindowState` (JSON): son pencere konumu, boyutu ve büyütülmüş durumu.
    pub const WINDOW_STATE: &str = "ui.window_state";
    /// `u8` 0..=3: kayıtlı hareket seviyesi (0 Kapalı, 1 Sade, 2 Dengeli, 3 Gösterişli).
    pub const MOTION_LEVEL: &str = "motion.level";
    /// `bool`, varsayılan açık: Windows "animasyonları göster" kapalıysa en çok "Sade".
    pub const MOTION_FOLLOW_SYSTEM: &str = "motion.follow_system";
    /// `bool`, varsayılan açık: çalan şarkının kapağından bulanık pencere zemini.
    pub const COVER_BACKGROUND: &str = "ui.cover_background";
    /// `"small" | "medium" | "large"` (`prefs::ImageCacheSize`).
    pub const IMAGE_CACHE: &str = "cache.images";
    /// `"cover"` ya da `"#rrggbb"` (`prefs::ACCENT_PALETTE`).
    pub const ACCENT: &str = "appearance.accent";
    /// `u32` yüzde: 90, 100, 110, 120.
    pub const TEXT_SCALE: &str = "appearance.text_scale";
    /// `bool`: sıkı yoğunluk.
    pub const COMPACT: &str = "appearance.compact";
    /// `u8` 0..=2: kapak köşeleri (keskin, yumuşak, yuvarlak).
    pub const COVER_ROUND: &str = "appearance.cover_round";
    /// `bool`, varsayılan açık: son ve sık dinlenen sanatçılar kenar çubuğunda görünür.
    pub const SIDEBAR_ARTISTS: &str = crate::pages::sidebar_artists::SHOW_KEY;
    /// `bool`, varsayılan açık: sanatçı sayfasında Spotify aylık dinleyici sayısı aranır.
    pub const SPOTIFY_LISTENERS: &str = "integrations.spotify_listeners";
    /// `bool`, varsayılan açık: yerel müzik klasörleri izlenir, değişince yeniden taranır.
    pub const LOCAL_WATCH: &str = "local.watch_folders";
    /// `bool`, varsayılan kapalı: akıllı listeler kitaplıkta görünür.
    pub const SHOW_SMART_PLAYLISTS: &str = "library.show_smart_playlists";
    /// `bool`, varsayılan kapalı: kişisel şarkı puanı satırlarda ve çalan şarkıda görünür.
    pub const TRACK_RATINGS: &str = "tracks.ratings";
    /// `bool`, varsayılan açık: konum çubuğunun arkasında dalga biçimi (önbellekteki sesten hesaplanır).
    pub const WAVEFORM: &str = "ui.waveform";
    /// `bool`, varsayılan kapalı: sağdaki "Şimdi çalan" paneli açık mı.
    pub const NOW_PANEL_OPEN: &str = "ui.now_panel_open";
    /// `u32` 300..=480 mantıksal piksel, varsayılan 360: panel genişliği.
    pub const NOW_PANEL_WIDTH: &str = "ui.now_panel_width";
    /// `"flowy" | "windows" | "minimal" | "mac"`, varsayılan Flowy üst barı; çalışırken uygulanır.
    pub const TITLEBAR: &str = "appearance.titlebar";
    /// `bool`, varsayılan açık: açılışta son kuyruk duraklatılmış olarak geri yüklenir.
    pub const RESTORE_QUEUE: &str = "player.restore_queue";
    /// `u8`: alt çubuktaki sağ süre (0 temanın varsayılanı, 1 toplam, 2 kalan).
    pub const TIME_MODE: &str = "ui.time_mode";
    /// `bool`, varsayılan açık: oynatma çubuğundaki karıştır düğmesi "Akıllı karıştır" adımını da içerir.
    pub const SMART_SHUFFLE: &str = flowy_store::keys::SMART_SHUFFLE;
    /// `bool`, varsayılan açık: 30+ şarkılı yerel listede son çalan şarkı hatırlanır ve liste
    /// sayfasında "Kaldığın yerden devam et" çipi çıkar.
    pub const PLAYLIST_RESUME: &str = "playlist.resume_position";
    /// Son kuyruk (JSON, `bridge::SavedQueue`); kapanışta yazılır.
    pub const LAST_QUEUE: &str = "player.last_queue";
    /// `"on" | "off"`, varsayılan açık. Önceki sürümde bool olarak kaydedilirdi.
    pub const PRELOAD: &str = "player.preload";
    /// `bool`: sessize alınca duraklat, ses açılınca devam et.
    pub const PAUSE_ON_MUTE: &str = "player.pause_on_mute";
    /// `u8` 0..=2: çalan satırın göstergesi (0 yok, 1 seviye, 2 spektrum); varsayılan 1.
    pub const VISUALIZER: &str = "ui.visualizer";
    /// `u32` yüzde: 2, 5, 10 (ses kaydırıcısında ok tuşu adımı).
    pub const VOLUME_STEP: &str = "player.volume_step";
    /// `bool`, varsayılan kapalı: Sözler panelinde Enstrüman (akor) bölümü.
    pub const CHORDS_PANEL: &str = "lyrics.chords_panel";
    /// `u8` 0..=2: varsayılan enstrüman (gitar, ukulele, piyano).
    pub const CHORDS_INSTRUMENT: &str = "lyrics.chords_instrument";
    /// `bool`, varsayılan kapalı: Japonca, Korece ve Çince sözlerin altında Latin harfli okunuş.
    pub const LYRIC_READING: &str = "lyrics.reading";
    /// `"ask" | "always" | "never"`, varsayılan `"ask"`: çökme/donma raporlarını gönderme.
    pub const CRASH_REPORTS: &str = "privacy.crash_reports";

    /// `bool`, varsayılan kapalı: ana sayfada genel (bölge) raflar süzülmeden gösterilir.
    pub const HOME_SHOW_GENERIC: &str = "home.show_generic";
    /// `bool`, varsayılan açık: ana sayfa zevk profili yerel dinleme geçmişini kullanır
    /// (en çok dinlenen sanatçıların sayfaları sağlayıcıdan istenir).
    pub const HOME_PERSONALIZE: &str = "home.personalize";
    /// `Vec<pages::home::SeedArtist>`: ilk açılışta seçilen ya da türlerden bulunan sanatçılar.
    pub const HOME_SEED_ARTISTS: &str = "home.seed_artists";
    /// `Vec<String>`: ilk açılışta seçilen türler (`pages::home::GENRES`).
    pub const HOME_SEED_GENRES: &str = "home.seed_genres";
    /// `bool`: ilk açılış seçicisi tamamlandı ya da geçildi.
    pub const HOME_ONBOARDING_DONE: &str = "home.onboarding_done";
    /// `bool`: YouTube girişinden sonra aktarma penceresi henüz gösterilmedi ya da
    /// yanıtlanmadı. Bu cihazdaki oturuma aittir; taşınmaz ve sıfırlanmaz.
    pub const ACCOUNT_IMPORT_OFFER: &str = "account.import_offer";

    /// "Ayarları sıfırla"nın sildiği anahtarlar (yalnız görünüm ve davranış; kütüphane,
    /// geçmiş, ses düzeyi, son kuyruk, güncelleme tercihi ve OpenGL hata bayrağı korunur).
    /// Yalnız taşınabilir tercihler. Sanatçı ziyaretlerini sıfırlamaya ayrıca ekliyoruz.
    pub const RESETTABLE: &[&str] = &[
        crate::display_prefs::KEY,
        LIGHT_MODE,
        TRANSPARENCY,
        BACKDROP,
        MOTION_LEVEL,
        MOTION_FOLLOW_SYSTEM,
        COVER_BACKGROUND,
        IMAGE_CACHE,
        ACCENT,
        TEXT_SCALE,
        COMPACT,
        COVER_ROUND,
        SIDEBAR_ARTISTS,
        SHOW_SMART_PLAYLISTS,
        flowy_core::LISTS_ENABLED_KEY,
        LOCAL_WATCH,
        SPOTIFY_LISTENERS,
        TRACK_RATINGS,
        TITLEBAR,
        WAVEFORM,
        NOW_PANEL_OPEN,
        NOW_PANEL_WIDTH,
        crate::pages::settings::SIDEBAR_WIDTH,
        crate::pages::settings::LIBRARY_DENSITY,
        PRELOAD,
        RESTORE_QUEUE,
        SMART_SHUFFLE,
        PLAYLIST_RESUME,
        PAUSE_ON_MUTE,
        VISUALIZER,
        VOLUME_STEP,
        CHORDS_PANEL,
        CHORDS_INSTRUMENT,
        LYRIC_READING,
        HOME_SHOW_GENERIC,
        HOME_PERSONALIZE,
        CRASH_REPORTS,
        SHARE_FILE_EXPORT,
        crate::pages::settings::CROSSFADE_KEY,
        crate::pages::settings::NORMALIZE_KEY,
        flowy_core::SEARCH_PERSONALIZE_KEY,
        flowy_core::SPONSORBLOCK_KEY,
        flowy_store::STATS_ENABLED_KEY,
        // Oyun modu seçimi ve indirme seçeneği; kullanıcının listeleri korunur.
        crate::game::keys::MODE,
        crate::game::keys::PAUSE_DOWNLOADS,
        // Otomatik indirme ve ağa göre kalite ayarları (indirilen dosyalar korunur).
        flowy_store::AUTO_FREQUENT_KEY,
        flowy_store::AUTO_LIKED_KEY,
        flowy_store::AUTO_QUOTA_KEY,
        flowy_store::WIFI_ONLY_KEY,
        flowy_store::WIFI_QUALITY_KEY,
        flowy_store::MOBILE_QUALITY_KEY,
    ];

    pub(crate) fn reset_preferences(store: &flowy_store::Store) -> anyhow::Result<()> {
        let mut keys = RESETTABLE.to_vec();
        keys.push(crate::pages::sidebar_artists::VISITS_KEY);
        store.remove_settings(&keys)
    }
}

/// `Store` iş parçacığında sırayla çalışan iş.
pub type StoreJob = Box<dyn FnOnce(&flowy_store::Store) + Send>;

/// Uyarı kaydı (dosya günlüğü, `diag`). Kullanıcıya gösterilmez; sunucu metni yalnız burada
/// görünür. Kullanıcı klasörü ve gizli değerler günlüğe yazılmadan önce maskelenir.
pub fn warn(msg: impl std::fmt::Display) {
    diag::log("uyarı", msg);
}

/// Veri klasörleri.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataDirs {
    pub db: std::path::PathBuf,
    pub images: std::path::PathBuf,
    pub ytmusic: std::path::PathBuf,
    /// Dosya günlüğü, çökme ve donma raporları.
    pub logs: std::path::PathBuf,
}

/// `FLOWY_DATA_DIR` verilmişse her şey onun altında; yoksa veritabanı
/// `%APPDATA%/Flowy`, önbellekler `%LOCALAPPDATA%/Flowy` altında.
pub fn data_dirs(
    override_dir: Option<std::path::PathBuf>,
    roaming: std::path::PathBuf,
    local: std::path::PathBuf,
) -> DataDirs {
    match override_dir {
        Some(d) => DataDirs {
            db: d.join("flowy.db"),
            images: d.join("images"),
            ytmusic: d.join("ytmusic"),
            logs: d.join("logs"),
        },
        None => DataDirs {
            db: roaming.join("Flowy").join("flowy.db"),
            images: local.join("Flowy").join("images"),
            ytmusic: local.join("Flowy").join("ytmusic"),
            logs: local.join("Flowy").join("logs"),
        },
    }
}
