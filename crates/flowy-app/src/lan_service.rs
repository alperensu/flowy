//! "Cihazlarım" (LAN eşitleme) yaşam döngüsü, arayüzden bağımsız: host (bu bilgisayarı paylaş),
//! alıcı (başka bir bilgisayara bağlan), loopback çalma geçidi ve çekirdeğin `lan` sağlayıcısı.
//!
//! Arayüz (`pages/devices.rs`) bu yapıyı kullanır; uçtan uca testler de aynı yapıyla iki
//! "uygulama örneği" kurar (`tests/lan_e2e.rs`). Burada hiçbir şey ekrana çizilmez; ağ ve dosya
//! işleri çağıran iş parçacığında yapılır, arayüz bunları kendi iş parçacıklarında çağırır.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Context as _;
use flowy_lan::{
    FileTokenStore, HostConfig, LanAudio, LanGateway, LanHost, LanInterface, LanReceiver,
    PairApprover, ReceiverConfig,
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
    /// Kayıtlı adres gitmişti; eşleşmiş bir cihaz olduğu için aynı özel ağdaki yeni adreste
    /// yeniden başladı (`from` → dinlenen adres). TLS kimliği değişmedi.
    Moved { from: Ipv4Addr, to: SocketAddr },
}

/// `old` adresinin ağında (aynı alt ağ) olan ilk arayüz adresi. Başka ağdaki bir adrese
/// kendiliğinden geçilmez: cihazlar yalnız aynı ağda yeniden bulunabilir.
pub fn replacement_address(old: Ipv4Addr, interfaces: &[LanInterface]) -> Option<Ipv4Addr> {
    // Eski adresin ağını yeni arayüzlerin maskesiyle karşılaştır; link-local en sona kalır.
    interfaces
        .iter()
        .find(|i| i.address != old && i.same_subnet(old))
        .map(|i| i.address)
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
    /// The provider this service installed in the core (cleared only if still the current one).
    audio: Mutex<Option<Arc<dyn flowy_plugin_api::AudioProvider>>>,
    store: Store,
    /// Audio gateway and saved sharing were brought up; `shutdown` clears it, so a service that
    /// is installed again in the same process starts again.
    booted: AtomicBool,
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
            audio: Mutex::new(None),
            store,
            booted: AtomicBool::new(false),
            lifecycle: Mutex::new(()),
        }))
    }

    pub fn host(&self) -> &Arc<LanHost> {
        &self.host
    }

    pub fn receiver(&self) -> &Arc<LanReceiver> {
        &self.receiver
    }

    /// `true`: hizmeti ayağa kaldırmak çağırana düşer (ilk kez ya da `shutdown` sonrası).
    pub fn begin_boot(&self) -> bool {
        !self.booted.swap(true, Ordering::SeqCst)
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
        let audio: Arc<dyn flowy_plugin_api::AudioProvider> =
            Arc::new(LanAudio::new(self.receiver.clone(), gateway.clone()));
        flowy_core::install_lan_audio(audio.clone());
        *self.audio.lock().unwrap_or_else(|e| e.into_inner()) = Some(audio);
        *g = Some(gateway);
        Ok(())
    }

    /// Paylaşım açıksa kayıtlı adreste yeniden başlatır. `available`: bu bilgisayarın şu anki
    /// özel IPv4 adresleri; kayıtlı adres bunların içinde değilse paylaşım kapalı kalır.
    pub fn restore(&self, available: &[Ipv4Addr]) -> Restore {
        self.restore_inner(available, &[])
    }

    /// Gibi [`LanService::restore`]; ayrıca kayıtlı adres gitmişse ve eşleşmiş aktif bir cihaz
    /// varsa aynı ağdaki yeni adrese geçer ([`Restore::Moved`]).
    pub fn restore_on(&self, interfaces: &[LanInterface]) -> Restore {
        let addrs: Vec<Ipv4Addr> = interfaces.iter().map(|i| i.address).collect();
        self.restore_inner(&addrs, interfaces)
    }

    fn has_paired_device(&self) -> bool {
        self.store
            .lan_devices()
            .map(|d| d.iter().any(|d| d.state == flowy_store::DEVICE_ACTIVE))
            .unwrap_or(false)
    }

    /// Çalışırken ağ adresi değişti (DHCP, Wi-Fi değişimi): dinleyici eski adreste kaldıysa ve
    /// eşleşmiş cihaz varsa aynı ağdaki yeni adrese taşınır. Yeni dinlenen adres ya da `None`.
    pub fn check_network(&self, interfaces: &[LanInterface]) -> Option<SocketAddr> {
        let _one = self.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
        let SocketAddr::V4(now) = self.running_addr()? else {
            return None;
        };
        if interfaces.iter().any(|i| i.address == *now.ip()) || !self.has_paired_device() {
            return None;
        }
        let to = replacement_address(*now.ip(), interfaces)?;
        // Kullanıcı ayarı (açık) korunur: yalnız dinleyici yeni adrese geçer.
        self.host.shutdown();
        self.host.start(to, None).ok()
    }

    fn restore_inner(&self, available: &[Ipv4Addr], interfaces: &[LanInterface]) -> Restore {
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
            // Eşleşmiş cihaz varsa aynı ağda yeni adres aranır; yoksa eskisi gibi kapalı kalır.
            if self.has_paired_device()
                && let Some(to) = replacement_address(addr, interfaces)
                && let Ok(sock) = self.host.start(to, None)
            {
                return Restore::Moved {
                    from: addr,
                    to: sock,
                };
            }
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
        self.booted.store(false, Ordering::SeqCst);
        self.host.shutdown();
        if let Some(g) = self
            .gateway
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            g.stop();
            if let Some(a) = self.audio.lock().unwrap_or_else(|e| e.into_inner()).take() {
                flowy_core::clear_lan_audio_if(&a);
            }
        }
    }
}

impl Drop for LanService {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn iface(addr: [u8; 4]) -> LanInterface {
        let address = Ipv4Addr::from(addr);
        let netmask = Ipv4Addr::new(255, 255, 255, 0);
        LanInterface {
            name: "wifi".into(),
            address,
            netmask,
            broadcast: flowy_lan::broadcast_of(address, netmask),
        }
    }

    fn service_over(store: Store, data: &Path) -> Arc<LanService> {
        let (approver, _requests) = flowy_lan::ChannelApprover::new(Duration::from_secs(1));
        LanService::new(
            store.clone(),
            LocalLibrary::new(store, data.join("covers")),
            data,
            Arc::new(approver),
            ServiceConfig::default(),
        )
        .unwrap()
    }

    /// H-03: veritabanı açılamayınca boş yedek depo "kaydı yok" der; gerçek klasördeki
    /// indirilmiş ve yarım dosyalar buna bakılarak silinmez.
    #[test]
    fn an_in_memory_store_never_cleans_the_real_offline_folder() {
        let dir = tempfile::tempdir().unwrap();
        let offline = offline_dir(dir.path());
        std::fs::create_dir_all(&offline).unwrap();
        let done = offline.join("11111111-1111-4111-8111-111111111111.audio");
        let part = offline.join("22222222-2222-4222-8222-222222222222.audio.part");
        for f in [&done, &part] {
            std::fs::write(f, b"ses").unwrap();
        }
        let s = service_over(Store::open_in_memory().unwrap(), dir.path());
        s.install_audio().unwrap();
        s.shutdown();
        assert!(done.is_file() && part.is_file());

        // Kalıcı depoda temizlik eskisi gibi çalışır.
        let s = service_over(
            Store::open(&dir.path().join("flowy.db")).unwrap(),
            dir.path(),
        );
        s.install_audio().unwrap();
        s.shutdown();
        assert!(!done.exists() && !part.exists());
    }

    /// L-02: kapatılan hizmet aynı süreçte yeniden kurulursa geçit yeniden başlar.
    #[test]
    fn a_shut_down_service_boots_again() {
        let dir = tempfile::tempdir().unwrap();
        let s = service_over(
            Store::open(&dir.path().join("flowy.db")).unwrap(),
            dir.path(),
        );
        assert!(s.begin_boot());
        assert!(
            !s.begin_boot(),
            "çalışan hizmet ikinci kez ayağa kaldırılmaz"
        );
        s.install_audio().unwrap();
        s.shutdown();
        assert!(s.gateway.lock().unwrap().is_none());
        assert!(s.begin_boot());
        s.install_audio().unwrap();
        assert!(s.gateway.lock().unwrap().is_some());
        s.shutdown();
    }

    #[test]
    fn a_moved_address_is_found_only_in_the_same_network() {
        let old = Ipv4Addr::new(192, 168, 1, 20);
        assert_eq!(
            replacement_address(old, &[iface([192, 168, 1, 57]), iface([10, 0, 0, 5])]),
            Some(Ipv4Addr::new(192, 168, 1, 57))
        );
        // Another network is never adopted on its own.
        assert_eq!(replacement_address(old, &[iface([10, 0, 0, 5])]), None);
        assert_eq!(replacement_address(old, &[]), None);
    }
}
