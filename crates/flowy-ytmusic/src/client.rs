use std::path::Path;
use std::sync::{Arc, Mutex};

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
    rp: RustyPipe,
    visitor: Mutex<Option<String>>,
    pub(crate) nodes: Arc<NodeMemory>,
}

impl YtMusic {
    /// Ağ erişimi yapmaz; önbellek `cache_dir/rustypipe_cache.json` dosyasındadır.
    pub fn new(cache_dir: &Path) -> anyhow::Result<Arc<YtMusic>> {
        let rp = RustyPipe::builder()
            .storage_dir(cache_dir)
            .no_botguard()
            .no_reporter()
            .build()
            .map_err(|e| anyhow::anyhow!("rustypipe başlatılamadı: {e}"))?;
        Ok(Arc::new(YtMusic {
            rp,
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
        self.rp.query()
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
