//! Flowy masaüstü uygulaması: Slint arayüz iskeleti, tema ve çekirdek köprüsü.

slint::include_modules!();

pub mod backend;
pub mod bridge;
pub mod images;
pub mod meta;
pub mod pages;
pub mod update;
pub mod window;

/// Ayar anahtarları (`Store::get`/`set`).
pub mod keys {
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
    /// `bool` (varsayılan kapalı): uygulama odakta değilken de çalışan genel kısayollar.
    pub const GLOBAL_HOTKEYS: &str = "ui.global_hotkeys";
    /// `bool`: "tepsiye küçültüldü" bildirimi bir kez gösterildi.
    pub const TRAY_NOTICE_SHOWN: &str = "ui.tray_notice_shown";
    /// `window::WindowState` (JSON): son pencere konumu, boyutu ve büyütülmüş durumu.
    pub const WINDOW_STATE: &str = "ui.window_state";
}

/// `Store` iş parçacığında sırayla çalışan iş.
pub type StoreJob = Box<dyn FnOnce(&flowy_store::Store) + Send>;

/// Uyarı kaydı (stderr). Kullanıcıya gösterilmez; sunucu metni yalnız burada görünür.
pub fn warn(msg: impl std::fmt::Display) {
    eprintln!("[uyarı] flowy: {msg}");
}

/// Veri klasörleri.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataDirs {
    pub db: std::path::PathBuf,
    pub images: std::path::PathBuf,
    pub ytmusic: std::path::PathBuf,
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
        },
        None => DataDirs {
            db: roaming.join("Flowy").join("flowy.db"),
            images: local.join("Flowy").join("images"),
            ytmusic: local.join("Flowy").join("ytmusic"),
        },
    }
}
