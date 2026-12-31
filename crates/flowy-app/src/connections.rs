//! Ayarlar → Bağlantılar: Discord etkinliği, ListenBrainz ve Last.fm.
//!
//! Arayüz yalnız ayar anahtarlarını yazar ve [`Integrations`] eylemlerini çağırır; gizli
//! değerler (belirteç, gizli anahtar) hizmetin anahtar deposu yoluyla saklanır, buradan
//! geri okunmaz ve ekranda gösterilmez. Ağ çağrıları arayüz iş parçacığında yapılmaz.

use crate::i18n::{t, tn};
use std::cell::RefCell;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crossbeam_channel::Sender;
use flowy_integrations::{
    DEFAULT_DISCORD_APP_ID, DiscordLink, Integrations, LinkState, ProviderStatus, keys,
    resolve_discord_app_id, valid_app_id,
};
use flowy_store::Store;
use slint::{ComponentHandle, Weak};

use crate::{AppState, AppWindow, ConnectionsState, Page, SettingsState, StoreJob};

/// Bağlantılar kategorisinin dizini (`prefs::CATEGORIES`).
const CATEGORY: i32 = 10;
const POLL: Duration = Duration::from_secs(1);

static INTEGRATIONS: Mutex<Option<Arc<Integrations>>> = Mutex::new(None);
/// Last.fm 1. adımın istek belirteci (gizli değil, tek kullanımlık); yalnız bellekte.
static LF_REQUEST: Mutex<Option<String>> = Mutex::new(None);

thread_local! {
    static TIMER: RefCell<Option<slint::Timer>> = const { RefCell::new(None) };
}

/// Çalışan hizmeti arayüze tanıtır (`None`: kapanış ya da çekirdek yok).
pub fn set_integrations(i: Option<Arc<Integrations>>) {
    *INTEGRATIONS.lock().unwrap_or_else(|e| e.into_inner()) = i;
}

pub(crate) fn integrations() -> Option<Arc<Integrations>> {
    INTEGRATIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

// ---- Saf yardımcılar (testli) ----------------------------------------------------------

/// Durum noktası: 0 kapalı, 1 bekliyor, 2 bağlı, 3 sorun var.
pub fn discord_line(state: DiscordLink, showing: bool, private: bool) -> (i32, &'static str) {
    match state {
        DiscordLink::Disabled => (0, t("Kapalı")),
        DiscordLink::NotConfigured => (3, t("Uygulama kimliği eksik ya da geçersiz")),
        _ if private => (1, t("Gizli oturumda gönderilmiyor")),
        DiscordLink::Waiting => (1, t("Discord açık değil; açılınca bağlanılacak")),
        DiscordLink::Connected if showing => (2, t("Discord'da dinlediğin şarkı görünüyor")),
        DiscordLink::Connected => (2, t("Bağlandı; şarkı çalınca Discord'da görünecek")),
    }
}

/// ListenBrainz ve Last.fm için Türkçe durum satırı.
pub fn provider_line(p: &ProviderStatus, is_lastfm: bool, private: bool) -> (i32, String) {
    match p.state {
        LinkState::Disabled => (0, t("Kapalı").into()),
        LinkState::NotConfigured if p.message.starts_with("Anahtar deposuna") => {
            (3, t("Anahtar deposuna erişilemedi; yeniden bağlan").into())
        }
        LinkState::NotConfigured => (
            3,
            match (is_lastfm, p.keys_ok) {
                (false, _) => t("Hesap bağlı değil"),
                (true, false) => t("API anahtarı girilmemiş"),
                (true, true) => t("Hesap bağlı değil"),
            }
            .into(),
        ),
        LinkState::NeedsAuth => (3, t("Oturum reddedildi; yeniden bağlan").into()),
        LinkState::Ready if private => (1, t("Gizli oturumda gönderilmiyor").into()),
        LinkState::Ready if p.pending > 0 => (2, tn("Bağlandı ({n} dinleme sırada)", p.pending)),
        LinkState::Ready => (2, t("Bağlandı").into()),
    }
}

/// "abcd••••" (kısa anahtarda yalnız noktalar); anahtarın tamamı hiçbir yerde gösterilmez.
pub fn mask_key(k: &str) -> String {
    let head: String = k.chars().take(4).collect();
    if k.chars().count() <= 6 {
        "••••".into()
    } else {
        format!("{head}••••")
    }
}

/// Özel Discord kimliği alanının doğrulaması: `Ok(saklanacak değer)` (boş = yerleşik kimlik).
pub fn check_discord_id(input: &str) -> Result<String, &'static str> {
    let t = input.trim();
    if t.is_empty() || valid_app_id(t) {
        Ok(t.to_string())
    } else {
        Err(crate::i18n::t(
            "Geçersiz kimlik: yalnız rakamlardan oluşan 15–25 haneli bir sayı olmalı.",
        ))
    }
}

/// Last.fm izin sayfası adresi yalnız `https://www.last.fm/` altında açılır.
pub fn lastfm_url_ok(url: &str) -> bool {
    url.starts_with("https://www.last.fm/")
}

// ---- Kurulum ---------------------------------------------------------------------------

fn flag_job(key: &'static str, v: bool) -> StoreJob {
    Box::new(move |st: &Store| {
        if let Err(e) = st.set(key, &v) {
            crate::warn(format!("ayar kaydedilemedi ({key}): {e:#}"));
        }
        if let Some(i) = integrations() {
            i.refresh();
        }
    })
}

fn toast(msg: &'static str) {
    crate::bridge::post(move |sh| sh.show_toast(msg));
}

fn ui_do(weak: &Weak<AppWindow>, f: impl FnOnce(&AppWindow) + Send + 'static) {
    let _ = weak.upgrade_in_event_loop(move |ui| f(&ui));
}

/// Kayıtlı ayarları arayüze yükler. `sync_id`: özel kimlik kutusunu da doldur.
fn reload(tx: &Sender<StoreJob>, weak: &Weak<AppWindow>, sync_id: bool) {
    let weak = weak.clone();
    let _ = tx.send(Box::new(move |st: &Store| {
        let custom: String = st.get(keys::DISCORD_APP_ID).unwrap_or_default();
        let avail = valid_app_id(&resolve_discord_app_id(&custom, DEFAULT_DISCORD_APP_ID));
        let d_on = flowy_integrations::discord_enabled(st);
        let together = st
            .get::<bool>(keys::DISCORD_LISTEN_TOGETHER)
            .unwrap_or(true);
        let d_paused = st
            .get::<bool>(keys::DISCORD_SHOW_WHEN_PAUSED)
            .unwrap_or(false);
        let lb_on = st.get::<bool>(keys::LISTENBRAINZ_ENABLED).unwrap_or(false);
        let lf_on = st.get::<bool>(keys::LASTFM_ENABLED).unwrap_or(false);
        let lb_user: String = st.get(keys::LISTENBRAINZ_USER).unwrap_or_default();
        let lf_user: String = st.get(keys::LASTFM_USER).unwrap_or_default();
        let lf_key: String = st.get(keys::LASTFM_API_KEY).unwrap_or_default();
        ui_do(&weak, move |ui| {
            let c = ui.global::<ConnectionsState>();
            crate::listen_together::settings_loaded();
            c.set_discord_available(avail);
            c.set_discord_on(d_on);
            c.set_discord_listen_together(together);
            c.set_discord_paused(d_paused);
            if sync_id {
                c.set_discord_id(custom.trim().into());
            }
            c.set_lb_on(lb_on);
            // Bağlı bilgisi hizmetten gelir (aşağıda); hizmet henüz yayımlamadıysa kullanıcı adı.
            c.set_lb_connected(!lb_user.is_empty());
            c.set_lb_user(lb_user.into());
            c.set_lf_on(lf_on);
            c.set_lf_connected(!lf_user.is_empty());
            c.set_lf_user(lf_user.into());
            c.set_lf_has_keys(!lf_key.trim().is_empty());
            c.set_lf_key_mask(mask_key(lf_key.trim()).into());
            refresh_status(ui);
        });
    }));
}

/// Hizmetin anlık durumunu Türkçe satırlara çevirir (bellekten okur, ucuzdur).
fn refresh_status(ui: &AppWindow) {
    let c = ui.global::<ConnectionsState>();
    let private = ui.global::<SettingsState>().get_private_session();
    let Some(i) = integrations() else {
        c.set_discord_status(t("Henüz hazır değil").into());
        c.set_discord_level(0);
        c.set_lb_status(t("Henüz hazır değil").into());
        c.set_lb_level(0);
        c.set_lf_status(t("Henüz hazır değil").into());
        c.set_lf_level(0);
        return;
    };
    let st = i.status();
    // Oturum gerçekten var mı: kullanıcı adı eski kalmış olabilir (anahtar değişimi, depo
    // reddi, sunucu reddi). Yoksa "yeniden bağlan" durumu gösterilir; kuyruk korunur.
    if st.published {
        c.set_lb_connected(st.listenbrainz.linked && !st.listenbrainz.reauth);
        c.set_lf_connected(st.lastfm.linked && !st.lastfm.reauth);
        c.set_lf_has_keys(st.lastfm.keys_ok);
    }
    let (lvl, msg) = discord_line(st.discord.state, st.discord.showing, private);
    c.set_discord_level(lvl);
    c.set_discord_status(msg.into());
    let (lvl, msg) = provider_line(&st.listenbrainz, false, private);
    c.set_lb_level(lvl);
    c.set_lb_status(msg.into());
    let (lvl, msg) = provider_line(&st.lastfm, true, private);
    c.set_lf_level(lvl);
    c.set_lf_status(msg.into());
}

/// Discord başlatma kaydını (`discord-<kimlik>`) ayarlara göre eşitleyen kanca (etkin, kimlik,
/// önceki kimlik). Bin tarafı (sistem katmanı) uygulama başında kurar.
static DISCORD_LAUNCH_SYNC: std::sync::OnceLock<fn(bool, &str, Option<&str>)> =
    std::sync::OnceLock::new();

pub fn set_discord_launch_sync(f: fn(bool, &str, Option<&str>)) {
    let _ = DISCORD_LAUNCH_SYNC.set(f);
}

/// Ayar yazıldıktan sonra (store iş parçacığında) kaydı eşitler.
fn sync_discord_launch(st: &Store, previous: Option<&str>) {
    let Some(sync) = DISCORD_LAUNCH_SYNC.get() else {
        return;
    };
    let custom: String = st.get(keys::DISCORD_APP_ID).unwrap_or_default();
    let app_id = resolve_discord_app_id(&custom, DEFAULT_DISCORD_APP_ID);
    sync(flowy_integrations::discord_enabled(st), &app_id, previous);
}

pub fn install(ui: &AppWindow, tx: &Sender<StoreJob>) {
    let c = ui.global::<ConnectionsState>();
    let weak = ui.as_weak();

    {
        let (tx, weak) = (tx.clone(), weak.clone());
        c.on_set_discord_paused(move |on| {
            let _ = tx.send(flag_job(keys::DISCORD_SHOW_WHEN_PAUSED, on));
            reload(&tx, &weak, false);
        });
    }
    {
        let (tx, weak) = (tx.clone(), weak.clone());
        c.on_set_discord(move |on| {
            if let Some(ui) = weak.upgrade() {
                ui.global::<ConnectionsState>().set_discord_on(on);
                crate::listen_together::check_permission(&ui);
            }
            let _ = tx.send(flag_job(keys::DISCORD_ENABLED, on));
            let _ = tx.send(Box::new(|st: &Store| sync_discord_launch(st, None)));
            reload(&tx, &weak, false);
        });
    }
    {
        let (tx, weak) = (tx.clone(), weak.clone());
        c.on_set_discord_listen_together(move |on| {
            if let Some(ui) = weak.upgrade() {
                ui.global::<ConnectionsState>()
                    .set_discord_listen_together(on);
                crate::listen_together::check_permission(&ui);
            }
            let _ = tx.send(flag_job(keys::DISCORD_LISTEN_TOGETHER, on));
            reload(&tx, &weak, false);
        });
    }
    {
        let (tx, weak) = (tx.clone(), weak.clone());
        c.on_save_discord_id(move |text| {
            let Some(ui) = weak.upgrade() else { return };
            let c = ui.global::<ConnectionsState>();
            match check_discord_id(text.as_str()) {
                Err(msg) => c.set_discord_id_error(msg.into()),
                Ok(id) => {
                    c.set_discord_id_error("".into());
                    let _ = tx.send(Box::new(move |st: &Store| {
                        let previous_custom: String =
                            st.get(keys::DISCORD_APP_ID).unwrap_or_default();
                        let previous =
                            resolve_discord_app_id(&previous_custom, DEFAULT_DISCORD_APP_ID);
                        if let Err(e) = st.set(keys::DISCORD_APP_ID, &id) {
                            crate::warn(format!("Discord kimliği kaydedilemedi: {e:#}"));
                        }
                        sync_discord_launch(st, Some(&previous));
                        if let Some(i) = integrations() {
                            i.refresh();
                        }
                    }));
                    reload(&tx, &weak, true);
                    toast(t("Discord uygulama kimliği kaydedildi"));
                }
            }
        });
    }
    {
        let (tx, weak) = (tx.clone(), weak.clone());
        c.on_set_lb(move |on| {
            let _ = tx.send(flag_job(keys::LISTENBRAINZ_ENABLED, on));
            reload(&tx, &weak, false);
        });
    }
    {
        let (tx, weak) = (tx.clone(), weak.clone());
        c.on_connect_lb(move |token| {
            let Some(ui) = weak.upgrade() else { return };
            let c = ui.global::<ConnectionsState>();
            let token = token.trim().to_string();
            if token.is_empty() {
                c.set_lb_error(t("Önce belirteci yapıştır.").into());
                return;
            }
            let Some(i) = integrations() else {
                c.set_lb_error(t("Flowy henüz hazır değil; birazdan yeniden dene.").into());
                return;
            };
            c.set_lb_busy(true);
            c.set_lb_error("".into());
            let (tx, weak) = (tx.clone(), weak.clone());
            spawn("flowy-lb-connect", move || {
                let r = i.set_listenbrainz_token(&token);
                drop(token);
                if r.is_ok() {
                    let _ = tx.send(flag_job(keys::LISTENBRAINZ_ENABLED, true));
                }
                reload(&tx, &weak, false);
                ui_do(&weak, move |ui| {
                    let c = ui.global::<ConnectionsState>();
                    c.set_lb_busy(false);
                    c.set_lb_error(r.err().unwrap_or_default().into());
                });
            });
        });
    }
    {
        let (tx, weak) = (tx.clone(), weak.clone());
        c.on_disconnect_lb(move || {
            let Some(i) = integrations() else { return };
            let (tx, weak) = (tx.clone(), weak.clone());
            spawn("flowy-lb-disconnect", move || {
                let result = i.clear_listenbrainz();
                reload(&tx, &weak, false);
                ui_do(&weak, move |ui| {
                    if result.is_err() {
                        ui.global::<ConnectionsState>()
                            .set_lb_error(t("Oturum kapatılamadı. Tekrar dene.").into());
                        return;
                    }
                    ui.global::<ConnectionsState>().set_lb_error("".into());
                });
            });
        });
    }
    {
        let (tx, weak) = (tx.clone(), weak.clone());
        c.on_set_lf(move |on| {
            let _ = tx.send(flag_job(keys::LASTFM_ENABLED, on));
            reload(&tx, &weak, false);
        });
    }
    {
        let (tx, weak) = (tx.clone(), weak.clone());
        c.on_save_lf_keys(move |key, secret| {
            let Some(ui) = weak.upgrade() else { return };
            let c = ui.global::<ConnectionsState>();
            let Some(i) = integrations() else {
                c.set_lf_error(t("Flowy henüz hazır değil; birazdan yeniden dene.").into());
                return;
            };
            c.set_lf_busy(true);
            c.set_lf_error("".into());
            let (key, secret) = (key.to_string(), secret.to_string());
            let (tx, weak) = (tx.clone(), weak.clone());
            spawn("flowy-lf-keys", move || {
                let r = i.set_lastfm_credentials(&key, &secret);
                drop(secret);
                reload(&tx, &weak, false);
                ui_do(&weak, move |ui| {
                    let c = ui.global::<ConnectionsState>();
                    c.set_lf_busy(false);
                    match r {
                        Ok(()) => c.set_lf_edit_keys(false),
                        #[cfg(target_os = "linux")]
                        Err(e) => c.set_lf_error(t(&e).into()),
                        #[cfg(not(target_os = "linux"))]
                        Err(e) => c.set_lf_error(e.into()),
                    }
                });
            });
        });
    }
    {
        let weak = weak.clone();
        c.on_start_lf(move || {
            let Some(ui) = weak.upgrade() else { return };
            let c = ui.global::<ConnectionsState>();
            let Some(i) = integrations() else {
                c.set_lf_error(t("Flowy henüz hazır değil; birazdan yeniden dene.").into());
                return;
            };
            c.set_lf_busy(true);
            c.set_lf_error("".into());
            let weak = weak.clone();
            spawn("flowy-lf-begin", move || {
                let r = i.lastfm_begin_auth();
                let opened = match &r {
                    Ok(req) if lastfm_url_ok(&req.url) => {
                        *LF_REQUEST.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some(req.token.clone());
                        crate::pages::account_library::launch_browser(&req.url)
                    }
                    _ => false,
                };
                ui_do(&weak, move |ui| {
                    let c = ui.global::<ConnectionsState>();
                    c.set_lf_busy(false);
                    match r {
                        Ok(req) if lastfm_url_ok(&req.url) => {
                            c.set_lf_pending(true);
                            if !opened {
                                c.set_lf_error(
                                    t("Tarayıcı açılamadı; Last.fm izin sayfasını elle aç.").into(),
                                );
                            }
                        }
                        Ok(_) => c.set_lf_error(
                            t("Last.fm adresi beklenmedik; işlem durduruldu.").into(),
                        ),
                        Err(e) => c.set_lf_error(e.into()),
                    }
                });
            });
        });
    }
    {
        let (tx, weak) = (tx.clone(), weak.clone());
        c.on_finish_lf(move || {
            let Some(ui) = weak.upgrade() else { return };
            let c = ui.global::<ConnectionsState>();
            let Some(i) = integrations() else { return };
            let Some(token) = LF_REQUEST.lock().unwrap_or_else(|e| e.into_inner()).clone() else {
                c.set_lf_pending(false);
                return;
            };
            c.set_lf_busy(true);
            c.set_lf_error("".into());
            let (tx, weak) = (tx.clone(), weak.clone());
            spawn("flowy-lf-finish", move || {
                let r = i.lastfm_finish_auth(&token);
                if r.is_ok() {
                    *LF_REQUEST.lock().unwrap_or_else(|e| e.into_inner()) = None;
                    let _ = tx.send(flag_job(keys::LASTFM_ENABLED, true));
                }
                reload(&tx, &weak, false);
                ui_do(&weak, move |ui| {
                    let c = ui.global::<ConnectionsState>();
                    c.set_lf_busy(false);
                    match r {
                        Ok(_) => c.set_lf_pending(false),
                        Err(e) => c.set_lf_error(e.into()),
                    }
                });
            });
        });
    }
    {
        let weak = weak.clone();
        c.on_cancel_lf(move || {
            *LF_REQUEST.lock().unwrap_or_else(|e| e.into_inner()) = None;
            if let Some(ui) = weak.upgrade() {
                let c = ui.global::<ConnectionsState>();
                c.set_lf_pending(false);
                c.set_lf_error("".into());
            }
        });
    }
    {
        let (tx, weak) = (tx.clone(), weak.clone());
        c.on_disconnect_lf(move || {
            let Some(i) = integrations() else { return };
            let (tx, weak) = (tx.clone(), weak.clone());
            spawn("flowy-lf-disconnect", move || {
                let result = i.clear_lastfm_session();
                reload(&tx, &weak, false);
                ui_do(&weak, move |ui| {
                    if result.is_err() {
                        ui.global::<ConnectionsState>()
                            .set_lf_error(t("Oturum kapatılamadı. Tekrar dene.").into());
                        return;
                    }
                    let c = ui.global::<ConnectionsState>();
                    c.set_lf_error("".into());
                    c.set_lf_pending(false);
                });
            });
        });
    }

    // Canlı durum: yalnız bölüm görünürken saniyede bir bellekteki anlık görüntü okunur.
    // Zamanlayıcı görünürlük değişince başlar, bölüm kapanınca kendini durdurur (pil).
    let timer = slint::Timer::default();
    let w = ui.as_weak();
    timer.start(slint::TimerMode::Repeated, POLL, move || {
        let Some(ui) = w.upgrade() else { return };
        if section_visible(&ui) {
            refresh_status(&ui);
        } else {
            TIMER.with(|t| {
                if let Some(t) = t.borrow().as_ref() {
                    t.stop();
                }
            });
        }
    });
    timer.stop();
    TIMER.with(|t| *t.borrow_mut() = Some(timer));
    {
        let w = ui.as_weak();
        c.on_visibility(move |visible| {
            if !visible {
                return;
            }
            if let Some(ui) = w.upgrade() {
                refresh_status(&ui);
            }
            TIMER.with(|t| {
                if let Some(t) = t.borrow().as_ref() {
                    t.restart();
                }
            });
        });
    }
    reload(tx, &weak, true);
}

fn section_visible(ui: &AppWindow) -> bool {
    section_shown(
        ui.global::<AppState>().get_page() == Page::Settings,
        ui.global::<SettingsState>().get_category(),
        ui.global::<SettingsState>().get_searching(),
        ui.global::<AppState>().get_window_minimized(),
    )
}

/// Bölüm yoklaması yalnız ekrandayken sürer: Ayarlar sayfası, Bağlantılar kategorisi (ya da
/// arama) ve pencere küçültülmemiş/tepsiye gizlenmemiş.
fn section_shown(on_settings: bool, category: i32, searching: bool, minimized: bool) -> bool {
    on_settings && (category == CATEGORY || searching) && !minimized
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) {
    if std::thread::Builder::new()
        .name(name.into())
        .spawn(f)
        .is_err()
    {
        toast(t("İşlem başlatılamadı"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn polling_stops_while_minimized_or_in_tray() {
        assert!(section_shown(true, CATEGORY, false, false));
        assert!(section_shown(true, 0, true, false), "arama bölümü gösterir");
        assert!(!section_shown(true, CATEGORY, false, true), "küçültülmüş");
        assert!(!section_shown(true, 0, true, true));
        assert!(!section_shown(false, CATEGORY, false, false));
        assert!(!section_shown(true, CATEGORY + 1, false, false));
    }

    fn ps(state: LinkState, message: &str, pending: usize) -> ProviderStatus {
        ProviderStatus {
            state,
            message: message.into(),
            pending,
            linked: true,
            keys_ok: true,
            reauth: false,
        }
    }

    #[test]
    fn discord_status_maps_to_turkish_lines() {
        assert_eq!(
            discord_line(DiscordLink::Disabled, false, false),
            (0, "Kapalı")
        );
        assert_eq!(
            discord_line(DiscordLink::Waiting, false, false),
            (1, "Discord açık değil; açılınca bağlanılacak")
        );
        assert_eq!(
            discord_line(DiscordLink::Connected, true, false),
            (2, "Discord'da dinlediğin şarkı görünüyor")
        );
        assert_eq!(discord_line(DiscordLink::Connected, false, false).0, 2);
        assert_eq!(discord_line(DiscordLink::NotConfigured, false, false).0, 3);
        // Gizli oturum bağlı ya da bekleyen bağlantıyı "gönderilmiyor" olarak gösterir;
        // kapalı ve eksik kimlik durumu değişmez.
        assert_eq!(
            discord_line(DiscordLink::Connected, true, true),
            (1, "Gizli oturumda gönderilmiyor")
        );
        assert_eq!(
            discord_line(DiscordLink::Waiting, false, true).1,
            "Gizli oturumda gönderilmiyor"
        );
        assert_eq!(
            discord_line(DiscordLink::Disabled, false, true),
            (0, "Kapalı")
        );
        assert_eq!(discord_line(DiscordLink::NotConfigured, false, true).0, 3);
    }

    #[test]
    fn provider_status_maps_to_turkish_lines() {
        let off = ps(LinkState::Disabled, "Kapalı", 0);
        assert_eq!(provider_line(&off, false, false), (0, "Kapalı".into()));
        let nc = ps(
            LinkState::NotConfigured,
            "ListenBrainz belirteci girilmemiş",
            0,
        );
        assert_eq!(
            provider_line(&nc, false, false),
            (3, "Hesap bağlı değil".into())
        );
        let lf = ps(LinkState::NotConfigured, "x", 0);
        assert_eq!(
            provider_line(
                &ProviderStatus {
                    keys_ok: false,
                    ..lf.clone()
                },
                true,
                false
            )
            .1,
            "API anahtarı girilmemiş"
        );
        assert_eq!(provider_line(&lf, true, false).1, "Hesap bağlı değil");
        let denied = ps(
            LinkState::NotConfigured,
            "Anahtar deposuna erişim reddedildi; ayarlardan yeniden deneyin",
            0,
        );
        assert_eq!(
            provider_line(&denied, false, false).1,
            "Anahtar deposuna erişilemedi; yeniden bağlan"
        );
        let auth = ps(LinkState::NeedsAuth, "x", 0);
        assert_eq!(provider_line(&auth, false, false).0, 3);
        let ready = ps(LinkState::Ready, "x", 0);
        assert_eq!(provider_line(&ready, false, false), (2, "Bağlandı".into()));
        let queued = ps(LinkState::Ready, "x", 3);
        assert_eq!(
            provider_line(&queued, false, false).1,
            "Bağlandı (3 dinleme sırada)"
        );
        assert_eq!(
            provider_line(&queued, false, true),
            (1, "Gizli oturumda gönderilmiyor".into())
        );
    }

    #[test]
    fn keys_are_masked_and_ids_validated() {
        assert_eq!(mask_key("abcdef0123456789"), "abcd••••");
        assert_eq!(mask_key("abc"), "••••");
        assert!(!mask_key("abcdef0123456789").contains("0123"));
        assert_eq!(check_discord_id("  "), Ok(String::new()));
        assert_eq!(
            check_discord_id(" 123456789012345678 "),
            Ok("123456789012345678".into())
        );
        assert!(check_discord_id("12ab").is_err());
        assert!(check_discord_id("123").is_err());
        assert!(lastfm_url_ok("https://www.last.fm/api/auth/?api_key=x"));
        assert!(!lastfm_url_ok("https://evil.example/https://www.last.fm/"));
        assert!(!lastfm_url_ok("http://www.last.fm/"));
    }
}
