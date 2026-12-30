//! Paylaşma: YouTube Music bağlantıları (saf), panoya metin yazma ve tarayıcıda açma.
//! Bağlantılar yalnız sağlayıcı kimliğinden kurulur; kimlik yalnız `[A-Za-z0-9_-]` içerirse
//! kabul edilir (adrese ya da kabuğa özel karakter sızmaz).

const BASE: &str = "https://music.youtube.com";

/// Sağlayıcı kimliği güvenli mi (boş değil, makul uzunluk, yalnız harf/rakam/`_`/`-`).
fn safe_id(id: &str) -> Option<&str> {
    let ok = !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    ok.then_some(id)
}

/// Şarkı bağlantısı.
pub fn track_url(id: &str) -> Option<String> {
    safe_id(id).map(|id| format!("{BASE}/watch?v={id}"))
}

/// Sanatçı sayfası bağlantısı.
pub fn artist_url(id: &str) -> Option<String> {
    safe_id(id).map(|id| format!("{BASE}/channel/{id}"))
}

/// Albüm sayfası bağlantısı.
pub fn album_url(id: &str) -> Option<String> {
    safe_id(id).map(|id| format!("{BASE}/browse/{id}"))
}

/// Çalma listesi bağlantısı (YouTube liste kimliği).
pub fn playlist_url(yt_id: &str) -> Option<String> {
    safe_id(yt_id).map(|id| format!("{BASE}/playlist?list={id}"))
}

/// Metni panoya yazar (Unicode metin). Başarısızsa `false`.
#[cfg(windows)]
pub fn copy_text(text: &str) -> bool {
    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{
        GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock,
    };
    use windows_sys::Win32::System::Ole::CF_UNICODETEXT;

    let units: Vec<u16> = text.encode_utf16().chain([0]).collect();
    let bytes = units.len() * size_of::<u16>();
    // SAFETY: pano bu iş parçacığında açılıp kapanır. Bellek GMEM_MOVEABLE ayrılır, kilit
    // açıkken tam `bytes` kadar yazılır; SetClipboardData başarılı olursa sahiplik panoya
    // geçer (serbest bırakılmaz), başarısızsa burada serbest bırakılır.
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return false;
        }
        let mut ok = false;
        if EmptyClipboard() != 0 {
            let mem = GlobalAlloc(GMEM_MOVEABLE, bytes);
            if !mem.is_null() {
                let ptr = GlobalLock(mem).cast::<u16>();
                if ptr.is_null() {
                    GlobalFree(mem);
                } else {
                    std::ptr::copy_nonoverlapping(units.as_ptr(), ptr, units.len());
                    GlobalUnlock(mem);
                    if SetClipboardData(u32::from(CF_UNICODETEXT), mem).is_null() {
                        GlobalFree(mem);
                    } else {
                        ok = true;
                    }
                }
            }
        }
        CloseClipboard();
        ok
    }
}

/// Hazır bir `CF_DIB` görüntüsünü (bkz. `lyric_card::dib`) panoya yazar. Başarısızsa `false`.
#[cfg(windows)]
pub fn copy_dib(bytes: &[u8]) -> bool {
    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{
        GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock,
    };
    use windows_sys::Win32::System::Ole::CF_DIB;

    if bytes.is_empty() {
        return false;
    }
    // SAFETY: `copy_text` ile aynı düzen: pano bu iş parçacığında açılıp kapanır, bellek kilit
    // açıkken tam `bytes.len()` kadar yazılır; sahiplik yalnız SetClipboardData başarılıysa
    // panoya geçer.
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return false;
        }
        let mut ok = false;
        if EmptyClipboard() != 0 {
            let mem = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
            if !mem.is_null() {
                let ptr = GlobalLock(mem).cast::<u8>();
                if ptr.is_null() {
                    GlobalFree(mem);
                } else {
                    std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
                    GlobalUnlock(mem);
                    if SetClipboardData(u32::from(CF_DIB), mem).is_null() {
                        GlobalFree(mem);
                    } else {
                        ok = true;
                    }
                }
            }
        }
        CloseClipboard();
        ok
    }
}

/// Android: Kotlin `ClipboardManager` köprüsü (`android_platform`).
#[cfg(target_os = "android")]
pub fn copy_text(text: &str) -> bool {
    crate::android_platform::copy_text(text)
}

#[cfg(target_os = "linux")]
pub fn copy_text(text: &str) -> bool {
    crate::linux_desktop::copy_text(text)
}

#[cfg(not(any(windows, target_os = "android", target_os = "linux")))]
pub fn copy_text(_text: &str) -> bool {
    false
}

/// Gizli metni panoya yazar (eşleşme kodu, anahtar içeren yapılandırma). Android 13+ pano
/// önizlemesinde içerik gizlenir (`EXTRA_IS_SENSITIVE`); masaüstünde `copy_text` ile aynı.
/// Bağlantılar (herkese açık YouTube Music adresleri) gizli değildir: `copy_text` kullanılır.
#[cfg(target_os = "android")]
pub fn copy_text_sensitive(text: &str) -> bool {
    crate::android_platform::copy_text_sensitive(text)
}

#[cfg(not(target_os = "android"))]
pub fn copy_text_sensitive(text: &str) -> bool {
    copy_text(text)
}

/// Bağlantı paylaşımının sonucu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shared {
    /// Panoya kopyalandı ("Bağlantı kopyalandı" bildirimi gösterilir).
    Copied,
    /// Sistem paylaşım sayfası açıldı (sayfanın kendisi geri bildirimdir).
    Sheet,
    /// Ne paylaşılabildi ne kopyalandı.
    Failed,
}

/// Bağlantıyı paylaşır: Android'de sistem paylaşım sayfası (`ACTION_SEND`), olmazsa (ya da
/// masaüstünde) panoya kopyalama.
pub fn share_link(url: &str) -> Shared {
    #[cfg(target_os = "android")]
    if crate::android_platform::share_text(url) {
        return Shared::Sheet;
    }
    if copy_text(url) {
        Shared::Copied
    } else {
        Shared::Failed
    }
}

/// Kabuğa verilebilir mi: yalnız `https://music.youtube.com/` altında, boşluk ya da denetim
/// karakteri olmadan, makul uzunlukta.
fn is_music_url(url: &str) -> bool {
    url.len() <= 256
        && url.starts_with("https://music.youtube.com/")
        && url.chars().all(|c| c.is_ascii_graphic())
}

/// Bağlantıyı varsayılan tarayıcıda açar; YouTube Music dışındaki adresi açmaz.
pub fn open_url(url: &str) -> bool {
    is_music_url(url) && super::account_library::launch_browser(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn track_link_needs_a_safe_id() {
        assert_eq!(
            track_url("dQw4w9WgXcQ").as_deref(),
            Some("https://music.youtube.com/watch?v=dQw4w9WgXcQ")
        );
        assert_eq!(track_url("a&b"), None);
        assert_eq!(track_url(""), None);
    }

    #[test]
    fn links_are_built_from_safe_ids_only() {
        assert_eq!(
            artist_url("UCabc_123-x").as_deref(),
            Some("https://music.youtube.com/channel/UCabc_123-x")
        );
        assert_eq!(
            album_url("MPREb_9nq").as_deref(),
            Some("https://music.youtube.com/browse/MPREb_9nq")
        );
        assert_eq!(
            playlist_url("PLxyz").as_deref(),
            Some("https://music.youtube.com/playlist?list=PLxyz")
        );
        // Boş, boşluklu, adres ya da kabuk karakteri içeren kimlik bağlantı vermez.
        for bad in ["", "a b", "a/b", "a?b=1", "a&b", "a\"b", "a%20b", "ş"] {
            assert!(artist_url(bad).is_none(), "{bad:?}");
            assert!(album_url(bad).is_none(), "{bad:?}");
            assert!(playlist_url(bad).is_none(), "{bad:?}");
        }
        assert!(artist_url(&"a".repeat(65)).is_none());
    }

    #[test]
    fn only_music_youtube_links_reach_the_shell() {
        assert!(is_music_url("https://music.youtube.com/channel/UC1"));
        assert!(is_music_url("https://music.youtube.com/playlist?list=PL1"));
        for bad in [
            "",
            "http://music.youtube.com/channel/UC1",
            "https://music.youtube.com.evil.com/x",
            "https://evil.com/https://music.youtube.com/",
            "file://host/share/x.exe",
            "calc.exe",
            "https://music.youtube.com/a b",
            "https://music.youtube.com/a\nb",
            "https://music.youtube.com/\u{202e}x",
        ] {
            assert!(!is_music_url(bad), "{bad:?}");
        }
        assert!(!is_music_url(&format!(
            "https://music.youtube.com/{}",
            "a".repeat(300)
        )));
        assert!(!open_url("https://example.com/"));
    }
}
