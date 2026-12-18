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
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crossbeam_channel::Sender;
use flowy_core::{AppCommand, ControllerHandle};
use flowy_mcp::config::{McpConfig, SUFFIX_BYTES, TOKEN_BYTES, read_config};
use flowy_mcp::settings::{ACCENTS, LANGUAGES, PRESETS, SLEEP_OPTIONS, SettingValue, THEMES};
use flowy_mcp::tools::Call;
use flowy_plugin_api::{MetadataProvider, SearchResults, Track};
use flowy_store::Store;
use slint::ComponentHandle;

use crate::i18n::{t, tf};
use crate::meta::Meta;
use crate::{AppState, AppWindow, ConnectionsState, SettingsState, StoreJob};
use exec::{Exec, Host, HostFuture};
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

/// Geçerli `mcp.json`'u okur; yoksa ya da bozuksa yenisini üretip yazar.
fn load_or_create(dir: &Path) -> std::io::Result<McpConfig> {
    if let Some(c) = read_config(dir) {
        return Ok(c);
    }
    let cfg = random_config();
    write_config(dir, &cfg)?;
    Ok(cfg)
}

/// Yeni anahtar ve yeni boru adı (eskisi geçersiz olur).
fn rotate_config(dir: &Path) -> std::io::Result<McpConfig> {
    let cfg = random_config();
    write_config(dir, &cfg)?;
    Ok(cfg)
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

fn apply_setting_on_ui(ui: &AppWindow, key: &str, value: &SettingValue) -> Result<(), String> {
    let s = ui.global::<SettingsState>();
    let bad = || format!("setting '{key}' could not be applied");
    match (key, value) {
        ("performance_preset", _) => {
            s.invoke_set_preset(setting_index(key, value).ok_or_else(bad)?)
        }
        ("theme", _) => {
            s.set_theme_mode(setting_index(key, value).ok_or_else(bad)?);
            s.invoke_display_changed();
        }
        ("accent", _) => s.invoke_set_accent(setting_index(key, value).ok_or_else(bad)?),
        ("sleep_timer", _) => s.invoke_set_sleep(setting_index(key, value).ok_or_else(bad)?),
        ("language", _) => s.invoke_set_language(setting_index(key, value).ok_or_else(bad)?),
        ("text_scale", _) => s.invoke_set_text_scale(setting_index(key, value).ok_or_else(bad)?),
        ("compact", SettingValue::Bool(b)) => s.invoke_set_compact(*b),
        ("normalize", SettingValue::Bool(b)) => s.invoke_set_normalize(*b),
        ("show_smart_playlists", SettingValue::Bool(b)) => s.invoke_set_show_smart_playlists(*b),
        ("lyrics_auto_open", SettingValue::Bool(b)) => {
            s.set_lyrics_default(*b);
            s.invoke_display_changed();
        }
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

impl Host for AppHost {
    fn send(&self, cmd: AppCommand) -> bool {
        backend().is_some_and(|b| b.handle.try_send(cmd))
    }

    fn announce(&self, call: &Call) {
        let text = tf(
            "Yapay zekâ ajanı: {action}",
            &[("action", &action_label(call))],
        );
        crate::bridge::post(move |sh| sh.show_toast(&text));
    }

    fn library_changed(&self) {
        crate::pages::controller::post_pages(|p| p.library_changed_externally());
    }

    fn set_volume(&self, volume: f32) {
        // Çubuk, çekirdek ve kalıcı ayar, kullanıcının sürüklemesiyle aynı yoldan güncellenir.
        if let Some(weak) = lock(&UI).clone() {
            let _ = weak.upgrade_in_event_loop(move |ui| {
                ui.global::<AppState>().invoke_commit_volume(volume)
            });
        }
    }

    fn apply_setting(&self, key: &'static str, value: SettingValue) -> HostFuture<()> {
        let f = on_ui(move |ui| apply_setting_on_ui(ui, key, &value));
        Box::pin(async move { f.await? })
    }

    fn fetch_track(&self, video_id: String) -> HostFuture<Track> {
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
}

impl Running {
    fn stop(mut self) {
        if let Some(tx) = self.stop.take() {
            let _ = tx.send(());
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct Manager {
    dir: PathBuf,
    store: Store,
    running: Option<Running>,
}

#[cfg(windows)]
fn spawn_server(cfg: &McpConfig, store: &Store) -> std::io::Result<Running> {
    let store = store.reopen().unwrap_or_else(|| store.clone());
    let exec = Arc::new(Exec::new(Arc::new(AppHost), store));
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
            rt.block_on(async move {
                // Boru oluşturulamazsa (ör. ad kapılmış) başlatan hemen haberdar edilir.
                let serve = server::serve_pipe_ready(&pipe, ctx, ready_tx);
                tokio::select! {
                    r = serve => {
                        if let Err(e) = r {
                            crate::warn(format!("MCP borusu durdu: {e}"));
                        }
                    }
                    _ = stop_rx => {}
                }
            });
            // Çalışma zamanı düşünce açık bağlantılar ve boru kapanır.
        })?;
    match ready_rx.recv_timeout(Duration::from_secs(5)) {
        Ok(Ok(())) => Ok(Running {
            stop: Some(stop_tx),
            thread: Some(thread),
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
        return Ok(());
    }
    let cfg = load_or_create(&m.dir).map_err(|e| format!("mcp.json yazılamadı: {e}"))?;
    m.running =
        Some(spawn_server(&cfg, &m.store).map_err(|e| format!("MCP borusu açılamadı: {e}"))?);
    Ok(())
}

/// Anahtarı ve boru adını yeniler; sunucu açıksa yeni bilgilerle yeniden başlar (açık bağlantılar
/// kapanır).
fn rotate(on: bool) -> Result<(), String> {
    {
        let mut guard = lock(&MANAGER);
        let Some(m) = guard.as_mut() else {
            return Err("MCP is not initialised".into());
        };
        if let Some(r) = m.running.take() {
            r.stop();
        }
        rotate_config(&m.dir).map_err(|e| format!("mcp.json yazılamadı: {e}"))?;
    }
    apply_enabled(on)
}

/// Yapılandırma parçacığındaki köprü yolu: `Flowy.exe`nin yanındaki `flowy-mcp.exe`.
pub fn bridge_exe_path() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("flowy-mcp.exe")))
        .unwrap_or_else(|| PathBuf::from("flowy-mcp.exe"))
}

pub fn config_snippet() -> String {
    flowy_mcp::config::config_snippet(&bridge_exe_path())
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
    let enabled = store.get::<bool>(KEY).unwrap_or(false);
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
                    show_toast(t("Anahtar yenilenemedi"));
                }
            }
        });
    }
    c.on_copy_mcp_config(move || {
        if crate::pages::share::copy_text(&config_snippet()) {
            show_toast(t("Yapılandırma kopyalandı"));
        } else {
            show_toast(t("Panoya kopyalanamadı"));
        }
    });
}

/// Kapanışta sunucuyu durdurur.
pub fn shutdown() {
    if let Some(m) = lock(&MANAGER).as_mut()
        && let Some(r) = m.running.take()
    {
        r.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prefs::{Preset, accent_setting, text_scale_index};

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

    #[test]
    fn every_allowed_setting_has_an_apply_path() {
        // `set_setting` izin listesindeki her anahtar ya dizine çevrilir, ya doğrudan işlenir.
        let direct = [
            "compact",
            "normalize",
            "show_smart_playlists",
            "lyrics_auto_open",
            "crossfade_seconds",
            "eq_preset",
        ];
        for s in flowy_mcp::settings::ALLOWED {
            let indexed = [
                "performance_preset",
                "theme",
                "accent",
                "sleep_timer",
                "language",
                "text_scale",
            ];
            assert!(
                indexed.contains(&s.key) || direct.contains(&s.key),
                "{}",
                s.key
            );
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

    #[test]
    fn config_is_created_once_and_rotated() {
        #[cfg(windows)]
        {
            let dir = tempfile::tempdir().unwrap();
            let a = load_or_create(dir.path()).unwrap();
            let b = load_or_create(dir.path()).unwrap();
            assert_eq!(a, b);
            let c = rotate_config(dir.path()).unwrap();
            assert_ne!(a.token(), c.token());
            assert_ne!(a.pipe_name(), c.pipe_name());
            assert_eq!(read_config(dir.path()), Some(c));
        }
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
        let cfg = load_or_create(dir.path()).unwrap();
        let running = spawn_server(&cfg, &store).unwrap();

        let mut client = PipeClient::new(Some(dir.path().to_path_buf()));
        let out = client.call("list_playlists", serde_json::json!({}));
        assert!(!out.is_error, "{}", out.text);
        assert!(out.text.contains("Deneme"));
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

        // Yanlış anahtarla (dosya değiştirilmiş) bağlantı reddedilir.
        let other_dir = tempfile::tempdir().unwrap();
        let wrong = McpConfig::from_random([9; 32], [7; 8]);
        let forged = format!(
            r#"{{"token":"{}","pipe":"{}"}}"#,
            wrong.token(),
            cfg.pipe_name()
        );
        std::fs::write(flowy_mcp::config::config_path(other_dir.path()), forged).unwrap();
        let mut bad = PipeClient::new(Some(other_dir.path().to_path_buf()));
        assert_eq!(
            bad.call("now_playing", serde_json::json!({})).text,
            NOT_RUNNING
        );

        // Kapatınca açık bağlantı da, yeni bağlantı da düşer.
        running.stop();
        assert_eq!(
            client.call("now_playing", serde_json::json!({})).text,
            NOT_RUNNING
        );
        let mut fresh = PipeClient::new(Some(dir.path().to_path_buf()));
        assert_eq!(
            fresh.call("now_playing", serde_json::json!({})).text,
            NOT_RUNNING
        );
    }
}
