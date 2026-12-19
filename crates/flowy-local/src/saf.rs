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

/// Bir klasör girdisi. `id`, sağlayıcının kalıcı belge kimliğidir (adreslemenin tek anahtarı);
/// `name` yalnız görünen addır (uzantı ve başlık yedeği için), benzersiz olması gerekmez.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocEntry {
    pub id: String,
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
    /// `dir_id` (`""` kök) belge kimlikli klasörün altındaki girdiler.
    fn list(&self, root: &str, dir_id: &str) -> Result<Vec<DocEntry>, DocError>;
    /// `doc_id` belgesini okumak için, çağırana ait yeni bir tanıtıcıyla açar.
    fn open(&self, root: &str, doc_id: &str) -> Result<File, DocError>;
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

const REL_PREFIX: &str = "doc-";

/// Sağlayıcı belge kimliği için üst sınır (bayt). Masaüstü göreli yol sınırından bağımsızdır;
/// yüzde kodlama en çok 3 katına çıkarır.
pub const MAX_DOC_ID_BYTES: usize = 2048;
/// Kodlanmış SAF adresinin üst sınırı (karakter).
pub const MAX_SAF_REL_CHARS: usize = MAX_DOC_ID_BYTES * 3 + 16;

/// SAF parçasının depodaki göreli adresi: `doc-<yüzde kodlu belge kimliği>.<uzantı>`. Anahtar
/// sağlayıcının kalıcı belge kimliğidir (görünen ad değil); kodlama `/`, `:`, `.` içermez, bu
/// yüzden tek, güvenli bir yol parçasıdır. Uzantı yalnız kapsayıcı türünü tanımak içindir.
pub fn rel_for(doc_id: &str, display_name: &str) -> String {
    let mut out = String::from(REL_PREFIX);
    for b in doc_id.bytes() {
        if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    if let Some(ext) = std::path::Path::new(display_name)
        .extension()
        .and_then(|e| e.to_str())
        .filter(|e| !e.is_empty() && e.len() <= 8 && e.bytes().all(|b| b.is_ascii_alphanumeric()))
    {
        out.push('.');
        out.push_str(&ext.to_ascii_lowercase());
    }
    out
}

/// [`rel_for`]'un tersi: göreli adresten belge kimliği (biçim bozuksa `None`).
pub fn id_of_rel(rel: &str) -> Option<String> {
    let body = rel.strip_prefix(REL_PREFIX)?;
    let enc = body.rsplit_once('.').map_or(body, |(e, _)| e);
    if enc.is_empty() || enc.len() > MAX_DOC_ID_BYTES * 3 {
        return None;
    }
    let bytes = enc.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                let h = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
                out.push(u8::from_str_radix(h, 16).ok()?);
                i += 3;
            }
            b if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' => {
                out.push(b);
                i += 1;
            }
            _ => return None,
        }
    }
    String::from_utf8(out).ok().filter(|s| !s.is_empty())
}

/// Kökün şu an erişilebilir olup olmadığı: SAF için izin ve okunabilirlik, değilse klasör mü.
pub fn root_reachable(path: &str) -> bool {
    if is_saf(path) {
        return provider().is_some_and(|p| p.root_status(path).is_ok());
    }
    std::path::Path::new(path).is_dir()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rel_roundtrips_opaque_and_path_like_ids() {
        for id in ["primary:Music/Albüm/a b.mp3", "msf:1234", "12", "a%b.c"] {
            let rel = rel_for(id, "Şarkı.MP3");
            assert!(rel.ends_with(".mp3"), "{rel}");
            assert!(!rel[..rel.len() - 4].contains(['/', ':', '.', '\\']));
            assert_eq!(id_of_rel(&rel).as_deref(), Some(id));
        }
        // Adsız/uzantısız ad: yine de çözülür.
        assert_eq!(id_of_rel(&rel_for("x:1", "noext")).as_deref(), Some("x:1"));
    }

    #[test]
    fn long_turkish_ids_beyond_the_desktop_rel_limit_roundtrip() {
        let id = format!("primary:{}", "ğ".repeat(900));
        let rel = rel_for(&id, "a.mp3");
        assert!(rel.chars().count() > 1024);
        assert!(rel.chars().count() <= MAX_SAF_REL_CHARS);
        assert_eq!(id_of_rel(&rel).as_deref(), Some(id.as_str()));
    }

    #[test]
    fn same_display_name_different_ids_get_different_rels() {
        assert_ne!(rel_for("id1", "Şarkı.mp3"), rel_for("id2", "Şarkı.mp3"));
    }

    #[test]
    fn hostile_rels_are_refused() {
        for rel in [
            "",
            "doc-",
            "x.mp3",
            "../a.mp3",
            "doc-%zz.mp3",
            "doc-a/b.mp3",
            "doc-%",
        ] {
            assert!(id_of_rel(rel).is_none(), "{rel}");
        }
    }
}
