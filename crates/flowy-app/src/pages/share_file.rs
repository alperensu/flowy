//! Arkadaşa paylaşım dosyası (`.flowy-share`): ayar bayrağı, metinler ve dışa aktarma planı.
//! Dosya biçimi ve doğrulama `flowy_import::share_file` içindedir; burada yalnız arayüz
//! tarafının saf parçaları durur (menü bayrağı, kullanıcıya gösterilen özetler, hata metni).

use std::sync::atomic::{AtomicBool, Ordering};

use flowy_import::share_file::{ExportOutcome, ShareError};

use crate::i18n::{t, tf};

/// Ayar anahtarı (varsayılan kapalı).
pub const SETTING_KEY: &str = "sharing.file_export_enabled";

/// Önerilen dosya adı (kaydet penceresinde).
pub const SUGGESTED_NAME: &str = "Flowy-paylasim.flowy-share";

static EXPORT_ON: AtomicBool = AtomicBool::new(false);

/// "Arkadaşa gönder" menü girişleri gösterilsin mi.
pub fn export_enabled() -> bool {
    EXPORT_ON.load(Ordering::Relaxed)
}

pub fn set_export_enabled(on: bool) {
    EXPORT_ON.store(on, Ordering::Relaxed);
}

/// Dosyayı okurken ya da yazarken çıkan hatanın sakin Türkçe metni.
pub fn error_text(e: &ShareError) -> String {
    match e {
        ShareError::TooLarge => t("Dosya çok büyük (en fazla 1 MB)."),
        ShareError::Unreadable => t("Dosya okunamadı."),
        ShareError::Malformed => t("Bu dosya bir Flowy paylaşım dosyası değil ya da bozuk."),
        ShareError::UnsupportedVersion => {
            t("Bu dosya Flowy’nin daha yeni bir sürümüyle hazırlanmış. Flowy’yi güncelle.")
        }
        ShareError::Empty => t("Dosyada şarkı yok."),
        ShareError::TooManyEntries => t("Dosyada çok fazla şarkı var (en fazla 1000)."),
        ShareError::InvalidId => t("Dosyada geçersiz bir şarkı kimliği var."),
        ShareError::InvalidText => t("Dosyadaki bir metin geçersiz ya da çok uzun."),
        ShareError::NothingToShare => t("Paylaşılabilir şarkı yok."),
    }
    .to_string()
}

/// Kayıttan sonra gösterilen özet: kaç şarkı yazıldı, kaçı dışarıda kaldı.
pub fn saved_text(out: &ExportOutcome) -> String {
    let n = out.file.entries.len();
    let left = out.omitted + out.over_limit;
    if left == 0 {
        tf("Paylaşım dosyası kaydedildi ({n} şarkı)", &[("n", &n)])
    } else {
        tf(
            "Paylaşım dosyası kaydedildi ({n} şarkı); {left} şarkı dosyaya alınamadı",
            &[("n", &n), ("left", &left)],
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flowy_import::share_file::{ShareEntry, ShareFile, ShareKind};

    fn outcome(n: usize, omitted: usize, over: usize) -> ExportOutcome {
        ExportOutcome {
            file: ShareFile {
                format: "flowy-share".into(),
                schema_version: 1,
                kind: ShareKind::Playlist,
                title: "L".into(),
                entries: (0..n)
                    .map(|_| ShareEntry {
                        video_id: "aaaaaaaaaaa".into(),
                        title: String::new(),
                        artists: vec![],
                        duration_ms: None,
                    })
                    .collect(),
            },
            omitted,
            over_limit: over,
        }
    }

    #[test]
    fn export_is_off_by_default() {
        assert!(!export_enabled());
    }

    #[test]
    fn saved_text_reports_left_out_tracks() {
        assert_eq!(
            saved_text(&outcome(3, 0, 0)),
            "Paylaşım dosyası kaydedildi (3 şarkı)"
        );
        assert_eq!(
            saved_text(&outcome(3, 2, 1)),
            "Paylaşım dosyası kaydedildi (3 şarkı); 3 şarkı dosyaya alınamadı"
        );
    }

    #[test]
    fn every_error_has_calm_turkish_text() {
        for e in [
            ShareError::TooLarge,
            ShareError::Unreadable,
            ShareError::Malformed,
            ShareError::UnsupportedVersion,
            ShareError::Empty,
            ShareError::TooManyEntries,
            ShareError::InvalidId,
            ShareError::InvalidText,
            ShareError::NothingToShare,
        ] {
            let text = error_text(&e);
            assert!(text.ends_with('.'), "{text}");
        }
    }
}
