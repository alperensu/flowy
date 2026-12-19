//! Android'in Storage Access Framework (SAF) kökleri için platformdan bağımsız soyutlama.
//!
//! Kök yolu `content://…` ile başlıyorsa tarama ve açma, dosya sistemi yerine uygulamanın
//! enjekte ettiği [`DocProvider`] üzerinden yürür (Android'de `ContentResolver`). Parçalar yine
//! `kök + / ayrılmış göreli yol` ile adreslenir; oynatıcıya yine ayrı sahipli, aranabilir bir
//! [`File`] gider. Masaüstünde sağlayıcı hiç kurulmaz ve bu modül kullanılmaz.

use std::fs::File;
use std::sync::{Arc, OnceLock};

/// Kök yolunun SAF belge ağacı adresi olup olmadığı.
pub fn is_saf(path: &str) -> bool {
    path.starts_with("content://")
}

/// Bir klasör girdisi.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub mtime_ms: i64,
}

/// Sağlayıcı hatası; erişim kaybı ile "yok" ayrı tutulur (kurtarma durumu farklıdır).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocError {
    NotFound,
    /// Kalıcı izin geri alındı ya da hiç verilmedi.
    PermissionLost,
    Other(String),
}

/// Platformun belge ağacı erişimi. Her çağrı herhangi bir iş parçacığından gelebilir.
pub trait DocProvider: Send + Sync {
    /// Seçilen klasörün görünen adı.
    fn root_name(&self, root: &str) -> Option<String>;
    /// Kalıcı izin sürüyor mu ve kök okunabiliyor mu.
    fn root_status(&self, root: &str) -> Result<(), DocError>;
    /// `rel_dir` (`""` kök) altındaki girdiler.
    fn list(&self, root: &str, rel_dir: &str) -> Result<Vec<DocEntry>, DocError>;
    /// `rel` dosyasını okumak için, çağırana ait yeni bir tanıtıcıyla açar.
    fn open(&self, root: &str, rel: &str) -> Result<File, DocError>;
    /// Kök kitaplıktan kaldırıldı: bu ağaç için tutulan kalıcı okuma iznini bırakır (en az
    /// ayrıcalık). Varsayılan: bir şey yapmaz.
    fn release(&self, _root: &str) {}
    /// Sistem klasör seçicisini açar; sonuç (iptalde `None`) `done` ile bildirilir. Açılamazsa `false`.
    fn pick_folder(&self, done: Box<dyn FnOnce(Option<String>) + Send>) -> bool;
}

static PROVIDER: OnceLock<Arc<dyn DocProvider>> = OnceLock::new();

/// Sağlayıcıyı kurar (bir kez; ikinci çağrı yok sayılır).
pub fn set_provider(provider: Arc<dyn DocProvider>) {
    let _ = PROVIDER.set(provider);
}

pub fn provider() -> Option<Arc<dyn DocProvider>> {
    PROVIDER.get().cloned()
}

/// Kökün şu an erişilebilir olup olmadığı: SAF için izin ve okunabilirlik, değilse klasör mü.
pub fn root_reachable(path: &str) -> bool {
    if is_saf(path) {
        return provider().is_some_and(|p| p.root_status(path).is_ok());
    }
    std::path::Path::new(path).is_dir()
}
