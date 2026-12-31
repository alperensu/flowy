//! Yerel müzik (`provider = "local"`) ve yerel ağ cihazı müziği (`provider = "lan"`): kaynak
//! yönlendirme.
//!
//! Her akış çözümü (çalma, ön yükleme, önceden getirme, indirme) `audio_src` üzerinden geçer.
//! [`LocalFirstAudio`] bu sağlayıcıyı sarar: yerel parçalar YouTube çözümüne HİÇ gitmez, dosya
//! kitaplık üzerinden açılabiliyorsa `flowy-local:<kimlik>` akışına çözülür. Dosya yoksa ya da
//! açılamıyorsa açık bir hata döner (`NotFound`); denetleyici parçayı bir kez atlar, yeniden
//! denemez.

use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use flowy_audio::local::{self, LocalFile, LocalFiles, LocalOpenError};
use flowy_local::{LocalError, LocalLibrary};
use flowy_plugin_api::{
    AudioProvider, AudioStream, ErrorKind, ProviderError, ProviderResult, Track,
};
use flowy_store::{LAN_PROVIDER, Store};

/// Yerel parçaların sağlayıcı adı.
pub const LOCAL_PROVIDER: &str = "local";

/// Parça internetten (YouTube) değil de bu cihazın dosyalarından ya da yerel ağdaki başka bir
/// cihazdan mı geliyor? Böyle parçalar çevrimiçi çözüme, sayaçlara, Discord'a vb. girmez ve
/// ağ durumunu etkilemez.
pub fn is_local(track: &Track) -> bool {
    track.provider == LOCAL_PROVIDER || track.provider == LAN_PROVIDER
}

static LAN_AUDIO: RwLock<Option<Arc<dyn AudioProvider>>> = RwLock::new(None);

/// Yerel ağ (`lan`) parçalarını çözecek sağlayıcıyı kurar (sonuncu kurulan geçerlidir).
pub fn install_lan_audio(provider: Arc<dyn AudioProvider>) {
    *LAN_AUDIO.write().unwrap_or_else(|e| e.into_inner()) = Some(provider);
}

/// Yerel ağ sağlayıcısını kaldırır (özellik kapatıldı).
pub fn clear_lan_audio() {
    *LAN_AUDIO.write().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Yalnız `provider` hâlâ kurulu olan ise kaldırır: yerine yenisi kurulmuşsa ona dokunmaz
/// (eski hizmetin geç kapanışı yeni hizmetin sağlayıcısını silmez).
pub fn clear_lan_audio_if(provider: &Arc<dyn AudioProvider>) {
    let mut g = LAN_AUDIO.write().unwrap_or_else(|e| e.into_inner());
    if g.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, provider)) {
        *g = None;
    }
}

fn lan_audio() -> Option<Arc<dyn AudioProvider>> {
    LAN_AUDIO.read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Dosya yöneticisinden açılan parçalar yalnız bu oturumda geçerli.
#[cfg(target_os = "linux")]
static EXTERNAL: std::sync::Mutex<
    std::collections::VecDeque<(String, std::path::PathBuf, String)>,
> = std::sync::Mutex::new(std::collections::VecDeque::new());

#[cfg(target_os = "linux")]
pub fn external_track(path: &std::path::Path) -> Option<Track> {
    flowy_local::container_for_ext(path.extension()?)?;
    let file = flowy_local::open_external(path).ok()?;
    let key = flowy_local::file_key(&file)?;
    let id = format!("external-{key}");
    let mut files = EXTERNAL.lock().ok()?;
    files.retain(|(old, _, _)| old != &id);
    if files.len() >= 64 {
        files.pop_front();
    }
    files.push_back((id.clone(), path.to_path_buf(), key));
    Some(Track {
        provider: LOCAL_PROVIDER.into(),
        id,
        title: path.file_stem()?.to_string_lossy().into_owned(),
        artists: Vec::new(),
        album: None,
        duration_ms: None,
        thumbnails: Vec::new(),
        explicit: false,
        view_count: None,
    })
}

#[cfg(target_os = "linux")]
fn open_external(id: &str) -> Option<LocalFile> {
    let (_, path, key) = EXTERNAL
        .lock()
        .ok()?
        .iter()
        .find(|(key, _, _)| key == id)?
        .clone();
    let file = flowy_local::open_external(&path).ok()?;
    if flowy_local::file_key(&file)? != key {
        return None;
    }
    let len = file.metadata().ok()?.len();
    let ext = flowy_local::container_for_ext(path.extension()?)?.to_owned();
    Some(LocalFile {
        file,
        len,
        ext: Some(ext),
    })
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
        #[cfg(target_os = "linux")]
        if track_id.starts_with("external-") {
            return open_external(track_id)
                .ok_or_else(|| LocalOpenError::Missing("Yerel dosya bulunamadı".into()));
        }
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
        if track.provider == LAN_PROVIDER {
            // Never the online provider: the LAN source or a clear error.
            return match lan_audio() {
                Some(p) => p.resolve_streams(track).await,
                None => Err(ProviderError::new(
                    ErrorKind::NotFound,
                    "Yerel ağ kaynağı kapalı (cihaz bağlantısı yok)",
                )),
            };
        }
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

    fn stream_usable(&self, stream: &AudioStream) -> bool {
        self.inner.stream_usable(stream)
    }
}
