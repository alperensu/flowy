use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use crate::auth::{AccountCaps, CACHE_FILE, Core, KeyringStorage, SecretStore};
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

/// Bir oturumun ömrü. İstemcinin bütün kopyaları, deposu ve panik sonrası kurulan yenisi
/// aynı ömrü paylaşır; her giriş, çerez, çıkış ve oturum kaybı yeni bir ömür başlatır.
#[derive(Debug, Default)]
pub(crate) struct Life {
    ended: AtomicBool,
    /// Kütüphane çağrısı oturum hatası verdi: çerezin süresi doldu.
    expired: AtomicBool,
}

impl Life {
    pub(crate) fn ended(&self) -> bool {
        self.ended.load(Ordering::SeqCst)
    }

    /// Geri dönüşü yoktur (anahtar deposu kilidi altında çağrılır).
    pub(crate) fn end(&self) {
        self.ended.store(true, Ordering::SeqCst);
    }
}

/// Etkin oturum: istemci, deposu, yetenekleri ve kimliği tek değer. Hesaba bağlı her çağrı
/// başlarken bir kez alır ([`YtMusic::session`]) ve sonucunu ancak bu oturum sürüyorsa verir.
#[derive(Clone)]
pub(crate) struct Session {
    pub(crate) rp: RustyPipe,
    pub(crate) storage: KeyringStorage,
}

impl Session {
    fn life(&self) -> &Arc<Life> {
        self.storage.life()
    }

    pub(crate) fn same(&self, other: &Session) -> bool {
        Arc::ptr_eq(self.life(), other.life())
    }

    pub(crate) fn ended(&self) -> bool {
        self.life().ended()
    }

    pub(crate) fn end(&self) {
        self.life().end();
    }

    /// İstemcinin gerçekten taşıdığı kimlikler; bitmiş oturumda hiçbiri.
    pub(crate) fn caps(&self) -> AccountCaps {
        let caps = crate::guard::auth_caps(&self.rp);
        AccountCaps {
            authenticated_playback: caps.0,
            library: caps.1 && !self.life().expired.load(Ordering::SeqCst),
            sign_out_pending: false,
        }
    }

    /// Arada oturum bittiyse işi bırak.
    pub(crate) fn check(&self) -> ProviderResult<()> {
        if self.ended() {
            Err(ProviderError::new(ErrorKind::Auth, "oturum değişti"))
        } else {
            Ok(())
        }
    }

    /// Web oturumuyla biten bir işin sonucu: oturum sürüyorsa kabul edilir; oturum hatası
    /// yalnız bu oturumu süresi dolmuş sayar.
    pub(crate) fn settle<T>(&self, result: ProviderResult<T>) -> ProviderResult<T> {
        self.check()?;
        if matches!(&result, Err(e) if e.kind == ErrorKind::Auth) {
            self.life().expired.store(true, Ordering::SeqCst);
        }
        result
    }
}

/// rustypipe üzerinde çalışan YouTube Music istemcisi.
pub struct YtMusic {
    /// Yalnız [`YtMusic::install_session`] ve [`YtMusic::rebuild_session`] değiştirir.
    session: RwLock<Session>,
    pub(crate) cache_dir: PathBuf,
    pub(crate) secrets: Arc<SecretStore>,
    pub(crate) pending_login: Mutex<Option<Arc<rustypipe::client::OauthDeviceCode>>>,
    /// Oturum işlemleri (giriş, çerez, çıkış) ve istemci yenilemesi bu kilitle sıralanır;
    /// yenileme kilidi alamazsa atlanır (sonraki panikte yeniden denenir).
    pub(crate) auth_lock: tokio::sync::Mutex<()>,
    #[cfg(test)]
    pub(crate) fail_prepare: AtomicBool,
    #[cfg(test)]
    pub(crate) tv_reply: Mutex<Option<serde_json::Value>>,
    /// Bir sonraki sunucu iptalinin yanıtı; yoksa iptal hemen başarılı sayılır.
    #[cfg(test)]
    pub(crate) revoke_reply: Mutex<Option<tokio::sync::oneshot::Receiver<bool>>>,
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
    life: Arc<Life>,
) -> anyhow::Result<(RustyPipe, KeyringStorage)> {
    let storage = KeyringStorage::with_secrets(&cache_dir.join(CACHE_FILE), secrets.clone(), life);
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
        let (rp, storage) = build_rustypipe(cache_dir, &secrets, locale, Arc::default())?;
        Ok(Arc::new(YtMusic {
            session: RwLock::new(Session { rp, storage }),
            cache_dir: cache_dir.to_path_buf(),
            secrets,
            pending_login: Mutex::new(None),
            auth_lock: tokio::sync::Mutex::new(()),
            #[cfg(test)]
            fail_prepare: AtomicBool::new(false),
            #[cfg(test)]
            tv_reply: Mutex::new(None),
            #[cfg(test)]
            revoke_reply: Mutex::new(None),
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
        self.session().rp.query()
    }

    /// Şu anki oturum. Bir iş boyunca yeniden alınmaz: ikinci alış başka bir hesap olabilir.
    pub(crate) fn session(&self) -> Session {
        self.session
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Aynı depo, bölge ve anahtar deposuyla yeni bir örnek kurar (henüz kullanılmaz).
    pub(crate) fn build_replacement(
        &self,
        life: Arc<Life>,
    ) -> anyhow::Result<(RustyPipe, KeyringStorage)> {
        build_rustypipe(&self.cache_dir, &self.secrets, self.locale, life)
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

    /// Tek oturum geçişi (giriş, çerez, çıkış, oturum kaybı): eski oturum biter, yenisi yerine
    /// geçer. `_core` anahtar deposunun kilididir: kayıt ile oturum birlikte değişir ve eski
    /// istemcinin gecikmiş yazımı araya giremez.
    pub(crate) fn install_session(&self, _core: &Core, (rp, storage): (RustyPipe, KeyringStorage)) {
        storage.activate();
        {
            let mut session = self.session.write().unwrap_or_else(|e| e.into_inner());
            session.end();
            *session = Session { rp, storage };
        }
        self.pending_login
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        self.clear_session_state();
    }

    /// Panik sonrası: istemci değişir, oturum (ömrü) aynı kalır. Süren işler devam eder.
    pub(crate) fn rebuild_session(&self, _core: &Core, (rp, storage): (RustyPipe, KeyringStorage)) {
        let mut session = self.session.write().unwrap_or_else(|e| e.into_inner());
        session.storage.close();
        *session = Session { rp, storage };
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
