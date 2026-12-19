//! "Cihazlarım" (LAN eşitleme) yaşam döngüsü, arayüzden bağımsız: host (bu bilgisayarı paylaş),
//! alıcı (başka bir bilgisayara bağlan), loopback çalma geçidi ve çekirdeğin `lan` sağlayıcısı.
//!
//! Arayüz (`pages/devices.rs`) bu yapıyı kullanır; uçtan uca testler de aynı yapıyla iki
//! "uygulama örneği" kurar (`tests/lan_e2e.rs`). Burada hiçbir şey ekrana çizilmez; ağ ve dosya
//! işleri çağıran iş parçacığında yapılır, arayüz bunları kendi iş parçacıklarında çağırır.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Context as _;
use flowy_lan::{
    FileTokenStore, HostConfig, LanAudio, LanGateway, LanHost, LanReceiver, PairApprover,
    ReceiverConfig,
};
use flowy_local::LocalLibrary;
use flowy_store::Store;

/// Açılışta kayıtlı paylaşım durumunun sonucu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Restore {
    /// Paylaşım kapalıydı ya da hiç açılmamıştı.
    Off,
    /// Kayıtlı adreste yeniden başladı.
    Running(SocketAddr),
    /// Paylaşım açıktı ama kayıtlı ağ adresi artık bu bilgisayarda yok: kapalı kalır.
    AddressGone(Ipv4Addr),
    /// Adres duruyor ama dinleyici başlatılamadı (örn. bağlantı noktası açılamadı).
    Failed(Ipv4Addr),
}

/// Eşleşme penceresinin arayüze verilen görünümü.
#[derive(Clone, PartialEq, Eq)]
pub struct PairingView {
    /// QR ve kopyalama metni (`flowy-pair:v1:…`); gizli kod içerir, günlüğe yazılmaz.
    pub text: String,
    pub valid_for: Duration,
}

impl std::fmt::Debug for PairingView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PairingView")
            .field("text", &"<gizli>")
            .field("valid_for", &self.valid_for)
            .finish()
    }
}

/// Kurulum ayarları (ürün değerleri; testler kısaltır ve `allow_loopback` açar).
#[derive(Debug, Clone, Default)]
pub struct ServiceConfig {
    pub host: HostConfig,
    pub receiver: ReceiverConfig,
}

pub struct LanService {
    host: Arc<LanHost>,
    receiver: Arc<LanReceiver>,
    gateway: Mutex<Option<Arc<LanGateway>>>,
    store: Store,
    /// Serializes restore, enable, disable, shutdown and `remember_address`: the persisted
    /// setting and the running host never disagree because two of them interleaved.
    lifecycle: Mutex<()>,
}

/// Uygulama veri klasörü altındaki LAN klasörleri.
pub fn host_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("lan")
}
pub fn token_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("lan").join("tokens")
}
pub fn offline_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("lan-offline")
}

impl LanService {
    /// Hiçbir şey bağlamaz, sertifika üretmez, ağa çıkmaz.
    pub fn new(
        store: Store,
        library: LocalLibrary,
        data_dir: &Path,
        approver: Arc<dyn PairApprover>,
        cfg: ServiceConfig,
    ) -> anyhow::Result<Arc<Self>> {
        let host = LanHost::new(
            store.clone(),
            library,
            host_dir(data_dir),
            approver,
            cfg.host,
        )?;
        // Belirteçler uygulama veri klasöründe cihaz başına özel dosyadadır (testler kullanıcının
        // anahtar deposuna dokunmaz).
        let tokens = Arc::new(FileTokenStore::new(token_dir(data_dir)));
        let receiver = LanReceiver::new(store.clone(), tokens, offline_dir(data_dir), cfg.receiver);
        Ok(Arc::new(Self {
            host: Arc::new(host),
            receiver: Arc::new(receiver),
            gateway: Mutex::new(None),
            store,
            lifecycle: Mutex::new(()),
        }))
    }

    pub fn host(&self) -> &Arc<LanHost> {
        &self.host
    }

    pub fn receiver(&self) -> &Arc<LanReceiver> {
        &self.receiver
    }

    /// Alıcı tarafını hazırlar: çevrimdışı kopyaları denetler, çalma geçidini başlatır ve
    /// çekirdeğe `lan` sağlayıcısını kurar. Bir kez çağrılır (tekrarı zararsız).
    pub fn install_audio(&self) -> anyhow::Result<()> {
        let mut g = self.gateway.lock().unwrap_or_else(|e| e.into_inner());
        if g.is_some() {
            return Ok(());
        }
        self.receiver
            .reconcile_offline()
            .context("çevrimdışı kopyalar denetlenemedi")?;
        let gateway = Arc::new(LanGateway::start(self.receiver.clone())?);
        flowy_core::install_lan_audio(Arc::new(LanAudio::new(
            self.receiver.clone(),
            gateway.clone(),
        )));
        *g = Some(gateway);
        Ok(())
    }

    /// Paylaşım açıksa kayıtlı adreste yeniden başlatır. `available`: bu bilgisayarın şu anki
    /// özel IPv4 adresleri; kayıtlı adres bunların içinde değilse paylaşım kapalı kalır.
    pub fn restore(&self, available: &[Ipv4Addr]) -> Restore {
        let _one = self.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
        // The user got there first: the host already runs. That is success; nothing is
        // written (a failed second start must never turn the saved setting off).
        if let Some(addr) = self.running_addr() {
            return Restore::Running(addr);
        }
        let Ok(state) = self.store.lan_host_state(self.host.host_id()) else {
            return Restore::Off;
        };
        if !state.enabled {
            return Restore::Off;
        }
        // Başarısız her geri yükleme "kapalı"yı KALICI yazar: sonradan başka bir ağ seçmek
        // paylaşımı kullanıcının açık isteği olmadan bir sonraki açılışta başlatmasın.
        let off = |r: Restore| {
            let _ = self.store.lan_set_host_enabled(false);
            r
        };
        let Some(addr) = state.bind_addr.and_then(|a| a.parse::<Ipv4Addr>().ok()) else {
            return off(Restore::Off);
        };
        if !available.contains(&addr) {
            return off(Restore::AddressGone(addr));
        }
        match self.host.start(addr, None) {
            Ok(sock) => Restore::Running(sock),
            Err(_) => off(Restore::Failed(addr)),
        }
    }

    /// Paylaşımı seçilen adreste başlatır ve açık olarak kaydeder.
    pub fn enable(&self, address: Ipv4Addr) -> anyhow::Result<SocketAddr> {
        let _one = self.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
        if self.host.is_running() {
            self.host.stop();
        }
        self.host.start(address, None)
    }

    /// Kullanıcı kapattı: dinleyici kapanır, canlı akışlar kesilir, ayar kapalı kaydedilir.
    pub fn disable(&self) {
        let _one = self.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
        self.host.stop();
    }

    /// Paylaşım kapalıyken seçilen ağ adresini kaydeder (bir sonraki açılışta önerilir).
    /// Does nothing while the host runs: the address it actually bound was saved by `start`
    /// and must not be replaced by a choice the host is not using.
    pub fn remember_address(&self, address: Ipv4Addr) -> anyhow::Result<()> {
        let _one = self.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
        if self.host.is_running() {
            return Ok(());
        }
        let state = self.store.lan_host_state(self.host.host_id())?;
        self.store
            .lan_set_host_endpoint(&address.to_string(), state.port)
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn running_addr(&self) -> Option<SocketAddr> {
        self.host.local_addr().filter(|_| self.host.is_running())
    }

    /// Eşleşme penceresini açar (2 dk, tek kullanımlık kod).
    pub fn open_pairing(&self) -> anyhow::Result<PairingView> {
        let (offer, text) = self.host.open_pairing()?;
        Ok(PairingView {
            text,
            valid_for: offer.valid_for,
        })
    }

    /// Uygulama çıkışı: dinleyici ve geçit kapanır, ayar (açık/kapalı) korunur.
    pub fn shutdown(&self) {
        let _one = self.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
        self.host.shutdown();
        if let Some(g) = self
            .gateway
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            g.stop();
            flowy_core::clear_lan_audio();
        }
    }
}

impl Drop for LanService {
    fn drop(&mut self) {
        self.shutdown();
    }
}
