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

type AudioPair = (Arc<LanGateway>, Arc<dyn flowy_plugin_api::AudioProvider>);

/// Açılış ve kapanışın paylaştığı bellek içi durum (ağ/dosya işi sürerken hiç tutulmaz).
struct BootState {
    /// Hizmet ayağa kaldırıldı (ya da kaldırılıyor); `shutdown` en sonda sıfırlar.
    booted: bool,
    /// İlk açılış (`load_accept`, `install_audio`, `restore_on`) hâlâ sürüyor.
    booting: bool,
    /// `shutdown` çalışıyor ya da bitti; yeni bir `begin_boot`/`attach_boot` başlayana dek
    /// açılış işleri geçit ya da HTTPS sunucusu başlatmaz.
    closed: bool,
    /// `shutdown` gövdesi hâlâ `lifecycle` altında çalışıyor.
    shutting_down: bool,
    /// Her `shutdown`ta artar: yeni bir açılış `closed`'ı temizlese bile daha eski bir açılış
    /// iş parçacığı geçit ya da HTTPS sunucusunu başlatamaz.
    generation: u64,
}

/// [`LanService::attach_boot`] sonucu: çağıran hizmeti ayağa kaldıracak mı, ilk açılış
/// sürüyor mu, yoksa hizmet zaten hazır mı.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootAttach {
    /// Hizmeti ayağa kaldırmak çağırana düşer (ilk kez ya da `shutdown` sonrası); verilen
    /// nesil açılış iş parçacığına taşınır.
    Start(u64),
    /// İlk açılış başka bir iş parçacığında hâlâ sürüyor (aynı nesil).
    InProgress(u64),
    /// Hizmet zaten ayağa kalkmış (geçerli nesil).
    Ready(u64),
}

pub struct LanService {
    host: Arc<LanHost>,
    receiver: Arc<LanReceiver>,
    /// Çalma geçidi ve çekirdeğe kurulan ses sağlayıcısı tek kilitte tutulur: `shutdown`
    /// ikisini birlikte çıkarır, sonradan kurulan yeni sağlayıcıyı eski kapanış silemez.
    gateway: Mutex<Option<AudioPair>>,
    store: Store,
    /// Açılış durumu ve kapanış nesli (kilit sırası: `lifecycle` → `boot`; `gateway` ile
    /// birlikte tutulmaz).
    boot: Mutex<BootState>,
    /// `install_audio`, `restore`, `enable`, `disable`, `shutdown`, `check_network` ve
    /// `remember_address` çağrılarını sıraya sokar.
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
            boot: Mutex::new(BootState {
                booted: false,
                booting: false,
                closed: false,
                shutting_down: false,
                generation: 0,
            }),
            lifecycle: Mutex::new(()),
        }))
    }

    pub fn host(&self) -> &Arc<LanHost> {
        &self.host
    }

    pub fn receiver(&self) -> &Arc<LanReceiver> {
        &self.receiver
    }

    /// Arayüzün hizmete bağlanışı: ilk bağlanan (ya da `shutdown` sonrası ilk bağlanan)
    /// [`BootAttach::Start`] alır; ilk açılış sürerken bağlanan [`BootAttach::InProgress`];
    /// açılış bittikten sonra bağlanan [`BootAttach::Ready`].
    pub fn attach_boot(&self) -> BootAttach {
        let mut b = self.boot.lock().unwrap_or_else(|e| e.into_inner());
        if !b.booted && !b.shutting_down {
            b.booted = true;
            b.booting = true;
            b.closed = false;
            BootAttach::Start(b.generation)
        } else if b.booting {
            BootAttach::InProgress(b.generation)
        } else {
            BootAttach::Ready(b.generation)
        }
    }

    /// `true`: hizmeti ayağa kaldırmak çağırana düşer (ilk kez ya da `shutdown` sonrası).
    pub fn begin_boot(&self) -> bool {
        matches!(self.attach_boot(), BootAttach::Start(_))
    }

    /// İlk açılış (`load_accept`, `install_audio`, `restore_on`) tamamlandı: sonraki
    /// bağlantılar artık meşgul beklemez. Açılış nesli hâlâ geçerliyse `true` döner.
    pub fn finish_boot(&self, boot_gen: u64) -> bool {
        let mut b = self.boot.lock().unwrap_or_else(|e| e.into_inner());
        if b.generation == boot_gen {
            b.booting = false;
            !b.closed
        } else {
            false
        }
    }

    /// Verilen açılış nesli hâlâ geçerli mi (`shutdown` tarafından geçersiz kılınmadıysa `true`).
    pub fn is_boot_current(&self, boot_gen: u64) -> bool {
        let b = self.boot.lock().unwrap_or_else(|e| e.into_inner());
        !b.closed && b.generation == boot_gen
    }

    /// İlk açılış iş parçacığı hâlâ sürüyor mu.
    pub fn is_booting(&self) -> bool {
        self.boot.lock().unwrap_or_else(|e| e.into_inner()).booting
    }

    /// Alıcı tarafını hazırlar: çevrimdışı kopyaları denetler, çalma geçidini başlatır ve
    /// çekirdeğe `lan` sağlayıcısını kurar. Bir kez çağrılır (tekrarı zararsız).
    /// Kapanmış bir hizmette yeni `begin_boot` gelmeden hiçbir şey başlatmaz.
    pub fn install_audio(&self) -> anyhow::Result<()> {
        self.install_audio_inner(None)
    }

    /// Yalnız `boot_gen` hâlâ geçerliyse [`LanService::install_audio`] çalıştırır: `shutdown`
    /// sonrası gecikmiş bir açılış iş parçacığı geçidi yeniden başlatmaz.
    pub fn install_audio_for(&self, boot_gen: u64) -> anyhow::Result<()> {
        self.install_audio_inner(Some(boot_gen))
    }

    fn install_audio_inner(&self, expected_gen: Option<u64>) -> anyhow::Result<()> {
        // Kilit sırası: önce `lifecycle`, sonra (ayrı ayrı) `boot` ve `gateway`.
        let _one = self.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
        {
            let b = self.boot.lock().unwrap_or_else(|e| e.into_inner());
            if b.closed || expected_gen.is_some_and(|g| b.generation != g) {
                return Ok(());
            }
        }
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
        *g = Some((gateway, audio));
        Ok(())
    }

    /// Paylaşım açıksa kayıtlı adreste yeniden başlatır. `available`: bu bilgisayarın şu anki
    /// özel IPv4 adresleri; kayıtlı adres bunların içinde değilse paylaşım kapalı kalır.
    pub fn restore(&self, available: &[Ipv4Addr]) -> Restore {
        self.restore_inner(available, &[], None)
    }

    /// Gibi [`LanService::restore`]; ayrıca kayıtlı adres gitmişse ve eşleşmiş aktif bir cihaz
    /// varsa aynı ağdaki yeni adrese geçer ([`Restore::Moved`]).
    pub fn restore_on(&self, interfaces: &[LanInterface]) -> Restore {
        let addrs: Vec<Ipv4Addr> = interfaces.iter().map(|i| i.address).collect();
        self.restore_inner(&addrs, interfaces, None)
    }

    /// Yalnız `boot_gen` hâlâ geçerliyse [`LanService::restore_on`] çalıştırır: `shutdown`
    /// sonrası gecikmiş bir açılış iş parçacığı HTTPS sunucusunu yeniden başlatmaz.
    pub fn restore_on_for(&self, boot_gen: u64, interfaces: &[LanInterface]) -> Restore {
        let addrs: Vec<Ipv4Addr> = interfaces.iter().map(|i| i.address).collect();
        self.restore_inner(&addrs, interfaces, Some(boot_gen))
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

    fn restore_inner(
        &self,
        available: &[Ipv4Addr],
        interfaces: &[LanInterface],
        expected_gen: Option<u64>,
    ) -> Restore {
        let _one = self.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(boot_gen) = expected_gen {
            let b = self.boot.lock().unwrap_or_else(|e| e.into_inner());
            if b.closed || b.generation != boot_gen {
                return Restore::Off;
            }
        }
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
        // Kilit sırası: önce `lifecycle`, sonra (ayrı ayrı) `boot` ve `gateway`.
        let _one = self.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
        {
            let mut b = self.boot.lock().unwrap_or_else(|e| e.into_inner());
            b.generation = b.generation.wrapping_add(1);
            b.booting = false;
            b.closed = true;
            b.shutting_down = true;
        }
        self.host.shutdown();
        let pair = self
            .gateway
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some((g, a)) = pair {
            g.stop();
            flowy_core::clear_lan_audio_if(&a);
        }
        // `booted` en sonda, hâlâ `lifecycle` altındayken sıfırlanır: kapanış bitmeden
        // yeni bir `begin_boot` / `attach_boot` başlayamaz.
        let mut b = self.boot.lock().unwrap_or_else(|e| e.into_inner());
        b.booted = false;
        b.shutting_down = false;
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

    /// Çekirdekteki tek `LAN_AUDIO` yuvasına dokunan testler birbirini ezmesin.
    static AUDIO_TEST: Mutex<()> = Mutex::new(());

    struct DummyOnline;

    #[async_trait::async_trait]
    impl flowy_plugin_api::AudioProvider for DummyOnline {
        fn id(&self) -> &str {
            "dummy"
        }

        async fn resolve_streams(
            &self,
            _track: &flowy_plugin_api::Track,
        ) -> flowy_plugin_api::ProviderResult<Vec<flowy_plugin_api::AudioStream>> {
            unreachable!()
        }
    }

    /// Çekirdekte `lan` ses sağlayıcısı şu an kurulu mu.
    fn lan_audio_installed(store: &Store) -> bool {
        use flowy_plugin_api::AudioProvider as _;
        let core = flowy_core::LocalFirstAudio::new(
            Arc::new(DummyOnline),
            Arc::new(flowy_core::LibraryFiles::new(store.clone())),
        );
        let track = flowy_plugin_api::Track {
            provider: flowy_store::LAN_PROVIDER.into(),
            id: "gecersiz".into(),
            title: String::new(),
            artists: Vec::new(),
            album: None,
            duration_ms: None,
            thumbnails: Vec::new(),
            explicit: false,
            view_count: None,
        };
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let err = rt.block_on(core.resolve_streams(&track)).unwrap_err();
        !err.message.contains("kapalı")
    }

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

    fn service_over_with(store: Store, data: &Path, cfg: ServiceConfig) -> Arc<LanService> {
        let (approver, _requests) = flowy_lan::ChannelApprover::new(Duration::from_secs(1));
        LanService::new(
            store.clone(),
            LocalLibrary::new(store, data.join("covers")),
            data,
            Arc::new(approver),
            cfg,
        )
        .unwrap()
    }

    fn service_over(store: Store, data: &Path) -> Arc<LanService> {
        service_over_with(store, data, ServiceConfig::default())
    }

    /// H-03: veritabanı açılamayınca boş yedek depo "kaydı yok" der; gerçek klasördeki
    /// indirilmiş ve yarım dosyalar buna bakılarak silinmez.
    #[test]
    fn an_in_memory_store_never_cleans_the_real_offline_folder() {
        let _serial = AUDIO_TEST.lock().unwrap_or_else(|e| e.into_inner());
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
        let _serial = AUDIO_TEST.lock().unwrap_or_else(|e| e.into_inner());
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

    /// Kapanış ile yeni ses sağlayıcısı kurulumu yarıştığında eski kapanış yeni sağlayıcıyı
    /// asla kaldırmaz; geçit ve sağlayıcı aynı kilitten birlikte alınır.
    #[test]
    fn shutdown_racing_install_keeps_the_new_provider() {
        let _serial = AUDIO_TEST.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("flowy.db")).unwrap();
        let s = service_over(store.clone(), dir.path());
        flowy_core::clear_lan_audio();
        assert!(!lan_audio_installed(&store));

        for _ in 0..5 {
            assert!(s.begin_boot());
            s.install_audio().unwrap();
            assert!(lan_audio_installed(&store));
            let old_port = s.gateway.lock().unwrap().as_ref().unwrap().0.port();

            let s_down = s.clone();
            let s_up = s.clone();
            let down = std::thread::spawn(move || s_down.shutdown());
            let up = std::thread::spawn(move || {
                while !s_up.begin_boot() {
                    std::thread::yield_now();
                }
                s_up.install_audio().unwrap();
            });
            down.join().unwrap();
            up.join().unwrap();

            let new_port = s
                .gateway
                .lock()
                .unwrap()
                .as_ref()
                .expect("yeni geçit kurulu olmalı")
                .0
                .port();
            assert_ne!(new_port, old_port);
            assert!(
                lan_audio_installed(&store),
                "eski kapanış yeni sağlayıcıyı silmemeli"
            );
            s.shutdown();
            assert!(!lan_audio_installed(&store));
        }

        // Farklı bir hizmetin sonradan kurduğu sağlayıcıyı eski hizmetin kapanışı silmez.
        let s2 = service_over(store.clone(), dir.path());
        assert!(s.begin_boot());
        s.install_audio().unwrap();
        assert!(s2.begin_boot());
        s2.install_audio().unwrap();
        s.shutdown();
        assert!(lan_audio_installed(&store));
        s2.shutdown();
        assert!(!lan_audio_installed(&store));
    }

    /// `shutdown` sonrası koşan gecikmiş açılış iş parçacığı geçidi de HTTPS sunucusunu da
    /// yeniden başlatmaz; yeni bir açılış başladığında bile eski nesil dokunamaz.
    #[test]
    fn boot_after_shutdown_starts_nothing() {
        let _serial = AUDIO_TEST.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("flowy.db")).unwrap();
        let s = service_over_with(
            store.clone(),
            dir.path(),
            ServiceConfig {
                host: HostConfig {
                    allow_loopback: true,
                    ..HostConfig::default()
                },
                receiver: ReceiverConfig::default(),
            },
        );
        flowy_core::clear_lan_audio();

        // Depoda "paylaşım açık + 127.0.0.1" kaydı hazırla, sonra kapat.
        s.enable(Ipv4Addr::LOCALHOST).unwrap();
        s.shutdown();
        assert!(s.running_addr().is_none());

        let BootAttach::Start(old_gen) = s.attach_boot() else {
            panic!("ilk açılış başlamalı");
        };
        assert!(s.is_booting());
        s.shutdown();
        assert!(!s.is_booting());
        assert!(!s.is_boot_current(old_gen));

        // Gecikmiş açılış iş parçacığı kapanıştan sonra çalışır: hiçbir şey başlamaz.
        let lo = iface([127, 0, 0, 1]);
        s.install_audio_for(old_gen).unwrap();
        assert!(s.gateway.lock().unwrap().is_none());
        assert!(!lan_audio_installed(&store));
        assert_eq!(
            s.restore_on_for(old_gen, std::slice::from_ref(&lo)),
            Restore::Off
        );
        assert!(s.running_addr().is_none());
        // Yeni `begin_boot` gelmeden doğrudan `install_audio` da geçit başlatmaz.
        s.install_audio().unwrap();
        assert!(s.gateway.lock().unwrap().is_none());
        // Kalıcı "açık" ayarı eski açılış yüzünden kapatılmadı.
        assert!(store.lan_host_state(s.host().host_id()).unwrap().enabled);

        // Yeni açılış başlayınca bile eski neslin çağrıları hiçbir şey başlatmaz.
        let BootAttach::Start(new_gen) = s.attach_boot() else {
            panic!("yeni açılış başlamalı");
        };
        assert_ne!(new_gen, old_gen);
        s.install_audio_for(old_gen).unwrap();
        assert!(s.gateway.lock().unwrap().is_none());
        assert_eq!(
            s.restore_on_for(old_gen, std::slice::from_ref(&lo)),
            Restore::Off
        );
        assert!(s.running_addr().is_none());

        // Yeni nesil normal biçimde geçidi ve HTTPS sunucusunu başlatır.
        s.install_audio_for(new_gen).unwrap();
        assert!(s.gateway.lock().unwrap().is_some());
        assert!(matches!(
            s.restore_on_for(new_gen, std::slice::from_ref(&lo)),
            Restore::Running(_)
        ));
        assert!(s.running_addr().is_some());
        assert!(s.finish_boot(new_gen));
        assert!(!s.is_booting());
        s.shutdown();
        assert!(!lan_audio_installed(&store));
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
