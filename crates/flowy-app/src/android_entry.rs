//! Android giriş noktası (iskelet): masaüstü `main.rs` yerine `flowy-android` bunu çağırır.
//!
//! Bu aşamada yalnız mevcut Slint arayüzü ve yerel depo açılır; çekirdek (ses, YouTube Music),
//! medya oturumu ve yerel dosya seçici sonraki görevlerdedir. Ekranda görünen şarkı ve bildirim
//! ÖRNEK DURUMDUR ve öyle adlandırılmıştır.

use std::path::PathBuf;

use slint::ComponentHandle;

use crate::bridge::{Shell, with_shell};
use crate::{AppState, AppWindow, DataDirs, data_dirs, warn};
use flowy_store::Store;

/// Uygulamanın veri (`filesDir`) ve önbellek (`cacheDir`) klasörleri.
pub struct AndroidPaths {
    pub files_dir: PathBuf,
    pub cache_dir: PathBuf,
}

/// Android'de masaüstüne özgü özellikler (tepsi, SMTC, güncelleyici, MCP, Discord, yt-dlp yedeği,
/// dosya pencereleri, yerel klasör taraması) derlenmez ya da sessizce devre dışıdır.
pub fn run(paths: AndroidPaths) {
    let dirs: DataDirs = data_dirs(
        Some(paths.files_dir.clone()),
        paths.files_dir.clone(),
        paths.cache_dir.clone(),
    );
    for d in [&dirs.images, &dirs.ytmusic, &dirs.logs] {
        let _ = std::fs::create_dir_all(d);
    }
    // Depo: paketlenmiş SQLite'ın Android'de açıldığını doğrular.
    let store = match Store::open(&dirs.db) {
        Ok(s) => {
            log::info!("depo açıldı: flowy.db");
            Some(s)
        }
        Err(e) => {
            warn(format!("veritabanı açılamadı: {e:#}"));
            None
        }
    };
    log::info!(
        "iskelet: çekirdek, ses, MCP, güncelleyici, tepsi ve Discord Android'de devre dışı"
    );
    let ui = match AppWindow::new() {
        Ok(ui) => ui,
        Err(e) => {
            log::error!("pencere oluşturulamadı: {e}");
            return;
        }
    };
    Shell::install(&ui);
    {
        // ÖRNEK DURUM: gerçek bir şarkı değil.
        let state = ui.global::<AppState>();
        let mut now = state.get_now();
        now.has_track = true;
        now.title = "Örnek şarkı (Android iskeleti)".into();
        now.artist = "Örnek durum — çekirdek bağlı değil".into();
        state.set_now(now);
    }
    with_shell(|sh| sh.show_toast("Android iskeleti: örnek durum, çekirdek henüz bağlı değil"));
    drop(store);
    if let Err(e) = ui.run() {
        log::error!("olay döngüsü hatası: {e}");
    }
}
