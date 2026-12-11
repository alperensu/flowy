//! Sağlayıcı (YouTube Music) istekleri için kalıcı çalışma zamanı.
//!
//! Tek iş parçacığı, `enable_all` (G/Ç + zaman) ve süreç boyunca açık: `YtMusic`in HTTP
//! bağlantı havuzu bu çalışma zamanında açılan bağlantıları tutar; çalışma zamanı bırakılırsa
//! sonraki istekler ölü bağlantılara düşebilir. UI hiçbir zaman ağı beklemez; sonuçlar
//! `bridge::post` ile UI iş parçacığına döner.

use std::future::Future;
use std::sync::Arc;

use flowy_ytmusic::YtMusic;

#[derive(Clone)]
pub struct Meta {
    handle: tokio::runtime::Handle,
    pub yt: Arc<YtMusic>,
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
        Ok(Meta { handle, yt })
    }

    pub fn spawn(&self, fut: impl Future<Output = ()> + Send + 'static) {
        self.handle.spawn(fut);
    }
}
