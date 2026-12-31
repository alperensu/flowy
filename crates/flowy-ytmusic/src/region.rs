//! Kullanıcının ülkesi: Windows bölge ayarından gelen kodun ayrıştırılması ve ana sayfadaki
//! "<Ülke>'de popüler" başlığı için Türkçe ülke adları. Ağ ya da IP konumu kullanılmaz;
//! Windows çağrıları uygulamada (`system::region`), burada yalnız saf işlevler var.

use crate::client::{DEFAULT_REGION, locale_for};

/// Bilinen ülkeler: ISO 3166 alfa-2 kodu, Türkçe adı ve bulunma hâli (ünlü uyumu ve sert
/// ünsüz benzeşmesi elle yazıldı: Türkiye'de, Almanya'da, Irak'ta, İsveç'te).
const COUNTRIES: &[(&str, &str, &str)] = &[
    ("TR", "Türkiye", "Türkiye'de"),
    ("AZ", "Azerbaycan", "Azerbaycan'da"),
    ("CY", "Kıbrıs", "Kıbrıs'ta"),
    ("DE", "Almanya", "Almanya'da"),
    ("AT", "Avusturya", "Avusturya'da"),
    ("CH", "İsviçre", "İsviçre'de"),
    ("NL", "Hollanda", "Hollanda'da"),
    ("BE", "Belçika", "Belçika'da"),
    ("FR", "Fransa", "Fransa'da"),
    ("GB", "Birleşik Krallık", "Birleşik Krallık'ta"),
    ("IE", "İrlanda", "İrlanda'da"),
    ("IT", "İtalya", "İtalya'da"),
    ("ES", "İspanya", "İspanya'da"),
    ("PT", "Portekiz", "Portekiz'de"),
    ("SE", "İsveç", "İsveç'te"),
    ("NO", "Norveç", "Norveç'te"),
    ("DK", "Danimarka", "Danimarka'da"),
    ("FI", "Finlandiya", "Finlandiya'da"),
    ("PL", "Polonya", "Polonya'da"),
    ("GR", "Yunanistan", "Yunanistan'da"),
    ("BG", "Bulgaristan", "Bulgaristan'da"),
    ("RO", "Romanya", "Romanya'da"),
    ("RU", "Rusya", "Rusya'da"),
    ("UA", "Ukrayna", "Ukrayna'da"),
    ("GE", "Gürcistan", "Gürcistan'da"),
    ("KZ", "Kazakistan", "Kazakistan'da"),
    ("IQ", "Irak", "Irak'ta"),
    ("SA", "Suudi Arabistan", "Suudi Arabistan'da"),
    (
        "AE",
        "Birleşik Arap Emirlikleri",
        "Birleşik Arap Emirlikleri'nde",
    ),
    ("EG", "Mısır", "Mısır'da"),
    ("US", "ABD", "ABD'de"),
    ("CA", "Kanada", "Kanada'da"),
    ("MX", "Meksika", "Meksika'da"),
    ("BR", "Brezilya", "Brezilya'da"),
    ("AR", "Arjantin", "Arjantin'de"),
    ("JP", "Japonya", "Japonya'da"),
    ("KR", "Güney Kore", "Güney Kore'de"),
    ("IN", "Hindistan", "Hindistan'da"),
    ("AU", "Avustralya", "Avustralya'da"),
];

/// Ülke tablosunda olmayan bölgeler için başlık.
pub const UNKNOWN_PLACE: &str = "Ülkende";

fn entry(code: &str) -> Option<&'static (&'static str, &'static str, &'static str)> {
    let code = code.trim().to_ascii_uppercase();
    COUNTRIES.iter().find(|(c, ..)| *c == code)
}

/// Ülkenin Türkçe adı (tabloda yoksa `None`).
pub fn country_name(code: &str) -> Option<&'static str> {
    entry(code).map(|e| e.1)
}

/// Bulunma hâli: "Türkiye'de", "Almanya'da"; bilinmeyen ülkede [`UNKNOWN_PLACE`].
pub fn place(code: &str) -> &'static str {
    entry(code).map(|e| e.2).unwrap_or(UNKNOWN_PLACE)
}

/// Ana sayfadaki ülke rafının başlığı: "Türkiye'de popüler".
pub fn popular_title(code: &str) -> String {
    format!("{} popüler", place(code))
}

/// Ülke rafı başlığının ülkeden sonraki kısmı: "Almanya'da yükselenler" → "yükselenler".
/// Başlık bilinen bir ülkeyle başlamıyorsa `None`.
pub fn without_place(title: &str) -> Option<&str> {
    COUNTRIES
        .iter()
        .map(|e| e.2)
        .chain([UNKNOWN_PLACE])
        .find_map(|p| title.strip_prefix(p)?.strip_prefix(' '))
}

/// Ülke listeleri alınamazsa kullanılan yedek arama sorgusu ("Türkiye top 50").
pub fn fallback_query(code: &str) -> String {
    let name = country_name(code).unwrap_or("Global");
    format!("{name} top 50")
}

/// `GetGeoInfoW(GEO_ISO2)` çıktısından (sonda NUL olabilir) iki harfli ülke kodu.
pub fn iso2_from_utf16(buf: &[u16]) -> Option<String> {
    let end = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
    let s = String::from_utf16(&buf[..end]).ok()?;
    is_iso2(&s).then(|| s.to_ascii_uppercase())
}

/// Yerel ayar adından ülke kodu: "tr-TR" → "TR", "zh-Hans-CN" → "CN". Bölge parçası
/// yoksa (`"tr"`) ya da sayısal bölge ise (`"es-419"`) `None`.
pub fn country_from_locale_name(name: &str) -> Option<String> {
    let name = name.split('_').next().unwrap_or(name);
    name.split('-')
        .skip(1)
        .find(|p| is_iso2(p))
        .map(|p| p.to_ascii_uppercase())
}

fn is_iso2(s: &str) -> bool {
    s.len() == 2 && s.chars().all(|c| c.is_ascii_alphabetic())
}

/// İstemcinin kullanacağı bölge: algılanan kod sağlayıcıda geçerliyse o, değilse
/// [`DEFAULT_REGION`]. Başlangıcı hiçbir zaman başarısız kılmaz.
pub fn resolve_region(detected: Option<&str>) -> String {
    detected
        .map(|c| c.trim().to_ascii_uppercase())
        .filter(|c| locale_for(c).is_ok())
        .unwrap_or_else(|| DEFAULT_REGION.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_use_turkish_locative() {
        assert_eq!(popular_title("TR"), "Türkiye'de popüler");
        assert_eq!(popular_title("de"), "Almanya'da popüler");
        assert_eq!(popular_title("IQ"), "Irak'ta popüler");
        assert_eq!(popular_title("SE"), "İsveç'te popüler");
        assert_eq!(popular_title("US"), "ABD'de popüler");
        assert_eq!(popular_title("ZZ"), "Ülkende popüler");
        for code in ["TR", "GB", "AE", "ZZ"] {
            assert_eq!(without_place(&popular_title(code)), Some("popüler"));
        }
        assert_eq!(without_place("Popüler listeler"), None);
        assert_eq!(without_place("Türkiye'den yeniler"), None);
        assert_eq!(fallback_query("TR"), "Türkiye top 50");
        assert_eq!(fallback_query("ZZ"), "Global top 50");
    }

    #[test]
    fn every_table_country_is_valid_in_provider() {
        for (code, ..) in COUNTRIES {
            assert!(locale_for(code).is_ok(), "{code}");
        }
    }

    #[test]
    fn parses_windows_geo_and_locale_names() {
        let w = |s: &str| s.encode_utf16().chain([0, 0]).collect::<Vec<u16>>();
        assert_eq!(iso2_from_utf16(&w("TR")).as_deref(), Some("TR"));
        assert_eq!(iso2_from_utf16(&w("de")).as_deref(), Some("DE"));
        assert_eq!(iso2_from_utf16(&w("TUR")), None);
        assert_eq!(iso2_from_utf16(&[0, 0]), None);
        assert_eq!(country_from_locale_name("tr-TR").as_deref(), Some("TR"));
        assert_eq!(
            country_from_locale_name("zh-Hans-CN").as_deref(),
            Some("CN")
        );
        assert_eq!(
            country_from_locale_name("de-DE_phoneb").as_deref(),
            Some("DE")
        );
        assert_eq!(country_from_locale_name("es-419"), None);
        assert_eq!(country_from_locale_name("tr"), None);
    }

    #[test]
    fn region_falls_back_to_default() {
        assert_eq!(resolve_region(Some("de")), "DE");
        assert_eq!(resolve_region(Some("XX")), DEFAULT_REGION);
        assert_eq!(resolve_region(None), DEFAULT_REGION);
    }
}
