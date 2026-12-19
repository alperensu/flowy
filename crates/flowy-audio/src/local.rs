//! Yerel dosya girdisi: tam, aranabilir bir dosya tutamacı (ağ yok, önbellek yok).
//!
//! Çalma katmanı yerel parçaları `flowy-local:<parça kimliği>` adresli bir [`AudioStream`] ile
//! alır; adresin yolla ilgisi yoktur, yalnız kitaplık kimliğini taşır. Motor dosyayı
//! [`LocalFiles::open`] ile (kitaplığın güvenli, tutamaç tabanlı açışıyla) açar. Her açış kendi
//! tutamacını ve konumunu kullanır; böylece geçiş (crossfade), yeniden açma ve ön yükleme aynı
//! dosyada birbirinin okuma konumunu bozmaz.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::{Arc, RwLock};

use flowy_plugin_api::{AudioCodec, AudioStream};
use symphonia::core::io::MediaSource;

/// Yerel parça akışlarının adres öneki.
pub const URL_PREFIX: &str = "flowy-local:";

/// Açılmış yerel dosya.
#[derive(Debug)]
pub struct LocalFile {
    pub file: File,
    /// Açılan dosyanın bayt uzunluğu.
    pub len: u64,
    /// Biçim ipucu (`mp3`, `flac`, `m4a`, `ogg`, `opus`, `wav`); yalnız ipucudur, içerik yoklanır.
    pub ext: Option<String>,
}

/// Yerel parça açılamadı.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LocalOpenError {
    /// Dosya yok, kayıp ya da kitaplıkta tanınmıyor.
    #[error("{0}")]
    Missing(String),
    /// Dosya var ama açılamadı (erişim, güvensiz yol...).
    #[error("{0}")]
    Failed(String),
}

/// Kitaplık kimliğinden dosya açan kaynak (kitaplık katmanı gerçekler).
pub trait LocalFiles: Send + Sync {
    fn open(&self, track_id: &str) -> Result<LocalFile, LocalOpenError>;
}

static INSTALLED: RwLock<Option<Arc<dyn LocalFiles>>> = RwLock::new(None);

/// Süreç genelindeki yerel dosya kaynağını kurar (sonuncu kurulan geçerlidir).
pub fn install(files: Arc<dyn LocalFiles>) {
    *INSTALLED.write().unwrap_or_else(|e| e.into_inner()) = Some(files);
}

/// Kurulu yerel dosya kaynağı.
pub fn installed() -> Option<Arc<dyn LocalFiles>> {
    INSTALLED.read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Yerel parça için akış tanımı.
pub fn stream_for(track_id: &str, len: u64, ext: Option<&str>) -> AudioStream {
    AudioStream {
        url: format!("{URL_PREFIX}{track_id}"),
        codec: AudioCodec::Other(ext.unwrap_or("local").to_string()),
        bitrate: 0,
        content_length: Some(len),
        expires_at: None,
        loudness_db: None,
        headers: Vec::new(),
    }
}

/// `url` yerel bir akışsa parça kimliği.
pub fn track_id_of(url: &str) -> Option<&str> {
    url.strip_prefix(URL_PREFIX).filter(|id| !id.is_empty())
}

#[cfg(windows)]
fn read_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    std::os::windows::fs::FileExt::seek_read(file, buf, offset)
}

#[cfg(unix)]
fn read_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(file, buf, offset)
}

/// Konumsal okuyan, kendi imleci olan aranabilir dosya kaynağı.
pub struct FileSource {
    file: Arc<File>,
    pos: u64,
    len: u64,
}

impl FileSource {
    pub fn new(file: File, len: u64) -> Self {
        Self {
            file: Arc::new(file),
            pos: 0,
            len,
        }
    }
}

impl Read for FileSource {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.len || buf.is_empty() {
            return Ok(0);
        }
        let want = buf
            .len()
            .min((self.len - self.pos).min(usize::MAX as u64) as usize);
        let n = loop {
            match read_at(&self.file, &mut buf[..want], self.pos) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                other => break other?,
            }
        };
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for FileSource {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let target = match to {
            SeekFrom::Start(p) => Some(p),
            SeekFrom::End(d) => self.len.checked_add_signed(d),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
        };
        match target {
            Some(p) => {
                self.pos = p;
                Ok(p)
            }
            None => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "negatif okuma konumu",
            )),
        }
    }
}

impl MediaSource for FileSource {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        Some(self.len)
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    #[test]
    fn url_carries_only_the_id() {
        let s = stream_for("abc-123", 10, Some("mp3"));
        assert_eq!(s.url, "flowy-local:abc-123");
        assert_eq!(track_id_of(&s.url), Some("abc-123"));
        assert_eq!(track_id_of("https://x/y"), None);
        assert_eq!(track_id_of("flowy-local:"), None);
    }

    #[test]
    fn sources_keep_independent_positions() {
        let mut f = tempfile::tempfile().unwrap();
        f.write_all(b"0123456789").unwrap();
        let shared = Arc::new(f);
        let make = || FileSource {
            file: shared.clone(),
            pos: 0,
            len: 10,
        };
        let (mut a, mut b) = (make(), make());
        let mut buf = [0u8; 4];
        a.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"0123");
        b.seek(SeekFrom::Start(6)).unwrap();
        b.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"6789");
        a.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"4567");
        assert_eq!(a.seek(SeekFrom::End(-1)).unwrap(), 9);
        assert!(a.seek(SeekFrom::End(-11)).is_err());
        assert_eq!(a.read(&mut buf).unwrap(), 1);
        assert_eq!(a.read(&mut buf).unwrap(), 0);
    }
}
