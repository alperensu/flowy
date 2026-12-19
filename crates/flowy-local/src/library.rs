//! The handle the rest of the app uses: root management, scanning, safe track opening.

use std::collections::HashSet;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use flowy_plugin_api::Track;
use flowy_store::{LocalRoot, Store};

use crate::access::{self, RootHandle};
use crate::cover;
use crate::error::LocalError;
use crate::scanner::{self, ScanOptions, ScanProgress, ScanReport};

/// An opened local file: the handle plus facts the player needs.
#[derive(Debug)]
pub struct OpenedTrack {
    pub file: File,
    /// Length in bytes of the opened file.
    pub len: u64,
    /// `mp3`, `flac`, `m4a`, `ogg`, `opus` or `wav`.
    pub container: String,
    pub root_id: String,
    /// The file system's id of the opened handle (volume + file id), when it has one.
    pub file_key: Option<String>,
    /// Modification time (ms since the epoch) read from the opened handle.
    pub mtime_ms: i64,
}

/// The file-system id a scan records for an open file (tests build index rows with it).
#[doc(hidden)]
pub fn file_key(file: &std::fs::File) -> Option<String> {
    crate::access::file_key_of(file)
}

#[derive(Clone)]
pub struct LocalLibrary {
    store: Store,
    cache_dir: PathBuf,
    /// Roots being scanned right now: one scan per root at a time.
    scanning: Arc<Mutex<HashSet<String>>>,
}

struct ScanGuard {
    set: Arc<Mutex<HashSet<String>>>,
    root_id: String,
}

impl Drop for ScanGuard {
    fn drop(&mut self) {
        self.set
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.root_id);
    }
}

/// Kök ekleme/kaldırma ile kalıcı klasör izninin bırakılması tek kilit altında yürür: eşzamanlı iki
/// "aynı klasörü ekle" ya da "ekle + kaldır" birbirinin izni bırakmasına yol açamaz.
static ROOTS_LOCK: Mutex<()> = Mutex::new(());

impl LocalLibrary {
    /// Aynı ağaç adresini kullanan kök kalmadıysa izni bırakır (`ROOTS_LOCK` altında çağrılır).
    fn release_grant_if_unused(&self, uri: &str) {
        let in_use = self
            .store
            .local_roots()
            .map(|roots| roots.iter().any(|r| r.path == uri))
            // Okunamıyorsa izni koru: yanlışlıkla bırakmak veri kaybettirir, tutmak zarar vermez.
            .unwrap_or(true);
        if !in_use && let Some(provider) = crate::saf::provider() {
            provider.release(uri);
        }
    }

    /// `cache_dir` holds the cover thumbnails (created on demand).
    pub fn new(store: Store, cache_dir: impl Into<PathBuf>) -> Self {
        Self {
            store,
            cache_dir: cache_dir.into(),
            scanning: Arc::default(),
        }
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn cache_dir(&self) -> &Path {
        &self.cache_dir
    }

    /// Registers a folder after canonicalising it. Refused when it is a device path, not a
    /// folder, or the same as / inside / above an existing root.
    pub fn add_root(&self, path: &Path, display_name: Option<&str>) -> anyhow::Result<LocalRoot> {
        if let Some(uri) = path.to_str().filter(|p| crate::saf::is_saf(p)) {
            // Sağlayıcı sorguları (yavaş/takılı olabilir) kilidin DIŞINDA; kilit yalnız kısa kayıt ve
            // izin kararını sıralar.
            let probe = self.probe_saf_root(uri, display_name);
            let _guard = ROOTS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let res = probe.and_then(|name| self.add_saf_root(uri, &name));
            if res.is_err() {
                // Reddedilen klasör (iç içe, izin yok): seçicinin aldığı kalıcı izin tutulmaz,
                // ama başka bir kök aynı ağacı kullanıyorsa (eşzamanlı ekleme) dokunulmaz.
                self.release_grant_if_unused(uri);
            }
            return res;
        }
        let canon = access::canonical_root(path)?;
        let canon_str = canon.to_string_lossy().into_owned();
        let name = display_name
            .map(str::to_owned)
            .filter(|n| !n.trim().is_empty())
            .or_else(|| canon.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_else(|| canon_str.clone());
        let identity = access::dir_identity(&canon)?;
        let id = uuid::Uuid::new_v4().to_string();
        self.store
            .add_local_root(&id, &canon_str, &name, Some(&identity))
    }

    /// SAF klasörünün erişimini ve görünen adını sağlayıcıdan sorar (kilitsiz).
    fn probe_saf_root(&self, uri: &str, display_name: Option<&str>) -> anyhow::Result<String> {
        let provider = crate::saf::provider()
            .ok_or_else(|| anyhow::anyhow!("bu cihazda klasör erişimi (SAF) kurulu değil"))?;
        provider
            .root_status(uri)
            .map_err(|_| anyhow::anyhow!("klasöre erişim izni yok"))?;
        Ok(display_name
            .map(str::to_owned)
            .filter(|n| !n.trim().is_empty())
            .or_else(|| provider.root_name(uri))
            .unwrap_or_else(|| "Müzik".to_string()))
    }

    /// SAF kaydı (`ROOTS_LOCK` altında, sağlayıcı çağrısı yok). Aynı klasör yeniden seçilirse
    /// (izin yenilendi) mevcut kök döner, böylece katalog ve parça kimlikleri korunur.
    fn add_saf_root(&self, uri: &str, name: &str) -> anyhow::Result<LocalRoot> {
        if let Some(r) = self
            .store
            .local_roots()?
            .into_iter()
            .find(|r| r.path == uri)
        {
            return Ok(r);
        }
        let id = uuid::Uuid::new_v4().to_string();
        self.store.add_local_root(&id, uri, name, None)
    }

    pub fn roots(&self) -> anyhow::Result<Vec<LocalRoot>> {
        self.store.local_roots()
    }

    /// Removes the root and its catalog rows; files on disk are untouched.
    pub fn remove_root(&self, root_id: &str) -> anyhow::Result<bool> {
        let _guard = ROOTS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let saf_uri = self
            .store
            .local_roots()?
            .into_iter()
            .find(|r| r.id == root_id)
            .map(|r| r.path)
            .filter(|p| crate::saf::is_saf(p));
        let removed = self.store.remove_local_root(root_id)?;
        if removed && let Some(uri) = saf_uri {
            // Kalıcı klasör izni de bırakılır; başka bir kök hâlâ kullanıyorsa bırakılmaz.
            self.release_grant_if_unused(&uri);
        }
        Ok(removed)
    }

    /// Scans one registered root on the calling thread (the path always comes from the store).
    /// Run it from a worker; set `opts.cancel` to stop it. Fails at once when the root is
    /// already being scanned.
    pub fn scan(
        &self,
        root_id: &str,
        opts: &ScanOptions,
        progress: &mut dyn FnMut(&ScanProgress),
    ) -> anyhow::Result<ScanReport> {
        let root = self
            .store
            .local_root(root_id)?
            .ok_or_else(|| anyhow::anyhow!("kitaplık klasörü bulunamadı"))?;
        {
            let mut set = self.scanning.lock().unwrap_or_else(|e| e.into_inner());
            if !set.insert(root.id.clone()) {
                anyhow::bail!("bu klasör zaten taranıyor");
            }
        }
        let _guard = ScanGuard {
            set: self.scanning.clone(),
            root_id: root.id.clone(),
        };
        scanner::scan_root(&self.store, &root, opts, progress)
    }

    /// Default scan options with this library's cover cache.
    pub fn scan_options(&self) -> ScanOptions {
        ScanOptions::new(self.cache_dir.clone())
    }

    /// Opens a track's file through the safe path. Fails for unknown or missing tracks.
    pub fn open_track(&self, track_id: &str) -> Result<OpenedTrack, LocalError> {
        let loc = self
            .store
            .local_track_location(track_id)
            .map_err(|e| LocalError::Io(std::io::Error::other(e.to_string())))?
            .ok_or(LocalError::UnknownTrack)?;
        if !loc.available {
            return Err(LocalError::Unavailable);
        }
        let opened = RootHandle::open(Path::new(&loc.root_path), loc.root_identity.as_deref())
            .and_then(|root| root.open_file(&loc.rel_path));
        let (file, len, file_key, mtime_ms) = match opened {
            Ok(v) => (v.file, v.len, v.file_key, v.mtime_ms),
            Err(LocalError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(LocalError::Unavailable);
            }
            Err(e) => return Err(e),
        };
        let container = Path::new(&loc.rel_path)
            .extension()
            .and_then(crate::tags::container_for_ext)
            .unwrap_or("")
            .to_string();
        Ok(OpenedTrack {
            file,
            len,
            container,
            root_id: loc.root_id,
            file_key,
            mtime_ms,
        })
    }

    pub fn track(&self, track_id: &str) -> anyhow::Result<Option<Track>> {
        Ok(self.store.local_track(track_id)?.map(|r| r.to_track()))
    }

    pub fn search(&self, query: &str, limit: usize) -> anyhow::Result<Vec<Track>> {
        Ok(self
            .store
            .local_search(query, limit)?
            .iter()
            .map(|r| r.to_track())
            .collect())
    }

    /// Path of a cover thumbnail (`Thumbnail::url` without the `local-cover:` prefix), when the
    /// key is well-formed and the file exists.
    pub fn cover_file(&self, cover_key: &str) -> Option<PathBuf> {
        cover::cover_path(&self.cache_dir, cover_key).filter(|p| p.is_file())
    }
}
