use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Arc, Mutex, RwLock};

use crate::auth::{CACHE_FILE, KeyringStorage, SecretStore};
use crate::mapping::map_error;
use crate::visitors::StreamSource;
use flowy_plugin_api::{ErrorKind, ProviderError, ProviderResult};
use rustypipe::client::{RustyPipe, RustyPipeQuery};
use rustypipe::param::{Country, Language};

const MAX_QUERY_CHARS: usize = 200;
/// Saklanan ziyaretçi verisi bu süreden eskiyse yenilenir.
pub(crate) const VISITOR_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(24 * 3600);

/// Default region: Türkiye.
pub const DEFAULT_REGION: &str = "TR";

/// Country and language for a two-letter country code (case-insensitive). The language is
/// the country's main language for a few known countries, English otherwise. An unknown
/// code is an error.
pub(crate) fn locale_for(country_code: &str) -> anyhow::Result<(Country, Language)> {
    let code = country_code.trim().to_ascii_uppercase();
    let country = code
        .parse::<Country>()
        .map_err(|_| anyhow::anyhow!("geçersiz ülke kodu: {country_code:?}"))?;
    let lang = match country {
        Country::Tr => Language::Tr,
        Country::De | Country::At => Language::De,
        Country::Fr => Language::Fr,
        Country::Es => Language::Es,
        Country::It => Language::It,
        _ => Language::En,
    };
    Ok((country, lang))
}

/// Arama metnini temizler: boşlukları kırpar, boşsa `None`, 200 karakterden uzunsa
/// karakter sınırında keser.
pub fn normalize_query(q: &str) -> Option<String> {
    let q = q.trim();
    if q.is_empty() {
        return None;
    }
    Some(q.chars().take(MAX_QUERY_CHARS).collect())
}

/// Kopyaları hâlâ kullanılıyor olabilecek en çok eski örnek.
const MAX_REPLACED: usize = 8;

/// rustypipe üzerinde çalışan YouTube Music istemcisi.
pub struct YtMusic {
    /// Çıkışta yeni (belirteçsiz) bir örnekle değiştirilir.
    rp: RwLock<RustyPipe>,
    pub(crate) cache_dir: PathBuf,
    pub(crate) secrets: Arc<SecretStore>,
    pub(crate) storage: Mutex<KeyringStorage>,
    pub(crate) session_expired: AtomicBool,
    pub(crate) pending_login: Mutex<Option<Arc<rustypipe::client::OauthDeviceCode>>>,
    /// Bekleyen girişin son anı (kod süresi + 5 sn); o ana kadar yenileme yapılmaz.
    pub(crate) login_deadline: Mutex<Option<std::time::Instant>>,
    /// Her çıkışta artar; çıkıştan önce başlamış bir `finish_login` oturumu geri getiremez.
    pub(crate) auth_gen: AtomicU64,
    /// Oturum işlemleri (giriş, çerez, çıkış) ve istemci yenilemesi bu kilitle sıralanır;
    /// yenileme kilidi alamazsa atlanır (sonraki panikte yeniden denenir).
    pub(crate) auth_lock: tokio::sync::Mutex<()>,
    #[cfg(test)]
    pub(crate) fail_prepare: AtomicBool,
    #[cfg(test)]
    pub(crate) tv_reply: Mutex<Option<serde_json::Value>>,
    /// Yerine yenisi kurulan örnekler; süren görevler kopyalarını tutuyor olabilir.
    replaced: Mutex<Vec<RustyPipe>>,
    /// Ziyaretçi kimliği, düğüm hafızası ve verilen akış adresleri.
    pub(crate) source: Arc<StreamSource>,
    locale: (Country, Language),
    /// Bölgenin iki harfli kodu ("TR"); ana sayfa başlıkları ve yedek arama için.
    region: String,
    /// Son panik sonrası yenileme anı (hız sınırı için).
    pub(crate) last_rebuild: Mutex<Option<std::time::Instant>>,
    /// Panik sonrası yapılan yenileme sayısı.
    pub(crate) rebuilds: AtomicU64,
}

fn build_rustypipe(
    cache_dir: &Path,
    secrets: &Arc<SecretStore>,
    locale: (Country, Language),
) -> anyhow::Result<(RustyPipe, KeyringStorage)> {
    let storage = KeyringStorage::with_secrets(&cache_dir.join(CACHE_FILE), secrets.clone());
    build_client(storage, locale)
}

fn build_client(
    storage: KeyringStorage,
    locale: (Country, Language),
) -> anyhow::Result<(RustyPipe, KeyringStorage)> {
    let rp = RustyPipe::builder()
        .storage(Box::new(storage.clone()))
        .country(locale.0)
        .lang(locale.1)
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
        Self::with_region(cache_dir, DEFAULT_REGION)
    }

    /// Starts with the given country code (`"TR"`, `"US"`, ...); search results and the
    /// catalog follow that region. Fails on an invalid code. [`YtMusic::new`] uses `"TR"`.
    pub fn with_region(cache_dir: &Path, country_code: &str) -> anyhow::Result<Arc<YtMusic>> {
        let secrets = SecretStore::system().map_err(|e| anyhow::anyhow!("{}", e.message))?;
        let locale = locale_for(country_code)?;
        Self::with_secrets(
            cache_dir,
            secrets,
            locale,
            country_code.trim().to_ascii_uppercase(),
        )
    }

    /// Verilen anahtar deposu girdisiyle başlatır (yalnızca test/enjeksiyon; üretimde
    /// [`YtMusic::new`] kullanılır).
    pub fn with_keyring_entry(
        cache_dir: &Path,
        entry: keyring::Entry,
    ) -> anyhow::Result<Arc<YtMusic>> {
        Self::with_secrets(
            cache_dir,
            SecretStore::new(entry),
            locale_for(DEFAULT_REGION)?,
            DEFAULT_REGION.to_string(),
        )
    }

    fn with_secrets(
        cache_dir: &Path,
        secrets: SecretStore,
        locale: (Country, Language),
        region: String,
    ) -> anyhow::Result<Arc<YtMusic>> {
        let secrets = Arc::new(secrets);
        let (rp, storage) = build_rustypipe(cache_dir, &secrets, locale)?;
        secrets.refresh();
        Ok(Arc::new(YtMusic {
            rp: RwLock::new(rp),
            cache_dir: cache_dir.to_path_buf(),
            secrets,
            storage: Mutex::new(storage),
            session_expired: AtomicBool::new(false),
            pending_login: Mutex::new(None),
            login_deadline: Mutex::new(None),
            auth_gen: AtomicU64::new(0),
            auth_lock: tokio::sync::Mutex::new(()),
            #[cfg(test)]
            fail_prepare: AtomicBool::new(false),
            #[cfg(test)]
            tv_reply: Mutex::new(None),
            replaced: Mutex::new(Vec::new()),
            source: Arc::new(StreamSource::new()),
            locale,
            region,
            last_rebuild: Mutex::new(None),
            rebuilds: AtomicU64::new(0),
        }))
    }

    /// Bilinen ziyaretçi verisi (Task 3 akış çözümü için). İlk başarılı istekten
    /// önce ve [`VISITOR_MAX_AGE`]'den eskiyse `None`.
    pub fn visitor_data(&self) -> Option<String> {
        self.visitor_at(std::time::Instant::now())
    }

    pub(crate) fn visitor_at(&self, now: std::time::Instant) -> Option<String> {
        self.source.visitor_at(now).map(|v| v.id)
    }

    /// Ziyaretçi verisini saklar (`None`: unutur; sonraki istek yeniden alır).
    pub(crate) fn set_visitor(&self, v: Option<String>) {
        self.source.set_visitor(v);
    }

    /// Active region (used by home charts).
    pub(crate) fn country(&self) -> Country {
        self.locale.0
    }

    /// Bölgenin iki harfli kodu ("TR").
    pub fn region_code(&self) -> &str {
        &self.region
    }

    pub(crate) fn language(&self) -> Language {
        self.locale.1
    }

    pub(crate) fn query(&self) -> RustyPipeQuery {
        self.rp_handle().query()
    }

    pub(crate) fn rp_handle(&self) -> RustyPipe {
        self.rp.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Aynı depo, bölge ve anahtar deposuyla yeni bir örnek kurar (henüz kullanılmaz).
    pub(crate) fn build_replacement(&self) -> anyhow::Result<(RustyPipe, KeyringStorage)> {
        build_rustypipe(&self.cache_dir, &self.secrets, self.locale)
    }

    pub(crate) fn prepare_rustypipe(
        &self,
        snapshot: &serde_json::Map<String, serde_json::Value>,
    ) -> anyhow::Result<(RustyPipe, KeyringStorage)> {
        #[cfg(test)]
        if self.fail_prepare.load(std::sync::atomic::Ordering::SeqCst) {
            anyhow::bail!("istemci hazırlığı başarısız");
        }
        let storage = KeyringStorage::staged(
            &self.cache_dir.join(CACHE_FILE),
            self.secrets.clone(),
            snapshot,
        );
        build_client(storage, self.locale)
    }

    /// Yeni örneği devreye alır; eski deposu kapatılır (artık yazmaz).
    pub(crate) fn install_rustypipe(&self, rp: RustyPipe, storage: KeyringStorage) {
        let previous =
            std::mem::replace(&mut *self.rp.write().unwrap_or_else(|e| e.into_inner()), rp);
        {
            let mut replaced = self.replaced.lock().unwrap_or_else(|e| e.into_inner());
            if replaced.len() >= MAX_REPLACED {
                replaced.remove(0);
            }
            replaced.push(previous);
        }
        let old = std::mem::replace(
            &mut *self.storage.lock().unwrap_or_else(|e| e.into_inner()),
            storage,
        );
        old.close();
    }

    /// Eski örneklerin belirtecini ve çerezini yerelde düşürür.
    pub(crate) fn forget_replaced_clients(&self) {
        let replaced =
            std::mem::take(&mut *self.replaced.lock().unwrap_or_else(|e| e.into_inner()));
        for rp in replaced {
            rp.user_auth_forget();
        }
    }

    /// Hesaba bağlı, birden çok istekli iş başlarken alınır.
    pub(crate) fn session_generation(&self) -> u64 {
        self.auth_gen.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Arada çıkış yapıldıysa işi bırak.
    pub(crate) fn check_session(&self, generation: u64) -> ProviderResult<()> {
        if self.session_generation() == generation {
            Ok(())
        } else {
            Err(ProviderError::new(ErrorKind::Auth, "oturum değişti"))
        }
    }

    /// Çıkışta hesaba bağlı bellek durumunu (ziyaretçi verisi, düğüm hafızası) temizler.
    pub(crate) fn clear_session_state(&self) {
        self.source.clear();
    }

    /// Ziyaretçi verisini (rustypipe önbelleğinden) alıp saklar; hatalar yok sayılır.
    /// rustypipe ağ yokken burada paniğe düşer (`visitor_data.rs` `unwrap`); panik
    /// yakalanır, istemci yenilenir ve çağıran kendi ağ hatasını görür.
    pub(crate) async fn remember_visitor(&self) {
        if self.visitor_data().is_some() {
            return;
        }
        let q = self.query();
        let got = self
            .guard(async { q.get_visitor_data(false).await.map_err(|e| map_error(&e)) })
            .await;
        // rustypipe aynı kimliği yeniden verebilir: kısıtlı olduğu görülen geri alınmaz.
        if let Ok(vd) = got
            && !self.source.is_limited(&vd)
        {
            self.set_visitor(Some(vd));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locale_defaults_and_errors() {
        assert_eq!(locale_for("TR").unwrap(), (Country::Tr, Language::Tr));
        assert_eq!(locale_for(" tr ").unwrap(), (Country::Tr, Language::Tr));
        assert_eq!(locale_for("US").unwrap(), (Country::Us, Language::En));
        assert!(locale_for("zzzz").is_err());
        assert!(locale_for("").is_err());
        assert_eq!(DEFAULT_REGION, "TR");
    }
}
