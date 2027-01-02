//! Telefonda sistem köprüleri: pano, tarayıcıda açma, sistem paylaşım sayfası, dokunsal geri
//! bildirim ve belge seçici. Asıl iş Kotlin'dedir (`PlatformBridge`/`DocBridge`, JNI ile
//! `flowy-android`); bu modül köprünün Rust yüzünü ve **girdi doğrulamasını** tutar. Masaüstünde
//! köprü hiç kurulmaz: tüm işlevler `false`/yok döner. Metinler günlüğe yazılmaz.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use slint::ComponentHandle;

use crate::AppWindow;

/// Pano/paylaşım metni için üst sınır (bayt).
pub const MAX_TEXT_BYTES: usize = 64 * 1024;
/// Tarayıcıda açılacak adres için üst sınır (bayt).
pub const MAX_URL_BYTES: usize = 2048;

/// Dokunsal geri bildirim türü.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HapticKind {
    /// Hafif dokunuş (düğme, beğenme, eşik).
    Click,
    /// Uzun basma onayı.
    LongPress,
}

/// Belge seçicinin sonucu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocPick {
    /// Seçilen belgenin uygulama önbelleğindeki geçici kopyası (normal dosya yolu).
    Picked(PathBuf),
    /// Kullanıcı vazgeçti.
    Cancelled,
    /// Belge kopyalanamadı (çok büyük, okunamadı, seçici yok).
    Failed,
}

/// Kotlin köprüsünün Rust'a sunduğu iş (`flowy-android`, JNI).
pub trait Platform: Send + Sync {
    /// Metni panoya yazar; `sensitive` ise Android 13+ pano önizlemesinde gizlenir
    /// (`EXTRA_IS_SENSITIVE`). Bağlantılar gizli değildir: `false`; eşleşme kodu, MCP
    /// yapılandırması (anahtar içerir) gibi metinler `true`.
    fn copy_text(&self, text: &str, sensitive: bool) -> bool;
    /// Doğrulanmış bir http/https adresini tarayıcıda açar.
    fn open_url(&self, url: &str) -> bool;
    /// Sistem paylaşım sayfasını açar (`text/plain`).
    fn share_text(&self, text: &str) -> bool;
    /// Dokunsal geri bildirim (hata verirse sessizce geçer).
    fn haptic(&self, kind: HapticKind);
    /// Sistemde animasyonlar açık mı ("animasyonları kaldır" kapalıysa `true`).
    fn animators_enabled(&self) -> bool {
        true
    }
    /// Is Android's battery saver on.
    fn power_saving(&self) -> bool {
        false
    }
    /// Durum ve gezinme çubuğu simgeleri: `true` ise arkaları açık, simgeler koyu çizilir.
    fn set_system_bars(&self, top_light: bool, bottom_light: bool) {
        let _ = (top_light, bottom_light);
    }
    /// Belge seçiciyi açar; sonuç tam bir kez `done` ile gelir. Açılamazsa `false` döner ve
    /// `done` çağrılmaz.
    fn pick_document(&self, done: Box<dyn FnOnce(DocPick) + Send>) -> bool;
    /// Uygulamanın paylaşım klasöründeki (`share_dir`) bir PNG'yi sistem paylaşım sayfasıyla
    /// paylaşır (FileProvider). Köprü desteklemiyorsa `false`.
    fn share_image(&self, path: &std::path::Path) -> bool {
        let _ = path;
        false
    }
    /// Paylaşım klasöründeki bir PNG'yi galeriye (Resimler/Flowy) kopyalar. Köprü
    /// desteklemiyorsa ya da depolama izni yoksa `false`.
    fn save_image(&self, path: &std::path::Path) -> bool {
        let _ = path;
        false
    }
}

static SHARE_DIR: OnceLock<std::path::PathBuf> = OnceLock::new();

/// Paylaşılacak kartların klasörü: uygulama önbelleğindeki `share/` (FileProvider yalnız bunu
/// açar). Android girişi bir kez verir.
pub fn set_share_dir(cache_dir: &std::path::Path) {
    let _ = SHARE_DIR.set(cache_dir.join("share"));
}

pub fn share_dir() -> Option<std::path::PathBuf> {
    SHARE_DIR.get().cloned()
}

/// Paylaşım klasöründeki bir PNG'yi sistem paylaşım sayfasıyla paylaşır. Klasör dışındaki ya da
/// PNG olmayan dosya paylaşılmaz (Kotlin de aynı denetimi yapar).
pub fn share_image(path: &std::path::Path) -> bool {
    is_share_png(path) && platform().is_some_and(|p| p.share_image(path))
}

/// Paylaşım klasöründeki bir PNG'yi galeriye kopyalar (aynı dosya denetimiyle).
pub fn save_image(path: &std::path::Path) -> bool {
    is_share_png(path) && platform().is_some_and(|p| p.save_image(path))
}

fn is_share_png(path: &std::path::Path) -> bool {
    share_dir().is_some_and(|dir| path.parent() == Some(dir.as_path()))
        && path.extension().is_some_and(|e| e == "png")
}

static PLATFORM: OnceLock<Arc<dyn Platform>> = OnceLock::new();

/// Köprü bir kez kurulur (`flowy-android`).
pub fn set_platform(p: Arc<dyn Platform>) {
    let _ = PLATFORM.set(p);
}

/// Kurulu köprü (masaüstünde yok).
pub fn platform() -> Option<Arc<dyn Platform>> {
    PLATFORM.get().cloned()
}

thread_local! {
    static DISPLAY_WATCH: std::cell::RefCell<Option<slint::Timer>> =
        const { std::cell::RefCell::new(None) };
}

/// Saniyelik görünüm denetimi: arka planda durur, geri dönünce sürer.
pub fn keep_display_watch(timer: slint::Timer) {
    DISPLAY_WATCH.with(|t| *t.borrow_mut() = Some(timer));
}

/// Etkinliğin yaşam döngüsü (`flowy-android` olay dinleyicisi).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lifecycle {
    /// Ön planda (`onResume`).
    Resumed,
    /// Duraklatıldı ya da durduruldu (arka plan, ekran kapalı).
    Paused,
    /// Pencere odağı geri geldi (hızlı ayarlar kapandı).
    Focused,
}

/// Arayüz iş parçacığından: arka plandayken sürekli hareket durur (masaüstündeki "küçültülmüş"
/// ile aynı yol), geri dönünce sistemin animasyon ayarı yeniden okunur.
pub fn lifecycle(state: Lifecycle) {
    match state {
        Lifecycle::Resumed => {
            refresh_system_animations();
            crate::bridge::with_shell(|sh| sh.set_minimized(false));
            crate::pages::controller::with_pages(|p| p.refresh_list_order(true));
            DISPLAY_WATCH.with(|t| {
                if let Some(t) = &*t.borrow() {
                    t.restart();
                }
            });
        }
        Lifecycle::Paused => {
            crate::bridge::with_shell(|sh| sh.set_minimized(true));
            DISPLAY_WATCH.with(|t| {
                if let Some(t) = &*t.borrow() {
                    t.stop();
                }
            });
        }
        Lifecycle::Focused => refresh_system_animations(),
    }
}

/// Sistemin animasyon ayarını köprüden okur; arayüz bunu saniyelik denetimde uygular.
pub fn refresh_system_animations() {
    if let Some(p) = platform() {
        crate::motion::set_system_animations(p.animators_enabled());
    }
}

/// Sistem çubuğu simgelerini ekrandaki yüzeye göre ayarlar. Java yalnız değer (ya da Slint'in
/// kendi seçimini yenilediği pencere zemini) değişince, Slint'in yazmasından sonra çağrılır.
pub fn install_system_bars(ui: &AppWindow) {
    let timer = slint::Timer::default();
    let last = std::rc::Rc::new(std::cell::Cell::new(None));
    let weak = ui.as_weak();
    let schedule = move || {
        let (weak, last) = (weak.clone(), last.clone());
        timer.start(slint::TimerMode::SingleShot, BAR_DELAY, move || {
            let Some(ui) = weak.upgrade() else { return };
            let now = (
                ui.get_bar_top_light(),
                ui.get_bar_bottom_light(),
                ui.get_bar_window_light(),
            );
            if last.replace(Some(now)) != Some(now)
                && let Some(p) = platform()
            {
                p.set_system_bars(now.0, now.1);
            }
        });
    };
    schedule();
    ui.on_bars_changed(schedule);
}

const BAR_DELAY: std::time::Duration = std::time::Duration::from_millis(100);

/// Adres tarayıcıda açılabilir mi. Kotlin `UrlRules.isSafeHttpUrl` ile BİREBİR aynı kural:
///  - 1..2048 bayt, her bayt ASCII görünür (0x21..=0x7E): boşluk, denetim, ASCII dışı yok;
///  - ters eğik çizgi yok; şema yalnız `http://` ya da `https://` (büyük/küçük harf fark etmez);
///  - otorite (ilk `/ ? #` öncesi) boş değil, `@` (kullanıcı bilgisi) yok;
///  - ana makine: etiketler boş değil (tek sondaki nokta serbest), yalnız harf/rakam/`-`/`.`, ya da
///    köşeli parantezli IPv6 (hex, `:`, `.`); port varsa 1..=65535 rakam, boş port yok.
///
/// `file:`, `content:`, `intent:`, `javascript:` gibi şemalar ve şemasız metin reddedilir.
pub fn is_safe_http_url(url: &str) -> bool {
    if url.is_empty()
        || url.len() > MAX_URL_BYTES
        || !url.bytes().all(|b| (0x21..=0x7e).contains(&b))
        || url.contains('\\')
    {
        return false;
    }
    let rest = match (url.get(..8), url.get(..7)) {
        (Some(p), _) if p.eq_ignore_ascii_case("https://") => &url[8..],
        (_, Some(p)) if p.eq_ignore_ascii_case("http://") => &url[7..],
        _ => return false,
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let port: Option<&str>;
    if let Some(bracketed) = authority.strip_prefix('[') {
        let Some(end) = bracketed.find(']') else {
            return false;
        };
        let inner = &bracketed[..end];
        if inner.is_empty()
            || !inner.contains(':')
            || !inner
                .bytes()
                .all(|b| b.is_ascii_hexdigit() || b == b':' || b == b'.')
        {
            return false;
        }
        port = match &bracketed[end + 1..] {
            "" => None,
            tail => match tail.strip_prefix(':') {
                Some(p) => Some(p),
                None => return false,
            },
        };
    } else {
        let host;
        match authority.rsplit_once(':') {
            Some((h, p)) => {
                host = h;
                port = Some(p);
            }
            None => {
                host = authority;
                port = None;
            }
        }
        let h = host.strip_suffix('.').unwrap_or(host);
        if h.is_empty()
            || !h
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
            || h.split('.').any(str::is_empty)
        {
            return false;
        }
    }
    port.is_none_or(|p| {
        !p.is_empty()
            && p.len() <= 5
            && p.bytes().all(|b| b.is_ascii_digit())
            && p.parse::<u32>().is_ok_and(|n| (1..=65535).contains(&n))
    })
}

/// Metni panoya yazar (Android). Köprü yoksa ya da metin sınırı aşılıyorsa `false`.
pub fn copy_text(text: &str) -> bool {
    text.len() <= MAX_TEXT_BYTES && platform().is_some_and(|p| p.copy_text(text, false))
}

/// Gizli metni panoya yazar (eşleşme kodu, anahtar içeren yapılandırma): Android 13+ pano
/// önizlemesinde gizlenir.
pub fn copy_text_sensitive(text: &str) -> bool {
    text.len() <= MAX_TEXT_BYTES && platform().is_some_and(|p| p.copy_text(text, true))
}

/// Adresi sistem tarayıcısında açar; güvenli bir http/https adresi değilse açmaz.
pub fn open_url(url: &str) -> bool {
    is_safe_http_url(url) && platform().is_some_and(|p| p.open_url(url))
}

/// Metni sistem paylaşım sayfasıyla paylaşır.
pub fn share_text(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= MAX_TEXT_BYTES
        && platform().is_some_and(|p| p.share_text(text))
}

/// Dokunsal geri bildirim; köprü yoksa (masaüstü) hiçbir şey yapmaz.
pub(crate) fn haptic(kind: HapticKind) {
    if let Some(p) = platform() {
        p.haptic(kind);
    }
}

/// Belge seçiciyi açar. Açılamazsa `false`.
pub fn pick_document(done: impl FnOnce(DocPick) + Send + 'static) -> bool {
    platform().is_some_and(|p| p.pick_document(Box::new(done)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_http_and_https_with_a_host_are_openable() {
        for ok in [
            "https://music.youtube.com/watch?v=abc",
            "http://example.com",
            "HTTPS://Example.com/Path",
            "HtTp://example.com",
            "https://www.last.fm/api/auth/?api_key=k&token=t",
            "https://localhost:8080/x",
            "https://[::1]/x",
            "https://[::1]:8443/x",
            "https://example.com?q=1",
            "https://example.com#f",
            "https://example.com./x",
            "https://192.168.1.1:65535/",
        ] {
            assert!(is_safe_http_url(ok), "{ok}");
        }
        for bad in [
            "",
            "file:///sdcard/x",
            "content://media/external/file/1",
            "intent://scan/#Intent;scheme=zxing;end",
            "javascript:alert(1)",
            "data:text/html,hi",
            "market://details?id=app.flowy",
            "tel:112",
            "ftp://example.com/x",
            "example.com",
            "https:/example.com",
            "https:example.com",
            "https://",
            "https:///path",
            "https://:80/x",
            "https://user@example.com/",
            "https://example.com@evil.test/",
            "https://music.youtube.com@evil.test/",
            "https://exa mple.com/",
            "https://example.com/\n",
            "https://example.com/\t",
            "https://example.com/\u{0}",
            "https://example.com/ü",
            "https://example.com/\u{202e}",
            "https://.example.com/",
            "https://a..b/",
            "https://exa_mple.com/",
            "https://example.com:abc/",
            "https://example.com:/",
            "https://:::/",
            "https://[::1]evil.com/",
            "https://example.com:65536/",
            "https://example.com:0/",
            "https://example.com:123456/",
            "https://example.com\\@evil.test/",
            "https://[]/",
            "https://[zz::1]/",
            "https://[abc]/",
            " https://example.com",
            "https://example.com ",
            "xhttps://example.com",
            "https\u{212a}://example.com",
        ] {
            assert!(!is_safe_http_url(bad), "{bad:?}");
        }
        assert!(!is_safe_http_url(&format!(
            "https://example.com/{}",
            "a".repeat(MAX_URL_BYTES)
        )));
    }

    #[test]
    fn without_a_bridge_everything_fails_closed() {
        // Masaüstünde köprü kurulmaz.
        assert!(platform().is_none());
        assert!(!copy_text("x"));
        assert!(!open_url("https://example.com"));
        assert!(!share_text("x"));
        assert!(!pick_document(|_| {}));
        haptic(HapticKind::Click); // çökmez
    }

    #[test]
    fn oversized_text_is_refused_before_the_bridge() {
        let big = "a".repeat(MAX_TEXT_BYTES + 1);
        assert!(!copy_text(&big));
        assert!(!share_text(&big));
        assert!(!share_text(""));
    }
}
