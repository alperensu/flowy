//! Kullanıcının ülkesi, Windows bölge ayarından (Ayarlar › Saat ve dil › Bölge). Ağ ya da IP
//! konumu kullanılmaz. Ayrıştırma `flowy_ytmusic::region` içinde (saf, testli).

use flowy_ytmusic::region::{country_from_locale_name, iso2_from_utf16};
use windows_sys::Win32::Globalization::{
    GEO_ISO2, GEOCLASS_NATION, GEOID_NOT_AVAILABLE, GetGeoInfoW, GetUserDefaultLocaleName,
    GetUserGeoID,
};

/// Yerel ayar adı için en büyük uzunluk (`LOCALE_NAME_MAX_LENGTH`).
const LOCALE_NAME_MAX: usize = 85;

/// ISO 3166 alfa-2 ülke kodu: önce bölge (GEOID), yoksa kullanıcı yerel ayarı ("tr-TR").
pub(crate) fn user_country() -> Option<String> {
    geo_country().or_else(locale_country)
}

fn geo_country() -> Option<String> {
    // SAFETY: parametresiz sorgu; yalnız bir tamsayı döner.
    let geo = unsafe { GetUserGeoID(GEOCLASS_NATION) };
    if geo == GEOID_NOT_AVAILABLE {
        return None;
    }
    let mut buf = [0u16; 16];
    // SAFETY: arabellek ve uzunluğu doğru; işlev en çok `buf.len()` karakter yazar.
    let n = unsafe { GetGeoInfoW(geo, GEO_ISO2, buf.as_mut_ptr(), buf.len() as i32, 0) };
    if n <= 0 {
        return None;
    }
    iso2_from_utf16(&buf[..(n as usize).min(buf.len())])
}

fn locale_country() -> Option<String> {
    let mut buf = [0u16; LOCALE_NAME_MAX];
    // SAFETY: arabellek ve uzunluğu doğru; işlev en çok `buf.len()` karakter yazar.
    let n = unsafe { GetUserDefaultLocaleName(buf.as_mut_ptr(), buf.len() as i32) };
    if n <= 0 {
        return None;
    }
    let end = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
    country_from_locale_name(&String::from_utf16_lossy(&buf[..end]))
}
