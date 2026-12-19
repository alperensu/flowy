//! Yerel müzik (`provider = "local"`): kaynak yönlendirme.
//!
//! Her akış çözümü (çalma, ön yükleme, önceden getirme, indirme) `audio_src` üzerinden geçer.
//! [`LocalFirstAudio`] bu sağlayıcıyı sarar: yerel parçalar YouTube çözümüne HİÇ gitmez, dosya
//! kitaplık üzerinden açılabiliyorsa `flowy-local:<kimlik>` akışına çözülür. Dosya yoksa ya da
//! açılamıyorsa açık bir hata döner (`NotFound`); denetleyici parçayı bir kez atlar, yeniden
//! denemez.

use std::sync::Arc;

use async_trait::async_trait;
use flowy_audio::local::{self, LocalFile, LocalFiles, LocalOpenError};
use flowy_local::{LocalError, LocalLibrary};
use flowy_plugin_api::{
    AudioProvider, AudioStream, ErrorKind, ProviderError, ProviderResult, Track,
};
use flowy_store::Store;

/// Yerel parçaların sağlayıcı adı.
pub const LOCAL_PROVIDER: &str = "local";

/// Parça yerel kitaplıktan mı?
pub fn is_local(track: &Track) -> bool {
    track.provider == LOCAL_PROVIDER
}

/// Mağazadan açılan yerel kitaplık üzerinden dosya açar.
pub struct LibraryFiles {
    lib: LocalLibrary,
}

impl LibraryFiles {
    pub fn new(store: Store) -> Self {
        // Yalnız `open_track` kullanılır: kapak önbelleği klasörü gerekmez.
        Self {
            lib: LocalLibrary::new(store, std::path::PathBuf::new()),
        }
    }
}

impl LocalFiles for LibraryFiles {
    fn open(&self, track_id: &str) -> Result<LocalFile, LocalOpenError> {
        match self.lib.open_track(track_id) {
            Ok(o) => Ok(LocalFile {
                file: o.file,
                len: o.len,
                ext: Some(o.container).filter(|c| !c.is_empty()),
            }),
            Err(LocalError::UnknownTrack) => {
                Err(LocalOpenError::Missing("Yerel parça kitaplıkta yok".into()))
            }
            Err(LocalError::Unavailable) => Err(LocalOpenError::Missing(
                "Yerel dosya bulunamadı (taşınmış ya da silinmiş olabilir)".into(),
            )),
            Err(e) => Err(LocalOpenError::Failed(format!(
                "Yerel dosya açılamadı: {e}"
            ))),
        }
    }
}

/// Yerel parçaları önce yakalayan sağlayıcı sarmalayıcısı.
pub struct LocalFirstAudio {
    inner: Arc<dyn AudioProvider>,
    files: Arc<dyn LocalFiles>,
}

impl LocalFirstAudio {
    pub fn new(inner: Arc<dyn AudioProvider>, files: Arc<dyn LocalFiles>) -> Self {
        Self { inner, files }
    }
}

#[async_trait]
impl AudioProvider for LocalFirstAudio {
    fn id(&self) -> &str {
        self.inner.id()
    }

    async fn resolve_streams(&self, track: &Track) -> ProviderResult<Vec<AudioStream>> {
        if !is_local(track) {
            return self.inner.resolve_streams(track).await;
        }
        let files = self.files.clone();
        let id = track.id.clone();
        // Dosya açmak engelleyicidir: denetleyicinin çalışanında yapılmaz.
        let opened = tokio::task::spawn_blocking(move || files.open(&id).map(|f| (f.len, f.ext)))
            .await
            .map_err(|_| ProviderError::new(ErrorKind::Internal, "Yerel dosya açma işi çöktü"))?;
        match opened {
            Ok((len, ext)) => Ok(vec![local::stream_for(&track.id, len, ext.as_deref())]),
            Err(LocalOpenError::Missing(m)) => Err(ProviderError::new(ErrorKind::NotFound, m)),
            Err(LocalOpenError::Failed(m)) => Err(ProviderError::new(ErrorKind::Unavailable, m)),
        }
    }
}
