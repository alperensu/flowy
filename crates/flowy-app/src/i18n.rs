//! Slint ve Rust için uygulamanın arayüz dili.

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

type Catalog = (&'static str, &'static [(&'static str, &'static str)]);
type Plurals = &'static [(&'static str, &'static [&'static str])];
include!(concat!(env!("OUT_DIR"), "/i18n_catalogs.rs"));

// Türkçe kaynak dili, arayüzü başlatmayan testler için de varsayılandır.
static ACTIVE: AtomicUsize = AtomicUsize::new(TR_INDEX);
static SELECT_LOCK: Mutex<()> = Mutex::new(());

const OPTIONS: [&str; 9] = ["auto", "tr", "en", "es", "de", "pt-BR", "fr", "ru", "ja"];

pub fn option(index: i32) -> Option<&'static str> {
    OPTIONS.get(usize::try_from(index).ok()?).copied()
}

pub fn option_index(preference: &str) -> i32 {
    OPTIONS
        .iter()
        .position(|tag| *tag == preference)
        .unwrap_or(0) as i32
}

fn map_known_locale(locale: &str) -> Option<&'static str> {
    match locale
        .split(['-', '_'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "tr" => Some("tr"),
        "en" => Some("en"),
        "es" => Some("es"),
        "de" => Some("de"),
        "pt" => Some("pt-BR"),
        "fr" => Some("fr"),
        "ru" => Some("ru"),
        "ja" => Some("ja"),
        _ => None,
    }
}

pub fn map_locale(locale: &str) -> &'static str {
    map_known_locale(locale).unwrap_or("en")
}

fn select_preferred_locale<I, S>(locales: I) -> &'static str
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    locales
        .into_iter()
        .find_map(|locale| map_known_locale(locale.as_ref()))
        .unwrap_or("en")
}

#[cfg(any(windows, test))]
fn decode_double_null_utf16(buffer: &[u16]) -> Vec<String> {
    buffer
        .split(|&c| c == 0)
        .take_while(|entry| !entry.is_empty())
        .map(String::from_utf16_lossy)
        .collect()
}

pub fn resolve(preference: &str) -> &'static str {
    match OPTIONS[option_index(preference) as usize] {
        "auto" => select_preferred_locale(windows_ui_locales()),
        tag => tag,
    }
}

#[cfg(windows)]
fn windows_ui_locales() -> Vec<String> {
    use windows_sys::Win32::Globalization::{GetUserPreferredUILanguages, MUI_LANGUAGE_NAME};
    let (mut count, mut len) = (0, 0);
    // İlk çağrı UTF-16 tamponunun boyutunu, ikincisi çift-null sonlandırmalı sıralı dilleri verir.
    unsafe {
        if GetUserPreferredUILanguages(
            MUI_LANGUAGE_NAME,
            &mut count,
            std::ptr::null_mut(),
            &mut len,
        ) == 0
            || len == 0
        {
            return Vec::new();
        }
        let mut buffer = vec![0u16; len as usize];
        if GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, buffer.as_mut_ptr(), &mut len)
            == 0
        {
            return Vec::new();
        }
        let filled = &buffer[..(len as usize).min(buffer.len())];
        decode_double_null_utf16(filled)
    }
}

#[cfg(target_os = "linux")]
fn windows_ui_locales() -> Vec<String> {
    let mut locales = std::env::var("LANGUAGE")
        .unwrap_or_default()
        .split(':')
        .map(str::to_owned)
        .collect::<Vec<_>>();
    locales.extend(
        ["LC_ALL", "LC_MESSAGES", "LANG"]
            .into_iter()
            .filter_map(|key| std::env::var(key).ok()),
    );
    locales
}

#[cfg(not(any(windows, target_os = "android", target_os = "linux")))]
fn windows_ui_locales() -> Vec<String> {
    Vec::new()
}

#[cfg(target_os = "android")]
static ANDROID_LOCALES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Android: cihazın arayüz dilleri (öncelik sırasıyla), açılışta bir kez verilir.
#[cfg(target_os = "android")]
pub fn set_android_locales(locales: Vec<String>) {
    *ANDROID_LOCALES.lock().unwrap_or_else(|p| p.into_inner()) = locales;
}

#[cfg(target_os = "android")]
fn windows_ui_locales() -> Vec<String> {
    ANDROID_LOCALES
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
}

/// İlk Slint bileşeni oluşturulduktan sonra ve gösterilmeden önce çağrılır.
pub fn select(tag: &str) -> Result<(), slint::SelectBundledTranslationError> {
    let _guard = SELECT_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    slint::select_bundled_translation(tag)?;
    let index = CATALOGS
        .iter()
        .position(|catalog| catalog.0 == tag)
        .unwrap_or(TR_INDEX);
    ACTIVE.store(index, Ordering::Release);
    Ok(())
}

pub fn active() -> &'static str {
    CATALOGS[ACTIVE.load(Ordering::Acquire)].0
}

/// Metni çeviri kataloğu çıkarıcısına (`scripts/i18n-extract.py`) işaretler, çevirmez.
/// Dinamik olarak `t(&değişken)` ile çevrilen sabit metinler için kullanılır; çeviri
/// çalışma zamanında yine `t` ile yapılır, bu yüzden burada iki kez çevrilmez.
pub const fn mark(s: &'static str) -> &'static str {
    s
}

pub fn t(source: &str) -> &str {
    let index = ACTIVE.load(Ordering::Acquire);
    if index == TR_INDEX {
        return source;
    }
    let find = |catalog: Catalog| {
        catalog
            .1
            .binary_search_by_key(&source, |entry| entry.0)
            .ok()
            .map(|i| catalog.1[i].1)
    };
    find(CATALOGS[index])
        .or_else(|| {
            (index != EN_INDEX)
                .then(|| find(CATALOGS[EN_INDEX]))
                .flatten()
        })
        .unwrap_or(source)
}

pub fn tn(source: &str, n: usize) -> String {
    let index = ACTIVE.load(Ordering::Acquire);
    if index == TR_INDEX {
        return source.replace("{n}", &n.to_string());
    }
    let find = |index: usize, form| {
        let entries = PLURALS[index];
        entries
            .binary_search_by_key(&source, |entry| entry.0)
            .ok()
            .and_then(|i| entries[i].1.get(form).copied())
    };
    let form = match CATALOGS[index].0 {
        "tr" | "ja" => 0,
        "fr" | "pt-BR" => usize::from(n > 1),
        "ru" => match (n % 10, n % 100) {
            (1, m) if m != 11 => 0,
            (2..=4, m) if !(12..=14).contains(&m) => 1,
            _ => 2,
        },
        _ => usize::from(n != 1),
    };
    let text = find(index, form)
        .or_else(|| {
            (index != EN_INDEX)
                .then(|| find(EN_INDEX, usize::from(n != 1)))
                .flatten()
        })
        .unwrap_or(source);
    text.replace("{n}", &n.to_string())
}

/// Adlandırılmış yer tutucular çevirilerde yeniden sıralanabilir.
pub fn tf(source: &str, args: &[(&str, &dyn std::fmt::Display)]) -> String {
    use std::fmt::Write as _;
    let mut output = String::new();
    let mut rest = t(source);
    while let Some((prefix, after_open)) = rest.split_once('{') {
        let Some((name, after_close)) = after_open.split_once('}') else {
            break;
        };
        if let Some(next_open) = name.find('{') {
            output.push_str(prefix);
            output.push('{');
            output.push_str(&after_open[..next_open]);
            rest = &after_open[next_open..];
            continue;
        }
        output.push_str(prefix);
        if let Some((_, value)) = args.iter().find(|(key, _)| *key == name) {
            write!(output, "{value}").expect("String yazılamadı");
        } else {
            write!(output, "{{{name}}}").expect("String yazılamadı");
        }
        rest = after_close;
    }
    output.push_str(rest);
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_gorunum_dili_eslemesi() {
        for (locale, tag) in [
            ("tr-TR", "tr"),
            ("en-GB", "en"),
            ("es-MX", "es"),
            ("de-CH", "de"),
            ("PT-pt", "pt-BR"),
            ("pt_BR", "pt-BR"),
            ("fr-CA", "fr"),
            ("ru-RU", "ru"),
            ("ja-JP", "ja"),
            ("zh-CN", "en"),
            ("", "en"),
        ] {
            assert_eq!(map_locale(locale), tag, "{locale}");
            assert_eq!(resolve(tag), tag);
        }
        assert_eq!(option(-1), None);
        assert_eq!(option(9), None);
        assert_eq!(option_index("es-MX"), 0);
    }

    #[test]
    fn tercih_edilen_dil_listesi_sirayla_denenir() {
        assert_eq!(select_preferred_locale(["zh-CN", "ja-JP", "en-US"]), "ja");
        assert_eq!(select_preferred_locale(["zh-CN", "en-US", "tr-TR"]), "en");
        assert_eq!(select_preferred_locale(["zh-CN", "ko-KR"]), "en");
        assert_eq!(select_preferred_locale(Vec::<String>::new()), "en");

        let mut buf: Vec<u16> = "zh-CN\0ja-JP\0en-US\0\0".encode_utf16().collect();
        buf.extend("tr-TR\0".encode_utf16());
        assert_eq!(
            decode_double_null_utf16(&buf),
            vec!["zh-CN", "ja-JP", "en-US"]
        );
        assert!(decode_double_null_utf16(&[0, 0]).is_empty());
    }

    #[test]
    fn tf_duz_suslu_parantez_sonrasini_ikame_eder() {
        assert_eq!(tf("Durum { ek: {x}", &[("x", &42)]), "Durum { ek: 42");
        assert_eq!(tf("{a} { { {b}", &[("a", &"A"), ("b", &"B")]), "A { { B");
        assert_eq!(tf("{{x}}", &[("x", &7)]), "{7}");
        assert_eq!(tf("Açık { parantez", &[("x", &1)]), "Açık { parantez");
        assert_eq!(
            tf("{a} {missing}", &[("a", &"{b}"), ("b", &"X")]),
            "{b} {missing}"
        );
    }

    #[test]
    fn tn_turkcede_katalog_disi_metni_ingilizceye_dusurmez() {
        assert_eq!(tn("deneme {n} öğe", 3), "deneme 3 öğe");
    }
}
