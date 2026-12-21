//! Telefonda sistem köprüleri: pano, tarayıcıda açma, sistem paylaşım sayfası, dokunsal geri
//! bildirim ve belge seçici. Asıl iş Kotlin'dedir (`PlatformBridge`/`DocBridge`, JNI ile
//! `flowy-android`); bu modül köprünün Rust yüzünü ve **girdi doğrulamasını** tutar. Masaüstünde
//! köprü hiç kurulmaz: tüm işlevler `false`/yok döner. Metinler günlüğe yazılmaz.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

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
    /// Metni panoya yazar.
    fn copy_text(&self, text: &str) -> bool;
    /// Doğrulanmış bir http/https adresini tarayıcıda açar.
    fn open_url(&self, url: &str) -> bool;
    /// Sistem paylaşım sayfasını açar (`text/plain`).
    fn share_text(&self, text: &str) -> bool;
    /// Dokunsal geri bildirim (hata verirse sessizce geçer).
    fn haptic(&self, kind: HapticKind);
    /// Belge seçiciyi açar; sonuç tam bir kez `done` ile gelir. Açılamazsa `false` döner ve
    /// `done` çağrılmaz.
    fn pick_document(&self, done: Box<dyn FnOnce(DocPick) + Send>) -> bool;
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

/// Adres tarayıcıda açılabilir mi: yalnız `http`/`https`, ana makine adı var, kullanıcı bilgisi
/// (`@`) yok, boşluk/denetim karakteri yok, makul uzunlukta. `file:`, `content:`, `intent:`,
/// `javascript:` gibi şemalar ve şemasız metin reddedilir.
pub fn is_safe_http_url(url: &str) -> bool {
    if url.is_empty() || url.len() > MAX_URL_BYTES || !url.bytes().all(|b| b.is_ascii_graphic()) {
        return false;
    }
    let lower = url.to_ascii_lowercase();
    let Some(rest) = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))
    else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority.rsplit_once(':').map_or(authority, |(h, port)| {
        if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) {
            h
        } else {
            authority
        }
    });
    !authority.contains('@')
        && !host.is_empty()
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'[' | b']' | b':'))
        && !host.starts_with('.')
}

/// Metni panoya yazar (Android). Köprü yoksa ya da metin sınırı aşılıyorsa `false`.
pub fn copy_text(text: &str) -> bool {
    text.len() <= MAX_TEXT_BYTES && platform().is_some_and(|p| p.copy_text(text))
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
            "https://www.last.fm/api/auth/?api_key=k&token=t",
            "https://localhost:8080/x",
            "https://[::1]/x",
            "https://example.com?q=1",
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
            "https://",
            "https:///path",
            "https://:80/x",
            "https://user@example.com/",
            "https://example.com@evil.test/",
            "https://exa mple.com/",
            "https://example.com/\n",
            "https://example.com/ü",
            "https://.example.com/",
            "https://exa_mple.com/",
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
