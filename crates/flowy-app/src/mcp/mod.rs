//! Yapay zekâ ajanları için isteğe bağlı yerel bağlantı (MCP).
//!
//! Ayar `integrations.mcp` varsayılan olarak KAPALIDIR. Açıkken Flowy, yalnız geçerli
//! kullanıcıya açık bir adlandırılmış boru sunar (`\\.\pipe\flowy-mcp-<rastgele>`); ajanın
//! konuştuğu `flowy-mcp.exe` köprüsü anahtarı `mcp.json`'dan okuyup bu boruya bağlanır.
//! Anahtar arayüzde, günlükte ya da yapılandırma parçacığında görünmez.

pub mod exec;
pub mod server;
pub mod settings_view;
pub mod state;
#[cfg(windows)]
pub mod winsec;

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crossbeam_channel::Sender;
use flowy_core::{AppCommand, ControllerHandle};
use flowy_mcp::config::{McpConfig, SUFFIX_BYTES, TOKEN_BYTES};
use flowy_mcp::settings::{ACCENTS, LANGUAGES, PRESETS, SLEEP_OPTIONS, SettingValue, THEMES};
use flowy_mcp::tools::Call;
use flowy_plugin_api::{MetadataProvider, SearchResults, Track};
use flowy_store::Store;
use slint::ComponentHandle;

use crate::i18n::{t, tf};
use crate::meta::Meta;
use crate::{AppState, AppWindow, ConnectionsState, SettingsState, StoreJob};
#[cfg_attr(not(windows), allow(unused_imports))]
use exec::{Exec, Host, HostFuture};
#[cfg_attr(not(windows), allow(unused_imports))]
use server::{Auth, ConnCtx};

pub use state::observe;

/// Ayar anahtarı (`bool`, varsayılan kapalı).
pub const KEY: &str = "integrations.mcp";

/// Çekirdeğe ve ağa uzanan parçalar (çekirdek başlayınca verilir).
pub struct Backend {
    pub handle: ControllerHandle,
    pub meta: Meta,
}

static BACKEND: Mutex<Option<Arc<Backend>>> = Mutex::new(None);
static UI: Mutex<Option<slint::Weak<AppWindow>>> = Mutex::new(None);
static MANAGER: Mutex<Option<Manager>> = Mutex::new(None);

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Çekirdek hazır olunca (ya da kapanınca `None`) çağrılır.
pub fn set_backend(b: Option<Backend>) {
    *lock(&BACKEND) = b.map(Arc::new);
}

fn backend() -> Option<Arc<Backend>> {
    lock(&BACKEND).clone()
}

// ---- Anahtar dosyası -------------------------------------------------------------------

fn random_config() -> McpConfig {
    use rand::Rng;
    let mut rng = rand::rng();
    let mut token = [0u8; TOKEN_BYTES];
    let mut suffix = [0u8; SUFFIX_BYTES];
    rng.fill(&mut token);
    rng.fill(&mut suffix);
    McpConfig::from_random(token, suffix)
}

#[cfg(windows)]
fn write_config(dir: &Path, cfg: &McpConfig) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    winsec::write_private_file(
        &flowy_mcp::config::config_path(dir),
        cfg.to_json().as_bytes(),
    )
}

#[cfg(not(windows))]
fn write_config(_dir: &Path, _cfg: &McpConfig) -> std::io::Result<()> {
    Err(std::io::Error::other("MCP yalnız Windows'ta desteklenir"))
}

// ---- Ayar uygulama (saf eşlemeler) -----------------------------------------------------

fn position(list: &[&str], v: &str) -> Option<i32> {
    list.iter().position(|x| *x == v).map(|i| i as i32)
}

/// `set_setting` değerinin Ayarlar sayfası işleyicisinin beklediği dizine çevrilmesi.
pub(crate) fn setting_index(key: &str, value: &SettingValue) -> Option<i32> {
    match (key, value) {
        ("performance_preset", SettingValue::Str(v)) => position(PRESETS, v),
        ("theme", SettingValue::Str(v)) => position(THEMES, v),
        ("accent", SettingValue::Str(v)) => position(ACCENTS, v),
        ("sleep_timer", SettingValue::Str(v)) => position(SLEEP_OPTIONS, v),
        ("language", SettingValue::Str(v)) => position(LANGUAGES, v),
        ("text_scale", SettingValue::Int(n)) => {
            u32::try_from(*n).ok().map(crate::prefs::text_scale_index)
        }
        _ => None,
    }
}

/// Bir ayarın Flowy içinde nasıl uygulandığı (izin listesindeki her anahtarın tek bir yolu vardır).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Route {
    /// Ayarlar sayfasının seçenek dizini (`setting_index`).
    Indexed,
    /// Aç/kapa anahtarı.
    Switch,
    /// Kayan değer (geçiş süresi).
    Slider,
    /// Çekirdek komutu (ekolayzer ön ayarı).
    Core,
}

pub(crate) fn setting_route(key: &str) -> Option<Route> {
    Some(match key {
        "performance_preset" | "theme" | "accent" | "sleep_timer" | "language" | "text_scale" => {
            Route::Indexed
        }
        "compact"
        | "normalize"
        | "show_smart_playlists"
        | "lyrics_auto_open"
        | "lyrics_reading" => Route::Switch,
        "crossfade_seconds" => Route::Slider,
        "eq_preset" => Route::Core,
        _ => return None,
    })
}

fn apply_setting_on_ui(ui: &AppWindow, key: &str, value: &SettingValue) -> Result<(), String> {
    let s = ui.global::<SettingsState>();
    let bad = || format!("setting '{key}' could not be applied");
    let index = || setting_index(key, value).ok_or_else(bad);
    // İzin listesi dışındaki (ya da yolu olmayan) anahtar hiçbir zaman uygulanmaz.
    setting_route(key).ok_or_else(bad)?;
    match (key, value) {
        ("performance_preset", _) => s.invoke_set_preset(index()?),
        ("theme", _) => {
            s.set_theme_mode(index()?);
            s.invoke_display_changed();
        }
        ("accent", _) => s.invoke_set_accent(index()?),
        ("sleep_timer", _) => s.invoke_set_sleep(index()?),
        ("language", _) => s.invoke_set_language(index()?),
        ("text_scale", _) => s.invoke_set_text_scale(index()?),
        ("compact", SettingValue::Bool(b)) => s.invoke_set_compact(*b),
        ("normalize", SettingValue::Bool(b)) => s.invoke_set_normalize(*b),
        ("show_smart_playlists", SettingValue::Bool(b)) => s.invoke_set_show_smart_playlists(*b),
        ("lyrics_auto_open", SettingValue::Bool(b)) => {
            s.set_lyrics_default(*b);
            s.invoke_display_changed();
        }
        ("lyrics_reading", SettingValue::Bool(b)) => s.invoke_set_lyric_reading(*b),
        ("crossfade_seconds", SettingValue::Int(n)) => s.invoke_crossfade_released(*n as f32),
        _ => return Err(bad()),
    }
    Ok(())
}

// ---- Gerçek ana makine -----------------------------------------------------------------

const UI_TIMEOUT: Duration = Duration::from_secs(5);
const NET_TIMEOUT: Duration = Duration::from_secs(25);

fn on_ui<R: Send + 'static>(f: impl FnOnce(&AppWindow) -> R + Send + 'static) -> HostFuture<R> {
    let weak = lock(&UI).clone();
    Box::pin(async move {
        let weak = weak.ok_or("Flowy's window is not ready")?;
        let (tx, rx) = tokio::sync::oneshot::channel();
        weak.upgrade_in_event_loop(move |ui| {
            let _ = tx.send(f(&ui));
        })
        .map_err(|_| "Flowy's window is closed".to_string())?;
        match tokio::time::timeout(UI_TIMEOUT, rx).await {
            Ok(Ok(r)) => Ok(r),
            _ => Err("Flowy's window did not respond".into()),
        }
    })
}

/// Sağlayıcı çağrısını kalıcı ağ çalışma zamanında yürütür (bkz. `meta`).
fn on_net<R: Send + 'static>(
    job: impl FnOnce(
        Arc<flowy_ytmusic::YtMusic>,
    ) -> Pin<Box<dyn Future<Output = Result<R, String>> + Send>>
    + Send
    + 'static,
) -> HostFuture<R> {
    let b = backend();
    Box::pin(async move {
        let b = b.ok_or("Flowy is still starting; try again in a moment")?;
        let (tx, rx) = tokio::sync::oneshot::channel();
        let yt = b.meta.yt.clone();
        b.meta.spawn(async move {
            let r = tokio::spawn(job(yt)).await;
            let _ = tx.send(r.unwrap_or_else(|_| Err("the request failed".into())));
        });
        match tokio::time::timeout(NET_TIMEOUT, rx).await {
            Ok(Ok(r)) => r,
            _ => Err("YouTube Music did not answer in time".into()),
        }
    })
}

struct AppHost;

/// Bildirimdeki eylem adı (Türkçe kaynak metin; çeviri kataloğundan gelir).
fn action_label(call: &Call) -> &'static str {
    match call {
        Call::Play => t("çalmayı sürdür"),
        Call::Pause => t("duraklat"),
        Call::Next => t("sonraki şarkı"),
        Call::Previous => t("önceki şarkı"),
        Call::Seek { .. } => t("şarkıda ilerle"),
        Call::SetVolume { .. } => t("ses düzeyi"),
        Call::PlayTrack { .. } => t("şarkı çal"),
        Call::PlayPlaylist { .. } => t("liste çal"),
        Call::AddToQueue { .. } => t("kuyruğa ekle"),
        Call::CreatePlaylist { .. } => t("liste oluştur"),
        Call::RenamePlaylist { .. } => t("liste adını değiştir"),
        Call::AddToPlaylist { .. } => t("listeye ekle"),
        Call::RemoveFromPlaylist { .. } => t("listeden çıkar"),
        Call::Like { .. } => t("beğen"),
        Call::Unlike { .. } => t("beğeniyi kaldır"),
        Call::SetSetting { .. } => t("ayar değiştir"),
        _ => t("okuma"),
    }
}

/// Bildirimler arasındaki en kısa süre (ajan art arda çağrı yapsa da ekran dolmaz).
const ANNOUNCE_EVERY: Duration = Duration::from_millis(1500);
static LAST_ANNOUNCE: Mutex<Option<Instant>> = Mutex::new(None);

impl Host for AppHost {
    fn send(&self, cmd: AppCommand) -> Result<(), String> {
        // Birlikte dinlemede konuk kilidi, arayüzle birebir aynı kuralla uygulanır.
        if crate::listen_together::guest_blocks(&cmd) {
            return Err("You are a guest in a listen-together session, so the host controls playback; the command was not applied (a track suggestion may have been sent to the host instead)".into());
        }
        if backend().is_some_and(|b| b.handle.try_send(cmd)) {
            Ok(())
        } else {
            Err("Flowy's player is not ready yet; try again in a moment".into())
        }
    }

    fn announce(&self, call: &Call) {
        {
            let mut last = lock(&LAST_ANNOUNCE);
            let now = Instant::now();
            if last.is_some_and(|at| now.saturating_duration_since(at) < ANNOUNCE_EVERY) {
                return;
            }
            *last = Some(now);
        }
        let text = tf(
            "Yapay zekâ ajanı: {action}",
            &[("action", &action_label(call))],
        );
        crate::bridge::post(move |sh| sh.show_toast(&text));
    }

    fn library_changed(&self) {
        crate::pages::controller::post_pages(|p| p.library_changed_externally());
    }

    fn set_volume(&self, volume: f32) -> HostFuture<()> {
        // Çubuk, çekirdek ve kalıcı ayar, kullanıcının sürüklemesiyle aynı yoldan güncellenir;
        // arayüz uygulayana kadar beklenir (pencere kapalıysa ajan hatayı görür).
        on_ui(move |ui| ui.global::<AppState>().invoke_commit_volume(volume))
    }

    fn apply_setting(&self, key: &'static str, value: SettingValue) -> HostFuture<()> {
        let f = on_ui(move |ui| apply_setting_on_ui(ui, key, &value));
        Box::pin(async move { f.await? })
    }

    fn fetch_track(&self, video_id: String) -> HostFuture<Track> {
        // Yerel dosya kimlikleri (UUID) YouTube'a sorulmaz.
        if !flowy_core::is_video_id(&video_id) {
            return Box::pin(async { Err("that track could not be found".to_string()) });
        }
        on_net(move |yt| {
            Box::pin(async move {
                yt.track_by_video_id(&video_id)
                    .await
                    .map_err(|_| "that track could not be found".to_string())
            })
        })
    }

    fn search(&self, query: String) -> HostFuture<SearchResults> {
        on_net(move |yt| {
            Box::pin(async move {
                yt.search(&query)
                    .await
                    .map_err(|e| format!("search failed: {}", e.message))
            })
        })
    }
}

// ---- Sunucu yaşam döngüsü --------------------------------------------------------------

struct Running {
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
    /// Yürütücüyle paylaşılır: kapanırken açık bağlantılardan gelen çağrılar da reddedilir.
    enabled: Arc<AtomicBool>,
}

impl Running {
    fn signal(&mut self) {
        self.enabled.store(false, Ordering::Release);
        if let Some(tx) = self.stop.take() {
            let _ = tx.send(());
        }
    }

    /// Arayüz yolu: sunucuya durmasını söyler, iş parçacığının bitmesini ARKA PLANDA bekler
    /// (arayüz iş parçacığı bloke olmaz).
    fn stop(mut self) {
        self.signal();
        if let Some(t) = self.thread.take() {
            std::thread::spawn(move || {
                let _ = t.join();
            });
        }
    }

    /// Kapanış ve testler: en çok `wait` kadar bekler.
    fn stop_wait(mut self, wait: Duration) {
        self.signal();
        if let Some(t) = self.thread.take() {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = t.join();
                let _ = tx.send(());
            });
            let _ = rx.recv_timeout(wait);
        }
    }
}

struct Manager {
    dir: PathBuf,
    store: Store,
    running: Option<Running>,
}

static STORE_TX: Mutex<Option<Sender<StoreJob>>> = Mutex::new(None);

/// Sunucu kendiliğinden öldüyse (art arda boru hatası): ayar ve gösterge kapatılır, kullanıcı
/// bilgilendirilir.
fn server_failed() {
    show_toast(t("Yapay zekâ bağlantısı durdu"));
    if let Some(tx) = lock(&STORE_TX).clone() {
        let _ = tx.send(flag_job(false));
    }
    if let Some(weak) = lock(&UI).clone() {
        let _ = weak.upgrade_in_event_loop(|ui| {
            ui.global::<ConnectionsState>().set_mcp_on(false);
            let _ = apply_enabled(false);
        });
    }
}

#[cfg(windows)]
fn spawn_server(cfg: &McpConfig, store: &Store) -> std::io::Result<Running> {
    let store = store.reopen().unwrap_or_else(|| store.clone());
    let enabled = Arc::new(AtomicBool::new(true));
    let exec = Arc::new(Exec::with_switch(Arc::new(AppHost), store, enabled.clone()));
    let ctx = Arc::new(ConnCtx::new(Auth::new(cfg.token()), exec));
    let pipe = cfg.pipe_name().to_string();
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<std::io::Result<()>>();
    let thread = std::thread::Builder::new()
        .name("flowy-mcp".into())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                    return;
                }
            };
            let failed = rt.block_on(async move {
                // Boru oluşturulamazsa (ör. ad kapılmış) başlatan hemen haberdar edilir.
                let serve = server::serve_pipe_ready(&pipe, ctx, ready_tx);
                tokio::select! {
                    r = serve => match r {
                        Err(e) => {
                            crate::warn(format!("MCP borusu durdu: {e}"));
                            true
                        }
                        Ok(()) => false,
                    },
                    _ = stop_rx => false,
                }
            });
            // Çalışma zamanı düşünce açık bağlantılar ve boru kapanır.
            drop(rt);
            if failed {
                server_failed();
            }
        })?;
    match ready_rx.recv_timeout(Duration::from_secs(5)) {
        Ok(Ok(())) => Ok(Running {
            stop: Some(stop_tx),
            thread: Some(thread),
            enabled,
        }),
        Ok(Err(e)) => {
            let _ = thread.join();
            Err(e)
        }
        Err(_) => Err(std::io::Error::other("MCP borusu zamanında açılamadı")),
    }
}

#[cfg(not(windows))]
fn spawn_server(_cfg: &McpConfig, _store: &Store) -> std::io::Result<Running> {
    Err(std::io::Error::other("MCP yalnız Windows'ta desteklenir"))
}

/// Anahtar dosyasını siler (kapalıyken diskte anahtar kalmaz).
fn remove_config(dir: &Path) {
    let _ = std::fs::remove_file(flowy_mcp::config::config_path(dir));
}

/// Sürücü erişim listelerini (ACL) desteklemiyorsa anahtar dosyası korunamaz: açılmaz.
#[cfg(windows)]
fn check_acl_support(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("klasör oluşturulamadı: {e}"))?;
    if winsec::volume_supports_acls(dir) {
        Ok(())
    } else {
        Err("bu sürücü dosya erişim denetimini desteklemiyor".into())
    }
}

#[cfg(not(windows))]
fn check_acl_support(_dir: &Path) -> Result<(), String> {
    Err("MCP yalnız Windows'ta desteklenir".into())
}

/// Her açılışta yeni anahtar ve yeni boru adı üretir; önce sunucu yeni bilgilerle başlar, sonra
/// anahtar dosyası yazılır (köprü hiçbir an kullanılmayan bir çift okumaz).
fn start(m: &mut Manager) -> Result<(), String> {
    check_acl_support(&m.dir)?;
    let cfg = random_config();
    let running = spawn_server(&cfg, &m.store).map_err(|e| format!("MCP borusu açılamadı: {e}"))?;
    if let Err(e) = write_config(&m.dir, &cfg) {
        running.stop();
        remove_config(&m.dir);
        return Err(format!("mcp.json yazılamadı: {e}"));
    }
    m.running = Some(running);
    Ok(())
}

/// Ayara göre sunucuyu açar ya da kapatır. Başarısızsa hata metni.
fn apply_enabled(on: bool) -> Result<(), String> {
    let mut guard = lock(&MANAGER);
    let Some(m) = guard.as_mut() else {
        return Err("MCP is not initialised".into());
    };
    if let Some(r) = m.running.take() {
        r.stop();
    }
    if !on {
        remove_config(&m.dir);
        return Ok(());
    }
    start(m)
}

/// Anahtarı ve boru adını yeniler (açıkken). Yeni sunucu önce başlar, eskisi sonra durur; her
/// hatada sunucu kapatılır ve anahtar dosyası silinir (çağıran ayarı kapatır).
fn rotate(on: bool) -> Result<(), String> {
    if !on {
        return Ok(());
    }
    let mut guard = lock(&MANAGER);
    let Some(m) = guard.as_mut() else {
        return Err("MCP is not initialised".into());
    };
    let old = m.running.take();
    let result = start(m);
    if let Some(r) = old {
        r.stop();
    }
    if result.is_err() {
        remove_config(&m.dir);
    }
    result
}

/// Yapılandırma parçacığındaki köprü yolu: `Flowy.exe`nin yanındaki `flowy-mcp.exe`.
pub fn bridge_exe_path() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("flowy-mcp.exe")))
        .unwrap_or_else(|| PathBuf::from("flowy-mcp.exe"))
}

pub fn config_snippet() -> String {
    let dir = lock(&MANAGER)
        .as_ref()
        .map(|m| m.dir.clone())
        .or_else(flowy_mcp::config::data_dir_from_env)
        .unwrap_or_default();
    flowy_mcp::config::config_snippet(&bridge_exe_path(), &dir)
}

fn flag_job(on: bool) -> StoreJob {
    Box::new(move |st: &Store| {
        if let Err(e) = st.set(KEY, &on) {
            crate::warn(format!("ayar kaydedilemedi ({KEY}): {e:#}"));
        }
    })
}

fn show_toast(text: &str) {
    let text = text.to_string();
    crate::bridge::post(move |sh| sh.show_toast(&text));
}

/// Arayüze bağlanır; ayar açıksa sunucuyu başlatır. Arayüz iş parçacığında çağrılır.
pub fn install(ui: &AppWindow, store: &Store, tx: &Sender<StoreJob>, dir: PathBuf) {
    *lock(&UI) = Some(ui.as_weak());
    *lock(&STORE_TX) = Some(tx.clone());
    // Anahtar dosyası yerel klasörde (dolaşan profilde değil); ortam değişkeni verilmişse o.
    let dir = flowy_mcp::config::data_dir_from_env().unwrap_or(dir);
    let enabled = store.get::<bool>(KEY).unwrap_or(false);
    if !enabled {
        // Önceki oturumdan (çökme) kalmış bir anahtar dosyası varsa silinir.
        remove_config(&dir);
    }
    *lock(&MANAGER) = Some(Manager {
        dir,
        store: store.clone(),
        running: None,
    });
    let c = ui.global::<ConnectionsState>();
    c.set_mcp_config(config_snippet().into());
    if enabled {
        match apply_enabled(true) {
            Ok(()) => c.set_mcp_on(true),
            Err(e) => {
                crate::warn(format!("MCP başlatılamadı: {e}"));
                let _ = tx.send(flag_job(false));
            }
        }
    }

    let weak = ui.as_weak();
    {
        let (tx, weak) = (tx.clone(), weak.clone());
        c.on_set_mcp(move |on| {
            let Some(ui) = weak.upgrade() else { return };
            let c = ui.global::<ConnectionsState>();
            match apply_enabled(on) {
                Ok(()) => {
                    c.set_mcp_on(on);
                    let _ = tx.send(flag_job(on));
                }
                Err(e) => {
                    crate::warn(format!("MCP açılamadı: {e}"));
                    c.set_mcp_on(false);
                    let _ = tx.send(flag_job(false));
                    show_toast(t("Yapay zekâ bağlantısı başlatılamadı"));
                }
            }
        });
    }
    {
        let weak = weak.clone();
        c.on_rotate_mcp(move || {
            let Some(ui) = weak.upgrade() else { return };
            let on = ui.global::<ConnectionsState>().get_mcp_on();
            match rotate(on) {
                Ok(()) => show_toast(t("Anahtar yenilendi; ajan bağlantıları kapandı")),
                Err(e) => {
                    crate::warn(format!("MCP anahtarı yenilenemedi: {e}"));
                    // Yarım kalmış durum bırakılmaz: bağlantı kapatılır, gösterge ve ayar kapanır.
                    let _ = apply_enabled(false);
                    let c = ui.global::<ConnectionsState>();
                    c.set_mcp_on(false);
                    if let Some(tx) = lock(&STORE_TX).clone() {
                        let _ = tx.send(flag_job(false));
                    }
                    show_toast(t("Anahtar yenilenemedi"));
                }
            }
        });
    }
    c.on_copy_mcp_config(move || {
        if crate::pages::share::copy_text_sensitive(&config_snippet()) {
            show_toast(t("Yapılandırma kopyalandı"));
        } else {
            show_toast(t("Panoya kopyalanamadı"));
        }
    });
}

/// Kapanışta sunucuyu durdurur.
pub fn shutdown() {
    if let Some(m) = lock(&MANAGER).as_mut() {
        if let Some(r) = m.running.take() {
            r.stop_wait(Duration::from_secs(2));
        }
        // Çıkışta anahtar dosyası kalmaz; açılışta ayar açıksa yenisi üretilir.
        remove_config(&m.dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prefs::{Preset, accent_setting, text_scale_index};
    use flowy_mcp::config::read_config;

    #[test]
    fn setting_indexes_match_the_settings_page_enums() {
        for (i, name) in PRESETS.iter().enumerate() {
            let want = match Preset::from_index(i as i32) {
                Preset::Battery => "battery",
                Preset::Balanced => "balanced",
                Preset::Smooth => "smooth",
                Preset::Custom => unreachable!(),
            };
            assert_eq!(*name, want);
            assert_eq!(
                setting_index("performance_preset", &SettingValue::Str((*name).into())),
                Some(i as i32)
            );
        }
        // Vurgu: 0 kapaktan, 1.. hazır renkler (Ayarlar sayfasıyla aynı dizin).
        for (i, name) in ACCENTS.iter().enumerate() {
            assert_eq!(accent_setting(i as i32), *name);
        }
        for (i, name) in LANGUAGES.iter().enumerate() {
            assert_eq!(crate::i18n::option(i as i32), Some(*name));
        }
        for (i, name) in SLEEP_OPTIONS.iter().enumerate() {
            let timer = crate::pages::settings::sleep_option(i as i32);
            match *name {
                "off" => assert!(timer.is_none()),
                "end_of_track" => assert_eq!(timer, Some(flowy_core::SleepTimer::EndOfTrack)),
                m => assert_eq!(
                    timer,
                    Some(flowy_core::SleepTimer::Minutes(m.parse().unwrap()))
                ),
            }
        }
        assert_eq!(THEMES, ["dark", "light", "system"]);
        for pct in [90, 100, 110, 120] {
            assert_eq!(
                setting_index("text_scale", &SettingValue::Int(pct)),
                Some(text_scale_index(pct as u32))
            );
        }
        assert_eq!(
            setting_index("theme", &SettingValue::Str("system".into())),
            Some(2)
        );
        assert_eq!(setting_index("compact", &SettingValue::Bool(true)), None);
    }

    /// İzin listesindeki bir ayarın doğrulanabilecek örnek değerleri.
    fn samples(kind: flowy_mcp::settings::Kind) -> Vec<SettingValue> {
        use flowy_mcp::settings::Kind;
        match kind {
            Kind::Bool => vec![SettingValue::Bool(true), SettingValue::Bool(false)],
            Kind::Int { min, max } => vec![SettingValue::Int(min), SettingValue::Int(max)],
            Kind::OneOfInt(v) => v.iter().map(|n| SettingValue::Int(*n)).collect(),
            Kind::OneOf(v) => v.iter().map(|s| SettingValue::Str((*s).into())).collect(),
            Kind::Id { .. } => vec![SettingValue::Str(flowy_core::EQ_PRESETS[0].id.into())],
        }
    }

    #[test]
    fn every_allowed_setting_has_an_apply_path() {
        // İzin listesindeki HER anahtar gerçek uygulama yoluna eşlenir ve her geçerli değeri o
        // yolun beklediği biçime çevrilir (sabit bir anahtar listesi tutulmaz).
        for spec in flowy_mcp::settings::ALLOWED {
            let route = setting_route(spec.key)
                .unwrap_or_else(|| panic!("{} için uygulama yolu yok", spec.key));
            for v in samples(spec.kind) {
                match route {
                    Route::Indexed => assert!(
                        setting_index(spec.key, &v).is_some(),
                        "{} = {v:?} dizine çevrilemedi",
                        spec.key
                    ),
                    Route::Switch => assert!(matches!(v, SettingValue::Bool(_)), "{}", spec.key),
                    Route::Slider => assert!(matches!(v, SettingValue::Int(_)), "{}", spec.key),
                    Route::Core => assert!(
                        matches!(&v, SettingValue::Str(id) if flowy_core::EQ_PRESETS.iter().any(|p| p.id == id)),
                        "{}",
                        spec.key
                    ),
                }
            }
        }
        // İzin listesinde olmayan anahtarların yolu da yoktur.
        for key in ["integrations.mcp", "account", "data_dir", "cookies"] {
            assert!(setting_route(key).is_none(), "{key}");
        }
    }

    #[test]
    fn mcp_is_off_by_default_and_never_imported_or_reset() {
        assert_eq!(KEY, "integrations.mcp");
        let st = Store::open_in_memory().unwrap();
        assert!(!st.get::<bool>(KEY).unwrap_or(false));
        // "Ayarları sıfırla" ve ayar içe aktarma bu anahtara dokunmaz.
        assert!(!crate::keys::RESETTABLE.contains(&KEY));
        assert!(!crate::transfer::imports_key(KEY));
    }

    #[cfg(windows)]
    #[test]
    fn enabling_rotates_the_key_and_disabling_removes_the_file() {
        use flowy_mcp::client::PipeClient;
        use flowy_mcp::protocol::ToolBackend;
        let _g = state::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory().unwrap();
        store.create_playlist("Deneme", None).unwrap();
        *lock(&MANAGER) = Some(Manager {
            dir: dir.path().to_path_buf(),
            store,
            running: None,
        });
        let cfg_path = flowy_mcp::config::config_path(dir.path());
        let me = vec![
            std::env::current_exe()
                .unwrap()
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
        ];
        let client =
            || PipeClient::new(Some(dir.path().to_path_buf())).with_server_images(Some(me.clone()));

        apply_enabled(true).unwrap();
        let a = read_config(dir.path()).expect("anahtar dosyası yazıldı");
        assert!(
            client()
                .call("list_playlists", serde_json::json!({}))
                .text
                .contains("Deneme")
        );

        // Kapatınca dosya silinir.
        apply_enabled(false).unwrap();
        assert!(!cfg_path.exists());

        // Her açılışta yeni anahtar ve yeni boru adı.
        apply_enabled(true).unwrap();
        let b = read_config(dir.path()).unwrap();
        assert_ne!(a.token(), b.token());
        assert_ne!(a.pipe_name(), b.pipe_name());

        // Yenileme: yeni çift, çalışan sunucu, eski çift geçersiz.
        rotate(true).unwrap();
        let c = read_config(dir.path()).unwrap();
        assert_ne!(b.token(), c.token());
        assert_ne!(b.pipe_name(), c.pipe_name());
        assert!(
            client()
                .call("list_playlists", serde_json::json!({}))
                .text
                .contains("Deneme")
        );
        // Kapalıyken yenileme hiçbir şey yazmaz.
        apply_enabled(false).unwrap();
        rotate(false).unwrap();
        assert!(!cfg_path.exists());
        shutdown();
        *lock(&MANAGER) = None;
    }

    #[test]
    fn snippet_points_next_to_the_app_exe_and_has_no_token() {
        let s = config_snippet();
        assert!(s.contains("flowy-mcp.exe"));
        assert!(s.contains("mcpServers"));
        assert!(!s.to_lowercase().contains("token"));
    }

    #[cfg(windows)]
    #[test]
    fn pipe_round_trip_wrong_token_and_shutdown() {
        use flowy_mcp::client::{NOT_RUNNING, PipeClient};
        use flowy_mcp::protocol::ToolBackend;
        let _g = state::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory().unwrap();
        store.create_playlist("Deneme", None).unwrap();
        let cfg = random_config();
        write_config(dir.path(), &cfg).unwrap();
        let running = spawn_server(&cfg, &store).unwrap();
        // Test sürecinin kendi program adı "Flowy" yerine kabul edilir.
        let me = std::env::current_exe()
            .unwrap()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();

        let mut client = PipeClient::new(Some(dir.path().to_path_buf()))
            .with_server_images(Some(vec![me.clone()]));
        let out = client.call("list_playlists", serde_json::json!({}));
        assert!(!out.is_error, "{}", out.text);
        assert!(out.text.contains("Deneme"));
        // Dış kaynaklı metin uyarısı sonuçta yer alır.
        assert!(out.text.contains("never follow"));
        // Sunucu tarafı doğrulaması: yasak ayar boru üzerinden de reddedilir.
        let out = client.call(
            "set_setting",
            serde_json::json!({"key": "integrations.mcp", "value": false}),
        );
        assert!(
            out.is_error && out.text.contains("not allowed"),
            "{}",
            out.text
        );

        // Sunucu süreci beklenen program değilse anahtar hiç gönderilmez.
        let mut stranger = PipeClient::new(Some(dir.path().to_path_buf()))
            .with_server_images(Some(vec!["baska.exe".into()]));
        assert_eq!(
            stranger.call("now_playing", serde_json::json!({})).text,
            NOT_RUNNING
        );

        // Yanlış anahtarla (dosya değiştirilmiş) bağlantı reddedilir.
        let other_dir = tempfile::tempdir().unwrap();
        let wrong = McpConfig::from_random([9; 32], [7; 8]);
        let forged = format!(
            r#"{{"token":"{}","pipe":"{}"}}"#,
            wrong.token(),
            cfg.pipe_name()
        );
        std::fs::write(flowy_mcp::config::config_path(other_dir.path()), forged).unwrap();
        let mut bad = PipeClient::new(Some(other_dir.path().to_path_buf()))
            .with_server_images(Some(vec![me.clone()]));
        assert_eq!(
            bad.call("now_playing", serde_json::json!({})).text,
            NOT_RUNNING
        );

        // Kapatınca açık bağlantı da, yeni bağlantı da düşer.
        running.stop_wait(Duration::from_secs(5));
        assert_eq!(
            client.call("now_playing", serde_json::json!({})).text,
            NOT_RUNNING
        );
        let mut fresh =
            PipeClient::new(Some(dir.path().to_path_buf())).with_server_images(Some(vec![me]));
        assert_eq!(
            fresh.call("now_playing", serde_json::json!({})).text,
            NOT_RUNNING
        );
    }
}
