//! rustypipe çağrıları için panik sınırı ve istemci yenileme.
//!
//! rustypipe 0.11 ağ yokken `unwrap` ile paniğe düşer (ör. `util/visitor_data.rs`
//! `new_visitor_data`). Panik burada yakalanıp tipli bir hataya çevrilir; ardından
//! rustypipe örneği (aynı depo, bölge ve oturumla) en fazla 30 saniyede bir yenilenir.

use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::Ordering;
use std::task::Poll;
use std::time::{Duration, Instant};

use flowy_plugin_api::{ErrorKind, ProviderError, ProviderResult};

use crate::YtMusic;

/// Yakalanan bir panik yerine dönen hata metni.
pub const PANIC_MESSAGE: &str = "YouTube istemcisi beklenmedik bir hata verdi.";
/// İki istemci yenilemesi arasındaki en kısa süre.
pub(crate) const REBUILD_INTERVAL: Duration = Duration::from_secs(30);

/// Cihaz kodu yanıtı geçerlilik süresi vermezse bekleyen giriş bu kadar engeller.
pub(crate) const LOGIN_PENDING_FALLBACK: Duration = Duration::from_secs(30 * 60);
/// Sunucunun bildirdiği süreye üst sınır (aşırı bir değer yenilemeyi kilitlemesin).
const LOGIN_PENDING_CAP: Duration = Duration::from_secs(2 * 3600);

/// Paniği yakalanmış hata (`ErrorKind::Internal`).
pub fn panic_error() -> ProviderError {
    ProviderError::new(ErrorKind::Internal, PANIC_MESSAGE)
}

/// Bekleyen girişin son anı: kodun geçerlilik süresi + 5 sn (`finish_login`'in beklediği
/// süre); süre bildirilmemişse [`LOGIN_PENDING_FALLBACK`].
pub(crate) fn login_deadline(now: Instant, expires_in_s: u32) -> Instant {
    let d = if expires_in_s == 0 {
        LOGIN_PENDING_FALLBACK
    } else {
        (Duration::from_secs(u64::from(expires_in_s)) + Duration::from_secs(5))
            .min(LOGIN_PENDING_CAP)
    };
    now + d
}

/// Bekleyen giriş yenilemeyi hâlâ engelliyor mu? Hiç onaylanmayan bir kod en fazla
/// süresi dolana kadar engeller (son an bilinmiyorsa temkinli: engeller).
pub(crate) fn login_blocks_rebuild(pending: bool, deadline: Option<Instant>, now: Instant) -> bool {
    pending && deadline.is_none_or(|d| now < d)
}

/// `fut`'u çalıştırır; bir yoklama (poll) paniklerse `Err(())` döner. Ödünç alan
/// (`'static` olmayan) geleceklerle de çalışır.
pub(crate) async fn catch_panic<F: Future>(fut: F) -> Result<F::Output, ()> {
    let mut fut = std::pin::pin!(fut);
    std::future::poll_fn(
        move |cx| match catch_unwind(AssertUnwindSafe(|| fut.as_mut().poll(cx))) {
            Ok(Poll::Pending) => Poll::Pending,
            Ok(Poll::Ready(v)) => Poll::Ready(Ok(v)),
            Err(_) => Poll::Ready(Err(())),
        },
    )
    .await
}

/// Örneğin kimlik yetenekleri: (OAuth/TV, çerez/web).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct AuthCaps(pub(crate) bool, pub(crate) bool);

impl AuthCaps {
    /// `self` (yeni) eskinin sahip olduğu bir yeteneği kaybediyor mu?
    pub(crate) fn loses(self, old: AuthCaps) -> bool {
        (old.0 && !self.0) || (old.1 && !self.1)
    }
}

pub(crate) fn auth_caps(rp: &rustypipe::client::RustyPipe) -> AuthCaps {
    use rustypipe::client::ClientType;
    let q = rp.query();
    AuthCaps(
        q.auth_enabled(ClientType::Tv),
        q.auth_enabled(ClientType::Desktop),
    )
}

/// Yenileme hız sınırı: son yenilemeden `REBUILD_INTERVAL` geçtiyse izin verir.
pub(crate) fn rebuild_due(last: Option<Instant>, now: Instant) -> bool {
    last.is_none_or(|t| now.saturating_duration_since(t) >= REBUILD_INTERVAL)
}

impl YtMusic {
    /// rustypipe'a dokunan bir çağrıyı panik sınırıyla çalıştırır: panik
    /// [`PANIC_MESSAGE`] hatasına döner ve istemci yenilemesi tetiklenir.
    pub(crate) async fn guard<T>(
        &self,
        fut: impl Future<Output = ProviderResult<T>>,
    ) -> ProviderResult<T> {
        let result = catch_panic(fut).await;
        if self.check_session_loss() {
            return Err(ProviderError::new(
                ErrorKind::Other,
                crate::auth::SESSION_LOST,
            ));
        }
        match result {
            Ok(r) => r,
            Err(()) => {
                self.on_panic(Instant::now());
                Err(panic_error())
            }
        }
    }

    /// Bir panikten sonra rustypipe örneğini yeniler (hız sınırlı). Giriş beklenirken veya
    /// bir oturum işlemi (`auth_lock`) sürerken yenilenmez: eski depo kapanır ve süren
    /// yazım kaybolurdu; o durumda bir sonraki panikte yeniden denenir. Yeni örnek oturumu
    /// (çerez/OAuth) anahtar deposundan okur; ziyaretçi verisi yeniden alınır.
    pub(crate) fn on_panic(&self, now: Instant) {
        let mut last = self.last_rebuild.lock().unwrap_or_else(|e| e.into_inner());
        if !rebuild_due(*last, now) {
            return;
        }
        let pending = self
            .pending_login
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some();
        let deadline = *self
            .login_deadline
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if login_blocks_rebuild(pending, deadline, now) {
            return;
        }
        let Ok(_auth) = self.auth_lock.try_lock() else {
            return;
        };
        if self.reconcile_session_loss() {
            return;
        }
        *last = Some(now);
        drop(last);
        // Kurulum anahtar deposunu okur ve paylaşılan yetenekleri günceller; iptalde geri alınır.
        let caps_before = self.secrets.caps();
        let Ok((rp, storage)) = self.build_replacement() else {
            self.secrets.restore_caps(caps_before);
            return;
        };
        // Anahtar deposu o an okunamadıysa yeni örnek oturumsuz kalabilir: oturum düşecekse
        // yenileme iptal, eski örnek (ve onun yetenekleri) sürer.
        if auth_caps(&rp).loses(auth_caps(&self.rp_handle())) {
            storage.close();
            self.secrets.restore_caps(caps_before);
            return;
        }
        self.install_rustypipe(rp, storage);
        self.set_visitor(None);
        self.rebuilds.fetch_add(1, Ordering::SeqCst);
    }

    /// Panik sonrası yapılan istemci yenilemesi sayısı.
    pub fn client_rebuilds(&self) -> u64 {
        self.rebuilds.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{KEYRING_ACCOUNT, KEYRING_SERVICE};

    fn yt() -> (tempfile::TempDir, std::sync::Arc<YtMusic>) {
        keyring::set_default_credential_builder(keyring::mock::default_credential_builder());
        let dir = tempfile::tempdir().unwrap();
        let e = keyring::Entry::new(KEYRING_SERVICE, KEYRING_ACCOUNT).unwrap();
        let yt = YtMusic::with_keyring_entry(dir.path(), e).unwrap();
        (dir, yt)
    }

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    #[test]
    fn rebuild_due_respects_interval() {
        let t0 = Instant::now();
        assert!(rebuild_due(None, t0));
        assert!(!rebuild_due(Some(t0), t0 + Duration::from_secs(29)));
        assert!(rebuild_due(Some(t0), t0 + REBUILD_INTERVAL));
    }

    #[test]
    fn catch_panic_passes_values_and_catches_panics() {
        let rt = rt();
        assert_eq!(rt.block_on(catch_panic(async { 7 })), Ok(7));
        let borrowed = String::from("ödünç");
        let r = rt.block_on(catch_panic(async {
            tokio::task::yield_now().await;
            if borrowed.len() > 1 {
                panic!("rustypipe unwrap");
            }
            1
        }));
        assert_eq!(r, Err(()));
    }

    #[test]
    fn panic_becomes_error_and_rebuilds_client_rate_limited() {
        let (_dir, yt) = yt();
        let rt = rt();
        let r: ProviderResult<u8> = rt.block_on(yt.guard(async { panic!("rustypipe unwrap") }));
        assert_eq!(r, Err(panic_error()));
        assert_eq!(yt.client_rebuilds(), 1);
        // 30 sn içinde ikinci panik yenilemez.
        let r: ProviderResult<u8> = rt.block_on(yt.guard(async { panic!("yine") }));
        assert!(r.is_err());
        assert_eq!(yt.client_rebuilds(), 1);
        // Süre dolunca yine yenilenir.
        let later = Instant::now() + REBUILD_INTERVAL + Duration::from_secs(1);
        yt.on_panic(later);
        assert_eq!(yt.client_rebuilds(), 2);
        // Başarılı sonuçlar dokunulmadan geçer.
        assert_eq!(rt.block_on(yt.guard(async { Ok::<u8, _>(3) })), Ok(3));
        assert_eq!(yt.client_rebuilds(), 2);
    }

    #[test]
    fn rebuild_waits_for_auth_op_and_keeps_session_from_keyring() {
        keyring::set_default_credential_builder(keyring::mock::default_credential_builder());
        let dir = tempfile::tempdir().unwrap();
        let e = keyring::Entry::new(KEYRING_SERVICE, KEYRING_ACCOUNT).unwrap();
        e.set_password(
            r#"{"oauth_token":{"access_token":"a","refresh_token":"r","expires_at":"2030-01-01T00:00:00Z"}}"#,
        )
        .unwrap();
        let yt = YtMusic::with_keyring_entry(dir.path(), e).unwrap();
        let tv = rustypipe::client::ClientType::Tv;
        assert!(yt.query().auth_enabled(tv));
        yt.set_visitor(Some("vd".into()));
        // Bir oturum işlemi (ör. import_cookie) sürerken: yenileme atlanır, sayaç ve hız
        // sınırı ilerlemez (sonraki panikte yeniden denenir).
        let held = yt.auth_lock.try_lock().unwrap();
        yt.on_panic(Instant::now());
        assert_eq!(yt.client_rebuilds(), 0);
        assert!(yt.last_rebuild.lock().unwrap().is_none());
        drop(held);
        yt.on_panic(Instant::now());
        assert_eq!(yt.client_rebuilds(), 1);
        // Yeni istemci oturumu anahtar deposundan aldı; ziyaretçi verisi yeniden alınacak.
        assert!(yt.query().auth_enabled(tv));
        assert!(yt.capabilities().authenticated_playback);
        assert_eq!(yt.visitor_data(), None);
    }

    #[test]
    fn visitor_data_expires_after_max_age() {
        let (_dir, yt) = yt();
        yt.set_visitor(Some("vd".into()));
        let now = Instant::now();
        assert_eq!(yt.visitor_at(now).as_deref(), Some("vd"));
        assert_eq!(
            yt.visitor_at(now + crate::client::VISITOR_MAX_AGE + Duration::from_secs(1)),
            None
        );
    }

    #[test]
    fn pending_login_blocks_rebuild_until_the_code_expires() {
        let t0 = Instant::now();
        // Kod 30 dk geçerli: 15. dakikada hâlâ engeller, süre + 5 sn sonra engellemez.
        let d = login_deadline(t0, 1800);
        assert_eq!(d, t0 + Duration::from_secs(1805));
        assert!(!login_blocks_rebuild(false, Some(d), t0));
        assert!(login_blocks_rebuild(
            true,
            Some(d),
            t0 + Duration::from_secs(15 * 60)
        ));
        assert!(!login_blocks_rebuild(true, Some(d), d));
        // Süre bildirilmezse 30 dk; aşırı süre sınırlanır.
        assert_eq!(login_deadline(t0, 0), t0 + LOGIN_PENDING_FALLBACK);
        assert_eq!(login_deadline(t0, u32::MAX), t0 + LOGIN_PENDING_CAP);
        // Son an bilinmiyorsa temkinli: engeller.
        assert!(login_blocks_rebuild(true, None, t0));
    }

    #[test]
    fn stale_pending_login_no_longer_blocks_rebuild() {
        let (_dir, yt) = yt();
        *yt.pending_login.lock().unwrap() = Some(std::sync::Arc::new(
            serde_json::from_value(serde_json::json!({
                "device_code": "d", "user_code": "u", "expires_in": 60,
                "interval": 5, "verification_url": "https://www.google.com/device"
            }))
            .unwrap(),
        ));
        let t0 = Instant::now();
        *yt.login_deadline.lock().unwrap() = Some(login_deadline(t0, 60));
        yt.on_panic(t0 + Duration::from_secs(60));
        assert_eq!(yt.client_rebuilds(), 0);
        yt.on_panic(t0 + Duration::from_secs(66));
        assert_eq!(yt.client_rebuilds(), 1);
    }

    #[test]
    fn no_rebuild_while_login_pending() {
        let (_dir, yt) = yt();
        *yt.pending_login.lock().unwrap() = Some(std::sync::Arc::new(
            serde_json::from_value(serde_json::json!({
                "device_code": "d", "user_code": "u", "expires_in": 60,
                "interval": 5, "verification_url": "https://www.google.com/device"
            }))
            .unwrap(),
        ));
        yt.on_panic(Instant::now());
        assert_eq!(yt.client_rebuilds(), 0);
    }
}
