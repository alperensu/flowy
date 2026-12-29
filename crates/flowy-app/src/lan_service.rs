//! "Cihazlarım" (LAN eşitleme) yaşam döngüsü, arayüzden bağımsız: host (bu bilgisayarı paylaş),
//! alıcı (başka bir bilgisayara bağlan), loopback çalma geçidi ve çekirdeğin `lan` sağlayıcısı.
//!
//! Arayüz (`pages/devices.rs`) bu yapıyı kullanır; uçtan uca testler de aynı yapıyla iki
//! "uygulama örneği" kurar (`tests/lan_e2e.rs`). Burada hiçbir şey ekrana çizilmez; ağ ve dosya
//! işleri çağıran iş parçacığında yapılır, arayüz bunları kendi iş parçacıklarında çağırır.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Context as _;
use flowy_lan::{
    FileTokenStore, HostConfig, LanAudio, LanGateway, LanHost, LanInterface, LanReceiver, Listener,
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
    /// Kayıtlı adres gitmişti; eşleşmiş bir cihaz olduğu için aynı özel ağdaki yeni adreste
    /// yeniden başladı (`from` → dinlenen adres). TLS kimliği değişmedi.
    Moved { from: Ipv4Addr, to: SocketAddr },
    /// Şu an başlatılamadı ama eşleşmiş bir cihaz var: ayar açık kalır, hizmet bekler ve
    /// [`LanService::check_network`] uygun olunca kendiliğinden başlatır.
    Waiting(ShareWait),
}

/// Paylaşım açık ama henüz dinlenemiyor: hangi adres bekleniyor ve neden.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShareWait {
    pub addr: Ipv4Addr,
    /// `false`: adres bu bilgisayarda (henüz) yok. `true`: adres var, dinleyici açılamadı.
    pub bind_failed: bool,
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

fn has_active(devices: &[flowy_store::LanDevice]) -> bool {
    devices
        .iter()
        .any(|d| d.state == flowy_store::DEVICE_ACTIVE)
}

/// Eşleşme penceresinin arayüze verilen görünümü.
#[derive(Clone, PartialEq, Eq)]
pub struct PairingView {
    /// QR ve kopyalama metni (`flowy-pair:v1:…`); gizli kod içerir, günlüğe yazılmaz.
    pub text: String,
    pub valid_for: Duration,
    /// Pencerenin kapandığı an; ekrandaki geri sayım da buna bakar.
    pub expires: Instant,
    /// Penceredeki tek kullanımlık kod: geç gelen sonuç hâlâ açık pencerenin mi, bununla bakılır.
    pub code: String,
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
    /// Bir açılış üstlenildi; `shutdown` başında sıfırlar.
    booted: bool,
    /// İlk açılış (`load_accept`, `install_audio`, `restore_on`) hâlâ sürüyor.
    booting: bool,
    /// `shutdown` çalışıyor ya da bitti; yeni bir `begin_boot`/`attach_boot` başlayana dek
    /// açılış işleri geçit ya da HTTPS sunucusu başlatmaz.
    closed: bool,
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
    /// Paylaşım açık ve ağ bekleniyor. Yalnız `lifecycle` altında yazılır; `check_network`
    /// yalnız bu doluyken başlatmayı yeniden dener.
    wait: Mutex<Option<ShareWait>>,
    /// `install_audio`, `restore`, `enable`, `disable`, `shutdown`, `check_network`,
    /// `revoke_device`, `open_pairing` ve `remember_address` çağrılarını sıraya sokar.
    lifecycle: Mutex<()>,
    /// Aç, kapat, eşleşme ve `shutdown` isteklerinin ortak nesli (yaprak kilit).
    intent: Mutex<Intent>,
}

/// Kullanıcı isteklerinin nesli. Ağ denetimi artırmaz; bekleyen bir seçimi geçersiz kılamaz.
#[derive(Default)]
struct Intent {
    /// Son aç/kapat niyeti ya da kapanış.
    seq: u64,
    /// Son eşleşme isteği ya da onu geçersiz kılan olay (aç/kapat, kapanış, panel kapandı).
    pairing: u64,
    /// Bundan eski bir kapatma artık uygulanmaz: daha yeni bir açma uygulandı ya da kapanış oldu.
    settled: u64,
    /// Depoya henüz yazılamamış son "kapalı"nın numarası. Değişmez: doluyken kullanıcının
    /// geçerli durumu "kapalı"dır, depo "açık" diyor olabilir; paylaşım kendiliğinden
    /// başlamaz ve çıkışta yazma yeniden denenir.
    /// - Koyan: [`LanService::claim_off`] (tıklama anı) ve dinleyiciyi kapatıp ayarı
    ///   yazamayan, sonra da başlatamayan bir ağ değişikliği.
    /// - Silen: "kapalı"nın depoya yazılması ya da bundan yeni bir açmanın gerçekten
    ///   başlaması. Yalnız niyet ([`LanService::claim_on`]) ya da hata silmez.
    unsaved_off: Option<u64>,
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
                generation: 0,
            }),
            wait: Mutex::new(None),
            lifecycle: Mutex::new(()),
            intent: Mutex::default(),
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
        // `shutdown` sürerken de sıradaki açılış buradan üstlenilir: açılış adımları
        // `lifecycle` kilidinde kapanışın bitmesini bekler.
        if !b.booted {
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

    /// Paylaşım açıksa ve eşleşmiş etkin cihaz varsa kayıtlı adreste yeniden başlatır.
    /// `available`: bu bilgisayarın şu anki özel IPv4 adresleri; kayıtlı adres bunların içinde
    /// değilse ayar açık kalır ve ağ beklenir ([`Restore::Waiting`]). Cihaz yoksa kapanır.
    pub fn restore(&self, available: &[Ipv4Addr]) -> Restore {
        // Yalnız adresin kendisi: /32 maskeyle başka bir adres "aynı ağ" sayılmaz.
        let only: Vec<LanInterface> = available
            .iter()
            .map(|&address| LanInterface {
                name: String::new(),
                address,
                netmask: Ipv4Addr::BROADCAST,
                broadcast: address,
            })
            .collect();
        self.restore_inner(&only, None)
    }

    /// Gibi [`LanService::restore`]; ayrıca kayıtlı adres gitmişse aynı ağdaki yeni adrese
    /// geçer ([`Restore::Moved`]).
    pub fn restore_on(&self, interfaces: &[LanInterface]) -> Restore {
        self.restore_inner(interfaces, None)
    }

    /// Yalnız `boot_gen` hâlâ geçerliyse [`LanService::restore_on`] çalıştırır: `shutdown`
    /// sonrası gecikmiş bir açılış iş parçacığı HTTPS sunucusunu yeniden başlatmaz.
    pub fn restore_on_for(&self, boot_gen: u64, interfaces: &[LanInterface]) -> Restore {
        self.restore_inner(interfaces, Some(boot_gen))
    }

    fn has_paired_device(&self) -> bool {
        self.store.lan_devices().is_ok_and(|d| has_active(&d))
    }

    /// Paylaşım açık ama ağ bekleniyorsa ne beklendiği.
    pub fn waiting(&self) -> Option<ShareWait> {
        *self.wait.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn set_waiting(&self, wait: Option<ShareWait>) {
        *self.wait.lock().unwrap_or_else(|e| e.into_inner()) = wait;
    }

    fn wait_for(&self, addr: Ipv4Addr, bind_failed: bool) -> ShareWait {
        let wait = ShareWait { addr, bind_failed };
        self.set_waiting(Some(wait));
        wait
    }

    /// Dinleyicinin durumu ve (dinlemiyorsa) beklenen ağ. `lifecycle` almaz (arayüz iş
    /// parçacığı çağırır); bekleme ↔ çalışma geçişinin ortasında ikisi birden boş görünmesin
    /// diye dinleyiciye beklemeden sonra bir daha bakılır: yeni durum her zaman eskisi
    /// silinmeden yazılır.
    pub fn share_state(&self) -> (Listener, Option<ShareWait>) {
        match self.host.listener() {
            now @ Listener::Running(_) => (now, None),
            now @ Listener::Died(_) => (now, self.waiting()),
            Listener::Stopped => match self.waiting() {
                Some(wait) => (Listener::Stopped, Some(wait)),
                None => (self.host.listener(), None),
            },
        }
    }

    /// Dinleyici yok, bekleme yok, yeniden başlatılacak ölü dinleyici de yok. `lifecycle`
    /// bekler (süren bir geçişin ortası görülmez); arayüz iş parçacığından çağrılmaz.
    pub fn is_off(&self) -> bool {
        let _one = self.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
        self.share_state() == (Listener::Stopped, None)
    }

    /// Ağın düzenli denetimi (`pages/devices.rs`, 10 saniyede bir). Eşleşmiş cihaz varken:
    ///
    /// - dinlenen adres gittiyse (DHCP, Wi-Fi değişimi, kablo çıktı, uyku) aynı ağdaki yeni
    ///   adrese taşınır; yoksa dinleyici kapanır ve ağ beklenir,
    /// - ağ bekleniyorsa kayıtlı adres (ya da aynı ağdaki yenisi) gelince başlatır,
    /// - dinleyici iş parçacığı beklenmedik biçimde bittiyse yeniden başlatır.
    ///
    /// Başka bir ağda hiçbir zaman başlamaz. Bekleyen ya da dinleyicisi ölmüş paylaşım, etkin
    /// cihaz kalmadıysa başlamaz ve kapanır. Yeni dinlenen adres ya da `None`.
    pub fn check_network(&self, interfaces: &[LanInterface]) -> Option<SocketAddr> {
        let _one = self.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
        if self.boot.lock().unwrap_or_else(|e| e.into_inner()).closed {
            return None;
        }
        if let Some(SocketAddr::V4(now)) = self.running_addr() {
            if interfaces.iter().any(|i| i.address == *now.ip()) || !self.has_paired_device() {
                return None;
            }
            // Kullanıcı ayarı (açık) korunur: yalnız dinleyici kapanır.
            self.wait_for(*now.ip(), false);
            self.host.shutdown();
        } else if let Some(SocketAddr::V4(dead)) = self.host.died_at() {
            self.wait_for(*dead.ip(), true);
            self.host.shutdown();
        } else {
            self.end_wait_if_alone();
            self.waiting()?;
        }
        match self.start_saved(interfaces) {
            Restore::Running(to) | Restore::Moved { to, .. } => Some(to),
            _ => None,
        }
    }

    /// Cihazın erişimini kaldırır. Bu son cihazsa ağ bekleme de biter ve paylaşım kapanır
    /// (cihaz yokken başlatılamayan paylaşımın kuralı); çalışan paylaşıma dokunmaz. İkisi aynı
    /// `lifecycle` kilidi altındadır: kendiliğinden başlatma aralarına giremez.
    pub fn revoke_device(&self, device_id: &str) -> anyhow::Result<bool> {
        let _one = self.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
        let done = self.host.revoke_device(device_id);
        self.end_wait_if_alone();
        done
    }

    fn end_wait_if_alone(&self) {
        // Ölmüş dinleyicinin yeniden başlaması da beklemedir.
        let dead = self.host.died_at().is_some();
        if (self.waiting().is_some() || dead)
            && self.store.lan_devices().is_ok_and(|d| !has_active(&d))
        {
            if dead {
                self.host.shutdown();
            }
            let _ = self.store.lan_set_host_enabled(false);
            self.set_waiting(None);
        }
    }

    fn restore_inner(&self, interfaces: &[LanInterface], expected_gen: Option<u64>) -> Restore {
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
        self.start_saved(interfaces)
    }

    /// Kayıtlı ayar açıksa kayıtlı adreste, o yoksa aynı ağdaki yeni adreste başlatır.
    /// `lifecycle` altında ve dinleyici yokken çağrılır; ayar her seferinde depodan okunur,
    /// yani kullanıcının kapatması her zaman geçerlidir. Etkin eşleşmiş cihaz yoksa
    /// kendiliğinden hiçbir zaman başlamaz, ayarı kapatır (ilk eşleşme için [`Self::enable`]).
    fn start_saved(&self, interfaces: &[LanInterface]) -> Restore {
        // Depo şu an okunamıyorsa hiçbir şey yazılmaz; süren bekleme bir sonraki denetime kalır.
        let (Ok(state), Ok(devices)) = (
            self.store.lan_host_state(self.host.host_id()),
            self.store.lan_devices(),
        ) else {
            return self.waiting().map_or(Restore::Off, Restore::Waiting);
        };
        // Kaydedilememiş "kapalı" depodaki "açık"tan yenidir.
        if self.intent().unsaved_off.is_some() {
            if self.store.lan_set_host_enabled(false).is_ok() {
                self.intent().unsaved_off = None;
            }
            self.set_waiting(None);
            return Restore::Off;
        }
        // Bekleme ancak gerçekten çıkılınca silinir: ağ işi sürerken arayüz "kapalı" okumasın.
        if !state.enabled {
            self.set_waiting(None);
            return Restore::Off;
        }
        // Eşleşmiş cihaz yokken "kapalı" KALICI yazılır: paylaşım kullanıcının açık isteği
        // olmadan sonraki bir açılışta başlamaz. Cihaz varken ayar açık kalır; o zaman da
        // yalnız kayıtlı ağ beklenir ve `remember_address` beklenen adresi değiştiremez.
        let off = || {
            let _ = self.store.lan_set_host_enabled(false);
            self.set_waiting(None);
            Restore::Off
        };
        let Some(addr) = state.bind_addr.and_then(|a| a.parse::<Ipv4Addr>().ok()) else {
            return off();
        };
        if !has_active(&devices) {
            return off();
        }
        let here = interfaces.iter().any(|i| i.address == addr);
        let target = if here {
            Some(addr)
        } else {
            replacement_address(addr, interfaces)
        };
        match target.map(|to| self.host.start(to, None)) {
            Some(Ok(sock)) => {
                self.set_waiting(None);
                if here {
                    Restore::Running(sock)
                } else {
                    Restore::Moved {
                        from: addr,
                        to: sock,
                    }
                }
            }
            failed => Restore::Waiting(self.wait_for(addr, failed.is_some())),
        }
    }

    fn intent(&self) -> std::sync::MutexGuard<'_, Intent> {
        self.intent.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn closed(&self) -> bool {
        self.boot.lock().unwrap_or_else(|e| e.into_inner()).closed
    }

    fn claim(&self) -> u64 {
        let mut i = self.intent();
        i.seq += 1;
        i.pairing += 1;
        i.seq
    }

    /// Dinleyiciyi kapatır ve "kapalı"yı yazar; yazıldıysa bekleyen kapatma da biter.
    /// `lifecycle` altında çağrılır.
    fn save_off(&self) -> anyhow::Result<()> {
        self.host.stop()?;
        self.intent().unsaved_off = None;
        Ok(())
    }

    /// Yeni "aç" (ya da ağ değiştir) niyeti. Niyet anında (iş parçacığı açılmadan) alınır;
    /// hiçbir ağ ya da disk işi beklemez.
    pub fn claim_on(&self) -> u64 {
        self.claim()
    }

    /// Yeni "kapat" niyeti. Uygulanamadan çıkılırsa [`LanService::shutdown`] kaydeder.
    pub fn claim_off(&self) -> u64 {
        let ticket = self.claim();
        self.intent().unsaved_off = Some(ticket);
        ticket
    }

    /// `ticket`tan sonra yeni bir aç/kapat niyeti (ya da kapanış) gelmedi.
    pub fn is_current(&self, ticket: u64) -> bool {
        self.intent().seq == ticket
    }

    /// [`LanService::enable_at`], niyet şimdi alınarak.
    pub fn enable(&self, address: Ipv4Addr) -> anyhow::Result<SocketAddr> {
        self.enable_at(address, self.claim_on())
    }

    /// Paylaşımı seçilen adreste başlatır ve açık olarak kaydeder. Kapanmış hizmette (yeni bir
    /// açılış başlayana dek) ya da arkasından daha yeni bir niyet gelmişse gecikmiş istek
    /// reddedilir ve hiçbir şey yazılmaz.
    pub fn enable_at(&self, address: Ipv4Addr, ticket: u64) -> anyhow::Result<SocketAddr> {
        let _one = self.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
        if self.closed() {
            anyhow::bail!("cihaz paylaşımı hizmeti kapandı");
        }
        if !self.is_current(ticket) {
            anyhow::bail!("paylaşım için daha yeni bir istek var");
        }
        // Ölmüş dinleyici de durdurulur: başlatma başarısızsa ayar açık, hizmet yok kalmasın.
        let mut unsaved = false;
        if self.host.listener() != Listener::Stopped
            && let Err(e) = self.host.stop()
        {
            crate::warn(format!("paylaşım ayarı kaydedilemedi: {e:#}"));
            unsaved = true;
        }
        // Başarısızsa süren bekleme (varsa) olduğu gibi kalır: kayıtlı ağ hâlâ beklenir.
        let addr = match self.host.start(address, None) {
            Ok(addr) => addr,
            Err(e) => {
                // Paylaşım kapalı kaldı ama depo "açık" diyor: bir kez daha yazılır.
                if unsaved && self.waiting().is_none() {
                    let mut i = self.intent();
                    i.unsaved_off = i.unsaved_off.max(Some(ticket));
                    drop(i);
                    if let Err(e) = self.save_off() {
                        crate::warn(format!("paylaşımın kapatılması kaydedilemedi: {e:#}"));
                    }
                }
                return Err(e);
            }
        };
        self.set_waiting(None);
        let mut i = self.intent();
        i.settled = ticket;
        if i.unsaved_off.is_some_and(|off| off < ticket) {
            i.unsaved_off = None;
        }
        Ok(addr)
    }

    /// Kullanıcı kapattı: dinleyici kapanır, canlı akışlar kesilir, ayar kapalı kaydedilir.
    /// Hata: dinleyici kapandı ama seçim kaydedilemedi.
    pub fn disable(&self) -> anyhow::Result<()> {
        self.disable_at(self.claim_off())
    }

    /// [`LanService::disable`], niyet numarası çağıranca alınmış. Kapanmış hizmette, kapanıştan
    /// önceki ya da daha yeni bir açma uygulandıktan sonra gelen istek hiçbir şey yapmaz;
    /// başarısız bir açma kapatmayı yutamaz.
    pub fn disable_at(&self, ticket: u64) -> anyhow::Result<()> {
        let _one = self.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
        if self.closed() || self.intent().settled > ticket {
            return Ok(());
        }
        self.set_waiting(None);
        self.save_off()
    }

    /// Paylaşım kapalıyken seçilen ağ adresini kaydeder (bir sonraki açılışta önerilir).
    /// Does nothing while the host runs: the address it actually bound was saved by `start`
    /// and must not be replaced by a choice the host is not using. The same while it waits for
    /// that network, and whenever the saved setting is on (a listener that just died): otherwise
    /// the periodic check would start sharing on another one.
    pub fn remember_address(&self, address: Ipv4Addr) -> anyhow::Result<()> {
        let _one = self.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
        if self.closed() || self.host.is_running() || self.waiting().is_some() {
            return Ok(());
        }
        let state = self.store.lan_host_state(self.host.host_id())?;
        if state.enabled {
            return Ok(());
        }
        self.store
            .lan_set_host_endpoint(&address.to_string(), state.port)
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn running_addr(&self) -> Option<SocketAddr> {
        self.host.local_addr()
    }

    /// Yeni eşleşme isteğinin numarası; önceki istekler geçersiz kalır.
    pub fn claim_pairing(&self) -> u64 {
        let mut i = self.intent();
        i.pairing += 1;
        i.pairing
    }

    /// `ticket`tan sonra eşleşmeyi geçersiz kılan bir şey olmadı.
    pub fn pairing_is_current(&self, ticket: u64) -> bool {
        self.intent().pairing == ticket
    }

    /// Eşleşme paneli kapandı ya da arayüz gitti: açık pencere kapanır, bekleyen istek de
    /// pencere açamaz.
    pub fn cancel_pairing(&self) {
        // Sıra önemli: önce numara, sonra pencere ([`LanService::open_pairing_at`]).
        self.claim_pairing();
        self.host.close_pairing();
    }

    /// Eşleşme penceresini açar (2 dk, tek kullanımlık kod).
    pub fn open_pairing(&self) -> anyhow::Result<PairingView> {
        self.open_pairing_at(self.claim_pairing())
    }

    /// [`LanService::open_pairing`], numarası çağıranca alınmış. Bayat istek ya da kapanmış
    /// hizmet pencere açmaz.
    pub fn open_pairing_at(&self, ticket: u64) -> anyhow::Result<PairingView> {
        // Durdurma ya da taşıma, adres okunup pencere açılana dek araya giremez.
        let _one = self.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
        if self.closed() || !self.pairing_is_current(ticket) {
            anyhow::bail!("eşleşme isteği artık geçerli değil");
        }
        let (offer, text) = self.host.open_pairing()?;
        // `cancel_pairing` kilit beklemez: pencere açılırken geldiyse kendi kodumuzu kapatırız.
        if !self.pairing_is_current(ticket) {
            self.host.close_pairing_if(&offer.code);
            anyhow::bail!("eşleşme isteği artık geçerli değil");
        }
        Ok(PairingView {
            text,
            valid_for: offer.valid_for,
            expires: offer.expires,
            code: offer.code,
        })
    }

    /// Uygulama çıkışı: dinleyici ve geçit kapanır, ayar (açık/kapalı) korunur.
    pub fn shutdown(&self) {
        // Kilit sırası: önce `lifecycle`, sonra (ayrı ayrı) `boot` ve `gateway`.
        let _one = self.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
        // Bekleyen bütün istekler, yeni bir açılış `closed`ı temizlese de geçersiz kalır. Nesil
        // `booted`dan önce ilerler: sıradaki açılışı üstlenen arayüzün isteği geçerli kalır.
        let off = {
            let mut i = self.intent();
            i.seq += 1;
            i.pairing += 1;
            i.settled = i.seq;
            i.unsaved_off.is_some()
        };
        {
            let mut b = self.boot.lock().unwrap_or_else(|e| e.into_inner());
            b.generation = b.generation.wrapping_add(1);
            b.booting = false;
            b.closed = true;
            b.booted = false;
        }
        self.set_waiting(None);
        if off {
            // "Kapat" uygulanamadan çıkılıyor: seçim burada kaydedilir.
            // Yazılamazsa bekleyen kapatma kalır: sonraki kapanış (ya da `Drop`) yeniden dener.
            if let Err(e) = self.save_off() {
                crate::warn(format!("paylaşımın kapatılması kaydedilemedi: {e:#}"));
            }
        } else {
            self.host.shutdown();
        }
        let pair = self
            .gateway
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some((g, a)) = pair {
            g.stop();
            flowy_core::clear_lan_audio_if(&a);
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

        // Depoda "paylaşım açık + 127.0.0.1 + eşleşmiş cihaz" kaydı hazırla, sonra kapat.
        store.lan_add_device(DEVICE, "Telefon", &[7; 32]).unwrap();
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

    const HOME: [u8; 4] = [192, 168, 77, 20];
    const DEVICE: &str = "33333333-3333-4333-8333-333333333333";

    /// Paylaşımı açık kaydedilmiş, kapalı duran hizmet; `saved` kayıtlı adrestir. Gerçek
    /// dinleyici yalnız 127.0.0.1'de açılır (bu bilgisayarda olmayan adreste bağlama başarısız
    /// olur), hiçbir test makinenin ağına bakmaz.
    fn shared_before(saved: Ipv4Addr, paired: bool) -> (tempfile::TempDir, Store, Arc<LanService>) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("flowy.db")).unwrap();
        let cfg = ServiceConfig {
            host: HostConfig {
                allow_loopback: true,
                ..HostConfig::default()
            },
            receiver: ReceiverConfig::default(),
        };
        let s = service_over_with(store.clone(), dir.path(), cfg);
        store.lan_set_host_endpoint(&saved.to_string(), 0).unwrap();
        store.lan_set_host_enabled(true).unwrap();
        if paired {
            store.lan_add_device(DEVICE, "Telefon", &[7; 32]).unwrap();
        }
        (dir, store, s)
    }

    fn enabled(s: &LanService) -> bool {
        s.store.lan_host_state(s.host.host_id()).unwrap().enabled
    }

    fn missing(addr: Ipv4Addr) -> ShareWait {
        ShareWait {
            addr,
            bind_failed: false,
        }
    }

    const LO: Ipv4Addr = Ipv4Addr::LOCALHOST;

    /// Asıl hata: Flowy, bilgisayar ağ adresi almadan açıldı. Ayar açık kalır ve adres gelince
    /// paylaşım kendiliğinden başlar.
    #[test]
    fn a_late_network_at_boot_keeps_sharing_on_and_starts_by_itself() {
        let (_d, _st, s) = shared_before(LO, true);
        let BootAttach::Start(boot) = s.attach_boot() else {
            panic!("ilk açılış")
        };
        assert_eq!(s.restore_on_for(boot, &[]), Restore::Waiting(missing(LO)));
        assert!(s.finish_boot(boot));
        assert!(enabled(&s), "ayar kalıcı olarak kapatıldı");
        // Ağ hâlâ yok: beklenir, hiçbir şey yazılmaz.
        for _ in 0..3 {
            assert_eq!(s.check_network(&[]), None);
            assert!(enabled(&s) && s.waiting() == Some(missing(LO)));
        }
        let to = s
            .check_network(&[iface([127, 0, 0, 1])])
            .expect("adres gelince başlamalı");
        assert_eq!((to.ip(), s.running_addr()), (LO.into(), Some(to)));
        assert_eq!(s.waiting(), None);
        s.shutdown();
    }

    /// Kayıtlı adres gelmedi ama aynı ağdan yenisi geldi: orada başlar.
    #[test]
    fn a_new_address_on_the_same_network_ends_the_wait() {
        let (_d, st, s) = shared_before(Ipv4Addr::new(127, 0, 0, 9), true);
        assert!(matches!(s.restore_on(&[]), Restore::Waiting(_)));
        assert_eq!(
            s.check_network(&[iface([127, 0, 0, 1])]).unwrap().ip(),
            std::net::IpAddr::from(LO)
        );
        let saved = st.lan_host_state(s.host.host_id()).unwrap();
        assert!(saved.enabled && saved.bind_addr.as_deref() == Some("127.0.0.1"));
        s.shutdown();
    }

    /// Güvenlik: beklerken başka bir ağa bağlanmak, orada paylaşım başlatmaz; kapalıyken
    /// geçerli olan "yalnız adresi hatırla" da beklenen ağı değiştiremez.
    #[test]
    fn another_network_is_never_used_without_the_user() {
        let home = Ipv4Addr::from(HOME);
        let (_d, st, s) = shared_before(home, true);
        let lo = [iface([127, 0, 0, 1])];
        assert_eq!(s.restore_on(&lo), Restore::Waiting(missing(home)));
        s.remember_address(LO).unwrap();
        for _ in 0..3 {
            assert_eq!(s.check_network(&lo), None);
        }
        assert!(s.running_addr().is_none() && enabled(&s));
        let saved = st.lan_host_state(s.host.host_id()).unwrap().bind_addr;
        assert_eq!(saved.as_deref(), Some("192.168.77.20"));
        // Kullanıcı o ağı açıkça seçerse başlar.
        s.enable(LO).unwrap();
        assert!(s.running_addr().is_some() && s.waiting().is_none());
        s.shutdown();
    }

    #[test]
    fn a_failed_bind_waits_and_is_tried_again() {
        let home = Ipv4Addr::from(HOME);
        let (_d, _st, s) = shared_before(home, true);
        let wait = ShareWait {
            addr: home,
            bind_failed: true,
        };
        // Adres listede ama bağlanamıyor (bu bilgisayarın adresi değil).
        assert_eq!(s.restore_on(&[iface(HOME)]), Restore::Waiting(wait));
        assert_eq!(s.check_network(&[iface(HOME)]), None);
        assert!(enabled(&s) && s.waiting() == Some(wait));
        // Beklerken seçilen adres de açılamazsa kayıtlı ağ beklenmeye devam eder.
        assert!(s.enable(Ipv4Addr::new(192, 168, 78, 1)).is_err());
        assert!(enabled(&s) && s.waiting() == Some(wait));
    }

    /// Güvenlik: eşleşmiş cihaz yokken paylaşım açılışta başlamaz, "kapalı" kalıcı yazılır.
    #[test]
    fn without_a_paired_device_sharing_never_starts_by_itself() {
        let home = Ipv4Addr::from(HOME);
        for (saved, net) in [
            (LO, vec![iface([127, 0, 0, 1])]),
            (home, vec![]),
            (home, vec![iface(HOME)]),
        ] {
            let (_d, _st, s) = shared_before(saved, false);
            assert_eq!(s.restore_on(&net), Restore::Off);
            assert!(s.running_addr().is_none() && s.waiting().is_none() && !enabled(&s));
            assert_eq!(s.check_network(&[iface([127, 0, 0, 1])]), None);
        }
    }

    #[test]
    fn switching_off_wins_even_when_it_races_the_retry() {
        let lo = [iface([127, 0, 0, 1])];
        let (_d, st, s) = shared_before(LO, true);
        s.restore_on(&[]);
        s.disable().unwrap();
        assert_eq!(s.check_network(&lo), None);
        assert!(!enabled(&s) && s.waiting().is_none());
        for _ in 0..20 {
            st.lan_set_host_enabled(true).unwrap();
            assert!(matches!(s.restore_on(&[]), Restore::Waiting(_)));
            std::thread::scope(|t| {
                t.spawn(|| s.check_network(&lo));
                t.spawn(|| s.disable().unwrap());
            });
            assert!(s.running_addr().is_none() && !enabled(&s));
            assert_eq!(s.check_network(&lo), None);
        }
    }

    #[test]
    fn removing_the_last_device_ends_the_wait() {
        let lo = [iface([127, 0, 0, 1])];
        let (_d, _st, s) = shared_before(LO, true);
        s.restore_on(&[]);
        assert!(!s.revoke_device("yok").unwrap());
        assert!(s.waiting().is_some(), "cihaz dururken bekleme sürer");
        assert!(s.revoke_device(DEVICE).unwrap());
        assert!(s.waiting().is_none() && !enabled(&s));
        assert_eq!(s.check_network(&lo), None);

        // Arayüz haber vermese de bir sonraki denetim aynı sonuca varır, ağ gelmiş olsa bile.
        let (_d, st, s) = shared_before(LO, true);
        s.restore_on(&[]);
        st.lan_revoke_device(DEVICE).unwrap();
        assert_eq!(s.check_network(&lo), None);
        assert!(s.waiting().is_none() && !enabled(&s));
    }

    /// Son cihazın kaldırılması ile kendiliğinden başlatma hangi sırayla gelirse gelsin, cihaz
    /// kaldırıldıktan sonra başlatma olmaz.
    #[test]
    fn revoking_the_last_device_is_ordered_with_the_retry() {
        let lo = [iface([127, 0, 0, 1])];
        // Önce iptal: ağ gelmiş olsa da başlamaz.
        let (_d, _st, s) = shared_before(LO, true);
        s.restore_on(&[]);
        assert!(s.revoke_device(DEVICE).unwrap());
        assert_eq!(s.check_network(&lo), None);
        assert!(s.running_addr().is_none() && s.waiting().is_none() && !enabled(&s));

        // Önce başlatma: cihaz etkinken başladı; iptal çalışan paylaşıma dokunmaz (kullanıcı
        // yeni cihaz ekleyebilir), ama dinleyici ölürse bir daha kendiliğinden başlamaz.
        let (_d, _st, s) = shared_before(LO, true);
        s.restore_on(&[]);
        assert!(s.check_network(&lo).is_some());
        assert!(s.revoke_device(DEVICE).unwrap());
        assert!(s.running_addr().is_some() && enabled(&s));
        s.host.end_listener_for_tests();
        assert_eq!(s.check_network(&lo), None);
        assert!(s.running_addr().is_none() && s.host.died_at().is_none());
        assert!(s.waiting().is_none() && !enabled(&s));

        // Denetim cihazı etkin gördükten sonra kayıt iptal edildi: başlatmanın kendi kontrolü
        // yakalar.
        let (_d, st, s) = shared_before(LO, true);
        s.restore_on(&[]);
        st.lan_revoke_device(DEVICE).unwrap();
        assert_eq!(s.start_saved(&lo), Restore::Off);
        assert!(s.running_addr().is_none() && s.waiting().is_none() && !enabled(&s));

        // Süren bir başlatma varken iptal sırasını bekler.
        let (_d, st, s) = shared_before(LO, true);
        s.restore_on(&[]);
        std::thread::scope(|t| {
            let busy = s.lifecycle.lock().unwrap();
            let revoke = t.spawn(|| s.revoke_device(DEVICE).unwrap());
            std::thread::sleep(std::time::Duration::from_millis(100));
            assert!(!revoke.is_finished() && has_active(&st.lan_devices().unwrap()));
            drop(busy);
            assert!(revoke.join().unwrap());
        });
        assert!(s.waiting().is_none() && !enabled(&s));
    }

    #[test]
    fn a_shut_down_service_never_retries() {
        let lo = [iface([127, 0, 0, 1])];
        let (_d, _st, s) = shared_before(LO, true);
        let BootAttach::Start(old) = s.attach_boot() else {
            panic!("ilk açılış")
        };
        s.restore_on_for(old, &[]);
        s.shutdown();
        assert_eq!(s.check_network(&lo), None);
        assert!(s.waiting().is_none() && enabled(&s), "çıkış ayarı korur");
        // Yeni açılışta eski neslin geç kalan geri yüklemesi beklemeyi de başlatamaz.
        let BootAttach::Start(new) = s.attach_boot() else {
            panic!("yeni açılış")
        };
        assert_eq!(s.restore_on_for(old, &[]), Restore::Off);
        assert_eq!(s.check_network(&lo), None);
        assert!(matches!(s.restore_on_for(new, &[]), Restore::Waiting(_)));
        assert!(s.check_network(&lo).is_some());
        s.shutdown();
    }

    /// Kablo çıktı ya da uyku: adres gidince beklenir, dönünce aynı bağlantı noktasında yeniden
    /// dinlenir. Eşleşmiş cihaz yokken çalışan dinleyiciye dokunulmaz.
    #[test]
    fn a_dropped_network_while_running_comes_back_by_itself() {
        let lo = [iface([127, 0, 0, 1])];
        let (_d, st, s) = shared_before(LO, false);
        let addr = s.enable(LO).unwrap();
        assert_eq!(s.check_network(&[]), None);
        assert_eq!(s.running_addr(), Some(addr));
        st.lan_add_device(DEVICE, "Telefon", &[7; 32]).unwrap();
        assert_eq!(s.check_network(&lo), None, "ağ yerindeyken dokunulmaz");
        assert_eq!(s.check_network(&[]), None);
        assert!(s.running_addr().is_none() && enabled(&s));
        assert_eq!(s.waiting(), Some(missing(LO)));
        assert_eq!(s.check_network(&lo), Some(addr));
        s.shutdown();
    }

    /// Ölmüş dinleyiciden açılamayan bir ağa geçmek, çalışandan geçmek gibidir: paylaşım kapanır
    /// ve ayar kapalı yazılır.
    #[test]
    fn a_failed_switch_from_a_dead_listener_leaves_sharing_off() {
        let (_d, _st, s) = shared_before(LO, true);
        s.enable(LO).unwrap();
        s.host.end_listener_for_tests();
        assert!(s.enable(Ipv4Addr::from(HOME)).is_err());
        assert!(s.host.died_at().is_none() && s.waiting().is_none() && !enabled(&s));
    }

    /// Uygulama kapanırken geciken açma isteği paylaşımı açmaz; yeni açılışta yeniden çalışır.
    #[test]
    fn a_late_enable_after_shutdown_is_refused() {
        let (_d, st, s) = shared_before(LO, true);
        st.lan_set_host_enabled(false).unwrap();
        assert!(s.begin_boot());
        s.shutdown();
        assert!(s.enable(LO).is_err());
        assert!(s.running_addr().is_none() && !enabled(&s));
        assert!(s.begin_boot());
        assert!(s.enable(LO).is_ok() && enabled(&s));
        s.shutdown();
    }

    /// Başlatmanın disk/veritabanı işi sürerken: bekleme silinmemiştir ve arayüzün okuduğu
    /// durum hiçbir kilitte takılmaz.
    #[test]
    fn a_start_in_progress_still_reads_as_waiting_and_never_blocks() {
        use std::sync::mpsc;
        let (_d, _st, s) = shared_before(LO, true);
        s.restore_on(&[]);
        let (inside, entered) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        let released = Mutex::new(released);
        s.host.pause_start_for_tests(move || {
            inside.send(()).unwrap();
            let _ = released
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(20));
        });
        let retry = {
            let s = s.clone();
            std::thread::spawn(move || s.check_network(&[iface([127, 0, 0, 1])]))
        };
        entered.recv_timeout(Duration::from_secs(20)).unwrap();
        let (answer, got) = mpsc::channel();
        let reader = s.clone();
        std::thread::spawn(move || answer.send(reader.share_state()));
        assert_eq!(
            got.recv_timeout(Duration::from_secs(5)),
            Ok((Listener::Stopped, Some(missing(LO)))),
            "arayüz okuması takıldı ya da \"kapalı\" gördü"
        );
        release.send(()).unwrap();
        let addr = retry.join().unwrap().unwrap();
        assert_eq!(s.share_state(), (Listener::Running(addr), None));
        s.shutdown();
    }

    /// Geciken açma, arkasından gelen kapatmayı ya da kapanışı geri alamaz; geciken kapatma da
    /// uygulanmış yeni açmayı söndürmez.
    #[test]
    fn a_late_request_never_undoes_a_newer_one() {
        let (_d, _st, s) = shared_before(LO, true);
        let old = s.claim_on();
        s.disable().unwrap();
        assert!(s.enable_at(LO, old).is_err());
        assert!(s.running_addr().is_none() && !enabled(&s));

        // Kapanış ve yeniden açılış `closed`'ı temizler; eski istek yine geçmez.
        assert!(s.begin_boot());
        let old = s.claim_on();
        s.shutdown();
        assert!(s.begin_boot());
        assert!(s.enable_at(LO, old).is_err());
        assert!(s.running_addr().is_none() && !enabled(&s));

        let off = s.claim_off();
        let addr = s.enable(LO).unwrap();
        s.disable_at(off).unwrap();
        assert_eq!(s.running_addr(), Some(addr));
        assert!(enabled(&s));

        // Arkasından gelen açma başarısız olduysa kapatma yine uygulanır.
        let off = s.claim_off();
        assert!(s.enable(Ipv4Addr::from(HOME)).is_err());
        s.store.lan_set_host_enabled(true).unwrap();
        s.disable_at(off).unwrap();
        assert!(!enabled(&s));
        s.shutdown();
    }

    /// "Kapat"tan hemen sonra çıkış: seçim kapanışta kaydedilir. Geciken işçi kapanıştan
    /// sonra hiçbir şey yapmaz, sonraki açılışın dinleyicisini de durdurmaz.
    #[test]
    fn quitting_right_after_off_keeps_off_and_the_late_worker_does_nothing() {
        let (_d, _st, s) = shared_before(LO, true);
        s.enable(LO).unwrap();
        let off = s.claim_off();
        s.shutdown();
        assert!(!enabled(&s), "kapatma kayboldu");
        s.disable_at(off).unwrap();

        // Yeni açılışta kullanıcı yine açtı; eski işçi şimdi geliyor.
        assert!(s.begin_boot());
        let addr = s.enable(LO).unwrap();
        s.disable_at(off).unwrap();
        assert_eq!(s.running_addr(), Some(addr));
        assert!(enabled(&s));

        // Kapatma niyeti yoksa çıkış ayarı korur.
        s.enable(LO).unwrap();
        s.shutdown();
        assert!(enabled(&s));
        // Başlamamış bir açma, kaydedilmemiş kapatmayı silmez.
        assert!(s.begin_boot());
        s.enable(LO).unwrap();
        s.claim_off();
        s.claim_on();
        s.shutdown();
        assert!(!enabled(&s));
    }

    /// Yazılamayan "kapalı" yutulmaz; kapanış bir kez daha dener.
    #[test]
    fn a_failed_off_save_is_reported_and_retried_on_exit() {
        let (_d, _st, s) = shared_before(LO, true);
        s.enable(LO).unwrap();
        s.host.fail_next_off_save_for_tests(|| {});
        assert!(s.disable().is_err());
        assert!(s.running_addr().is_none() && enabled(&s));
        s.shutdown();
        assert!(!enabled(&s));
    }

    /// Yazılamayan "kapalı", arkasından gelen açma da başarısız olursa unutulmaz: ne çıkışta
    /// ne de aynı süreçteki yeni açılışta paylaşım geri gelir.
    #[test]
    fn a_failed_enable_does_not_forget_an_unsaved_off() {
        let (_d, _st, s) = shared_before(LO, true);
        s.enable(LO).unwrap();
        s.host.fail_next_off_save_for_tests(|| {});
        assert!(s.disable().is_err());
        assert!(s.enable(Ipv4Addr::from(HOME)).is_err());
        assert!(enabled(&s), "henüz yazılamadı");
        assert_eq!(s.restore_on(&[iface([127, 0, 0, 1])]), Restore::Off);
        assert!(s.running_addr().is_none() && !enabled(&s));

        let (_d, _st, s) = shared_before(LO, true);
        s.enable(LO).unwrap();
        s.host.fail_next_off_save_for_tests(|| {});
        assert!(s.disable().is_err());
        assert!(s.enable(Ipv4Addr::from(HOME)).is_err());
        s.shutdown();
        assert!(!enabled(&s));

        // Ağ değiştirirken dinleyici kapandı, yazılamadı ve yenisi de açılamadı.
        let (_d, _st, s) = shared_before(LO, true);
        s.enable(LO).unwrap();
        s.host.fail_next_off_save_for_tests(|| {});
        assert!(s.enable(Ipv4Addr::from(HOME)).is_err());
        assert!(s.running_addr().is_none() && !enabled(&s));
    }

    /// Kapanışta yazılamayan "kapalı", o sırada yeni açılışı üstlenip açan kullanıcıyı ezmez.
    #[test]
    fn a_failed_save_on_exit_does_not_erase_a_later_on() {
        let (_d, _st, s) = shared_before(LO, true);
        s.enable(LO).unwrap();
        s.claim_off();
        let ticket = Arc::new(Mutex::new(0));
        let (other, got) = (Arc::downgrade(&s), ticket.clone());
        s.host.fail_next_off_save_for_tests(move || {
            let s = other.upgrade().unwrap();
            assert!(s.begin_boot());
            *got.lock().unwrap() = s.claim_on();
        });
        s.shutdown();
        let ticket = *ticket.lock().unwrap();
        s.enable_at(LO, ticket).unwrap();
        s.shutdown();
        assert!(enabled(&s), "yeni açma ezildi");
    }

    /// Nesil `booted` sıfırlanmadan önce ilerler: sıradaki açılışı üstlenenin isteği bayat
    /// sayılmaz.
    #[test]
    fn shutdown_advances_the_intent_before_the_next_boot_can_start() {
        let (_d, _st, s) = shared_before(LO, true);
        assert!(s.begin_boot());
        let held = s.intent();
        let down = {
            let s = s.clone();
            std::thread::spawn(move || s.shutdown())
        };
        for _ in 0..40 {
            assert!(s.boot.lock().unwrap().booted, "nesilden önce sıfırlandı");
            std::thread::sleep(Duration::from_millis(5));
        }
        drop(held);
        down.join().unwrap();
        assert!(!s.boot.lock().unwrap().booted);
    }

    /// Bayat eşleşme isteği pencere açmaz: panel kapandı, aç/kapat geldi ya da hizmet kapandı.
    #[test]
    fn a_stale_pairing_request_opens_no_window() {
        let (_d, _st, s) = shared_before(LO, true);
        s.enable(LO).unwrap();
        let stale: [fn(&LanService); 3] = [
            LanService::cancel_pairing,
            |s| {
                s.enable(LO).unwrap();
            },
            |s| {
                s.shutdown();
                assert!(s.begin_boot());
                s.enable(LO).unwrap();
            },
        ];
        for make_stale in stale {
            let ticket = s.claim_pairing();
            make_stale(&s);
            assert!(s.open_pairing_at(ticket).is_err());
            assert!(!s.host.pairing_open());
        }
        assert!(s.open_pairing().is_ok());
        s.shutdown();
    }

    /// Ölü dinleyici "kapalı" değildir ve tek okumada görülür.
    #[test]
    fn a_dead_listener_is_not_off() {
        let (_d, _st, s) = shared_before(LO, true);
        let addr = s.enable(LO).unwrap();
        s.host.end_listener_for_tests();
        assert_eq!(s.share_state(), (Listener::Died(addr), None));
        assert!(!s.is_off());
        s.disable().unwrap();
        assert!(s.is_off());
    }

    /// Kapanış sürerken bağlanan arayüz "hazır" sanmaz: sıradaki açılışı üstlenir ve adımları
    /// kapanış bitince çalışır.
    #[test]
    fn attaching_while_shutting_down_boots_again() {
        let _serial = AUDIO_TEST.lock().unwrap_or_else(|e| e.into_inner());
        let (_d, _st, s) = shared_before(LO, true);
        assert!(s.begin_boot());
        // Kapanışı ortasında tut: geçit kilidi elimizde.
        let held = s.gateway.lock().unwrap();
        let down = {
            let s = s.clone();
            std::thread::spawn(move || s.shutdown())
        };
        while !s.boot.lock().unwrap().closed {
            std::thread::yield_now();
        }
        let BootAttach::Start(boot) = s.attach_boot() else {
            panic!("kapanan hizmet hazır sayıldı")
        };
        drop(held);
        down.join().unwrap();
        s.install_audio_for(boot).unwrap();
        assert!(s.gateway.lock().unwrap().is_some());
        assert!(s.finish_boot(boot));
        assert!(!s.begin_boot());
        assert!(s.enable(LO).is_ok());
        s.shutdown();
    }

    /// Dinleyici iş parçacığı kendiliğinden bittiyse "çalışıyor" denmez ve yeniden başlatılır.
    #[test]
    fn a_dead_listener_is_noticed_and_restarted() {
        let lo = [iface([127, 0, 0, 1])];
        let (_d, st, s) = shared_before(LO, true);
        let addr = s.enable(LO).unwrap();
        s.host.end_listener_for_tests();
        assert!(s.running_addr().is_none() && !s.host.is_running());
        assert_eq!(s.check_network(&lo), Some(addr));
        assert!(std::net::TcpStream::connect(addr).is_ok());
        // Denetim gelmeden seçilen ağ kayıtlı ağın yerine geçemez: paylaşım açık kaydedilmiş.
        let bound = || st.lan_host_state(s.host.host_id()).unwrap().bind_addr;
        s.host.end_listener_for_tests();
        s.remember_address(Ipv4Addr::from(HOME)).unwrap();
        assert_eq!(bound().as_deref(), Some("127.0.0.1"));
        assert_eq!(s.check_network(&[iface(HOME)]), None);
        assert_eq!(s.waiting(), Some(missing(LO)), "başka ağda başlamaz");
        assert_eq!(s.check_network(&lo), Some(addr));
        // Kullanıcının kapatması ölü dinleyicide de geçerlidir.
        s.host.end_listener_for_tests();
        s.disable().unwrap();
        assert_eq!(s.check_network(&lo), None);
        assert!(!enabled(&s));
        // Kapalıyken seçim eskisi gibi hatırlanır.
        s.remember_address(Ipv4Addr::from(HOME)).unwrap();
        assert_eq!(bound().as_deref(), Some("192.168.77.20"));
    }
}
