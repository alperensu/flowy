//! Telefonda QR ile eşleşme: kamera ekranı Kotlin'dedir (`QrBridge`/`ScanActivity`); bu modül
//! köprünün Rust yüzünü ve okunan metnin doğrulamasını tutar. Okunan metin GÜVENİLMEZ girdidir:
//! önce uzunluğu sınırlanır, sonra eşleşme metni ayrıştırıcısından (`PairingString::parse`)
//! geçirilir; geçmeyen hiçbir şey ağa gitmez. Metin (gizli kod içerir) asla günlüğe yazılmaz
//! ve URL olarak açılmaz.

use std::sync::{Arc, OnceLock};

use flowy_lan::wire::PairingString;

/// Okunan metin için üst sınır (bayt). Gerçek eşleşme metni ~130 karakterdir.
pub const MAX_SCANNED_BYTES: usize = 2 * 1024;

/// Tarayıcı ekranının sonucu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScanOutcome {
    /// Bir QR okundu (içeriği henüz doğrulanmadı).
    Text(String),
    /// Kullanıcı vazgeçti ya da geri döndü.
    Cancelled,
    /// Kamera izni verilmedi.
    PermissionDenied,
    /// Kamera yok ya da tarayıcı açılamadı.
    Unavailable,
}

/// Tarayıcı ekranına verilen, çevrilmiş metinler.
#[derive(Debug, Clone)]
pub struct ScanLabels {
    /// Kamera önizlemesinin üstündeki yönerge.
    pub hint: String,
    /// "Vazgeç" düğmesi.
    pub cancel: String,
}

/// Kotlin köprüsünün Rust'a sunduğu iş (`flowy-android`, JNI).
pub trait Scanner: Send + Sync {
    /// Tarayıcı ekranını açar; sonuç tam bir kez `done` ile gelir. Ekran açılamazsa `false`
    /// döner ve `done` çağrılmaz.
    fn scan(&self, labels: &ScanLabels, done: Box<dyn FnOnce(ScanOutcome) + Send>) -> bool;
}

static SCANNER: OnceLock<Arc<dyn Scanner>> = OnceLock::new();

/// Köprü bir kez kurulur (`flowy-android`).
pub fn set_scanner(s: Arc<dyn Scanner>) {
    let _ = SCANNER.set(s);
}

/// Kurulu tarayıcı (masaüstünde yok).
pub fn scanner() -> Option<Arc<dyn Scanner>> {
    SCANNER.get().cloned()
}

/// Okunan metin neden reddedildi (günlüğe yalnız bu tür yazılır).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reject {
    /// Boş.
    Empty,
    /// [`MAX_SCANNED_BYTES`] sınırını aşıyor (ayrıştırılmadan reddedilir).
    TooLong,
    /// Flowy eşleşme metni değil.
    NotPairing,
}

impl Reject {
    /// Günlük için sabit kısa ad.
    pub fn kind(self) -> &'static str {
        match self {
            Self::Empty => "bos",
            Self::TooLong => "cok-uzun",
            Self::NotPairing => "eslesme-degil",
        }
    }
}

/// Okunan QR metnini doğrular: sınır, sonra mevcut eşleşme ayrıştırıcısı. Başarıda, elle
/// yapıştırılmış gibi kullanılacak (kırpılmış) metni döndürür.
pub fn validate_scanned(text: &str) -> Result<String, Reject> {
    if text.len() > MAX_SCANNED_BYTES {
        return Err(Reject::TooLong);
    }
    let text = text.trim();
    if text.is_empty() {
        return Err(Reject::Empty);
    }
    PairingString::parse(text).ok_or(Reject::NotPairing)?;
    Ok(text.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = "flowy-pair:v1:192.168.1.20:53211:0b2f7c1e-7a53-4f6e-9a41-0123456789ab:AbCdEfGhIjKlMnOpQrStUvWxYz0123456789_-AbCdE:12345678";

    #[test]
    fn a_real_pairing_string_passes_and_is_trimmed() {
        assert_eq!(validate_scanned(GOOD).as_deref(), Ok(GOOD));
        assert_eq!(
            validate_scanned(&format!("  {GOOD}\n")).as_deref(),
            Ok(GOOD)
        );
    }

    #[test]
    fn garbage_is_rejected() {
        for bad in [
            "https://example.com/flowy-pair:v1:x",
            "hello",
            "flowy-pair:v1:",
            "flowy-pair:v2:192.168.1.20:5:x:y:z",
            &format!("{GOOD}:extra"),
            &GOOD.replace("12345678", "1234567"),
        ] {
            assert_eq!(validate_scanned(bad), Err(Reject::NotPairing), "{bad}");
        }
        assert_eq!(validate_scanned(""), Err(Reject::Empty));
        assert_eq!(validate_scanned("  \n"), Err(Reject::Empty));
    }

    #[test]
    fn too_long_input_is_rejected_before_parsing() {
        // Geçerli bir metnin ardına dolgu: ayrıştırılsaydı da geçmezdi, ama sınır önce gelir.
        let long = format!("{GOOD}{}", "A".repeat(MAX_SCANNED_BYTES));
        assert_eq!(validate_scanned(&long), Err(Reject::TooLong));
        assert_eq!(
            validate_scanned(&"x".repeat(MAX_SCANNED_BYTES + 1)),
            Err(Reject::TooLong)
        );
        // Sınırın tam değeri uzunluk denetiminden geçer, ayrıştırıcıda elenir.
        assert_eq!(
            validate_scanned(&"x".repeat(MAX_SCANNED_BYTES)),
            Err(Reject::NotPairing)
        );
    }

    #[test]
    fn reject_kinds_never_contain_input() {
        for r in [Reject::Empty, Reject::TooLong, Reject::NotPairing] {
            assert!(!r.kind().contains("flowy-pair"));
        }
    }
}
