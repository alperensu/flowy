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
pub const PANIC_MESSAGE: &str = "YouTube istemcisi beklenmedik bir hata verdi";
/// İki istemci yenilemesi arasındaki en kısa süre.
pub(crate) const REBUILD_INTERVAL: Duration = Duration::from_secs(30);

/// Paniği yakalanmış hata. Tür `Network`: rustypipe pratikte yalnız ağ yokken paniğe
/// düşer ve app'in eski sınırı da böyle eşliyordu (ör. `finish_login` bekleyen kodu
/// ağ hatasında silmez).
pub fn panic_error() -> ProviderError {
    ProviderError::new(ErrorKind::Network, PANIC_MESSAGE)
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
        match catch_panic(fut).await {
            Ok(r) => r,
            Err(()) => {
                self.on_panic(Instant::now());
                Err(panic_error())
            }
        }
    }

    /// Bir panikten sonra rustypipe örneğini yeniler (hız sınırlı). Giriş beklenirken
    /// yenilenmez: eski depo kapanır ve beklenen belirteç yazımı kaybolurdu.
    pub(crate) fn on_panic(&self, now: Instant) {
        let mut last = self.last_rebuild.lock().unwrap_or_else(|e| e.into_inner());
        if !rebuild_due(*last, now) {
            return;
        }
        let login_pending = self
            .pending_login
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some();
        if login_pending {
            return;
        }
        *last = Some(now);
        drop(last);
        if self.replace_rustypipe().is_ok() {
            self.rebuilds.fetch_add(1, Ordering::SeqCst);
        }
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
