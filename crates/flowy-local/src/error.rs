use std::io;

/// Why a local file could not be reached or read.
#[derive(Debug, thiserror::Error)]
pub enum LocalError {
    #[error("güvensiz yol reddedildi: {0}")]
    UnsafePath(&'static str),
    #[error("kitaplık klasörü bulunamadı ya da klasör değil")]
    BadRoot,
    #[error("parça bulunamadı")]
    UnknownTrack,
    #[error("dosya şu an erişilebilir değil (taşınmış ya da silinmiş olabilir)")]
    Unavailable,
    #[error("dosya okunamadı: {0}")]
    Io(#[from] io::Error),
}
