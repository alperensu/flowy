//! Sağlayıcı (YouTube Music) istekleri için kalıcı çalışma zamanı.
//!
//! Tek iş parçacığı, `enable_all` (G/Ç + zaman) ve süreç boyunca açık: `YtMusic`in HTTP
//! bağlantı havuzu bu çalışma zamanında açılan bağlantıları tutar; çalışma zamanı bırakılırsa
//! sonraki istekler ölü bağlantılara düşebilir. UI hiçbir zaman ağı beklemez; sonuçlar
//! `bridge::post` ile UI iş parçacığına döner.

use std::future::Future;
use std::sync::Arc;

pub(crate) mod automatic;
pub use automatic::Automatic;

use flowy_plugin_api::{ErrorKind, ProviderError, ProviderResult};
use flowy_ytmusic::YtMusic;

#[derive(Clone)]
pub struct Meta {
    handle: tokio::runtime::Handle,
    pub yt: Arc<YtMusic>,
    pub lists: Option<Automatic>,
}

impl Meta {
    pub fn start(yt: Arc<YtMusic>) -> anyhow::Result<Meta> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("flowy-meta".into())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(e) => {
                        let _ = tx.send(Err(anyhow::anyhow!("çalışma zamanı kurulamadı: {e}")));
                        return;
                    }
                };
                let _ = tx.send(Ok(rt.handle().clone()));
                rt.block_on(std::future::pending::<()>());
            })?;
        let handle = rx.recv()??;
        Ok(Meta {
            handle,
            yt,
            lists: None,
        })
    }

    /// Verilen çalışma zamanıyla. Sürülmeyen bir çalışma zamanında işler sırada bekler, ağa
    /// çıkılmaz.
    #[cfg(test)]
    pub fn on(handle: tokio::runtime::Handle, yt: Arc<YtMusic>) -> Meta {
        Meta {
            handle,
            yt,
            lists: None,
        }
    }

    pub fn spawn(&self, fut: impl Future<Output = ()> + Send + 'static) {
        self.handle.spawn(fut);
    }

    /// `spawn` ile aynı; dönen tutamaçla iş yarıda bırakılabilir (sayfa kapandı).
    pub fn spawn_abortable(
        &self,
        fut: impl Future<Output = ()> + Send + 'static,
    ) -> tokio::task::AbortHandle {
        self.handle.spawn(fut).abort_handle()
    }
}

/// Sağlayıcı çağrısını ayrı görevde çalıştırır. Çağrı içinde bir panik olursa (ör.
/// rustypipe ağ yokken `unwrap` ile düşer) görev sessizce ölür ve sonucu bekleyen sayfa
/// sonsuza dek "yükleniyor"da kalırdı; burada bu durum sıradan bir ağ hatasına çevrilir.
/// Meta çalışma zamanındaki bir görevin içinden çağrılmalıdır.
pub async fn guarded<T: Send + 'static>(
    fut: impl Future<Output = ProviderResult<T>> + Send + 'static,
) -> ProviderResult<T> {
    settled(tokio::spawn(fut).await)
}

/// `guarded` ile aynı; bekleyen iş bırakılırsa (`Meta::spawn_abortable` tutamacı) sağlayıcı
/// isteği de durur.
pub async fn guarded_abortable<T: Send + 'static>(
    fut: impl Future<Output = ProviderResult<T>> + Send + 'static,
) -> ProviderResult<T> {
    struct StopOnDrop(tokio::task::AbortHandle);
    impl Drop for StopOnDrop {
        fn drop(&mut self) {
            self.0.abort();
        }
    }
    let task = tokio::spawn(fut);
    let _stop = StopOnDrop(task.abort_handle());
    settled(task.await)
}

fn settled<T>(done: Result<ProviderResult<T>, tokio::task::JoinError>) -> ProviderResult<T> {
    match done {
        Ok(r) => r,
        Err(e) => Err(ProviderError::new(
            ErrorKind::Network,
            if e.is_panic() {
                "sağlayıcı isteği beklenmedik biçimde durdu"
            } else {
                "sağlayıcı isteği iptal edildi"
            },
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("çalışma zamanı")
    }

    #[test]
    fn guarded_turns_panic_into_network_error() {
        let r: ProviderResult<u8> = rt().block_on(guarded(async { panic!("rustypipe unwrap") }));
        let e = r.expect_err("panik hataya dönmeli");
        assert_eq!(e.kind, ErrorKind::Network);
    }

    #[test]
    fn guarded_passes_results_through() {
        let r = rt().block_on(guarded(async { Ok::<u8, ProviderError>(7) }));
        assert_eq!(r, Ok(7));
    }
}
