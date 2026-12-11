//! Typed errors. Display strings are user-visible, so they are Turkish.

use std::io;

/// Every failure the updater can report to the UI.
#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    /// The embedded public key is the placeholder or cannot be parsed.
    #[error("Güncelleme imza anahtarı yapılandırılmadı")]
    KeyNotConfigured,
    /// An embedded key is on the revoked list.
    #[error("Güncelleme imza anahtarı iptal edilmiş; güncelleme reddedildi")]
    KeyRevoked,
    /// Connection, TLS or timeout failure.
    #[error("Güncelleme sunucusuna ulaşılamadı: {0}")]
    Network(String),
    /// GitHub rate limit hit (HTTP 403/429).
    #[error("GitHub istek sınırına ulaşıldı; güncelleme denetimi daha sonra yinelenecek")]
    RateLimited {
        /// Unix time at which the limit resets, if GitHub said so.
        reset_unix: Option<u64>,
        /// `Retry-After` in seconds (secondary rate limit), if sent.
        retry_after_secs: Option<u64>,
    },
    /// Any other non-success status code.
    #[error("Güncelleme sunucusu beklenmeyen bir yanıt verdi (HTTP {0})")]
    HttpStatus(u16),
    /// The release JSON is malformed or has an unusable tag.
    #[error("Sürüm bilgisi okunamadı: {0}")]
    InvalidMetadata(String),
    /// A URL (initial or a redirect hop) failed the scheme/host allowlist.
    #[error("İzin verilmeyen indirme adresi reddedildi: {0}")]
    DisallowedUrl(String),
    /// The release has no installer asset with the expected name.
    #[error("Sürümde Windows kurulum dosyası bulunamadı ({0})")]
    InstallerMissing(String),
    /// The release has no `.sig` asset for the installer.
    #[error("Kurulum dosyasının imzası bulunamadı; güncelleme reddedildi")]
    SignatureMissing,
    /// The signature does not verify against the embedded key.
    #[error("Güncelleme imzası geçersiz; indirilen dosya silindi")]
    SignatureInvalid,
    /// The signature is valid but was made for a different file name/version.
    #[error("İmza bu sürümün kurulum dosyasına ait değil; indirilen dosya silindi")]
    SignatureWrongFile,
    /// SHA-256 digest published by GitHub does not match.
    #[error("Kurulum dosyasının SHA-256 özeti uyuşmuyor; indirilen dosya silindi")]
    HashMismatch,
    /// Declared or streamed size exceeds the cap.
    #[error("Dosya izin verilen boyutu aşıyor (en fazla {limit} bayt)")]
    TooLarge {
        /// Cap that was exceeded, in bytes.
        limit: u64,
    },
    /// Streamed size differs from the size GitHub announced.
    #[error("İndirilen dosyanın boyutu beklenenle uyuşmuyor")]
    SizeMismatch,
    /// The progress callback asked to stop.
    #[error("İndirme iptal edildi")]
    Cancelled,
    /// Local file system failure.
    #[error("Güncelleme dosyası yazılamadı: {0}")]
    Io(#[from] io::Error),
    /// The installer process could not be started.
    #[error("Kurulum başlatılamadı: {0}")]
    Launch(String),
    /// The installer asked for administrator rights. Flowy installs per-user,
    /// so this is never elevated automatically.
    #[error("Güncelleme yönetici izni istiyor; Flowy'yi siteden yeniden indir")]
    ElevationRequired,
    /// Portable copy: self-update is not available.
    #[error("Taşınabilir sürümde otomatik güncelleme yok; yeni sürümü GitHub sayfasından indir.")]
    PortableUnsupported,
    /// `data_dir` is not a per-user location (or `updates` is a link).
    #[error(
        "Güncelleme klasörü kullanıcı profilinin dışında ya da bir bağlantı; güvenlik nedeniyle reddedildi"
    )]
    InvalidDataDir,
    /// Launching installers is only implemented on Windows.
    #[error("Otomatik kurulum yalnızca Windows'ta destekleniyor")]
    Unsupported,
}

/// Crate-wide result alias.
pub type Result<T> = std::result::Result<T, UpdateError>;

/// Caps an untrusted or third-party message before it reaches the UI.
pub(crate) fn short(msg: impl AsRef<str>) -> String {
    const MAX: usize = 200;
    let clean: String = msg
        .as_ref()
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    match clean.char_indices().nth(MAX) {
        Some((i, _)) => format!("{}…", &clean[..i]),
        None => clean,
    }
}
