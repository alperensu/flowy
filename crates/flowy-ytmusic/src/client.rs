use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, RwLock};

use crate::auth::{CACHE_FILE, KeyringStorage, SecretStore};
use crate::nodes::NodeMemory;
use rustypipe::client::{RustyPipe, RustyPipeQuery};

const MAX_QUERY_CHARS: usize = 200;

/// Arama metnini temizler: boşlukları kırpar, boşsa `None`, 200 karakterden uzunsa
/// karakter sınırında keser.
pub fn normalize_query(q: &str) -> Option<String> {
    let q = q.trim();
    if q.is_empty() {
        return None;
    }
    Some(q.chars().take(MAX_QUERY_CHARS).collect())
}

/// rustypipe üzerinde çalışan YouTube Music istemcisi.
pub struct YtMusic {
    /// Çıkışta yeni (belirteçsiz) bir örnekle değiştirilir.
    rp: RwLock<RustyPipe>,
    pub(crate) cache_dir: PathBuf,
    pub(crate) secrets: Arc<SecretStore>,
    pub(crate) storage: Mutex<KeyringStorage>,
    pub(crate) session_expired: AtomicBool,
    pub(crate) pending_login: Mutex<Option<Arc<rustypipe::client::OauthDeviceCode>>>,
    visitor: Mutex<Option<String>>,
    pub(crate) nodes: Arc<NodeMemory>,
}

fn build_rustypipe(
    cache_dir: &Path,
    secrets: &Arc<SecretStore>,
) -> anyhow::Result<(RustyPipe, KeyringStorage)> {
    let storage = KeyringStorage::with_secrets(&cache_dir.join(CACHE_FILE), secrets.clone());
    let rp = RustyPipe::builder()
        .storage(Box::new(storage.clone()))
        .no_botguard()
        .no_reporter()
        .build()
        .map_err(|e| anyhow::anyhow!("rustypipe başlatılamadı: {e}"))?;
    Ok((rp, storage))
}

impl YtMusic {
    /// Ağ erişimi yapmaz; önbellek `cache_dir/rustypipe_cache.json` dosyasındadır. Oturum
    /// belirteçleri dosyaya değil işletim sistemi anahtar deposuna yazılır.
    pub fn new(cache_dir: &Path) -> anyhow::Result<Arc<YtMusic>> {
        let secrets = SecretStore::system().map_err(|e| anyhow::anyhow!("{}", e.message))?;
        Self::with_secrets(cache_dir, secrets)
    }

    /// Verilen anahtar deposu girdisiyle başlatır (yalnızca test/enjeksiyon; üretimde
    /// [`YtMusic::new`] kullanılır).
    pub fn with_keyring_entry(
        cache_dir: &Path,
        entry: keyring::Entry,
    ) -> anyhow::Result<Arc<YtMusic>> {
        Self::with_secrets(cache_dir, SecretStore::new(entry))
    }

    fn with_secrets(cache_dir: &Path, secrets: SecretStore) -> anyhow::Result<Arc<YtMusic>> {
        let secrets = Arc::new(secrets);
        let (rp, storage) = build_rustypipe(cache_dir, &secrets)?;
        secrets.refresh();
        Ok(Arc::new(YtMusic {
            rp: RwLock::new(rp),
            cache_dir: cache_dir.to_path_buf(),
            secrets,
            storage: Mutex::new(storage),
            session_expired: AtomicBool::new(false),
            pending_login: Mutex::new(None),
            visitor: Mutex::new(None),
            nodes: Arc::new(NodeMemory::new()),
        }))
    }

    /// Bilinen ziyaretçi verisi (Task 3 akış çözümü için). İlk başarılı istekten
    /// önce `None` olabilir.
    pub fn visitor_data(&self) -> Option<String> {
        self.visitor.lock().ok().and_then(|v| v.clone())
    }

    pub(crate) fn query(&self) -> RustyPipeQuery {
        self.rp_handle().query()
    }

    pub(crate) fn rp_handle(&self) -> RustyPipe {
        self.rp.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Çıkıştan sonra: eski örneği bırakıp belirteçsiz yenisini kurar.
    pub(crate) fn replace_rustypipe(&self) -> anyhow::Result<()> {
        let (rp, storage) = build_rustypipe(&self.cache_dir, &self.secrets)?;
        *self.rp.write().unwrap_or_else(|e| e.into_inner()) = rp;
        let old = std::mem::replace(
            &mut *self.storage.lock().unwrap_or_else(|e| e.into_inner()),
            storage,
        );
        old.close();
        Ok(())
    }

    /// Çıkışta hesaba bağlı bellek durumunu (ziyaretçi verisi, düğüm hafızası) temizler.
    pub(crate) fn clear_session_state(&self) {
        if let Ok(mut v) = self.visitor.lock() {
            *v = None;
        }
        self.nodes.clear();
    }

    /// Ziyaretçi verisini (rustypipe önbelleğinden) alıp saklar; hatalar yok sayılır.
    pub(crate) async fn remember_visitor(&self) {
        if self.visitor_data().is_some() {
            return;
        }
        if let Ok(vd) = self.query().get_visitor_data(false).await
            && let Ok(mut slot) = self.visitor.lock()
        {
            *slot = Some(vd);
        }
    }
}
