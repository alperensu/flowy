//! Slint ve Rust için uygulamanın arayüz dili.

use std::sync::atomic::{AtomicUsize, Ordering};

type Catalog = (&'static str, &'static [(&'static str, &'static str)]);
type Plurals = &'static [(&'static str, &'static [&'static str])];
include!(concat!(env!("OUT_DIR"), "/i18n_catalogs.rs"));

// Türkçe kaynak dili, arayüzü başlatmayan testler için de varsayılandır.
static ACTIVE: AtomicUsize = AtomicUsize::new(0);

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

pub fn map_locale(locale: &str) -> &'static str {
    match locale
        .split(['-', '_'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "tr" => "tr",
        "es" => "es",
        "de" => "de",
        "pt" => "pt-BR",
        "fr" => "fr",
        "ru" => "ru",
        "ja" => "ja",
        _ => "en",
    }
}

pub fn resolve(preference: &str) -> &'static str {
    match OPTIONS[option_index(preference) as usize] {
        "auto" => map_locale(&windows_ui_locale()),
        tag => tag,
    }
}

#[cfg(windows)]
fn windows_ui_locale() -> String {
    use windows_sys::Win32::Globalization::{GetUserPreferredUILanguages, MUI_LANGUAGE_NAME};
    let (mut count, mut len) = (0, 0);
    // İlk çağrı UTF-16 tamponunun boyutunu, ikincisi sıralı kullanıcı arayüzü dillerini verir.
    unsafe {
        if GetUserPreferredUILanguages(
            MUI_LANGUAGE_NAME,
            &mut count,
            std::ptr::null_mut(),
            &mut len,
        ) == 0
        {
            return String::new();
        }
        let mut buffer = vec![0u16; len as usize];
        if GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, buffer.as_mut_ptr(), &mut len)
            == 0
        {
            return String::new();
        }
        String::from_utf16_lossy(buffer.split(|c| *c == 0).next().unwrap_or_default())
    }
}

#[cfg(not(windows))]
fn windows_ui_locale() -> String {
    String::new()
}

/// İlk Slint bileşeni oluşturulduktan sonra ve gösterilmeden önce çağrılır.
pub fn select(tag: &str) -> Result<(), slint::SelectBundledTranslationError> {
    slint::select_bundled_translation(tag)?;
    let index = CATALOGS
        .iter()
        .position(|catalog| catalog.0 == tag)
        .unwrap_or(0);
    ACTIVE.store(index, Ordering::Relaxed);
    Ok(())
}

pub fn active() -> &'static str {
    CATALOGS[ACTIVE.load(Ordering::Relaxed)].0
}

pub fn t(source: &str) -> &str {
    let index = ACTIVE.load(Ordering::Relaxed);
    if index == 0 {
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
        .or_else(|| find(CATALOGS[1]))
        .unwrap_or(source)
}

pub fn tn(source: &str, n: usize) -> String {
    let index = ACTIVE.load(Ordering::Relaxed);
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
        .or_else(|| find(1, usize::from(n != 1)))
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
}
