//! Ayarlar → Cihazlar: bu bilgisayarı paylaş, cihaz eşle, başka bir bilgisayara bağlan;
//! Kitaplık → Cihazlarımdan için çevrimdışı indirme kuyruğu.
//!
//! Yaşam döngüsü ve ağ `crate::lan_service::LanService` içindedir. Burada yalnız arayüz
//! bağlanır: ağ, dosya ve veritabanı işleri arayüz iş parçacığında yapılmaz (her biri kısa
//! ömürlü bir iş parçacığında koşar, sonucu `post_ctl` ile arayüze döner). Paylaşım varsayılan
//! olarak kapalıdır; açılışta kayıtlı durum yeniden doğrulanır (ağ adresi yoksa kapalı kalır
//! ve söylenir). Windows güvenlik duvarına kural eklenmez.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crossbeam_channel::Sender;
use flowy_lan::{
    ApprovalRequest, ChannelApprover, LanError, LanInterface, Listener, PairCancel,
    private_interfaces,
};
use flowy_local::LocalLibrary;
use flowy_plugin_api::Track;
use flowy_store::{LanHostRecord, Store};
use slint::{
    ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, Timer, TimerMode,
    VecModel, Weak,
};

use crate::i18n::{t, tf, tn};
use crate::lan_service::{BootAttach, LanService, PairingView, Restore, ServiceConfig, ShareWait};
use crate::{
    AdapterRow, AppWindow, DeviceRow, DevicesState, EditHistoryRow, HostRow, PublishRow, StoreJob,
};

/// Eşleşme isteğine sahibin cevap süresi (host tarafındaki zaman aşımıyla aynı).
const APPROVE_FOR: Duration = Duration::from_secs(60);
/// Açılıştan sonra bağlı bilgisayarların ilk yenilenmesi için bekleme.
const STARTUP_REFRESH: Duration = Duration::from_secs(6);
/// Açılıştaki bildirimle aynı metin.
const NO_DATABASE: &str =
    "Veritabanı açılamadı: ayarlar kaydedilmeyecek, önbellek ve indirmeler kapalı";
/// "Kopyalandı" ibaresinin ekranda kalma süresi.
const COPIED_FOR: Duration = Duration::from_secs(2);
/// Aynı anda en çok bu kadar çevrimdışı indirme çalışır.
const DOWNLOAD_WORKERS: usize = 2;
/// Bir bilgisayarın sayfasını açmak, listesini en çok bu sıklıkla kendiliğinden yeniler.
const AUTO_REFRESH_EVERY: Duration = Duration::from_secs(60);

struct DevCtl {
    ui: Weak<AppWindow>,
    service: Option<Arc<LanService>>,
    /// Bu denetleyicinin kurulum nesli (`INSTALL_GEN`).
    install_gen: u64,
    /// İlk açılış sürerken beklenilen açılış nesli (`Some` iken paylaşım kontrolleri meşgul).
    boot_gen: Option<u64>,
    /// Veritabanı açılamadı: hizmet bu oturumda kurulmaz.
    no_database: bool,
    adapters: Vec<LanInterface>,
    selected: Option<Ipv4Addr>,
    running: Option<SocketAddr>,
    /// Paylaşım açık ama ağ bekleniyor (`running` boşken).
    waiting: Option<ShareWait>,
    busy: bool,
    /// Bu denetleyicinin süren aç/kapat isteğinin numarası.
    pending: Option<u64>,
    root_ids: Vec<String>,
    playlist_ids: Vec<i64>,
    device_ids: Vec<String>,
    revoke_confirm: Option<String>,
    /// Backups the user was shown in the clear-backups question (only these are deleted).
    clear_ids: Vec<i64>,
    hosts: Vec<LanHostRecord>,
    host_busy: HashSet<String>,
    host_failed: HashMap<String, HostFail>,
    forget_confirm: Option<String>,
    discard_confirm: Option<String>,
    /// "Listeyi gör" açık olan eş.
    /// (eş, silme sorusunun listesi mi; değilse hayaletlerinki).
    sync_open: Option<(String, bool)>,
    /// Son okunan eşitleme durumları (bilgisayardaki cihazlar).
    device_sync: HashMap<String, SyncFacts>,
    /// Ekrandaki cihaz ve bilgisayar kartlarının okuma numaraları ([`read_no`]).
    devices_shown: u64,
    hosts_shown: u64,
    pairing: Option<Pairing>,
    approvals: VecDeque<(ApprovalRequest, Instant)>,
    connect_gen: u64,
    /// "Vazgeç": süren eşleşme isteğinin iptal bayrağı.
    connect_cancel: Option<PairCancel>,
    visible: bool,
    tick: Timer,
    ticks: u32,
    notice_timer: Timer,
    copied_until: Option<Instant>,
    /// Bir bilgisayarın sayfası açılınca kendiliğinden yenilemenin son zamanı.
    last_auto: HashMap<String, Instant>,
    /// Yenileme sürerken yeni bir değişiklik haberi geldi: bitince bir kez daha yenilenir.
    host_dirty: HashSet<String>,
    /// Taşıma sihirbazı (açıksa): önizleme ve işaretler.
    mig: Option<MigUi>,
    /// Gösterilen taşıma durumunun okuma sırası (`MIG_READ`).
    mig_shown: u64,
    /// Sihirbaz bu oturumda kendiliğinden bir kez açıldı.
    mig_prompted: bool,
}

/// Taşıma sihirbazının tuttuğu önizleme ve seçim.
struct MigUi {
    host_id: String,
    preview: flowy_store::MigrationPreview,
    likes: bool,
    picks: Vec<bool>,
    /// Per list: add to the same-named list on the computer (default: a separate list with the
    /// "(Telefon)" suffix).
    merges: Vec<bool>,
}

/// Sihirbazın açılırken gördüğü durum.
enum MigLook {
    /// Bilgisayardaki Flowy taşımayı bilmiyor.
    TooOld,
    Running,
    Ready(String, Box<flowy_store::MigrationPreview>),
}

/// `None`: ortak hesap yok ya da kitaplık okunamadı.
fn mig_look(store: &Store) -> Option<MigLook> {
    let host = crate::account_edit::home_host(store)?;
    if !(crate::account_edit::likes_import_supported(store, &host)
        && crate::account_edit::playlists_supported(store, &host))
    {
        return Some(MigLook::TooOld);
    }
    if store
        .lan_migration_state()
        .ok()
        .flatten()
        .is_some_and(|s| s.state == "running")
    {
        return Some(MigLook::Running);
    }
    let preview = store.lan_migration_preview(&host, &mig_env()).ok()?;
    Some(MigLook::Ready(host, Box::new(preview)))
}

fn mig_env() -> flowy_store::MigEnv {
    flowy_store::MigEnv {
        valid_video_id: flowy_ytmusic::is_valid_video_id,
    }
}

/// Taşıma kuyruğa yazılırken ilerler; gönderici iş parçacığı buradan arayüzü tazeler.
pub fn migration_changed() {
    post_ctl(|c| c.mig_progress());
}

struct Pairing {
    deadline: Instant,
    code: String,
}

/// Açılmış ama henüz gösterilmemiş eşleşme penceresi. Gösterilmeden bırakılırsa (arayüz gitti,
/// istek bayat, olay döngüsü kapandı) yalnız kendi koduyla kapanır.
struct Offer {
    service: Arc<LanService>,
    view: PairingView,
    qr: Option<SharedPixelBuffer<Rgba8Pixel>>,
    shown: bool,
}

impl Drop for Offer {
    fn drop(&mut self) {
        if !self.shown {
            self.service.host().close_pairing_if(&self.view.code);
        }
    }
}

/// Bir bağlı bilgisayarın son yenilemesi neden başarısız oldu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HostFail {
    /// Ulaşılamıyor (kapalı, ağda değil).
    Offline,
    /// Erişim kaldırılmış: yeniden eşleşmek gerekir.
    Revoked,
    /// Kimlik (sertifika) uymuyor.
    Identity,
}

/// Taşıma durumunun son okunuşunun sırası: her okuma ayrı iş parçacığındadır, haberi geç varabilir.
static MIG_READ: ReadOrder = ReadOrder(std::sync::Mutex::new(0));

/// Okumaları tek tek yaptırır ve numaralar: büyük numara daha yeni durumdur.
struct ReadOrder(std::sync::Mutex<u64>);

impl ReadOrder {
    fn read<T>(&self, read: impl FnOnce() -> T) -> (u64, T) {
        let mut last = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let value = read();
        *last += 1;
        (*last, value)
    }
}

/// Her `install` çağrısında artan süreç genelindeki kurulum nesli: eski bir etkinlikten
/// geç gelen `database_missing` bildirimi yeni etkinliği etkilemez.
static INSTALL_GEN: AtomicU64 = AtomicU64::new(0);
/// Kart okumalarının sırası. Süreç boyunca artar: önceki arayüzün geç kalan okuması yenisininkinden
/// büyük olamaz.
static READ_NO: AtomicU64 = AtomicU64::new(0);

/// Yeni bir okumanın numarası; okuma başlamadan, isteyen yazma bittikten sonra alınır.
fn read_no() -> u64 {
    READ_NO.fetch_add(1, Ordering::SeqCst) + 1
}

/// `no` ekrandakinden yeni mi; yeniyse artık ekrandaki odur. Önce başlayıp sonra biten bir okuma,
/// anahtarı az önce değişen izni eski haliyle göstermez.
fn newer(shown: &mut u64, no: u64) -> bool {
    let newer = no > *shown;
    if newer {
        *shown = no;
    }
    newer
}

/// Kullanıcının uzaktan yönetim rızasını açılış yüklemesiyle sıraya sokan kapı.
struct AcceptGate {
    /// Kullanıcı rıza anahtarına dokunduysa son seçimi: açılış yüklemesi bunun üstüne yazamaz.
    user: Option<bool>,
    /// Kullanıcı hizmet bağlanmadan önce rızayı değiştirdi: açılışta depoya yazılır.
    pending_save: bool,
}

impl AcceptGate {
    const fn new() -> Self {
        Self {
            user: None,
            pending_save: false,
        }
    }

    /// Kullanıcı rıza anahtarını değiştirdi: bellek değeri hemen güncellenir ve bundan sonra
    /// gelecek açılış yüklemesinin üstüne yazması engellenir.
    fn set_user(&mut self, on: bool, has_service: bool, apply: impl FnOnce(bool)) {
        self.user = Some(on);
        self.pending_save = !has_service;
        apply(on);
    }

    /// Açılışta depodan okunan değeri yalnız kullanıcı henüz dokunmadıysa uygular; kullanıcı
    /// hizmet bağlanmadan önce değiştirdiyse depoya yazılması gereken seçimi döner.
    fn apply_loaded(&mut self, stored: bool, apply: impl FnOnce(bool)) -> Option<bool> {
        if self.user.is_none() {
            apply(stored);
            None
        } else if self.pending_save {
            self.pending_save = false;
            self.user
        } else {
            None
        }
    }
}

/// Kilit sırası: `persist_user_accept` içindeki yazma kilidi → `USER_ACCEPT`.
static USER_ACCEPT: Mutex<AcceptGate> = Mutex::new(AcceptGate::new());

fn persist_user_accept(store: &Store, fallback: bool) {
    // Sıra dışına çıkan yazmalar eski seçimi yenisinin üstüne yazmasın: son seçim yazılır.
    static WRITE: Mutex<()> = Mutex::new(());
    let _w = WRITE.lock().unwrap_or_else(|e| e.into_inner());
    let on = USER_ACCEPT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .user
        .unwrap_or(fallback);
    if let Err(e) = store.set(crate::lan_live::ACCEPT_KEY, &on) {
        crate::warn(format!("yönetim izni kaydedilemedi: {e:#}"));
    }
}

fn load_accept_with(
    gate: &Mutex<AcceptGate>,
    store: &Store,
    apply: impl FnOnce(bool),
    persist: impl FnOnce(&Store, bool),
) {
    let stored = store
        .get::<bool>(crate::lan_live::ACCEPT_KEY)
        .unwrap_or(true);
    let pending = gate
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .apply_loaded(stored, apply);
    if let Some(on) = pending {
        persist(store, on);
    }
}

/// Depodaki kayıtlı rızayı yükler; kullanıcı açılış sırasında (ya da öncesinde) rızayı
/// değiştirdiyse kayıtlı değer kullanıcının seçiminin üstüne asla yazılmaz.
fn load_accept_if_unset(store: &Store) {
    load_accept_with(
        &USER_ACCEPT,
        store,
        crate::lan_live::set_accepting_control,
        persist_user_accept,
    );
}

thread_local! {
    static CTL: RefCell<Option<DevCtl>> = const { RefCell::new(None) };
}

fn with_ctl(f: impl FnOnce(&mut DevCtl)) {
    CTL.with(|c| match c.try_borrow_mut() {
        Ok(mut c) => {
            if let Some(c) = c.as_mut() {
                f(c)
            }
        }
        Err(_) => crate::warn("cihazlar durumu meşgul, güncelleme atlandı"),
    });
}

fn post_ctl(f: impl FnOnce(&mut DevCtl) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || with_ctl(f));
}

/// Kurulumda paylaşım ancak kullanıcı düğmeye basarsa açılır. İşlem sürerken
/// adımdan çıkılırsa geç gelen sonuç eşleşme kodu üretemez.
pub(crate) fn setup_pairing(ui: &AppWindow) {
    let setup = ui.global::<crate::SetupState>();
    if !setup.get_active() || setup.get_step() != 5 {
        return;
    }
    with_ctl(|c| {
        if c.busy {
            return;
        }
        if c.running.is_some() {
            c.open_pairing();
        } else {
            c.set_share(true);
            setup.set_pairing(c.busy);
        }
    });
}

pub(crate) fn leave_setup_pairing() {
    with_ctl(|c| {
        let Some(ui) = c.ui() else { return };
        let setup = ui.global::<crate::SetupState>();
        setup.set_pairing(false);
        c.close_pairing();
        if ui.global::<DevicesState>().get_connect_state() == 1 {
            c.cancel_connect();
        }
    });
}

/// Arayüzü bağlar. `data_dir`: uygulama veri klasörü.
pub fn install(ui: &AppWindow, store_tx: &Sender<StoreJob>, data_dir: &Path) {
    // Yeni arayüz (Android'de etkinlik yeniden oluştu): LAN hizmeti süreç başına TEK'tir ve
    // yeniden kullanılır; eski arayüz denetleyicisi yalnız bırakılır. Hizmet kapatılıp
    // yeniden kurulmadığı için eski işçi, geç gelen `clear_lan_audio` ya da bayat bir hizmeti
    // yayımlayan geç kurulum sonucu olamaz.
    let install_gen = INSTALL_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    let mut old_ctl = CTL.with(|c| c.borrow_mut().take());
    // Süren bağlanma isteği hizmetle birlikte yaşar: sırası ve iptal bayrağı yeni arayüze geçer.
    let (connect_gen, connect_cancel) = old_ctl
        .as_mut()
        .map_or((0, None), |o| (o.connect_gen, o.connect_cancel.take()));
    drop(old_ctl);
    CTL.with(|c| {
        *c.borrow_mut() = Some(DevCtl {
            ui: ui.as_weak(),
            service: None,
            install_gen,
            boot_gen: None,
            no_database: false,
            adapters: Vec::new(),
            selected: None,
            running: None,
            waiting: None,
            busy: false,
            pending: None,
            root_ids: Vec::new(),
            playlist_ids: Vec::new(),
            device_ids: Vec::new(),
            revoke_confirm: None,
            clear_ids: Vec::new(),
            hosts: Vec::new(),
            host_busy: HashSet::new(),
            host_failed: HashMap::new(),
            forget_confirm: None,
            discard_confirm: None,
            sync_open: None,
            device_sync: HashMap::new(),
            devices_shown: 0,
            hosts_shown: 0,
            pairing: None,
            approvals: VecDeque::new(),
            connect_gen,
            connect_cancel,
            visible: false,
            tick: Timer::default(),
            ticks: 0,
            notice_timer: Timer::default(),
            copied_until: None,
            last_auto: HashMap::new(),
            host_dirty: HashSet::new(),
            mig: None,
            mig_shown: 0,
            mig_prompted: false,
        })
    });
    let s = ui.global::<DevicesState>();
    s.on_visibility(|v| with_ctl(|c| c.set_visible(v)));
    s.on_set_share(|on| with_ctl(|c| c.set_share(on)));
    s.on_select_adapter(|i| with_ctl(|c| c.select_adapter(i)));
    s.on_set_root(|i, on| with_ctl(|c| c.set_root(i, on)));
    s.on_set_playlist(|i, on| with_ctl(|c| c.set_playlist(i, on)));
    s.on_set_likes(|on| with_ctl(|c| c.set_likes(on)));
    s.on_open_pairing(|| with_ctl(|c| c.open_pairing()));
    s.on_close_pairing(|| with_ctl(|c| c.close_pairing()));
    s.on_copy_pairing(|| with_ctl(|c| c.copy_pairing()));
    s.on_answer_approval(|allow| with_ctl(|c| c.answer_approval(allow)));
    s.on_mig_show(|| with_ctl(|c| c.mig_show(false)));
    s.on_mig_toggle_likes(|on| with_ctl(|c| c.mig_toggle_likes(on)));
    s.on_mig_toggle_list(|i, on| with_ctl(|c| c.mig_toggle_list(i, on)));
    s.on_mig_toggle_merge(|i, on| with_ctl(|c| c.mig_toggle_merge(i, on)));
    s.on_mig_unhide(|| with_ctl(|c| c.mig_unhide()));
    s.on_mig_start(|| with_ctl(|c| c.mig_start()));
    s.on_mig_cancel(|| with_ctl(|c| c.mig_cancel()));
    s.on_mig_close(|never| with_ctl(|c| c.mig_close(never)));
    s.on_ask_revoke(|i| with_ctl(|c| c.ask_revoke(i)));
    s.on_confirm_revoke(|i| with_ctl(|c| c.confirm_revoke(i)));
    s.on_cancel_revoke(|| with_ctl(|c| c.cancel_revoke()));
    s.on_connect(|text| with_ctl(|c| c.connect(text.to_string())));
    s.on_cancel_connect(|| with_ctl(|c| c.cancel_connect()));
    s.on_scan_qr(|| with_ctl(|c| c.scan_qr()));
    s.on_refresh_host(|i| with_ctl(|c| c.refresh_host(i)));
    s.on_ask_discard(|i| with_ctl(|c| c.ask_discard(i)));
    s.on_confirm_discard(|i| with_ctl(|c| c.confirm_discard(i)));
    s.on_cancel_discard(|| with_ctl(|c| c.cancel_discard()));
    s.on_ask_forget(|i| with_ctl(|c| c.ask_forget(i)));
    s.on_confirm_forget(|i| with_ctl(|c| c.confirm_forget(i)));
    s.on_cancel_forget(|| with_ctl(|c| c.cancel_forget()));
    s.on_set_accept_control(|on| with_ctl(|c| c.set_accept_control(on)));
    s.on_set_device_control(|i, on| with_ctl(|c| c.set_device_control(i, on)));
    s.on_set_device_edit(|id, on| with_ctl(|c| c.set_device_edit(id.as_str(), on)));
    s.on_sync_act(|peer, act, shown| with_ctl(|c| c.sync_act(peer.as_str(), act, shown.as_str())));
    s.on_set_history(|peer, on| with_ctl(|c| c.set_history(peer.as_str(), on)));
    s.on_restore_backup(|id| with_ctl(|c| c.restore_backup(i64::from(id))));
    s.on_clear_backups(|| with_ctl(|c| c.ask_clear_backups()));
    s.on_confirm_clear_backups(|| with_ctl(|c| c.clear_backups()));
    s.on_cancel_clear_backups(|| {
        with_ctl(|c| {
            if let Some(ui) = c.ui() {
                ui.global::<DevicesState>()
                    .set_clear_confirm_text(SharedString::new());
            }
        })
    });
    s.on_device_op(|i, op| with_ctl(|c| c.device_op(i, op)));
    s.on_host_op(|i, op| with_ctl(|c| c.host_op(i, op)));

    let data = data_dir.to_path_buf();
    let _ = store_tx.send(Box::new(move |st: &Store| {
        let made = service_for_install(st, || {
            // Sahibin onayı: istekler o anki arayüze iletilir (`post_ctl` güncel denetleyiciye
            // gider), kullanıcı "İzin ver" / "Reddet" der.
            let (approver, requests) = ChannelApprover::new(APPROVE_FOR);
            let lib = LocalLibrary::new(st.clone(), crate::pages::local_music::cover_dir(&data));
            let service = LanService::new(
                st.clone(),
                lib,
                &data,
                Arc::new(approver),
                ServiceConfig::default(),
            )?;
            std::thread::Builder::new()
                .name("flowy-lan-approvals".into())
                .spawn(move || {
                    while let Ok(req) = requests.recv() {
                        post_ctl(move |c| c.approval_in(req));
                    }
                })
                .ok();
            Ok(service)
        });
        match made {
            Ok(Some(service)) => post_ctl(move |c| c.service_attach(service)),
            Ok(None) => post_ctl(move |c| c.database_missing(install_gen)),
            Err(e) => crate::warn(format!("cihaz paylaşımı kurulamadı: {e:#}")),
        }
    }));
}

/// Süreçteki hizmeti verir; yoksa `create` ile kurar. Kurulum tek kilit altındadır: arka
/// arkaya iki etkinlik iki hizmet kuramaz.
///
/// `None`: veritabanı açılamadı (`store` bellek içi yedek). Hizmet o zaman hiç kurulmaz: boş
/// yedeğe bağlanan bir hizmet indirilmiş dosyaları sahipsiz sanır, eşleşmeleri ve bekleyen
/// değişiklikleri süreçle birlikte kaybeder. Sonraki etkinlik veritabanını açabilirse hizmet
/// doğrudan ona kurulur.
fn service_for_install(
    store: &Store,
    create: impl FnOnce() -> anyhow::Result<Arc<LanService>>,
) -> anyhow::Result<Option<Arc<LanService>>> {
    static INIT: Mutex<()> = Mutex::new(());
    let _one = INIT.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(s) = service() {
        return Ok(Some(s));
    }
    if !store.is_persistent() {
        return Ok(None);
    }
    let s = create()?;
    set_service(Some(s.clone()));
    Ok(Some(s))
}

/// Uygulama çıkışı: dinleyici ve çalma geçidi kapanır; "paylaşım açık" ayarı korunur.
pub fn shutdown() {
    if let Some(s) = service() {
        s.shutdown();
    }
}

/// Etkinlik arayüzü bittiğinde: eşleşme penceresi kapanır, bekleyen onaylar reddedilir,
/// arayüz bağı bırakılır; LAN hizmeti çalışmaya devam eder.
pub fn detach_ui() {
    if let Some(s) = service() {
        s.cancel_pairing();
    }
    with_ctl(|c| c.detach_ui_inner());
}

/// Yerel bir klasör ya da liste kitaplıktan kalktı: yayınlanıyorsa kapsam güncellenir ve
/// o anda gönderilen yanıtlar kesilir.
pub fn library_scope_changed() {
    with_ctl(|c| {
        if let Some(s) = c.service.clone() {
            std::thread::spawn(move || s.host().invalidate_catalog());
        }
        c.reload_publish();
    });
}

/// Bir bilgisayarın sayfası açılınca: son kendiliğinden yenilemeden bu yana yeterince zaman
/// geçtiyse arka planda yeniler (sayfa önce eldeki listeyi gösterir).
pub fn refresh_host_if_old(host_id: &str) {
    let host_id = host_id.to_string();
    with_ctl(move |c| {
        let now = Instant::now();
        if c.last_auto
            .get(&host_id)
            .is_some_and(|t| now.duration_since(*t) < AUTO_REFRESH_EVERY)
        {
            return;
        }
        c.last_auto.insert(host_id.clone(), now);
        c.refresh_host_id(host_id, None);
    });
}

/// Canlı bağlantıdan: bağlı bilgisayarın kataloğu değişti. Yenileme sürüyorsa bitince bir kez
/// daha yapılır (haber kaybolmaz).
pub fn request_refresh(host_id: &str) {
    if !crate::android_media::ui_alive() && crate::account_edit::likes_use_account() {
        return refresh_without_ui(host_id);
    }
    let host_id = host_id.to_string();
    post_ctl(move |c| {
        if c.host_busy.contains(&host_id) {
            c.host_dirty.insert(host_id);
        } else {
            c.refresh_host_id(host_id, None);
        }
    });
}

/// Etkinlik kapalı, yalnız ön plan hizmeti çalıyor: bilgisayarın listesi yine yenilenir (bildirimin
/// kalbi ona bakar). Aynı bilgisayar için süren bir yenileme varsa bitince bir kez daha yapılır.
fn refresh_without_ui(host_id: &str) {
    /// Süren yenilemeler; `true`: bitince bir daha.
    static BUSY: std::sync::Mutex<std::collections::BTreeMap<String, bool>> =
        std::sync::Mutex::new(std::collections::BTreeMap::new());
    let busy = || BUSY.lock().unwrap_or_else(|e| e.into_inner());
    let Some(service) = service() else { return };
    if let Some(again) = busy().get_mut(host_id) {
        *again = true;
        return;
    }
    busy().insert(host_id.to_string(), false);
    let host = host_id.to_string();
    std::thread::spawn(move || {
        loop {
            if service.receiver().refresh(&host).is_ok() {
                crate::likes::lan_changed();
            }
            let mut b = busy();
            if b.get(&host) == Some(&true) {
                b.insert(host.clone(), false);
            } else {
                b.remove(&host);
                return;
            }
        }
    });
}

/// Canlı bağlantıdan: "şu an çalan" ya da bağlantı durumu değişti; satırlar yeniden çizilir.
pub fn live_changed() {
    post_ctl(|c| {
        c.reload_devices();
        c.reload_hosts();
    });
}

/// Kitaplık sayfası için yaşam döngüsü hizmeti (çalma ve indirme için alıcı).
///
/// Süreç genelinde tutulur: depo işçisi, ağ ve indirme iş parçacıkları da çağırır (UI iş
/// parçacığındaki `CTL` yalnız arayüz durumudur).
pub fn service() -> Option<Arc<LanService>> {
    SERVICE.read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Çalışan LAN hizmeti; `service_for_install` kurar, her iş parçacığından okunur.
static SERVICE: std::sync::RwLock<Option<Arc<LanService>>> = std::sync::RwLock::new(None);

/// Genel hizmeti değiştirir (`CTL.service` ile aynı yaşam döngüsü). Eski hizmet kilit altında
/// çıkarılır; `Drop` iş parçacıklarını beklediği için kilit ve çağıran iş parçacığı dışında
/// bırakılır.
fn set_service(service: Option<Arc<LanService>>) {
    let old = std::mem::replace(
        &mut *SERVICE.write().unwrap_or_else(|e| e.into_inner()),
        service,
    );
    drop_off_thread(old);
}

fn drop_off_thread(old: Option<Arc<LanService>>) {
    if let Some(old) = old {
        let _ = std::thread::Builder::new()
            .name("flowy-lan-drop".into())
            .spawn(move || drop(old));
    }
}

/// Ağ denetiminin aralığı.
const NET_CHECK: Duration = Duration::from_secs(10);

/// Paylaşım açıkken ağı izler ([`LanService::check_network`]): adres değişince taşınır, ağ geç
/// gelince ya da geri dönünce başlatır. 10 saniyede bir bakar; paylaşım kapalıyken yalnız
/// bellekteki durumu okur.
fn watch_network(service: Arc<LanService>) {
    static ONCE: AtomicBool = AtomicBool::new(false);
    if ONCE.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::Builder::new()
        .name("flowy-lan-net-watch".into())
        .spawn(move || {
            loop {
                std::thread::sleep(NET_CHECK);
                if network_tick(&service, private_interfaces) {
                    post_ctl(|c| c.share_moved());
                }
            }
        })
        .ok();
}

/// Ağın bir denetimi; paylaşımın durumu değiştiyse `true`. Ölmüş dinleyici de durumdandır:
/// yeniden başlatılamayıp kapanan paylaşım ekranda açık kalmaz.
fn network_tick(service: &LanService, interfaces: impl FnOnce() -> Vec<LanInterface>) -> bool {
    let before = service.share_state();
    if before == (Listener::Stopped, None) {
        return false;
    }
    // Aynı adreste yeniden başlayan dinleyicide durum aynı görünür ama eski eşleşme kodu
    // geçmez: başlatma da değişikliktir.
    let started = service.check_network(&interfaces()).is_some();
    started || service.share_state() != before
}

/// Paylaşımı arka planda açar. Niyet numarası çağıranın iş parçacığında alınır ve döner;
/// arkasından yeni bir niyet gelmişse açma reddedilir ([`DevCtl::share_enabled`]).
fn spawn_enable(service: Arc<LanService>, addr: Ipv4Addr) -> u64 {
    let ticket = service.claim_on();
    std::thread::spawn(move || {
        let res = service
            .enable_at(addr, ticket)
            .map_err(|e| format!("{e:#}"));
        post_ctl(move |c| c.share_enabled(ticket, res));
    });
    ticket
}

/// Paylaşım açık ama ağ beklenirken anahtarın altında yazan.
fn waiting_text(w: ShareWait) -> String {
    if w.bind_failed {
        tf(
            "Paylaşım açık ama {addr} adresinde başlatılamadı. Kendiliğinden yeniden denenecek.",
            &[("addr", &w.addr)],
        )
    } else {
        tf(
            "Paylaşım açık, ağ bekleniyor. Kayıtlı ağa ({addr}) bağlanınca kendiliğinden başlar.",
            &[("addr", &w.addr)],
        )
    }
}

/// "<cihaz> üzerinde çalıyor: Şarkı — Sanatçı" satırı ve çalıyor mu. Özel oturumda şarkı
/// bilgisi yoktur; boş ya da bayat rapor satır göstermez.
pub fn now_line(
    device: &str,
    r: &flowy_lan::wire::PresenceReport,
    age: Duration,
) -> (String, bool) {
    if age > Duration::from_secs(150) {
        return (String::new(), false);
    }
    if r.private {
        return (
            tf("{device} üzerinde çalıyor", &[("device", &device)]),
            false,
        );
    }
    let Some(track) = &r.track else {
        return (String::new(), false);
    };
    let what = if track.artist.is_empty() {
        track.title.clone()
    } else {
        format!("{} — {}", track.title, track.artist)
    };
    (
        tf(
            "{device} üzerinde çalıyor: {track}",
            &[("device", &device), ("track", &what)],
        ),
        r.playing,
    )
}

/// Kumanda düğmesinden uzaktan komut. Yüzde adımı ±10; uzaktan ses %100'ü aşamaz.
pub fn op_from_button(
    op: i32,
    r: &flowy_lan::wire::PresenceReport,
    age: Duration,
) -> Option<flowy_lan::wire::LanRemoteOp> {
    use flowy_lan::wire::LanRemoteOp as O;
    let pos = if r.playing {
        r.position_ms.saturating_add(age.as_millis() as u64)
    } else {
        r.position_ms
    };
    Some(match op {
        0 => O::Prev,
        1 => O::TogglePlay,
        2 => O::Next,
        3 => O::Seek {
            ms: pos.saturating_sub(10_000),
        },
        4 => O::Seek {
            ms: r.duration_ms.map_or(pos.saturating_add(10_000), |d| {
                pos.saturating_add(10_000).min(d)
            }),
        },
        5 => O::SetVolume {
            percent: r.volume_pct.saturating_sub(10).min(100) as u8,
        },
        6 => O::SetVolume {
            percent: r.volume_pct.saturating_add(10).min(100) as u8,
        },
        _ => return None,
    })
}

// ---- Saf yardımcılar (testli) ----------------------------------------------------------

/// "1:47" biçiminde kalan süre.
pub fn countdown_text(secs: u64) -> String {
    format!("{}:{:02}", secs / 60, secs % 60)
}

/// Bir bağlantı hatasının kullanıcıya gösterilen Türkçe açıklaması.
pub fn connect_error_text(e: &LanError) -> String {
    match e {
        LanError::Refused(code) => match code.as_str() {
            "denied" => t("Diğer bilgisayardaki kişi izin vermedi.").to_string(),
            "invalid_code" => {
                t("Eşleşme kodu yanlış. Diğer bilgisayarda yeni bir kod oluşturup metni yeniden yapıştır.")
                    .to_string()
            }
            "pairing_closed" => t(
                "Eşleşme penceresi kapalı ya da süresi doldu. Diğer bilgisayarda “Cihaz ekle”ye basıp yeni metni yapıştır.",
            )
            .to_string(),
            "rate_limited" => {
                t("Çok fazla deneme yapıldı. Biraz bekleyip yeniden dene.").to_string()
            }
            "busy" => t("Diğer bilgisayar şu an meşgul. Biraz sonra yeniden dene.").to_string(),
            _ => t("Diğer bilgisayar bağlantıyı kabul etmedi.").to_string(),
        },
        LanError::Network(_) => t(
            "Diğer bilgisayara ulaşılamadı. İkisinin de aynı ağda olduğundan ve paylaşımın açık olduğundan emin ol.",
        )
        .to_string(),
        LanError::FingerprintMismatch => {
            t("Diğer bilgisayarın kimliği doğrulanamadı. Eşleşme metnini yeniden al.").to_string()
        }
        LanError::Unauthorized => t("Bu bilgisayarın erişimi kaldırılmış.").to_string(),
        LanError::Other(_) | LanError::Protocol(_) => {
            t("Eşleşme metni okunamadı ya da geçersiz.").to_string()
        }
        _ => t("Bağlanılamadı.").to_string(),
    }
}

/// Bir bağlı bilgisayarın durumu: (düzey, kısa metin). Düzey `HostRow.level`.
pub fn host_status(
    stale: bool,
    refreshed: bool,
    busy: bool,
    failed: Option<HostFailKind>,
) -> (i32, String) {
    if busy {
        return (1, t("Yenileniyor…").to_string());
    }
    match failed {
        Some(HostFailKind::Revoked) => (
            4,
            t("Erişim kaldırıldı. Yeniden bağlanmak için diğer bilgisayardan yeni bir eşleşme metni al.")
                .to_string(),
        ),
        Some(HostFailKind::Identity) => (
            4,
            t("Kimlik doğrulanamadı. Bağlantıyı kaldırıp yeniden eşleş.").to_string(),
        ),
        Some(HostFailKind::Offline) => (
            3,
            t("Ulaşılamıyor (kapalı ya da ağda değil). Son bilinen liste gösteriliyor.").to_string(),
        ),
        None if stale => (
            3,
            t("Son yenileme tamamlanamadı. Son bilinen liste gösteriliyor.").to_string(),
        ),
        None if !refreshed => (0, t("Henüz yenilenmedi.").to_string()),
        None => (2, t("Güncel").to_string()),
    }
}

/// `HostFail`'in dışa açık eşi (testler için).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostFailKind {
    Offline,
    Revoked,
    Identity,
}

impl From<HostFail> for HostFailKind {
    fn from(f: HostFail) -> Self {
        match f {
            HostFail::Offline => HostFailKind::Offline,
            HostFail::Revoked => HostFailKind::Revoked,
            HostFail::Identity => HostFailKind::Identity,
        }
    }
}

/// Günlük için hata türü (uzak sunucudan gelen metin içermez).
fn error_kind(e: &LanError) -> &'static str {
    match e {
        LanError::Refused(_) => "reddedildi",
        LanError::Network(_) => "ağ",
        LanError::Unauthorized => "yetkisiz",
        LanError::FingerprintMismatch => "kimlik",
        LanError::NotFound => "bulunamadı",
        LanError::Changed => "dosya değişti",
        LanError::Cancelled => "iptal",
        _ => "diğer",
    }
}

fn fail_of(e: &LanError) -> HostFail {
    match e {
        LanError::Unauthorized => HostFail::Revoked,
        LanError::FingerprintMismatch => HostFail::Identity,
        _ => HostFail::Offline,
    }
}

/// Karekod: modül kenarı 5 piksel, 4 modül boşluk; beyaz zemin üstüne siyah.
pub fn qr_image(text: &str) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
    use qrcode::{Color, EcLevel, QrCode};
    const SCALE: usize = 5;
    const QUIET: usize = 4;
    let code = QrCode::with_error_correction_level(text.as_bytes(), EcLevel::L).ok()?;
    let n = code.width();
    let side = (n + 2 * QUIET) * SCALE;
    let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(side as u32, side as u32);
    let px = buf.make_mut_slice();
    let white = Rgba8Pixel::new(255, 255, 255, 255);
    let black = Rgba8Pixel::new(0, 0, 0, 255);
    for p in px.iter_mut() {
        *p = white;
    }
    let colors = code.to_colors();
    for my in 0..n {
        for mx in 0..n {
            if colors[my * n + mx] != Color::Dark {
                continue;
            }
            for dy in 0..SCALE {
                let y = (my + QUIET) * SCALE + dy;
                for dx in 0..SCALE {
                    px[y * side + (mx + QUIET) * SCALE + dx] = black;
                }
            }
        }
    }
    Some(buf)
}

fn computer_name() -> String {
    // Telefonda bilgisayar adı yok; host onay penceresinde anlaşılır bir ad görünsün.
    #[cfg(target_os = "android")]
    {
        return "Android telefon".to_string();
    }
    #[cfg(not(target_os = "android"))]
    std::env::var("COMPUTERNAME")
        .ok()
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| "Flowy".to_string())
}

fn seen_text(last_seen: Option<i64>) -> String {
    match last_seen {
        Some(secs) => tf(
            "Son görülme: {when}",
            &[(
                "when",
                &flowy_store::format_local(
                    secs.saturating_mul(1000),
                    flowy_store::local_utc_offset_min(),
                ),
            )],
        ),
        None => t("Henüz bağlanmadı").to_string(),
    }
}

fn synced_text(refreshed_at: Option<i64>) -> String {
    match refreshed_at {
        Some(secs) => tf(
            "Son eşitleme: {when}",
            &[(
                "when",
                &flowy_store::format_local(
                    secs.saturating_mul(1000),
                    flowy_store::local_utc_offset_min(),
                ),
            )],
        ),
        None => t("Henüz eşitlenmedi").to_string(),
    }
}

fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

/// Bağlı bir bilgisayar: kaydı, şarkı sayısı, silinebilecek ve gönderilmemiş değişiklik sayısı.
type HostFacts = (LanHostRecord, u64, usize, usize, SyncFacts);

/// Bir eşin beğeni eşitlemesi: arka planda okunur, satıra yazılır.
#[derive(Default)]
struct SyncFacts {
    status: flowy_store::SyncStatus,
    /// Bilgisayardaki Flowy kayıt eşitlemesini bilmiyor.
    too_old: bool,
    /// İki sorunun şarkıları ("Listeyi gör"); ikisi aynı anda bekleyebilir.
    ghost_songs: Vec<String>,
    brake_songs: Vec<String>,
    /// Geçmiş izni bu eşte soruluyorsa: (açık, yanıtlandı).
    history: Option<(bool, bool)>,
}

/// "Listeyi gör"de en çok bu kadar şarkı yazılır.
const SYNC_LIST_MAX: usize = 200;

impl SyncFacts {
    fn read(store: &Store, peer: &str, too_old: bool, history: Option<(bool, bool)>) -> Self {
        let status = store.sync_status(peer);
        let names = |tracks: anyhow::Result<Vec<Track>>| {
            tracks
                .unwrap_or_default()
                .iter()
                .take(SYNC_LIST_MAX)
                .map(|t| {
                    let title = flowy_store::safe_text(&t.title, 80);
                    match t.artists.first() {
                        Some(a) => format!("{} — {title}", flowy_store::safe_text(&a.name, 60)),
                        None => title,
                    }
                })
                .collect::<Vec<_>>()
        };
        let (mut ghost_songs, mut brake_songs) = (Vec::new(), Vec::new());
        if status.ghosts > 0 {
            ghost_songs = names(store.sync_ghosts(peer));
        }
        if status.brake > 0 {
            brake_songs = names(store.sync_brake_tracks(peer));
        }
        SyncFacts {
            status,
            too_old,
            ghost_songs,
            brake_songs,
            history,
        }
    }

    /// Açık geçmiş izninin tek satırlık durumu.
    fn history_line(&self) -> String {
        let e = &self.status.events;
        if e.refused {
            t("Öbür cihaz geçmişini paylaşmıyor; oradaki Cihazlar sayfasına bak").to_string()
        } else if e.waiting > 0 {
            tn("Gönderilecek {n} dinleme var", e.waiting)
        } else {
            String::new()
        }
    }

    /// `label`: karşı cihazın adı; `open`: açık şarkı listesi (`Ctl::sync_open`).
    fn row(&self, peer: &str, label: &str, open: Option<&(String, bool)>) -> crate::SyncRow {
        let s = &self.status;
        let mut line = String::new();
        if self.too_old {
            line = t("Beğenilerin iki cihazda aynı olması için bilgisayardaki Flowy'yi güncelle")
                .to_string();
        } else if s.clock_warning {
            line =
                t("Saat ayarı yanlış görünüyor; iki cihazın tarih ve saatini denetle").to_string();
        } else if s.full {
            line = t("Beğeni sınırı doldu; bazı beğeniler eşitlenmedi").to_string();
        } else if s.on && s.last_ok.is_some() {
            line = format!("{} · {}", t("Beğeniler ortak"), synced_text(s.last_ok));
            if s.waiting > 0 {
                line.push_str(" · ");
                line.push_str(&tn("Bekleyen {n} değişiklik", s.waiting));
            }
        }
        let who = flowy_store::safe_text(label, 40);
        let e = &s.events;
        let clear = match (e.clear_history, e.clear_stats) {
            (false, false) => None,
            (true, false) => Some(t(
                "“{who}” dinleme geçmişini temizledi. Burada da silinsin mi? Geri alınamaz.",
            )),
            (false, true) => Some(t(
                "“{who}” dinleme istatistiklerini temizledi. Burada da silinsin mi? Geri alınamaz.",
            )),
            (true, true) => Some(t(
                "“{who}” dinleme geçmişini ve istatistiklerini temizledi. Burada da silinsin mi? Geri alınamaz.",
            )),
        };
        let ask = |text: Option<String>| -> SharedString {
            text.map_or_else(SharedString::new, |x| {
                crate::pages::ui_text(&x.replace("{who}", &who))
            })
        };
        let open_list = open.filter(|o| o.0 == peer).map(|o| o.1);
        crate::SyncRow {
            peer: peer.into(),
            history: match self.history {
                None => 0,
                Some((true, _)) => 3,
                Some((false, false)) => 1,
                Some((false, true)) => 2,
            },
            history_line: self.history_line().as_str().into(),
            clear: ask(clear.map(str::to_string)),
            clear_id: e.clear_id.to_string().into(),
            erase: ask((e.erase > 0).then(|| {
                tn(
                    "“{who}” geçmişinden {n} şarkıyı sildi. Burada da silinsin mi? Geri alınamaz.",
                    e.erase,
                )
            })),
            erase_id: e.erase_id.to_string().into(),
            line: line.as_str().into(),
            warn: self.too_old || s.clock_warning || s.full,
            ghosts_id: s.ghosts_id.to_string().into(),
            brake_id: s.brake_id.to_string().into(),
            undo_id: s.undo_id.to_string().into(),
            ghosts: if s.ghosts > 0 {
                tn(
                    "Telefonda beğenili {n} şarkı bilgisayarda beğenili değil",
                    s.ghosts,
                )
            } else {
                String::new()
            }
            .as_str()
            .into(),
            brake: if s.brake > 0 {
                crate::pages::ui_text(
                    &tn(
                        "“{who}” {n} beğeniyi kaldırdı. Burada da kaldırılsın mı?",
                        s.brake,
                    )
                    .replace("{who}", &who),
                )
            } else {
                SharedString::new()
            },
            ghost_songs: crate::pages::ui_text(&self.ghost_songs.join("\n")),
            ghost_open: open_list == Some(false) && !self.ghost_songs.is_empty(),
            brake_songs: crate::pages::ui_text(&self.brake_songs.join("\n")),
            brake_open: open_list == Some(true) && !self.brake_songs.is_empty(),
            undo: if s.undoable > 0 && s.brake == 0 {
                tn("Son kaldırılan {n} beğeniyi geri al", s.undoable)
            } else {
                String::new()
            }
            .as_str()
            .into(),
        }
    }
}

/// Hesap seçilmiş ama hiç onaylanmamış bilgisayara gönderilmemiş `waiting` değişiklik: başka bir
/// bilgisayar izin verince hesap olabilsin diye kullanıcı açıkça silebilir (hiç taşınmazlar).
fn stranded_text(h: &LanHostRecord, waiting: usize) -> String {
    if waiting == 0 {
        return String::new();
    }
    tn(
        "{n} değişiklik “{host}” için bekliyor; bilgisayar henüz uygulamadı. Başka bir bilgisayardan izin aldıysan önce bunları sil.",
        waiting,
    )
    .replace("{host}", &h.label)
}

// ---- Denetleyici ------------------------------------------------------------------------

impl DevCtl {
    fn ui(&self) -> Option<AppWindow> {
        self.ui.upgrade()
    }

    /// Arayüz süreçteki tek hizmete bağlanır. İlk bağlanan (ya da `shutdown` sonrası ilk
    /// bağlanan) hizmeti ayağa kaldırır; ilk açılış sürerken bağlanan yeni etkinlik açılış
    /// bitene dek meşgul kalır ve bitince gerçek durumu alır; sonrakilerde dinleyici, çalma
    /// geçidi ve canlı döngüler olduğu gibi sürer.
    fn service_attach(&mut self, service: Arc<LanService>) {
        match service.attach_boot() {
            BootAttach::Start(boot_gen) => self.service_ready(service, boot_gen),
            BootAttach::InProgress(boot_gen) => {
                // Eski arayüzün eşleşme paneli gitti: kodu ekranda olmayan pencere hemen kapanır.
                service.cancel_pairing();
                self.attach_while_booting(service, boot_gen);
                self.reload_all();
                Timer::single_shot(STARTUP_REFRESH, || with_ctl(|c| c.refresh_all_hosts()));
            }
            BootAttach::Ready(boot_gen) => {
                // Eski arayüzün eşleşme paneli gitti: kodu ekranda olmayan pencere hemen kapanır.
                service.cancel_pairing();
                self.service = Some(service.clone());
                self.boot_gen = None;
                self.busy = false;
                self.read_share();
                self.publish_accept();
                self.publish_share_state();
                std::thread::spawn(move || {
                    // Geçit açılışta kurulamadıysa yeniden denenir (kuruluysa ya da kapanmışsa dokunmaz).
                    if let Err(e) = service.install_audio_for(boot_gen) {
                        crate::warn(format!("yerel ağ çalma kurulamadı: {e:#}"));
                    }
                    let adapters = private_interfaces();
                    post_ctl(move |c| c.set_adapters(adapters));
                });
                self.reload_all();
                Timer::single_shot(STARTUP_REFRESH, || with_ctl(|c| c.refresh_all_hosts()));
            }
        }
    }

    /// İlk açılış sürerken bağlanan yeni etkinlik: paylaşım kontrolleri açılış bitene dek
    /// meşgul kalır.
    fn attach_while_booting(&mut self, service: Arc<LanService>, boot_gen: u64) {
        self.service = Some(service);
        self.boot_gen = Some(boot_gen);
        self.busy = true;
        self.publish_accept();
        self.publish_share_state();
    }

    /// Veritabanı açılamadı: cihaz paylaşımı bu oturumda yok; nedeni sayfada yazar.
    /// Eski bir etkinlikten geç gelen bildirim ya da süreçte hizmet zaten kuruluysa yok sayılır.
    fn database_missing(&mut self, install_gen: u64) {
        if self.install_gen != install_gen || self.service.is_some() || service().is_some() {
            return;
        }
        self.no_database = true;
        self.notice(t(NO_DATABASE).to_string(), true);
    }

    fn service_ready(&mut self, service: Arc<LanService>, boot_gen: u64) {
        self.service = Some(service.clone());
        self.boot_gen = Some(boot_gen);
        // Startup restore runs in the same "busy" state as a manual start/stop: the switch
        // and the network picker are locked until it reports back.
        self.busy = true;
        self.publish_share_state();
        // Ağ ve dosya işleri arayüz iş parçacığında yapılmaz.
        std::thread::spawn(move || {
            if !service.is_boot_current(boot_gen) {
                post_ctl(move |c| c.boot_aborted(boot_gen));
                return;
            }
            // Kayıtlı rıza arayüze yayımlanmadan önce yüklenir; kullanıcı bu sırada rızayı
            // değiştirdiyse kayıtlı değer onun üstüne yazılmaz.
            load_accept_if_unset(service.store());
            post_ctl(|c| c.publish_accept());
            if let Err(e) = service.install_audio_for(boot_gen) {
                crate::warn(format!("yerel ağ çalma kurulamadı: {e:#}"));
            }
            if !service.is_boot_current(boot_gen) {
                service.finish_boot(boot_gen);
                post_ctl(move |c| c.boot_aborted(boot_gen));
                return;
            }
            let adapters = private_interfaces();
            let outcome = service.restore_on_for(boot_gen, &adapters);
            if !service.finish_boot(boot_gen) {
                post_ctl(move |c| c.boot_aborted(boot_gen));
                return;
            }
            post_ctl(move |c| c.restored(boot_gen, outcome, adapters));
            crate::lan_live::start(service.clone());
            watch_network(service);
        });
        self.reload_all();
        // Bağlı bilgisayarlar açılıştan kısa süre sonra arka planda yenilenir.
        Timer::single_shot(STARTUP_REFRESH, || with_ctl(|c| c.refresh_all_hosts()));
    }

    fn boot_aborted(&mut self, boot_gen: u64) {
        if self.boot_gen != Some(boot_gen) {
            return;
        }
        self.boot_gen = None;
        self.busy = false;
        self.read_share();
        self.publish_share_state();
    }

    /// Rıza anahtarını bellekteki (yüklenmiş) değere eşitler.
    fn publish_accept(&mut self) {
        if let Some(ui) = self.ui() {
            ui.global::<DevicesState>()
                .set_accept_control(crate::lan_live::accepting_control());
        }
    }

    fn restored(&mut self, boot_gen: u64, outcome: Restore, adapters: Vec<LanInterface>) {
        if self.boot_gen != Some(boot_gen) {
            return;
        }
        self.boot_gen = None;
        self.settle();
        self.set_adapters(adapters);
        // Durum hizmetten okundu; sonuç yalnız hâlâ geçerliyse söylenir. Beklemeyi durum
        // satırı söyler; uyarı değildir.
        if let Restore::Moved { from, to } = outcome
            && self.running == Some(to)
        {
            self.notice(
                tf(
                    "Ağ adresi değişti ({from} → {to}); paylaşım yeni adreste sürüyor.",
                    &[("from", &from), ("to", &to.ip())],
                ),
                false,
            );
        }
        self.publish_accept();
    }

    fn detach_ui_inner(&mut self) {
        if let Some(s) = self.service.as_ref() {
            s.cancel_pairing();
        }
        // Önce bekleyen onaylar temizlenir; ardından `close_pairing_ui` zamanlayıcıyı durdurur.
        self.approvals_clear();
        self.close_pairing_ui();
        self.ui = Weak::default();
        self.visible = false;
        self.tick.stop();
        self.notice_timer.stop();
    }

    fn set_visible(&mut self, v: bool) {
        self.visible = v;
        if v {
            self.reload_all();
            self.refresh_adapters();
        }
    }

    fn reload_all(&mut self) {
        self.reload_publish();
        self.reload_devices();
        self.reload_hosts();
    }

    // --- Bu bilgisayarı paylaş ---

    fn notice(&mut self, text: String, error: bool) {
        let Some(ui) = self.ui() else { return };
        let s = ui.global::<DevicesState>();
        s.set_share_notice(crate::pages::ui_text(&text));
        s.set_share_notice_error(error);
        if text.is_empty() || error {
            // Hata/uyarı kullanıcı yeni bir şey yapana kadar kalır.
            return;
        }
        let weak = self.ui.clone();
        self.notice_timer
            .start(TimerMode::SingleShot, Duration::from_secs(8), move || {
                if let Some(ui) = weak.upgrade() {
                    ui.global::<DevicesState>()
                        .set_share_notice(SharedString::new());
                }
            });
    }

    /// Hizmetin o anki gerçek durumu.
    fn read_share(&mut self) {
        let Some(s) = &self.service else { return };
        let (listener, waiting) = s.share_state();
        self.running = match listener {
            Listener::Running(addr) => Some(addr),
            _ => None,
        };
        self.waiting = match listener {
            Listener::Running(_) => None,
            // Ölen dinleyici kapalı değildir: ağ denetimi yeniden başlatana dek beklemedir.
            Listener::Died(SocketAddr::V4(dead)) => waiting.or(Some(ShareWait {
                addr: *dead.ip(),
                bind_failed: true,
            })),
            _ => waiting,
        };
        if let Some(addr) = self.share_address() {
            self.selected = Some(addr);
        }
    }

    /// Paylaşımın dinlediği ya da beklediği ağ adresi.
    fn share_address(&self) -> Option<Ipv4Addr> {
        match self.running {
            Some(SocketAddr::V4(v4)) => Some(*v4.ip()),
            _ => self.waiting.map(|w| w.addr),
        }
    }

    /// Süren işlem bitti: ekran, işlemin eski sonucuna değil hizmetin şimdiki durumuna uyar
    /// (arada ağ denetimi paylaşımı taşımış, bekletmiş ya da kapatmış olabilir).
    fn settle(&mut self) {
        self.busy = false;
        self.pending = None;
        self.read_share();
        self.check_pairing_window();
        if self.running.is_none() {
            self.close_pairing_ui();
            self.approvals_clear();
        }
        if self.share_address().is_none() {
            self.fit_selected();
        }
        self.publish_adapters();
        self.publish_share_state();
    }

    /// Ekrandaki kodun penceresi artık yoksa panel kapanır (dinleyici yeniden kuruldu, kod
    /// kullanıldı ya da beş yanlış kod girildi; sonuncusunun nedeni söylenir). Süresi dolan
    /// pencereyi [`DevCtl::on_tick`] yazar.
    fn check_pairing_window(&mut self) {
        let (Some(p), Some(s)) = (&self.pairing, &self.service) else {
            return;
        };
        if s.host().pairing_current(&p.code) {
            return;
        }
        let locked = s.host().pairing_locked_out(&p.code);
        if !locked && Instant::now() >= p.deadline {
            return;
        }
        self.close_pairing_ui();
        if locked {
            self.notice(
                t("Eşleşme kodu kapatıldı: 5 kez yanlış kod girildi. Yeniden denemek için yeni bir kod oluştur.")
                    .to_string(),
                true,
            );
        }
    }

    /// Aç isteğinin sonucu. Bayat sonuç yazılmaz ama ekran yine hizmetten okunur.
    fn share_enabled(&mut self, ticket: u64, res: Result<SocketAddr, String>) {
        if self.service.as_ref().is_some_and(|s| s.is_current(ticket)) {
            self.share_started(res);
            if let Some(ui) = self.ui() {
                let setup = ui.global::<crate::SetupState>();
                if setup.get_pairing() {
                    setup.set_pairing(false);
                    if setup.get_active() && setup.get_step() == 5 && self.running.is_some() {
                        self.open_pairing();
                    }
                }
            }
        } else {
            self.reconcile(ticket);
        }
    }

    /// Kapat isteğinin sonucu; `res` hatası: seçim kaydedilemedi.
    fn share_disabled(&mut self, ticket: u64, res: Result<(), String>) {
        if !self.service.as_ref().is_some_and(|s| s.is_current(ticket)) {
            self.reconcile(ticket);
            return;
        }
        self.share_stopped();
        if let Err(e) = res {
            crate::warn(format!("paylaşımın kapatılması kaydedilemedi: {e}"));
            self.notice(
                t("Paylaşım kapatıldı ama bu seçim kaydedilemedi: Flowy yeniden açılınca paylaşım tekrar başlayabilir. Anahtarı bir kez daha açıp kapatmayı dene.")
                    .to_string(),
                true,
            );
        }
    }

    /// Yok sayılan bir sonuçtan sonra ekran hizmetin durumuna uyar. Bekleyen kendi işlemimiz
    /// buysa meşgul de biter; başka bir işlem sürüyorsa o bitince okur.
    fn reconcile(&mut self, ticket: u64) {
        if self.pending == Some(ticket) {
            self.busy = false;
        }
        self.share_moved();
    }

    /// Ağ denetimi paylaşımı başlattı, taşıdı ya da beklemeye aldı. Durum hizmetten okunur: arada
    /// kullanıcının kapatması araya girdiyse eski sonuç ekrana yazılmaz.
    fn share_moved(&mut self) {
        if self.busy {
            // Süren açma/kapama bitince durumu kendisi okur (`settle`).
            return;
        }
        self.settle();
        self.refresh_adapters();
    }

    fn publish_share_state(&mut self) {
        let Some(ui) = self.ui() else { return };
        let s = ui.global::<DevicesState>();
        s.set_share_on(self.running.is_some());
        s.set_share_waiting(self.waiting.is_some());
        s.set_share_busy(self.busy);
        match self.running {
            Some(addr) => {
                s.set_share_status(
                    tf("Paylaşılıyor: {addr}", &[("addr", &addr)])
                        .as_str()
                        .into(),
                );
                s.set_share_level(2);
            }
            None => {
                let text = self.waiting.map(waiting_text).unwrap_or_default();
                s.set_share_status(text.as_str().into());
                s.set_share_level(0);
            }
        }
        self.sync_ticker();
    }

    fn set_adapters(&mut self, adapters: Vec<LanInterface>) {
        if let Some(addr) = self.share_address().filter(|_| !self.busy) {
            // Beklenen ağ listede yoksa hiçbiri seçili görünmez: başkasında başlamayacak.
            self.selected = Some(addr);
            self.adapters = adapters;
        } else {
            self.adapters = adapters;
            self.fit_selected();
        }
        self.publish_adapters();
    }

    /// Seçili adres bu bilgisayarda yoksa ilk uygun adres önerilir (yalnız seçili görünür,
    /// paylaşım başlamaz).
    fn fit_selected(&mut self) {
        if self
            .selected
            .is_none_or(|a| !self.adapters.iter().any(|x| x.address == a))
        {
            self.selected = self.adapters.first().map(|a| a.address);
        }
    }

    fn publish_adapters(&self) {
        let Some(ui) = self.ui() else { return };
        let rows: Vec<AdapterRow> = self
            .adapters
            .iter()
            .map(|a| AdapterRow {
                name: crate::pages::ui_text(&a.name),
                address: a.address.to_string().as_str().into(),
                selected: Some(a.address) == self.selected,
            })
            .collect();
        ui.global::<DevicesState>().set_adapters(model(rows));
    }

    fn refresh_adapters(&self) {
        std::thread::spawn(|| {
            let adapters = private_interfaces();
            post_ctl(move |c| c.set_adapters(adapters));
        });
    }

    fn set_share(&mut self, on: bool) {
        let Some(service) = self.service.clone() else {
            // Anahtar yerine döner; veritabanı yoksa nedeni zaten yazılı.
            self.publish_share_state();
            return;
        };
        if self.busy {
            return;
        }
        self.notice(String::new(), false);
        if on {
            let Some(addr) = self.selected else {
                self.notice(t("Önce paylaşım için bir ağ seç.").to_string(), true);
                self.publish_share_state();
                return;
            };
            self.busy = true;
            self.publish_share_state();
            self.pending = Some(spawn_enable(service, addr));
        } else {
            self.busy = true;
            self.close_pairing_ui();
            self.publish_share_state();
            // Niyet numarası iş parçacığından önce alınır: bekleyen açma artık geçmez.
            let ticket = service.claim_off();
            self.pending = Some(ticket);
            std::thread::spawn(move || {
                let res = service.disable_at(ticket).map_err(|e| format!("{e:#}"));
                post_ctl(move |c| c.share_disabled(ticket, res));
            });
        }
    }

    fn share_started(&mut self, res: Result<SocketAddr, String>) {
        // Ağ beklenirken başka bir ağ denenip açılamadıysa kayıtlı ağ beklenmeye devam eder ve
        // yine o seçili görünür; denenen ağa yeniden basılabilir.
        self.settle();
        match res {
            Ok(_) => self.notice(String::new(), false),
            Err(e) => {
                crate::warn(format!("paylaşım başlatılamadı: {e}"));
                self.notice(
                    t("Paylaşım başlatılamadı. Seçili ağ adresi kullanılamıyor olabilir; başka bir ağ seçip yeniden dene.")
                        .to_string(),
                    true,
                );
            }
        }
    }

    fn share_stopped(&mut self) {
        self.settle();
        self.reload_devices();
    }

    fn select_adapter(&mut self, i: i32) {
        // Başlatma/durdurma sürerken ağ değiştirilemez (sıra bozulmasın).
        if self.busy {
            return;
        }
        let Some(a) = usize::try_from(i).ok().and_then(|i| self.adapters.get(i)) else {
            return;
        };
        let addr = a.address;
        if self.selected == Some(addr) {
            return;
        }
        self.selected = Some(addr);
        self.publish_adapters();
        if let Some(service) = self.service.clone() {
            if self.running.is_some() || self.waiting.is_some() {
                // Açıkken (ya da ağ beklerken) kullanıcı başka ağ seçerse orada başlar.
                self.busy = true;
                self.close_pairing_ui();
                self.publish_share_state();
                self.pending = Some(spawn_enable(service, addr));
            } else {
                std::thread::spawn(move || {
                    let _ = service.remember_address(addr);
                });
            }
        }
    }

    // --- Neler paylaşılsın ---

    fn reload_publish(&mut self) {
        let Some(service) = self.service.clone() else {
            return;
        };
        std::thread::spawn(move || {
            let st = service.store().clone();
            let published: HashSet<String> = st
                .lan_published_roots()
                .unwrap_or_default()
                .into_iter()
                .collect();
            let roots: Vec<(String, String, String, bool)> = st
                .local_roots()
                .unwrap_or_default()
                .into_iter()
                .map(|r| {
                    let (avail, _) = st.local_root_counts(&r.id).unwrap_or((0, 0));
                    let on = published.contains(&r.id);
                    (r.id, r.display_name, tn("{n} şarkı", avail as usize), on)
                })
                .collect();
            let pub_lists: HashSet<i64> = st
                .lan_published_playlists()
                .unwrap_or_default()
                .into_iter()
                .map(|p| p.playlist_id)
                .collect();
            let lists: Vec<(i64, String, String, bool)> = st
                .playlists()
                .unwrap_or_default()
                .into_iter()
                .map(|p| {
                    (
                        p.id,
                        p.name,
                        tn("{n} şarkı", p.track_count as usize),
                        pub_lists.contains(&p.id),
                    )
                })
                .collect();
            let likes = st
                .lan_host_state(service.host().host_id())
                .map(|s| s.publish_likes)
                .unwrap_or(false);
            let count = st
                .lan_published_song_count()
                .ok()
                .map(|n| tn("{n} şarkı", n as usize));
            post_ctl(move |c| c.publish_loaded(roots, lists, likes, count));
        });
    }

    fn publish_loaded(
        &mut self,
        roots: Vec<(String, String, String, bool)>,
        lists: Vec<(i64, String, String, bool)>,
        likes: bool,
        count: Option<String>,
    ) {
        self.root_ids = roots.iter().map(|r| r.0.clone()).collect();
        self.playlist_ids = lists.iter().map(|r| r.0).collect();
        let Some(ui) = self.ui() else { return };
        let s = ui.global::<DevicesState>();
        s.set_roots(model(
            roots
                .into_iter()
                .map(|(id, name, detail, on)| PublishRow {
                    id: id.as_str().into(),
                    name: crate::pages::ui_text(&name),
                    detail: detail.as_str().into(),
                    on,
                })
                .collect(),
        ));
        s.set_playlists(model(
            lists
                .into_iter()
                .map(|(id, name, detail, on)| PublishRow {
                    id: id.to_string().as_str().into(),
                    name: crate::pages::ui_text(&name),
                    detail: detail.as_str().into(),
                    on,
                })
                .collect(),
        ));
        s.set_publish_likes(likes);
        s.set_publish_count(count.unwrap_or_default().into());
    }

    fn set_root(&mut self, i: i32, on: bool) {
        let (Some(service), Some(id)) = (
            self.service.clone(),
            usize::try_from(i)
                .ok()
                .and_then(|i| self.root_ids.get(i))
                .cloned(),
        ) else {
            return;
        };
        std::thread::spawn(move || {
            if let Err(e) = service.host().set_root_published(&id, on) {
                crate::warn(format!("klasör yayını değiştirilemedi: {e:#}"));
            }
            post_ctl(|c| c.reload_publish());
        });
    }

    fn set_playlist(&mut self, i: i32, on: bool) {
        let (Some(service), Some(id)) = (
            self.service.clone(),
            usize::try_from(i)
                .ok()
                .and_then(|i| self.playlist_ids.get(i))
                .copied(),
        ) else {
            return;
        };
        std::thread::spawn(move || {
            if let Err(e) = service.host().set_playlist_published(id, on) {
                crate::warn(format!("liste yayını değiştirilemedi: {e:#}"));
            }
            post_ctl(|c| c.reload_publish());
        });
    }

    fn set_likes(&mut self, on: bool) {
        let Some(service) = self.service.clone() else {
            return;
        };
        std::thread::spawn(move || {
            if let Err(e) = service.host().set_publish_likes(on) {
                crate::warn(format!("beğeni yayını değiştirilemedi: {e:#}"));
            }
            post_ctl(|c| c.reload_publish());
        });
    }

    // --- Eşleşme ---

    fn open_pairing(&mut self) {
        let Some(service) = self.service.clone() else {
            return;
        };
        if self.busy || self.running.is_none() {
            return;
        }
        let ticket = service.claim_pairing();
        std::thread::spawn(move || {
            let res = service
                .open_pairing_at(ticket)
                .map_err(|e| format!("{e:#}"))
                .map(|view| Offer {
                    qr: qr_image(&view.text),
                    service: service.clone(),
                    view,
                    shown: false,
                });
            // Kapanmış olay döngüsü işi düşürür: `Offer` penceresini kapatır.
            post_ctl(move |c| c.pairing_opened(ticket, res));
        });
    }

    /// Geç gelen sonuç (arayüz yok, istek bayat, paylaşım değişiyor ya da kapalı) gösterilmez;
    /// penceresi [`Offer`] ile kapanır ve ekran hizmetten okunur.
    fn pairing_opened(&mut self, ticket: u64, res: Result<Offer, String>) {
        let Some(ui) = self.ui() else { return };
        let stale = self.busy
            || self.running.is_none()
            || !self.service.as_ref().is_some_and(|s| {
                s.pairing_is_current(ticket)
                    && s.running_addr().is_some()
                    && res
                        .as_ref()
                        .map_or(true, |o| s.host().pairing_current(&o.view.code))
            });
        if stale {
            self.share_moved();
            return;
        }
        match res {
            Ok(mut offer) => {
                offer.shown = true;
                self.notice(String::new(), false);
                let s = ui.global::<DevicesState>();
                s.set_pair_qr(offer.qr.take().map(Image::from_rgba8).unwrap_or_default());
                s.set_pair_text(offer.view.text.as_str().into());
                s.set_pair_expired(false);
                s.set_pair_copied(false);
                s.set_pair_left(
                    countdown_text(offer.view.valid_for.as_secs())
                        .as_str()
                        .into(),
                );
                s.set_pairing_open(true);
                self.pairing = Some(Pairing {
                    deadline: offer.view.expires,
                    code: offer.view.code.clone(),
                });
                self.sync_ticker();
            }
            Err(e) => {
                crate::warn(format!("eşleşme penceresi açılamadı: {e}"));
                self.notice(t("Eşleşme penceresi açılamadı.").to_string(), true);
            }
        }
    }

    fn close_pairing(&mut self) {
        if let Some(s) = self.service.clone() {
            s.cancel_pairing();
        }
        self.close_pairing_ui();
    }

    /// Paneli kapatır ve gizli metni ekrandan siler.
    fn close_pairing_ui(&mut self) {
        self.pairing = None;
        self.copied_until = None;
        if let Some(ui) = self.ui() {
            let s = ui.global::<DevicesState>();
            s.set_pairing_open(false);
            s.set_pair_text(SharedString::new());
            s.set_pair_qr(Image::default());
            s.set_pair_expired(false);
        }
        self.sync_ticker();
    }

    fn copy_pairing(&mut self) {
        let Some(ui) = self.ui() else { return };
        let s = ui.global::<DevicesState>();
        if s.get_pair_expired() {
            return;
        }
        let text = s.get_pair_text().to_string();
        if text.is_empty() {
            return;
        }
        if crate::pages::share::copy_text_sensitive(&text) {
            s.set_pair_copied(true);
            self.copied_until = Some(Instant::now() + COPIED_FOR);
            self.sync_ticker();
        } else {
            self.notice(t("Metin panoya kopyalanamadı.").to_string(), true);
        }
    }

    // --- Onay isteği ---

    fn approval_in(&mut self, req: ApprovalRequest) {
        let Some(ui) = self.ui() else {
            req.respond(false);
            return;
        };
        let first = self.approvals.is_empty();
        self.approvals.push_back((req, Instant::now()));
        if first {
            // Her yeni soru varsayılanla (kumanda açık) başlar.
            ui.global::<DevicesState>().set_approval_allow_control(true);
            ui.global::<DevicesState>().set_approval_allow_edit(false);
        }
        self.show_approval();
        self.sync_ticker();
    }

    fn show_approval(&mut self) {
        let Some(ui) = self.ui() else { return };
        let s = ui.global::<DevicesState>();
        match self.approvals.front() {
            Some((req, _)) => {
                s.set_approval_label(crate::pages::ui_text(&req.info.label));
                s.set_approval_peer(req.info.peer.to_string().as_str().into());
                s.set_approval_replaces(
                    req.info
                        .replaces
                        .as_deref()
                        .map(crate::pages::ui_text)
                        .unwrap_or_default(),
                );
                s.set_approval_open(true);
            }
            None => {
                s.set_approval_open(false);
                s.set_approval_label(SharedString::new());
                s.set_approval_peer(SharedString::new());
                s.set_approval_replaces(SharedString::new());
            }
        }
    }

    // ---- Yerel kitaplığı ortak hesaba taşıma sihirbazı ----

    fn mig_store(&self) -> Option<flowy_store::Store> {
        self.service.as_ref().map(|s| s.receiver().store().clone())
    }

    /// Taşıma düğmesi: ortak hesap var, bilgisayar beğeni içe aktarmayı ve liste işlemlerini
    /// destekliyor ve taşınacak (ya da süren) bir şey var.
    fn mig_refresh_available(&mut self) {
        let Some(store) = self.mig_store() else {
            return;
        };
        let ready = crate::account_edit::home_host(&store).is_some_and(|h| {
            crate::account_edit::likes_import_supported(&store, &h)
                && crate::account_edit::playlists_supported(&store, &h)
        });
        let hidden = i32::try_from(store.lan_migration_hidden_count()).unwrap_or(0);
        let ui = self.ui.clone();
        if let Some(ui) = ui.upgrade() {
            let s = ui.global::<DevicesState>();
            s.set_mig_available(ready || hidden > 0);
            s.set_mig_ready(ready);
            s.set_mig_hidden(hidden);
        }
    }

    /// `auto`: bilgisayara ilk bağlanışta kendiliğinden açılış (yalnız bir kez ve hiç sorulmadıysa).
    /// Önizleme bütün beğenileri ve listeleri okur: arayüz iş parçacığında yapılmaz.
    fn mig_show(&mut self, auto: bool) {
        let Some(store) = self.mig_store() else {
            return;
        };
        std::thread::spawn(move || {
            let Some(found) = mig_look(&store) else {
                return;
            };
            post_ctl(move |c| c.mig_found(found, auto));
        });
    }

    fn mig_found(&mut self, found: MigLook, auto: bool) {
        let (host_id, preview) = match found {
            MigLook::TooOld if auto => return,
            MigLook::TooOld => {
                return crate::bridge::post(|sh| {
                    sh.show_toast(t(
                        "Bilgisayardaki Flowy bu işlemi henüz desteklemiyor; bilgisayarı güncelle",
                    ));
                });
            }
            MigLook::Running => {
                self.mig_progress();
                if let Some(ui) = self.ui.upgrade() {
                    ui.global::<DevicesState>().set_mig_open(true);
                }
                return;
            }
            MigLook::Ready(_, preview) if preview.transfer_total() == 0 => {
                if !auto {
                    crate::bridge::post(|sh| {
                        sh.show_toast(t("Bu telefonda hesaba taşınabilecek bir şey yok"));
                    });
                }
                return;
            }
            MigLook::Ready(host_id, preview) => (host_id, *preview),
        };
        self.mig = Some(MigUi {
            host_id,
            likes: preview.likes_transferable > 0,
            picks: vec![true; preview.playlists.len()],
            merges: vec![false; preview.playlists.len()],
            preview,
        });
        self.mig_render();
        if let Some(ui) = self.ui.upgrade() {
            let s = ui.global::<DevicesState>();
            s.set_mig_stage(0);
            s.set_mig_open(true);
        }
    }

    fn mig_selection(&self) -> Option<flowy_store::MigSelection> {
        let m = self.mig.as_ref()?;
        Some(flowy_store::MigSelection {
            include_likes: m.likes && m.preview.likes_transferable > 0,
            playlists: m
                .preview
                .playlists
                .iter()
                .zip(m.picks.iter().zip(&m.merges))
                .filter(|(_, (on, _))| **on)
                .map(|(p, (_, merge))| (p.local_id, *merge))
                .collect(),
        })
    }

    fn mig_render(&mut self) {
        let Some(m) = self.mig.as_ref() else {
            return;
        };
        let Some(ui) = self.ui.upgrade() else {
            return;
        };
        let s = ui.global::<DevicesState>();
        let p = &m.preview;
        s.set_mig_intro(
            t("Seçtiklerin bilgisayardaki ortak hesaba kopyalanır; telefondaki kopyalar silinmez. Aynı adlı liste bilgisayarda varsa yalnız eksik şarkılar eklenir. Telefonun kendi ses dosyaları hesaba yazılamaz, telefonda kalır.")
                .into(),
        );
        s.set_mig_has_likes(p.likes_transferable > 0);
        s.set_mig_likes_on(m.likes);
        s.set_mig_likes_label(tn("Beğenilerim ({n} şarkı)", p.likes_transferable).into());
        let rows: Vec<crate::MigRow> = p
            .playlists
            .iter()
            .zip(m.picks.iter().zip(&m.merges))
            .map(|(pl, (on, merge))| {
                let mut detail = tn("{n} şarkı taşınır", pl.transferable);
                if pl.total > pl.transferable {
                    detail.push_str(" · ");
                    detail.push_str(&tn("{n} şarkı telefonda kalır", pl.total - pl.transferable));
                }
                if pl.existing.is_some() && *merge {
                    detail.push_str(" · ");
                    detail.push_str(t("bilgisayardaki aynı adlı listeye eklenir"));
                } else if pl.target_name != pl.name {
                    detail.push_str(" · ");
                    detail.push_str(&tf(
                        "bilgisayarda “{name}” adıyla",
                        &[("name", &crate::pages::ui_text(&pl.target_name))],
                    ));
                }
                crate::MigRow {
                    name: crate::pages::ui_text(&pl.name),
                    detail: detail.into(),
                    checked: *on,
                    can_merge: pl.existing.is_some(),
                    merge: *merge,
                }
            })
            .collect();
        s.set_mig_lists(model(rows));
        let chosen = self.mig_selection();
        let n = chosen.as_ref().map_or(0, |c| {
            let likes = if c.include_likes {
                p.likes_transferable
            } else {
                0
            };
            likes
                + p.playlists
                    .iter()
                    .filter(|pl| c.playlists.iter().any(|(id, _)| *id == pl.local_id))
                    .map(|pl| pl.transferable)
                    .sum::<usize>()
        });
        let mut summary = tn("{n} şarkı taşınacak", n);
        if p.stays_on_phone() > 0 {
            summary.push_str(" · ");
            summary.push_str(&tn("{n} şarkı telefonda kalır", p.stays_on_phone()));
        }
        s.set_mig_summary(summary.into());
        s.set_mig_percent(if n == 0 { -1 } else { 0 });
    }

    fn mig_toggle_likes(&mut self, on: bool) {
        if let Some(m) = self.mig.as_mut() {
            m.likes = on;
        }
        self.mig_render();
    }

    fn mig_toggle_list(&mut self, i: i32, on: bool) {
        if let Some(m) = self.mig.as_mut()
            && let Some(slot) = usize::try_from(i).ok().and_then(|i| m.picks.get_mut(i))
        {
            *slot = on;
        }
        self.mig_render();
    }

    fn mig_toggle_merge(&mut self, i: i32, on: bool) {
        if let Some(m) = self.mig.as_mut()
            && let Some(slot) = usize::try_from(i).ok().and_then(|i| m.merges.get_mut(i))
        {
            *slot = on;
        }
        self.mig_render();
    }

    fn mig_unhide(&mut self) {
        let Some(store) = self.mig_store() else {
            return;
        };
        std::thread::spawn(move || {
            if let Err(e) = store.lan_migration_unhide() {
                crate::warn(format!("taşınan listeler gösterilemedi: {e:#}"));
            }
            post_ctl(|c| c.mig_refresh_available());
            crate::pages::controller::post_pages(|p| p.lan_changed());
        });
    }

    fn mig_start(&mut self) {
        let (Some(store), Some(choice)) = (self.mig_store(), self.mig_selection()) else {
            return;
        };
        // Seçim iş bitene kadar alınır: ikinci dokunuş ikinci bir iş başlatmaz.
        let Some(m) = self.mig.take() else {
            return;
        };
        std::thread::spawn(move || {
            let started = store.lan_migration_start(&m.host_id, &choice, &mig_env());
            post_ctl(move |c| match started {
                Ok(_) => {
                    // The "migrated" flag is written when the job finishes (atomically), not now.
                    crate::lan_live::kick();
                    c.mig_progress();
                    if let Some(ui) = c.ui.upgrade() {
                        let s = ui.global::<DevicesState>();
                        s.set_mig_stage(1);
                        s.set_mig_open(true);
                    }
                }
                Err(e) => {
                    crate::warn(format!("taşıma başlatılamadı: {e}"));
                    c.mig = Some(m);
                    crate::bridge::post(|sh| sh.show_toast(t("Taşıma başlatılamadı")));
                }
            });
        });
    }

    fn mig_cancel(&mut self) {
        let Some(store) = self.mig_store() else {
            return;
        };
        std::thread::spawn(move || {
            let _ = store.lan_migration_cancel();
            post_ctl(|c| c.mig_progress());
        });
    }

    /// `never`: bir daha sorma (taşıma işareti konur); aksi halde yalnız kapanır.
    fn mig_close(&mut self, never: bool) {
        if let (Some(store), Some(m)) = (self.mig_store(), self.mig.as_ref()) {
            // "Bir daha sorma": işaret konur. "Şimdi değil": bu bilgisayar için hatırlanır,
            // uygulama yeniden açılınca sihirbaz kendiliğinden gelmez (ayarlardan açılır).
            let host = m.host_id.clone();
            std::thread::spawn(move || {
                let _ = if never {
                    store.lan_migration_mark(&host)
                } else {
                    store.lan_migration_dismiss(&host)
                };
            });
        }
        self.mig = None;
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<DevicesState>().set_mig_open(false);
        }
    }

    /// Süren / biten taşımanın durumunu sihirbaza yazar (sihirbaz açıksa ya da iş sürüyorsa).
    /// Depo arayüz iş parçacığında beklenmez: taşımanın kendisi o sırada yazıyor olabilir.
    fn mig_progress(&mut self) {
        let Some(store) = self.mig_store() else {
            return;
        };
        std::thread::spawn(move || {
            if let (nth, Ok(Some(job))) = MIG_READ.read(|| store.lan_migration_state()) {
                post_ctl(move |c| {
                    // Daha önce okunmuş bir durum sonrakinin üstüne yazılmaz.
                    if nth > c.mig_shown {
                        c.mig_shown = nth;
                        c.mig_show_progress(job);
                    }
                });
            }
        });
    }

    fn mig_show_progress(&mut self, job: flowy_store::MigrationState) {
        let Some(ui) = self.ui.upgrade() else {
            return;
        };
        let s = ui.global::<DevicesState>();
        if self.mig.is_some() {
            return; // seçim ekranı açık
        }
        let percent = if job.total_items > 0 {
            i32::try_from(job.enqueued_items.saturating_mul(100) / job.total_items).unwrap_or(0)
        } else {
            0
        };
        s.set_mig_percent(percent);
        match job.state.as_str() {
            "running" => {
                s.set_mig_stage(1);
                s.set_mig_progress(
                    tf(
                        "{done} / {total} şarkı bilgisayara gönderilmek üzere sıraya alındı. Uygulamayı kapatsan da kaldığı yerden sürer.",
                        &[("done", &job.enqueued_items), ("total", &job.total_items)],
                    )
                    .into(),
                );
            }
            "done" => {
                if !s.get_mig_open() && s.get_mig_stage() == 1 {
                    s.set_mig_stage(2);
                    crate::bridge::post(|sh| sh.show_toast(t("Kitaplık taşıması bitti")));
                } else if s.get_mig_stage() == 1 {
                    s.set_mig_stage(2);
                    s.set_mig_progress(
                        tn(
                            "Taşıma bitti: {n} şarkı bilgisayardaki hesaba gönderildi.",
                            usize::try_from(job.total_items).unwrap_or(0),
                        )
                        .into(),
                    );
                }
            }
            "cancelled" if s.get_mig_stage() == 1 => {
                s.set_mig_stage(2);
                s.set_mig_progress(
                    t("Taşıma durduruldu. Sıraya alınanlar gönderilir, kalanlar telefonda duruyor.")
                        .into(),
                );
            }
            _ => {}
        }
    }

    fn answer_approval(&mut self, allow: bool) {
        let Some((req, _)) = self.approvals.pop_front() else {
            return;
        };
        let label = req.info.label.clone();
        let control = self
            .ui()
            .is_none_or(|ui| ui.global::<DevicesState>().get_approval_allow_control());
        // Kutudaki "İzin ver" / "Reddet" ile aynı çağrı; anahtarın değeri cihazın kumanda iznidir.
        // Kitaplık düzenleme izni varsayılan KAPALI; yalnız sahibi açarsa verilir.
        let edit = self
            .ui()
            .is_some_and(|ui| ui.global::<DevicesState>().get_approval_allow_edit());
        req.respond_with_edit(allow, control, edit);
        if let Some(ui) = self.ui() {
            ui.global::<DevicesState>().set_approval_allow_control(true);
            ui.global::<DevicesState>().set_approval_allow_edit(false);
        }
        self.show_approval();
        if allow {
            self.close_pairing_ui();
            self.notice(
                tf(
                    "“{name}” eşleşti.",
                    &[("name", &crate::pages::safe_text(&label, 60))],
                ),
                false,
            );
            // Cihaz kaydı birkaç yüz ms içinde yazılır.
            Timer::single_shot(Duration::from_millis(900), || {
                with_ctl(|c| c.reload_devices())
            });
        }
        self.sync_ticker();
    }

    fn approvals_clear(&mut self) {
        while let Some((req, _)) = self.approvals.pop_front() {
            req.respond(false);
        }
        self.show_approval();
    }

    // --- Eşleşmiş cihazlar ---

    fn reload_devices(&mut self) {
        let Some(service) = self.service.clone() else {
            return;
        };
        let no = read_no();
        std::thread::spawn(move || {
            let devices = service.host().devices().unwrap_or_default();
            let store = service.receiver().store().clone();
            let audit = store.lan_audit_recent(12).unwrap_or_default();
            let backups = store.lan_deleted_backups().unwrap_or_default();
            let sync = devices
                .iter()
                .filter(|d| d.state == "active")
                .map(|d| {
                    let history = Some((d.allow_sync, d.sync_asked));
                    let facts = SyncFacts::read(&store, &d.device_id, false, history);
                    (d.device_id.clone(), facts)
                })
                .collect();
            post_ctl(move |c| {
                if !newer(&mut c.devices_shown, no) {
                    return;
                }
                c.device_sync = sync;
                c.history_loaded(&audit, &backups);
                c.devices_loaded(devices)
            });
        });
    }

    /// Telefonların son düzenlemeleri; silinen listelerin yedeği duruyorsa "Geri al" ile.
    fn history_loaded(
        &self,
        audit: &[flowy_store::AuditEntry],
        backups: &[flowy_store::DeletedBackup],
    ) {
        let Some(ui) = self.ui() else { return };
        let mut rows: Vec<EditHistoryRow> = backups
            .iter()
            .map(|b| EditHistoryRow {
                id: i32::try_from(b.id).unwrap_or(0),
                text: crate::pages::ui_text(&crate::i18n::tf(
                    "“{who}” “{name}” listesini sildi — {n} şarkı, yedek 14 gün saklanır",
                    &[
                        ("who", &flowy_store::safe_text(&b.device_label, 40)),
                        ("name", &flowy_store::safe_text(&b.name, 60)),
                        ("n", &b.track_count),
                    ],
                ))
                .as_str()
                .into(),
                restorable: true,
            })
            .collect();
        rows.extend(audit.iter().map(|a| EditHistoryRow {
            id: 0,
            text: crate::pages::ui_text(&audit_line(a)).as_str().into(),
            restorable: false,
        }));
        ui.global::<DevicesState>().set_edit_history(model(rows));
    }

    fn restore_backup(&mut self, id: i64) {
        let Some(service) = self.service.clone() else {
            return;
        };
        std::thread::spawn(move || {
            let store = service.receiver().store().clone();
            if let Err(e) = store.lan_restore_deleted_playlist(id) {
                crate::warn(format!("silinen liste geri alınamadı: {e:#}"));
            }
            if let Some(h) = crate::lan_live::controller_handle() {
                h.send(flowy_core::AppCommand::LocalPlaylistChanged);
            }
            post_ctl(|c| c.reload_devices());
        });
    }

    /// Asks before the backups are deleted for good: the text says how many lists go.
    fn ask_clear_backups(&mut self) {
        let Some(service) = self.service.clone() else {
            return;
        };
        std::thread::spawn(move || {
            let ids: Vec<i64> = service
                .receiver()
                .store()
                .lan_deleted_backups()
                .map_or_else(|_| Vec::new(), |b| b.iter().map(|x| x.id).collect());
            let n = ids.len();
            post_ctl(move |c| {
                c.clear_ids = ids;
                if let Some(ui) = c.ui() {
                    let text = if n == 0 {
                        t("Silinecek liste yedeği yok").to_string()
                    } else {
                        tn(
                            "{n} silinmiş listenin yedeği kalıcı olarak silinecek; bu listeler artık geri getirilemez",
                            n,
                        )
                    };
                    ui.global::<DevicesState>()
                        .set_clear_confirm_text(text.as_str().into());
                }
            });
        });
    }

    fn clear_backups(&mut self) {
        let Some(service) = self.service.clone() else {
            return;
        };
        if let Some(ui) = self.ui() {
            ui.global::<DevicesState>()
                .set_clear_confirm_text(SharedString::new());
        }
        // Only the backups the question named go; one made meanwhile stays.
        let ids = std::mem::take(&mut self.clear_ids);
        std::thread::spawn(move || {
            for id in ids {
                let _ = service
                    .receiver()
                    .store()
                    .lan_discard_deleted_backups(Some(id));
            }
            post_ctl(|c| c.reload_devices());
        });
    }

    fn devices_loaded(&mut self, devices: Vec<flowy_store::LanDevice>) {
        let active: Vec<_> = devices
            .into_iter()
            .filter(|d| d.state == "active" && d.revoked_at.is_none())
            .collect();
        self.device_ids = active.iter().map(|d| d.device_id.clone()).collect();
        if self
            .revoke_confirm
            .as_ref()
            .is_some_and(|id| !self.device_ids.contains(id))
        {
            self.revoke_confirm = None;
        }
        self.publish_devices(&active);
    }

    fn publish_devices(&self, devices: &[flowy_store::LanDevice]) {
        let Some(ui) = self.ui() else { return };
        let rows: Vec<DeviceRow> = devices
            .iter()
            .map(|d| {
                let live = self.service.as_ref().and_then(|s| {
                    let p = s.host().device_presence(&d.device_id)?;
                    Some((p, s.host().device_online(&d.device_id)))
                });
                let (now, playing, can_send) = match &live {
                    Some((p, online)) => {
                        let (line, playing) = now_line(&d.label, &p.report, p.age);
                        (
                            line,
                            playing,
                            *online && d.allow_control && !p.report.private,
                        )
                    }
                    None => (String::new(), false, false),
                };
                DeviceRow {
                    id: d.device_id.as_str().into(),
                    label: crate::pages::ui_text(&d.label),
                    seen: seen_text(d.last_seen_at).as_str().into(),
                    confirm: self.revoke_confirm.as_deref() == Some(d.device_id.as_str()),
                    allow_control: d.allow_control,
                    allow_edit: d.allow_edit,
                    sync: self
                        .device_sync
                        .get(&d.device_id)
                        .unwrap_or(&SyncFacts::default())
                        .row(&d.device_id, &d.label, self.sync_open.as_ref()),
                    now: crate::pages::ui_text(&now),
                    playing,
                    can_send: can_send && !now.is_empty(),
                }
            })
            .collect();
        ui.global::<DevicesState>().set_devices(model(rows));
    }

    fn ask_revoke(&mut self, i: i32) {
        self.revoke_confirm = usize::try_from(i)
            .ok()
            .and_then(|i| self.device_ids.get(i))
            .cloned();
        self.reload_devices();
    }

    fn cancel_revoke(&mut self) {
        self.revoke_confirm = None;
        self.reload_devices();
    }

    fn confirm_revoke(&mut self, i: i32) {
        let (Some(service), Some(id)) = (
            self.service.clone(),
            usize::try_from(i)
                .ok()
                .and_then(|i| self.device_ids.get(i))
                .cloned(),
        ) else {
            return;
        };
        self.revoke_confirm = None;
        std::thread::spawn(move || {
            // Ağ beklenirken son cihaz da kaldırıldıysa beklenecek kimse kalmaz.
            let res = service.revoke_device(&id).map_err(|e| format!("{e:#}"));
            let off = service.is_off();
            post_ctl(move |c| c.device_revoked(res.map(drop), off));
        });
    }

    /// Yazılamayan iptal "kaldırıldı" demez: cihazın belirteci hâlâ geçer ve listede kalır.
    fn device_revoked(&mut self, res: Result<(), String>, off: bool) {
        self.share_ended_by_revoke(off);
        self.reload_devices();
        match res {
            Ok(()) => self.notice(t("Cihazın erişimi kaldırıldı.").to_string(), false),
            Err(e) => {
                crate::warn(format!("erişim kaldırılamadı: {e}"));
                self.notice(
                    t("Cihazın erişimi kaldırılamadı. Yeniden dene.").to_string(),
                    true,
                );
            }
        }
    }

    /// Son cihazın kaldırılması beklemeyi ya da ölmüş dinleyiciyi kapattıysa ekran da kapanır.
    fn share_ended_by_revoke(&mut self, off: bool) {
        if self.waiting.is_some() || (self.running.is_some() && off) {
            self.share_moved();
        }
    }

    // --- Başka bir bilgisayara bağlan ---

    fn set_connect(&self, state: i32, message: &str) {
        let Some(ui) = self.ui() else { return };
        let s = ui.global::<DevicesState>();
        s.set_connect_state(state);
        s.set_connect_message(crate::pages::ui_text(message));
    }

    fn connect(&mut self, text: String) {
        let Some(service) = self.service.clone() else {
            if self.no_database {
                self.set_connect(3, t(NO_DATABASE));
            }
            return;
        };
        let text = text.trim().to_string();
        if text.is_empty() {
            return;
        }
        // Süren önceki istek bırakılır (geç onayı atılır).
        if let Some(old) = self.connect_cancel.take() {
            old.cancel();
        }
        let cancel = PairCancel::default();
        self.connect_cancel = Some(cancel.clone());
        self.connect_gen += 1;
        let gen_id = self.connect_gen;
        self.set_connect(
            1,
            t("Bağlanılıyor… Diğer bilgisayarda “İzin ver”e basılması bekleniyor (en fazla 1 dakika)."),
        );
        let label = computer_name();
        std::thread::spawn(move || {
            let res = service.receiver().pair_cancellable(&text, &label, &cancel);
            // Metin gizli kod içerir: bellekte tutulmaz.
            drop(text);
            post_ctl(move |c| c.connected(gen_id, res));
        });
    }

    /// "QR kodu okut": kamera ekranını açar. Okunan metin doğrulanır; geçerliyse yapıştırılmış
    /// gibi aynı bağlanma akışına girer (aynı parmak izi sabitleme, aynı tek kullanımlık kod,
    /// aynı onay).
    fn scan_qr(&mut self) {
        let Some(ui) = self.ui() else { return };
        // Süren bir bağlanma varken ikinci bir tarama başlatılmaz.
        if ui.global::<DevicesState>().get_connect_state() == 1 {
            return;
        }
        let Some(scanner) = crate::android_qr::scanner() else {
            self.set_connect(
                3,
                t("Bu cihazda QR okuyucu açılamadı. Eşleşme metnini yapıştır."),
            );
            return;
        };
        let labels = crate::android_qr::ScanLabels {
            hint: t("Diğer bilgisayardaki eşleşme karekodunu çerçevenin içine al.").to_string(),
            cancel: t("Vazgeç").to_string(),
        };
        let setup = ui.global::<crate::SetupState>();
        let in_setup = setup.get_active();
        let opened = scanner.scan(
            &labels,
            Box::new(move |outcome| {
                post_ctl(move |c| {
                    if in_setup
                        && !c.ui().is_some_and(|ui| {
                            let setup = ui.global::<crate::SetupState>();
                            setup.get_active() && setup.get_step() == 5
                        })
                    {
                        return;
                    }
                    c.scanned(outcome);
                })
            }),
        );
        if opened {
            self.set_connect(0, "");
        } else {
            self.set_connect(
                3,
                t("Bu cihazda QR okuyucu açılamadı. Eşleşme metnini yapıştır."),
            );
        }
    }

    fn scanned(&mut self, outcome: crate::android_qr::ScanOutcome) {
        use crate::android_qr::ScanOutcome;
        match outcome {
            ScanOutcome::Cancelled => {}
            ScanOutcome::PermissionDenied => self.set_connect(
                3,
                t("Kamera izni verilmedi. QR kodu okutmak için kamera iznini aç ya da eşleşme metnini yapıştır."),
            ),
            ScanOutcome::Unavailable => self.set_connect(
                3,
                t("Bu cihazda QR okuyucu açılamadı. Eşleşme metnini yapıştır."),
            ),
            ScanOutcome::Text(text) => match crate::android_qr::validate_scanned(&text) {
                Ok(valid) => {
                    // Metin gizli kod içerir: yalnız bu sabit ifade günlüğe yazılır.
                    crate::diag::log("qr", "QR okundu");
                    drop(text);
                    self.connect(valid);
                }
                Err(why) => {
                    crate::diag::log("qr", format!("QR reddedildi: {}", why.kind()));
                    self.set_connect(3, t("Bu bir Flowy eşleşme kodu değil."));
                }
            },
        }
    }

    fn cancel_connect(&mut self) {
        // Süren istek iptal edilir: geç gelen onay atılır, belirteç ve bilgisayar kaydı
        // saklanmaz.
        if let Some(c) = self.connect_cancel.take() {
            c.cancel();
        }
        self.connect_gen += 1;
        self.set_connect(0, "");
    }

    fn connected(&mut self, gen_id: u64, res: Result<LanHostRecord, LanError>) {
        let current = gen_id == self.connect_gen;
        match res {
            Ok(rec) => {
                self.reload_hosts();
                if current {
                    self.set_connect(
                        2,
                        &tf(
                            "Bağlandı: {name}. Müzikler yükleniyor…",
                            &[("name", &crate::pages::safe_text(&rec.label, 60))],
                        ),
                    );
                }
                let host_id = rec.host_id.clone();
                self.refresh_host_id(host_id, Some(gen_id));
            }
            Err(e) => {
                if current {
                    self.set_connect(3, &connect_error_text(&e));
                }
            }
        }
    }

    // --- Bağlı bilgisayarlar ---

    fn reload_hosts(&mut self) {
        let Some(service) = self.service.clone() else {
            return;
        };
        let no = read_no();
        std::thread::spawn(move || {
            let rows: Vec<HostFacts> = service
                .receiver()
                .hosts()
                .unwrap_or_default()
                .into_iter()
                .map(|h| {
                    let n = service
                        .receiver()
                        .store()
                        .lan_mirror_song_count(&h.host_id)
                        .unwrap_or(0);
                    let waiting = service.store().lan_outbox_discardable(&h.host_id);
                    let s = service
                        .store()
                        .lan_outbox_summary(&h.host_id)
                        .unwrap_or_default();
                    let home = crate::account_edit::home_host(service.store()).as_deref()
                        == Some(h.host_id.as_str());
                    let too_old = home && {
                        let caps = service.store().lan_host_caps(&h.host_id);
                        !caps.is_empty()
                            && !caps.iter().any(|c| c == flowy_lan::wire::CAP_SYNC_RECORDS)
                    };
                    // Geçmiş yalnız ortak hesabın bilgisayarıyla paylaşılır.
                    let history = (home && !too_old).then(|| {
                        service
                            .store()
                            .lan_host_history(&h.host_id)
                            .unwrap_or_default()
                    });
                    let sync = SyncFacts::read(service.store(), &h.host_id, too_old, history);
                    (h, n, waiting, s.waiting + s.paused + s.failed, sync)
                })
                .collect();
            post_ctl(move |c| {
                if newer(&mut c.hosts_shown, no) {
                    c.hosts_loaded(rows);
                }
            });
        });
    }

    fn hosts_loaded(&mut self, rows: Vec<HostFacts>) {
        let ids: HashSet<String> = rows.iter().map(|(h, ..)| h.host_id.clone()).collect();
        self.host_failed.retain(|k, _| ids.contains(k));
        self.host_busy.retain(|k| ids.contains(k));
        if self
            .forget_confirm
            .as_ref()
            .is_some_and(|id| !ids.contains(id))
        {
            self.forget_confirm = None;
        }
        self.hosts = rows.iter().map(|(h, ..)| h.clone()).collect();
        let Some(ui) = self.ui() else { return };
        let out: Vec<HostRow> = rows
            .iter()
            .map(|(h, n, waiting, unsent, sync)| {
                let (level, status) = host_status(
                    h.stale,
                    h.refreshed_at.is_some(),
                    self.host_busy.contains(&h.host_id),
                    self.host_failed.get(&h.host_id).map(|f| (*f).into()),
                );
                let live = crate::lan_live::host_presence(&h.host_id);
                let (now, playing) = match &live {
                    Some((p, age)) => now_line(&h.label, p, *age),
                    None => (String::new(), false),
                };
                let can_control = crate::lan_live::can_control_host(&h.host_id)
                    && live.as_ref().is_some_and(|(p, _)| !p.private)
                    && !now.is_empty();
                HostRow {
                    now: crate::pages::ui_text(&now),
                    playing,
                    can_control,
                    id: h.host_id.as_str().into(),
                    label: crate::pages::ui_text(&h.label),
                    address: format!("{}:{}", h.address, h.port).as_str().into(),
                    status: crate::pages::ui_text(&status),
                    level,
                    synced: synced_text(h.refreshed_at).as_str().into(),
                    tracks: tn("{n} şarkı", *n as usize).as_str().into(),
                    busy: self.host_busy.contains(&h.host_id),
                    confirm: self.forget_confirm.as_deref() == Some(h.host_id.as_str()),
                    unsent: self.unsent_text(&h.host_id, *unsent).as_str().into(),
                    stranded: stranded_text(h, *waiting).as_str().into(),
                    sync: sync.row(&h.host_id, &h.label, self.sync_open.as_ref()),
                    discard_confirm: self.discard_confirm.as_deref() == Some(h.host_id.as_str()),
                }
            })
            .collect();
        ui.global::<DevicesState>().set_hosts(model(out));
    }

    fn refresh_all_hosts(&mut self) {
        let ids: Vec<String> = self.hosts.iter().map(|h| h.host_id.clone()).collect();
        for id in ids {
            self.refresh_host_id(id, None);
        }
    }

    fn refresh_host(&mut self, i: i32) {
        if let Some(id) = usize::try_from(i)
            .ok()
            .and_then(|i| self.hosts.get(i))
            .map(|h| h.host_id.clone())
        {
            self.refresh_host_id(id, None);
        }
    }

    /// Bir bağlı bilgisayarı arka planda yeniler. `connect_gen`: bağlanma sonrası ilk
    /// yenilemeyse bağlanma satırı da güncellenir.
    pub(crate) fn refresh_host_id(&mut self, host_id: String, connect_gen: Option<u64>) {
        let Some(service) = self.service.clone() else {
            return;
        };
        if !self.host_busy.insert(host_id.clone()) {
            self.host_dirty.insert(host_id);
            return;
        }
        self.host_failed.remove(&host_id);
        self.reload_hosts();
        std::thread::spawn(move || {
            let res = service.receiver().refresh(&host_id);
            let count = service
                .receiver()
                .store()
                .lan_mirror_song_count(&host_id)
                .ok();
            post_ctl(move |c| c.host_refreshed(host_id, connect_gen, res, count));
        });
    }

    fn host_refreshed(
        &mut self,
        host_id: String,
        connect_gen: Option<u64>,
        res: Result<flowy_lan::RefreshReport, LanError>,
        count: Option<u64>,
    ) {
        self.host_busy.remove(&host_id);
        match &res {
            Ok(report) => {
                self.host_failed.remove(&host_id);
                if let Some(g) = connect_gen
                    && g == self.connect_gen
                {
                    self.set_connect(
                        2,
                        &tn(
                            "Bağlandı. {n} şarkı eşitlendi.",
                            count.unwrap_or(report.tracks) as usize,
                        ),
                    );
                }
            }
            Err(e) => {
                self.host_failed.insert(host_id.clone(), fail_of(e));
                if let Some(g) = connect_gen
                    && g == self.connect_gen
                {
                    self.set_connect(
                        3,
                        &format!(
                            "{} {}",
                            t("Bağlandı ama müzikler yüklenemedi."),
                            connect_error_text(e)
                        ),
                    );
                }
            }
        }
        self.reload_hosts();
        crate::pages::controller::post_pages(|p| p.lan_changed());
        self.mig_refresh_available();
        // İlk hesap görüntüsü geldi: yerel kitaplık varsa taşıma sihirbazı bir kez kendiliğinden açılır.
        if res.is_ok()
            && !self.mig_prompted
            && self.mig.is_none()
            && self.mig_store().is_some_and(|s| {
                s.lan_account_home().ok().flatten().as_deref() == Some(host_id.as_str())
                    && s.lan_migration_due_for(&host_id)
            })
        {
            self.mig_prompted = true;
            self.mig_show(true);
        }
        // Yenileme sürerken yeni bir değişiklik haberi geldiyse bir kez daha.
        if self.host_dirty.remove(&host_id) && res.is_ok() {
            self.refresh_host_id(host_id, None);
        }
    }

    /// Bu bilgisayara gönderilmemiş değişiklik sayısını anlatır; yoksa boş.
    fn unsent_text(&self, host_id: &str, n: usize) -> String {
        if self.forget_confirm.as_deref() != Some(host_id) {
            return String::new();
        }
        if n == 0 {
            return String::new();
        }
        tf(
            "{n} değişiklik henüz bilgisayara gönderilmedi. Bağlantıyı kaldırırsan beğenilerin telefonda kalır, liste değişikliklerin kaybolur.",
            &[("n", &n.to_string())],
        )
    }

    /// Eşitleme sorularının yanıtı. `act`: 0 hayaletleri bilgisayara ekle, 1 telefondan kaldır,
    /// 2 hayaletlerin listesini aç/kapat, 3 silmeleri uygula, 4 silmeleri geri çevir, 5 son
    /// silinenleri geri al, 6 silmelerin listesini aç/kapat, 7/8 karşı tarafın geçmiş temizliği
    /// burada da uygulansın / burada kalsın, 9/10 tek tek dinleme silmeleri için aynısı. `shown`: gösterilen kümenin kimliği;
    /// yanıt yalnız kullanıcının gördüklerine uygulanır, sonradan gelenler yeniden sorulur.
    fn sync_act(&mut self, peer: &str, act: i32, shown: &str) {
        /// Yanıtı uygulanmakta olan eşler: o sırada ikinci dokunuş yok sayılır.
        static BUSY: Mutex<std::collections::BTreeSet<String>> =
            Mutex::new(std::collections::BTreeSet::new());
        let Some(service) = self.service.clone() else {
            return;
        };
        let peer = peer.to_string();
        if act == 2 || act == 6 {
            let want = (peer, act == 6);
            self.sync_open = (self.sync_open.as_ref() != Some(&want)).then_some(want);
            self.reload_devices();
            self.reload_hosts();
            return;
        }
        let Ok(shown) = shown.parse::<i64>() else {
            return;
        };
        let busy = || BUSY.lock().unwrap_or_else(|e| e.into_inner());
        if !busy().insert(peer.clone()) {
            return;
        }
        std::thread::spawn(move || {
            let store = service.receiver().store();
            let res = match act {
                0 => store.sync_answer_ghosts(&peer, shown, true),
                1 => store.sync_answer_ghosts(&peer, shown, false),
                3 => store.sync_answer_brake(&peer, shown, true),
                4 => store.sync_answer_brake(&peer, shown, false),
                5 => store.sync_undo_deletions(&peer, shown),
                7 | 8 => store.sync_answer_clear(&peer, shown, act == 7),
                9 | 10 => store.sync_answer_erase(&peer, shown, act == 9),
                _ => Ok(0),
            };
            busy().remove(&peer);
            if let Err(e) = res {
                crate::warn(format!("eşitleme yanıtı uygulanamadı: {e:#}"));
            }
            if act >= 7 {
                crate::lan_live::note_undeleted_backup(store);
                crate::pages::controller::post_pages(move |p| p.history_synced(true));
            }
            if let Some(h) = crate::lan_live::controller_handle() {
                h.send(flowy_core::AppCommand::RefreshLiked);
            }
            crate::likes::lan_changed();
            crate::lan_live::want_sync();
            service.host().notify_catalog_changed();
            live_changed();
        });
    }

    fn ask_discard(&mut self, i: i32) {
        self.discard_confirm = usize::try_from(i)
            .ok()
            .and_then(|i| self.hosts.get(i))
            .map(|h| h.host_id.clone());
        self.reload_hosts();
    }

    fn cancel_discard(&mut self) {
        self.discard_confirm = None;
        self.reload_hosts();
    }

    fn confirm_discard(&mut self, i: i32) {
        let (Some(service), Some(id)) = (
            self.service.clone(),
            usize::try_from(i)
                .ok()
                .and_then(|i| self.hosts.get(i))
                .map(|h| h.host_id.clone()),
        ) else {
            return;
        };
        self.discard_confirm = None;
        // Yazma kilidi arayüz iş parçacığında beklenmez.
        std::thread::spawn(move || {
            match service.store().lan_outbox_discard_unsent(&id) {
                Ok(0) => crate::bridge::post(|sh| {
                    sh.show_toast(t(
                        "Silinecek bekleyen değişiklik kalmadı; bilgisayar zaten yanıtlıyor ya da hesap onaylandı",
                    ))
                }),
                Ok(_) => {}
                Err(e) => crate::warn(format!("bekleyen değişiklikler silinemedi: {e:#}")),
            }
            // Silinen beğeniler telefonun kendi beğenisi oldu, silinen eklemeler görünümden
            // kalktı.
            crate::pages::controller::post_pages(|p| p.lan_changed());
            post_ctl(|c| c.reload_hosts());
        });
    }

    fn ask_forget(&mut self, i: i32) {
        self.forget_confirm = usize::try_from(i)
            .ok()
            .and_then(|i| self.hosts.get(i))
            .map(|h| h.host_id.clone());
        self.reload_hosts();
    }

    fn cancel_forget(&mut self) {
        self.forget_confirm = None;
        self.reload_hosts();
    }

    fn confirm_forget(&mut self, i: i32) {
        let (Some(service), Some(id)) = (
            self.service.clone(),
            usize::try_from(i)
                .ok()
                .and_then(|i| self.hosts.get(i))
                .map(|h| h.host_id.clone()),
        ) else {
            return;
        };
        self.forget_confirm = None;
        // Önce canlı bağlantı kesilir: yolda olan komutlar artık yürütülmez.
        crate::lan_live::on_host_forgotten(&id);
        std::thread::spawn(move || {
            // Silinecek çevrimdışı kopyaların sabitlenmiş kapakları da bırakılır (forget satırları siler).
            if let Ok(rows) = service.receiver().offline_rows(Some(&id)) {
                for r in rows {
                    crate::session_cover::forget_lan_cover(&flowy_store::lan_track_id(
                        &r.host_id,
                        &r.track_id,
                    ));
                }
            }
            if let Err(e) = service.receiver().forget(&id) {
                crate::warn(format!("bağlantı kaldırılamadı: {e:#}"));
            }
            post_ctl(|c| c.reload_hosts());
            crate::pages::controller::post_pages(|p| p.lan_changed());
        });
    }

    // --- Canlı: izin, rıza ve uzaktan kumanda ---

    fn set_accept_control(&mut self, on: bool) {
        let service = self.service.clone();
        USER_ACCEPT
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .set_user(
                on,
                service.is_some(),
                crate::lan_live::set_accepting_control,
            );
        if let Some(s) = service {
            let store = s.store().clone();
            std::thread::spawn(move || persist_user_accept(&store, on));
        }
        if let Some(ui) = self.ui() {
            ui.global::<DevicesState>().set_accept_control(on);
        }
    }

    fn set_device_control(&mut self, i: i32, on: bool) {
        let (Some(service), Some(id)) = (
            self.service.clone(),
            usize::try_from(i)
                .ok()
                .and_then(|i| self.device_ids.get(i))
                .cloned(),
        ) else {
            return;
        };
        std::thread::spawn(move || {
            if let Err(e) = service.host().set_device_control(&id, on) {
                crate::warn(format!("cihaz izni değiştirilemedi: {e:#}"));
            }
            post_ctl(|c| c.reload_devices());
        });
    }

    /// Düzenleme izni cihaz kimliğiyle verilir: satır sırası liste yenilenirken kayabilir.
    fn set_device_edit(&mut self, id: &str, on: bool) {
        let (Some(service), true) = (
            self.service.clone(),
            self.device_ids.iter().any(|d| d == id),
        ) else {
            return;
        };
        let id = id.to_string();
        std::thread::spawn(move || {
            if let Err(e) = service.host().set_device_edit(&id, on) {
                crate::warn(format!("cihaz düzenleme izni değiştirilemedi: {e:#}"));
            }
            post_ctl(|c| c.reload_devices());
        });
    }

    /// Geçmiş izni eşin kimliğiyle verilir: `peer` bu bilgisayara bağlı bir cihaz ya da bu
    /// cihazın bağlandığı bilgisayardır.
    fn set_history(&mut self, peer: &str, on: bool) {
        let Some(service) = self.service.clone() else {
            return;
        };
        let device = self.device_ids.iter().any(|d| d == peer);
        if !device && !self.hosts.iter().any(|h| h.host_id == peer) {
            return;
        }
        let peer = peer.to_string();
        std::thread::spawn(move || {
            let res = if device {
                service.host().set_device_sync(&peer, on)
            } else {
                service.store().lan_set_host_sync(&peer, on)
            };
            if let Err(e) = res {
                crate::warn(format!("geçmiş izni değiştirilemedi: {e:#}"));
            }
            if !device && on {
                crate::lan_live::want_sync();
            }
            post_ctl(|c| {
                c.reload_devices();
                c.reload_hosts();
            });
        });
    }

    /// Bu bilgisayardan bağlı bir cihaza (telefon) komut.
    fn device_op(&mut self, i: i32, op: i32) {
        let (Some(service), Some(id)) = (
            self.service.clone(),
            usize::try_from(i)
                .ok()
                .and_then(|i| self.device_ids.get(i))
                .cloned(),
        ) else {
            return;
        };
        std::thread::spawn(move || {
            let Some(p) = service.host().device_presence(&id) else {
                return;
            };
            let Some(cmd) = op_from_button(op, &p.report, p.age) else {
                return;
            };
            if let Err(e) = service
                .host()
                .send_command(&id, cmd, Some(p.report.playback_gen))
            {
                post_ctl(move |c| c.notice(e.to_string(), true));
            }
        });
    }

    /// Bu cihazdan bağlı bir bilgisayara komut.
    fn host_op(&mut self, i: i32, op: i32) {
        let (Some(service), Some(id)) = (
            self.service.clone(),
            usize::try_from(i)
                .ok()
                .and_then(|i| self.hosts.get(i))
                .map(|h| h.host_id.clone()),
        ) else {
            return;
        };
        std::thread::spawn(move || {
            let Some((report, age)) = crate::lan_live::host_presence(&id) else {
                return;
            };
            let Some(cmd) = op_from_button(op, &report, age) else {
                return;
            };
            match crate::lan_live::send_to_host(&service, &id, cmd, Some(report.playback_gen)) {
                Ok(flowy_lan::wire::CmdOutcome::Denied) => {
                    post_ctl(|c| {
                        c.notice(
                            t("Bilgisayar çalmayı yönetmene izin vermiyor.").to_string(),
                            true,
                        )
                    });
                }
                Ok(_) => {}
                Err(LanError::Refused(code)) if code == "control_off" => {
                    post_ctl(|c| {
                        c.notice(
                            t("Bilgisayar çalmayı yönetmene izin vermiyor.").to_string(),
                            true,
                        )
                    });
                }
                Err(e) => {
                    post_ctl(move |c| c.notice(connect_error_text(&e), true));
                }
            }
        });
    }

    // --- Saniyelik zamanlayıcı ---

    /// Geri sayım, onay zaman aşımı ve "Kopyalandı" için; iş yoksa durur.
    fn sync_ticker(&mut self) {
        let need =
            self.pairing.is_some() || !self.approvals.is_empty() || self.copied_until.is_some();
        if need && !self.tick.running() {
            self.ticks = 0;
            self.tick
                .start(TimerMode::Repeated, Duration::from_secs(1), || {
                    with_ctl(|c| c.on_tick())
                });
        } else if !need {
            self.tick.stop();
        }
    }

    fn on_tick(&mut self) {
        let now = Instant::now();
        self.ticks = self.ticks.wrapping_add(1);
        if let Some(until) = self.copied_until
            && now >= until
        {
            self.copied_until = None;
            if let Some(ui) = self.ui() {
                ui.global::<DevicesState>().set_pair_copied(false);
            }
        }
        self.check_pairing_window();
        if let Some(p) = &self.pairing {
            let left = p.deadline.saturating_duration_since(now).as_secs();
            let expired = now >= p.deadline;
            if let Some(ui) = self.ui() {
                let s = ui.global::<DevicesState>();
                s.set_pair_left(countdown_text(left).as_str().into());
                s.set_pair_expired(expired);
            }
            if expired {
                // Süresi dolan metin ekranda kalmaz.
                if let Some(s) = self.service.clone() {
                    s.host().close_pairing_if(&p.code);
                }
                self.pairing = None;
                if let Some(ui) = self.ui() {
                    let s = ui.global::<DevicesState>();
                    s.set_pair_text(SharedString::new());
                    s.set_pair_qr(Image::default());
                }
            } else if self.ticks.is_multiple_of(3) {
                self.reload_devices();
            }
        }
        // Cevapsız onay isteği host tarafında da düşer: kutu kapanır, kimse onaylanmaz.
        while self
            .approvals
            .front()
            .is_some_and(|(_, at)| now.duration_since(*at) >= APPROVE_FOR)
        {
            if let Some((req, _)) = self.approvals.pop_front() {
                req.respond(false);
            }
            self.show_approval();
        }
        self.sync_ticker();
    }
}

// ---- Çevrimdışı indirme kuyruğu ---------------------------------------------------------

type Job = Box<dyn FnOnce() + Send>;

fn download_queue() -> &'static Sender<Job> {
    static Q: OnceLock<Sender<Job>> = OnceLock::new();
    Q.get_or_init(|| {
        let (tx, rx) = crossbeam_channel::unbounded::<Job>();
        for n in 0..DOWNLOAD_WORKERS {
            let rx = rx.clone();
            std::thread::Builder::new()
                .name(format!("flowy-lan-download-{n}"))
                .spawn(move || {
                    while let Ok(job) = rx.recv() {
                        job();
                    }
                })
                .ok();
        }
        tx
    })
}

/// Etkin indirmelerin iptal bayrakları (parça kimliği → bayrak).
fn active() -> &'static Mutex<HashMap<String, Arc<AtomicBool>>> {
    static A: OnceLock<Mutex<HashMap<String, Arc<AtomicBool>>>> = OnceLock::new();
    A.get_or_init(Mutex::default)
}

/// İndirme durumu satır kodları (`pages::downloads::DL_*`).
pub use crate::pages::downloads::{DL_ACTIVE, DL_DONE, DL_FAILED, DL_NONE};

/// Bir `lan` parçasını çevrimdışı indirmek için kuyruğa alır. İlerleme sayfa denetleyicisine
/// en çok 4 kez/sn bildirilir.
pub fn download_offline(track: &Track) -> bool {
    let Some(service) = service() else {
        return false;
    };
    let Some((host, tid)) = flowy_store::split_lan_track_id(&track.id) else {
        return false;
    };
    let (host, tid) = (host.to_string(), tid.to_string());
    let key = flowy_core::track_key(track);
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut a = active().lock().unwrap_or_else(|e| e.into_inner());
        if a.contains_key(&track.id) {
            return true;
        }
        a.insert(track.id.clone(), cancel.clone());
    }
    let id = track.id.clone();
    crate::pages::controller::post_pages({
        let key = key.clone();
        move |p| p.lan_dl_set(&key, DL_ACTIVE, 0.0)
    });
    let _ = download_queue().send(Box::new(move || {
        let mut last = Instant::now() - Duration::from_secs(1);
        let key2 = key.clone();
        let res = service
            .receiver()
            .download(&host, &tid, &cancel, &mut |done, total| {
                if last.elapsed() < Duration::from_millis(250) {
                    return;
                }
                last = Instant::now();
                let frac = if total == 0 {
                    0.0
                } else {
                    (done as f32 / total as f32).clamp(0.0, 1.0)
                };
                let k = key2.clone();
                crate::pages::controller::post_pages(move |p| p.lan_dl_set(&k, DL_ACTIVE, frac));
            });
        active()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id);
        let (code, frac) = match res {
            Ok(_) => {
                // Çevrimdışı çalınabilen şarkının kapağı kopyayla birlikte kaydedilir.
                crate::session_cover::save_lan_cover(service.receiver(), &id);
                (DL_DONE, 1.0)
            }
            Err(LanError::Cancelled) => (DL_NONE, 0.0),
            Err(e) => {
                // Uzak metin günlüğe yazılmaz: yalnız yerel hata türü.
                crate::warn(format!("çevrimdışı indirme başarısız: {}", error_kind(&e)));
                (DL_FAILED, 0.0)
            }
        };
        crate::pages::controller::post_pages(move |p| p.lan_dl_set(&key, code, frac));
    }));
    true
}

/// Çevrimdışı kopyayı siler (iniyorsa durdurur).
pub fn remove_offline(track: &Track) -> bool {
    let Some(service) = service() else {
        return false;
    };
    let Some((host, tid)) = flowy_store::split_lan_track_id(&track.id) else {
        return false;
    };
    let (host, tid) = (host.to_string(), tid.to_string());
    if let Some(flag) = active()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&track.id)
    {
        flag.store(true, Ordering::SeqCst);
    }
    let key = flowy_core::track_key(track);
    let lan_id = track.id.clone();
    std::thread::spawn(move || {
        if let Err(e) = service.receiver().remove_offline(&host, &tid) {
            crate::warn(format!("çevrimdışı kopya silinemedi: {e:#}"));
        } else {
            crate::session_cover::forget_lan_cover(&lan_id);
        }
        crate::pages::controller::post_pages(move |p| p.lan_dl_set(&key, DL_NONE, 0.0));
    });
    true
}

/// Bir geçmiş satırı: "“Telefon” 3 şarkı ekledi — Liste".
fn audit_line(a: &flowy_store::AuditEntry) -> String {
    let who = flowy_store::safe_text(&a.device_label, 40);
    let name = a
        .target_name
        .as_deref()
        .map(|n| flowy_store::safe_text(n, 60))
        .unwrap_or_default();
    let what = match a.code.as_str() {
        "like_set" => crate::i18n::t("beğeni ekledi"),
        "like_unset" => crate::i18n::t("beğeni kaldırdı"),
        "entries_add" => crate::i18n::t("listeye şarkı ekledi"),
        "entry_remove" => crate::i18n::t("listeden şarkı çıkardı"),
        "entry_move" => crate::i18n::t("bir şarkıyı taşıdı"),
        "playlist_create" => crate::i18n::t("liste oluşturdu"),
        "playlist_rename" => crate::i18n::t("listeyi yeniden adlandırdı"),
        "likes_import" => crate::i18n::t("beğenilerini taşıdı"),
        "like_sync" => crate::i18n::t("beğenileri eşitledi"),
        "playlist_delete" => crate::i18n::t("bir listeyi sildi"),
        _ => crate::i18n::t("kitaplığı düzenledi"),
    };
    if name.is_empty() {
        format!("“{who}” {what} ({})", a.count)
    } else {
        format!("“{who}” {what} ({}) — {name}", a.count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Eski bir okuma yenisinden sonra gelirse ekrana yazılmaz.
    #[test]
    fn a_late_read_of_the_cards_does_not_replace_a_newer_one() {
        let (old, new) = (read_no(), read_no());
        let mut shown = 0;
        assert!(newer(&mut shown, new));
        assert!(!newer(&mut shown, old));
        assert!(!newer(&mut shown, new));
        assert!(newer(&mut shown, read_no()));
    }

    /// Geçmiş izni yanıtlanana kadar soru, sonra anahtardır; ortak hesap olmayan bilgisayarda hiç yoktur.
    #[test]
    fn the_history_permission_is_asked_once_and_then_a_switch() {
        let row = |history, events| {
            let facts = SyncFacts {
                history,
                status: flowy_store::SyncStatus {
                    events,
                    ..Default::default()
                },
                ..Default::default()
            };
            facts.row("eş", "Salon {n}", None)
        };
        let none = flowy_store::EventStatus::default;
        assert_eq!(row(None, none()).history, 0);
        assert_eq!(row(Some((false, false)), none()).history, 1);
        assert_eq!(row(Some((false, true)), none()).history, 2);
        let on = row(Some((true, true)), none());
        assert_eq!(
            (on.history, on.clear.as_str(), on.erase.as_str()),
            (3, "", "")
        );
        let asks = row(
            Some((true, true)),
            flowy_store::EventStatus {
                clear_stats: true,
                clear_id: 7,
                erase: 60,
                erase_id: 9,
                ..Default::default()
            },
        );
        assert_eq!((asks.clear_id.as_str(), asks.erase_id.as_str()), ("7", "9"));
        assert!(asks.clear.contains("Salon {n}") && !asks.clear.contains("{who}"));
        assert!(asks.erase.contains("60") && asks.erase.contains("Salon {n}"));
    }

    /// Taşıma durumunu sonra okuyan her zaman daha büyük numara alır; geç varan eski "sürüyor"
    /// haberi böylece "bitti"nin üstüne yazılmaz.
    #[test]
    fn a_later_read_of_the_move_has_the_higher_number() {
        static ORDER: ReadOrder = ReadOrder(Mutex::new(0));
        static STATE: AtomicU64 = AtomicU64::new(0);
        let threads: Vec<_> = (0..8)
            .map(|_| {
                std::thread::spawn(|| {
                    (0..200)
                        .map(|_| {
                            let read = ORDER.read(|| STATE.load(Ordering::SeqCst));
                            STATE.fetch_add(1, Ordering::SeqCst);
                            read
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        let mut reads: Vec<(u64, u64)> = threads
            .into_iter()
            .flat_map(|t| t.join().unwrap())
            .collect();
        reads.sort_unstable();
        assert!(
            reads
                .windows(2)
                .all(|w| w[0].0 < w[1].0 && w[0].1 <= w[1].1)
        );
    }

    /// Genel hizmeti değiştiren testler birbirini ezmesin.
    static SERVICE_TEST: Mutex<()> = Mutex::new(());

    fn test_service() -> Arc<LanService> {
        let dir = tempfile::tempdir().unwrap();
        let st = Store::open_in_memory().unwrap();
        let lib = LocalLibrary::new(st.clone(), dir.path().join("covers"));
        let (approver, _requests) = ChannelApprover::new(APPROVE_FOR);
        LanService::new(
            st,
            lib,
            dir.path(),
            Arc::new(approver),
            ServiceConfig::default(),
        )
        .unwrap()
    }

    /// Genel hizmet değişince her okuyan yenisini görür; kaldırılınca bayat hizmet kalmaz.
    #[test]
    fn service_follows_lifecycle_and_never_stays_stale() {
        let _g = SERVICE_TEST.lock().unwrap_or_else(|e| e.into_inner());
        let a = test_service();
        set_service(Some(a.clone()));
        assert!(Arc::ptr_eq(&service().unwrap(), &a));
        let b = test_service();
        set_service(Some(b.clone()));
        assert!(Arc::ptr_eq(&service().unwrap(), &b));
        set_service(None);
        assert!(service().is_none());
    }

    fn service_on(st: &Store, dir: &Path) -> anyhow::Result<Arc<LanService>> {
        let (approver, _requests) = ChannelApprover::new(APPROVE_FOR);
        LanService::new(
            st.clone(),
            LocalLibrary::new(st.clone(), dir.join("covers")),
            dir,
            Arc::new(approver),
            ServiceConfig::default(),
        )
    }

    fn service_with_loopback(st: &Store, dir: &Path) -> Arc<LanService> {
        let (approver, _requests) = ChannelApprover::new(APPROVE_FOR);
        LanService::new(
            st.clone(),
            LocalLibrary::new(st.clone(), dir.join("covers")),
            dir,
            Arc::new(approver),
            ServiceConfig {
                host: flowy_lan::HostConfig {
                    allow_loopback: true,
                    ..flowy_lan::HostConfig::default()
                },
                receiver: flowy_lan::ReceiverConfig::default(),
            },
        )
        .unwrap()
    }

    fn test_ctl(install_gen: u64) -> DevCtl {
        DevCtl {
            ui: Weak::default(),
            service: None,
            install_gen,
            boot_gen: None,
            no_database: false,
            adapters: Vec::new(),
            selected: None,
            running: None,
            waiting: None,
            busy: false,
            pending: None,
            root_ids: Vec::new(),
            playlist_ids: Vec::new(),
            device_ids: Vec::new(),
            revoke_confirm: None,
            clear_ids: Vec::new(),
            hosts: Vec::new(),
            host_busy: HashSet::new(),
            host_failed: HashMap::new(),
            forget_confirm: None,
            discard_confirm: None,
            sync_open: None,
            device_sync: HashMap::new(),
            devices_shown: 0,
            hosts_shown: 0,
            pairing: None,
            approvals: VecDeque::new(),
            connect_gen: 0,
            connect_cancel: None,
            visible: false,
            tick: Timer::default(),
            ticks: 0,
            notice_timer: Timer::default(),
            copied_until: None,
            last_auto: HashMap::new(),
            host_dirty: HashSet::new(),
            mig: None,
            mig_shown: 0,
            mig_prompted: false,
        }
    }

    /// Eski bir etkinlikten geç gelen `database_missing` ya da hizmet yayımlanmışken gelen
    /// bildirim yok sayılır; yalnız güncel nesil ve hizmet yokken işlenir.
    #[test]
    fn stale_database_missing_is_ignored() {
        let _g = SERVICE_TEST.lock().unwrap_or_else(|e| e.into_inner());
        set_service(None);
        let mut ctl = test_ctl(2);
        ctl.database_missing(1);
        assert!(
            !ctl.no_database,
            "eski kurulum neslinin bildirimi yok sayılmalı"
        );

        let svc = test_service();
        set_service(Some(svc));
        ctl.database_missing(2);
        assert!(!ctl.no_database, "hizmet yayımlanmışken yok sayılmalı");

        set_service(None);
        ctl.database_missing(2);
        assert!(ctl.no_database, "güncel nesil ve hizmet yokken işlenmeli");
    }

    /// İlk açılış sürerken bağlanan yeni etkinlik açılış bitene dek meşgul kalır ve bitince
    /// gerçek paylaşım durumunu alır.
    #[test]
    fn attaching_while_boot_runs_keeps_controls_busy_until_restored() {
        let dir = tempfile::tempdir().unwrap();
        let st = Store::open(&dir.path().join("flowy.db")).unwrap();
        let svc = service_with_loopback(&st, dir.path());

        let BootAttach::Start(boot_gen) = svc.attach_boot() else {
            panic!("ilk açılış başlamalı");
        };
        assert_eq!(svc.attach_boot(), BootAttach::InProgress(boot_gen));

        let mut ctl2 = test_ctl(2);
        ctl2.attach_while_booting(svc.clone(), boot_gen);
        assert!(ctl2.busy, "açılış sürerken kontroller meşgul kalmalı");
        assert_eq!(ctl2.boot_gen, Some(boot_gen));

        // Eski neslin sonucu yok sayılır.
        ctl2.restored(boot_gen.wrapping_add(1), Restore::Off, Vec::new());
        assert!(ctl2.busy);

        // Açılış bitince yeni etkinlik gerçek durumu alır.
        assert!(svc.finish_boot(boot_gen));
        assert_eq!(svc.attach_boot(), BootAttach::Ready(boot_gen));
        let addr = svc.enable(Ipv4Addr::LOCALHOST).unwrap();
        ctl2.restored(boot_gen, Restore::Running(addr), Vec::new());
        assert!(!ctl2.busy);
        assert_eq!(ctl2.running, Some(addr));
        assert_eq!(ctl2.selected, Some(Ipv4Addr::LOCALHOST));
        svc.shutdown();
    }

    /// Ağ bekleme ekranda söylenir, anahtar açık görünür; paylaşım başlayınca satır kendiliğinden
    /// yerini gerçek adrese bırakır. Kullanıcı arada kapattıysa geç gelen haber açık göstermez.
    #[test]
    fn the_page_says_it_waits_and_clears_when_sharing_starts() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = AppWindow::new().unwrap();
        slint::select_bundled_translation("tr").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let st = Store::open(&dir.path().join("flowy.db")).unwrap();
        let svc = service_with_loopback(&st, dir.path());
        st.lan_set_host_endpoint("127.0.0.1", 0).unwrap();
        st.lan_set_host_enabled(true).unwrap();
        st.lan_add_device("33333333-3333-4333-8333-333333333333", "Telefon", &[7; 32])
            .unwrap();
        let lo = LanInterface {
            name: "lo".into(),
            address: Ipv4Addr::LOCALHOST,
            netmask: Ipv4Addr::new(255, 0, 0, 0),
            broadcast: Ipv4Addr::new(127, 255, 255, 255),
        };
        let other = LanInterface {
            address: Ipv4Addr::new(10, 1, 1, 1),
            ..lo.clone()
        };
        let mut c = test_ctl(1);
        c.ui = ui.as_weak();
        let BootAttach::Start(boot) = svc.attach_boot() else {
            panic!("ilk açılış")
        };
        c.attach_while_booting(svc.clone(), boot);
        let net = [other];
        c.restored(boot, svc.restore_on_for(boot, &net), net.to_vec());
        let s = ui.global::<DevicesState>();
        assert!(s.get_share_waiting() && !s.get_share_on());
        assert_eq!(
            s.get_share_status(),
            "Paylaşım açık, ağ bekleniyor. Kayıtlı ağa (127.0.0.1) bağlanınca kendiliğinden başlar."
        );
        assert_eq!(s.get_share_notice(), "", "sakin durum, hata satırı değil");
        use slint::Model as _;
        assert!(s.get_adapters().iter().all(|a| !a.selected));

        let addr = svc.check_network(&[lo]).unwrap();
        c.share_moved();
        assert!(!s.get_share_waiting() && s.get_share_on());
        assert_eq!(s.get_share_status(), format!("Paylaşılıyor: {addr}"));

        svc.disable().unwrap();
        c.share_moved();
        assert!(!s.get_share_waiting() && !s.get_share_on());
        assert_eq!(s.get_share_status(), "");
        svc.shutdown();
    }

    /// Paylaşılan sayfa: hizmet 127.0.0.1'de dinler, ekran bunu gösterir.
    fn sharing_page(paired: bool) -> (tempfile::TempDir, AppWindow, Arc<LanService>, DevCtl) {
        i_slint_backend_testing::init_no_event_loop();
        let ui = AppWindow::new().unwrap();
        slint::select_bundled_translation("tr").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let st = Store::open(&dir.path().join("flowy.db")).unwrap();
        let svc = service_with_loopback(&st, dir.path());
        if paired {
            st.lan_add_device("33333333-3333-4333-8333-333333333333", "Telefon", &[7; 32])
                .unwrap();
        }
        assert!(svc.begin_boot());
        svc.enable(Ipv4Addr::LOCALHOST).unwrap();
        let mut c = test_ctl(1);
        c.ui = ui.as_weak();
        c.service = Some(svc.clone());
        c.settle();
        assert!(ui.global::<DevicesState>().get_share_on());
        (dir, ui, svc, c)
    }

    /// `open_pairing` işçisinin yaptığı: numara alır, pencereyi açar, sonucu verir.
    fn open_offer(svc: &Arc<LanService>) -> (u64, Result<Offer, String>) {
        let ticket = svc.claim_pairing();
        let view = svc.open_pairing_at(ticket).unwrap();
        let offer = Offer {
            service: svc.clone(),
            view,
            qr: None,
            shown: false,
        };
        (ticket, Ok(offer))
    }

    fn show_code(c: &mut DevCtl, svc: &Arc<LanService>) {
        let (ticket, res) = open_offer(svc);
        c.pairing_opened(ticket, res);
        assert!(c.pairing.is_some());
    }

    fn net(address: [u8; 4]) -> LanInterface {
        LanInterface {
            name: "test".into(),
            address: address.into(),
            netmask: Ipv4Addr::new(255, 255, 255, 0),
            broadcast: Ipv4Addr::from(address),
        }
    }

    /// Dinleyici öldü ve yeniden başlatılmadı: bekleme de çalışma da yokken bile ekran haber alır.
    #[test]
    fn a_dead_listener_that_stays_off_is_shown_off() {
        let (_d, ui, svc, mut c) = sharing_page(false);
        let s = ui.global::<DevicesState>();
        assert!(!network_tick(&svc, || vec![net([127, 0, 0, 1])]));
        svc.host().end_listener_for_tests();
        assert!(network_tick(&svc, || vec![net([127, 0, 0, 1])]));
        c.share_moved();
        assert!(!s.get_share_on() && !s.get_share_waiting());
        assert_eq!(s.get_share_status(), "");
        assert!(!network_tick(&svc, || panic!("kapalıyken ağa bakılmaz")));
    }

    /// Ölü dinleyici varken son cihaz kaldırıldı: denetim beklenmeden kapanır, ekran da öğrenir.
    #[test]
    fn revoking_the_last_device_ends_a_dead_listener_at_once() {
        const ID: &str = "33333333-3333-4333-8333-333333333333";
        let (_d, ui, svc, mut c) = sharing_page(true);
        let s = ui.global::<DevicesState>();
        svc.host().end_listener_for_tests();
        // Kaldırılan son cihaz değilse yeniden başlatma beklenir, ekran değişmez.
        svc.revoke_device("yok").unwrap();
        c.share_ended_by_revoke(svc.is_off());
        assert!(s.get_share_on() && svc.host().died_at().is_some());
        assert!(svc.revoke_device(ID).unwrap());
        let state = svc.store().lan_host_state(svc.host().host_id()).unwrap();
        assert!(svc.is_off() && !state.enabled);
        c.share_ended_by_revoke(true);
        assert!(!s.get_share_on() && !s.get_share_waiting());
    }

    /// Dinleyici yeniden kurulunca eski kod ekrandan kalkar; geçerli kod yerinde kalır.
    #[test]
    fn a_restarted_listener_closes_the_old_pairing_code() {
        let (_d, ui, svc, mut c) = sharing_page(true);
        let s = ui.global::<DevicesState>();
        show_code(&mut c, &svc);
        c.share_moved();
        assert!(c.pairing.is_some() && s.get_pairing_open());
        svc.host().end_listener_for_tests();
        assert!(network_tick(&svc, || vec![net([127, 0, 0, 1])]));
        c.share_moved();
        assert!(s.get_share_on(), "paylaşım sürüyor");
        assert!(c.pairing.is_none() && !s.get_pairing_open());
        svc.shutdown();
    }

    /// Aynı adreste yeniden başlayan dinleyici durumu değiştirmez gibi görünür; denetim yine de
    /// haber verir ve eski kod kalkar. Dinleyici, ilk okuma ile denetim arasında ölür.
    #[test]
    fn a_restart_on_the_same_address_is_reported() {
        let (_d, ui, svc, mut c) = sharing_page(true);
        let s = ui.global::<DevicesState>();
        show_code(&mut c, &svc);
        let addr = svc.running_addr();
        assert!(network_tick(&svc, || {
            svc.host().end_listener_for_tests();
            vec![net([127, 0, 0, 1])]
        }));
        assert_eq!(svc.running_addr(), addr);
        c.share_moved();
        assert!(c.pairing.is_none() && !s.get_pairing_open());
        svc.shutdown();
    }

    /// Geç gelen QR sonucu gösterilmez ve yalnız kendi penceresini kapatır.
    #[test]
    fn a_late_pairing_code_is_not_shown() {
        let (_d, ui, svc, mut c) = sharing_page(true);
        let s = ui.global::<DevicesState>();
        let closed = |svc: &LanService| !svc.host().pairing_open();
        // Yerine yeni istek geçti: eskisi gösterilmez, yeni pencere açık kalır.
        let (t1, old) = open_offer(&svc);
        let (t2, new) = open_offer(&svc);
        c.pairing_opened(t1, old);
        assert!(!s.get_pairing_open() && !closed(&svc));
        // Olay döngüsü kapalı (iş düşürüldü): gösterilmeyen pencere kapanır.
        drop(new);
        assert!(closed(&svc));
        // Meşgulken.
        c.busy = true;
        let (t3, res) = open_offer(&svc);
        c.pairing_opened(t3, res);
        assert!(!s.get_pairing_open() && closed(&svc));
        c.busy = false;
        // Arayüz hizmete henüz bağlanmadı.
        let (t4, res) = open_offer(&svc);
        c.service = None;
        c.pairing_opened(t4, res);
        assert!(closed(&svc));
        c.service = Some(svc.clone());
        // Arayüz ayrıldı.
        let (t5, res) = open_offer(&svc);
        let weak = std::mem::take(&mut c.ui);
        c.pairing_opened(t5, res);
        assert!(closed(&svc));
        c.ui = weak;
        // Kapatıldı: ne QR ne de hata yazılır.
        svc.disable().unwrap();
        c.share_stopped();
        c.pairing_opened(t2, Err("LAN sunucusu çalışmıyor".into()));
        assert_eq!(s.get_share_notice(), "");
        assert!(!s.get_pairing_open() && s.get_pair_text().is_empty());
        svc.shutdown();
    }

    /// Beş yanlış kod pencereyi kapatınca panel kapanır ve nedeni yazılır.
    #[test]
    fn a_locked_out_code_says_why_it_closed() {
        let (_d, ui, svc, mut c) = sharing_page(true);
        let s = ui.global::<DevicesState>();
        show_code(&mut c, &svc);
        svc.host().wrong_codes_for_tests(4);
        c.on_tick();
        assert!(s.get_pairing_open() && s.get_share_notice().is_empty());
        svc.host().wrong_codes_for_tests(1);
        c.on_tick();
        assert!(!s.get_pairing_open() && c.pairing.is_none());
        assert!(s.get_share_notice_error());
        assert!(s.get_share_notice().contains("5 kez yanlış kod"));
        // Yeni kod uyarıyı kaldırır.
        show_code(&mut c, &svc);
        assert_eq!(s.get_share_notice(), "");
        svc.shutdown();
    }

    /// Yok sayılan bayat sonuçtan sonra ekran hizmetten okunur: geciken "kapat", başarısız
    /// yeni "aç"tan sonra uygulandı.
    #[test]
    fn a_stale_result_still_brings_the_screen_up_to_date() {
        let (_d, ui, svc, mut c) = sharing_page(true);
        let s = ui.global::<DevicesState>();
        assert!(network_tick(&svc, Vec::new));
        c.share_moved();
        let off = svc.claim_off();
        let on = svc.claim_on();
        c.busy = true;
        c.pending = Some(on);
        let res = svc.enable_at(Ipv4Addr::new(192, 168, 78, 1), on);
        c.share_enabled(on, res.map_err(|e| format!("{e:#}")));
        assert!(!c.busy && s.get_share_waiting());
        svc.disable_at(off).unwrap();
        c.share_disabled(off, Ok(()));
        assert!(!s.get_share_waiting() && !s.get_share_on());

        // Kendi işlemi kapanışla geçersiz kaldı: meşgul kalmaz.
        let on = svc.claim_on();
        c.busy = true;
        c.pending = Some(on);
        svc.shutdown();
        c.share_enabled(on, Err("kapandı".into()));
        assert!(!c.busy);
    }

    #[test]
    fn a_failed_off_save_is_told_to_the_user() {
        let (_d, ui, svc, mut c) = sharing_page(true);
        let s = ui.global::<DevicesState>();
        svc.host().fail_next_off_save_for_tests(|| {});
        let off = svc.claim_off();
        let res = svc.disable_at(off).map_err(|e| format!("{e:#}"));
        c.share_disabled(off, res);
        assert!(!s.get_share_on() && s.get_share_notice_error());
        assert!(s.get_share_notice().contains("kaydedilemedi"));
        svc.shutdown();
    }

    /// Ölen dinleyici anahtarı kapatmaz: bekleme görünür, ağ seçimi orada başlatır.
    #[test]
    fn a_dead_listener_reads_as_waiting_until_it_is_restarted() {
        let (_d, ui, svc, mut c) = sharing_page(true);
        let s = ui.global::<DevicesState>();
        svc.host().end_listener_for_tests();
        c.settle();
        assert!(s.get_share_waiting() && !s.get_share_on());
        assert_eq!(c.selected, Some(Ipv4Addr::LOCALHOST));
        c.set_adapters(vec![net([192, 168, 78, 1])]);
        c.select_adapter(0);
        assert!(c.busy, "seçim yalnız hatırlandı");
        svc.shutdown();
    }

    /// Ekrandaki süre ile pencerenin süresi aynı andır: sonuç geç gelse de süre dolunca panel
    /// kapanmaz, "süre doldu" yazar.
    #[test]
    fn an_expired_code_says_so_even_when_it_was_shown_late() {
        let (_d, ui, svc, mut c) = sharing_page(true);
        let s = ui.global::<DevicesState>();
        let (ticket, res) = open_offer(&svc);
        let mut offer = res.ok().unwrap();
        // İki dakika beklenmez: aynı pencere kısa süreli olarak yeniden kurulur.
        let expires = svc.host().expire_pairing_for_tests(Duration::from_secs(2));
        offer.view.expires = expires;
        std::thread::sleep(Duration::from_millis(500));
        c.pairing_opened(ticket, Ok(offer));
        assert_eq!(c.pairing.as_ref().map(|p| p.deadline), Some(expires));
        std::thread::sleep(expires.saturating_duration_since(Instant::now()));
        c.on_tick();
        assert!(s.get_pairing_open() && s.get_pair_expired());
        svc.shutdown();
    }

    /// İptal yazılamadıysa "kaldırıldı" denmez.
    #[test]
    fn a_failed_revoke_is_not_reported_as_done() {
        let (_d, ui, svc, mut c) = sharing_page(true);
        let s = ui.global::<DevicesState>();
        c.device_revoked(Err("veritabanı kilitli".into()), false);
        assert!(s.get_share_notice_error());
        assert_eq!(
            s.get_share_notice(),
            "Cihazın erişimi kaldırılamadı. Yeniden dene."
        );
        c.device_revoked(Ok(()), false);
        assert!(!s.get_share_notice_error());
        svc.shutdown();
    }

    /// Beklenen ağ burada yokken paylaşım kapatıldı: var olan ağ seçili gelir.
    #[test]
    fn switching_off_while_waiting_selects_a_network_that_is_here() {
        use slint::Model as _;
        let (_d, ui, svc, mut c) = sharing_page(true);
        let s = ui.global::<DevicesState>();
        assert!(network_tick(&svc, Vec::new));
        c.share_moved();
        let here = net([10, 0, 0, 5]);
        c.set_adapters(vec![here.clone()]);
        assert!(!s.get_adapters().row_data(0).unwrap().selected);
        svc.disable().unwrap();
        c.share_stopped();
        assert_eq!(c.selected, Some(here.address));
        assert!(s.get_adapters().row_data(0).unwrap().selected);
        svc.shutdown();
    }

    /// İşlem sürerken gelen ağ değişikliği kaybolmaz: işlem bitince eski sonuç değil hizmetin
    /// durumu yazılır.
    #[test]
    fn a_change_during_a_running_action_is_shown_when_it_ends() {
        let (_d, ui, svc, mut c) = sharing_page(true);
        let s = ui.global::<DevicesState>();
        c.busy = true;
        let old = svc.running_addr().unwrap();
        assert!(network_tick(&svc, Vec::new));
        c.share_moved();
        assert!(s.get_share_on(), "işlem sürerken ekran değişmez");
        c.share_started(Ok(old));
        assert!(!c.busy && s.get_share_waiting() && !s.get_share_on());
        // Açılışın geç gelen sonucu da öyle.
        c.boot_gen = Some(7);
        c.busy = true;
        c.restored(7, Restore::Running(old), Vec::new());
        assert!(!c.busy && s.get_share_waiting() && !s.get_share_on());
        svc.shutdown();
    }

    /// Beklerken denenen ağ açılamadı: beklenen ağ seçili kalır, denenen ağa yeniden basılabilir.
    #[test]
    fn a_failed_network_choice_while_waiting_can_be_tried_again() {
        use slint::Model as _;
        let (_d, ui, svc, mut c) = sharing_page(true);
        let s = ui.global::<DevicesState>();
        assert!(network_tick(&svc, Vec::new));
        c.share_moved();
        // Bu adres hiçbir arayüzde yok: açılamaz.
        let other = Ipv4Addr::new(192, 168, 78, 1);
        c.set_adapters(vec![net(other.octets())]);
        for _ in 0..2 {
            c.select_adapter(0);
            assert!(c.busy, "seçim denenmedi");
            c.set_adapters(vec![net(other.octets())]);
            assert!(s.get_adapters().row_data(0).unwrap().selected);
            let res = svc.enable(other).map_err(|e| format!("{e:#}"));
            assert!(res.is_err());
            c.share_started(res);
            assert_eq!(c.selected, Some(Ipv4Addr::LOCALHOST));
            assert!(!s.get_adapters().row_data(0).unwrap().selected);
            assert!(s.get_share_waiting() && s.get_share_notice_error());
        }
        svc.shutdown();
    }

    /// Güvenlik: kullanıcı açılış sırasında (ya da hizmet bağlanmadan önce) uzaktan yönetim
    /// rızasını kapattıysa depodan okunan eski "açık" değer rızayı asla geri açamaz.
    #[test]
    fn consent_switched_off_during_boot_stays_off() {
        use std::cell::Cell;

        let store = Store::open_in_memory().unwrap();
        store.set(crate::lan_live::ACCEPT_KEY, &true).unwrap();

        // Senaryo 1: açılış başladı, kullanıcı rızayı kapattı, sonra `load_accept` koştu.
        let gate = Mutex::new(AcceptGate::new());
        let effective = Cell::new(true);
        gate.lock()
            .unwrap()
            .set_user(false, true, |on| effective.set(on));
        assert!(!effective.get());
        load_accept_with(
            &gate,
            &store,
            |on| effective.set(on),
            |st, on| {
                let _ = st.set(crate::lan_live::ACCEPT_KEY, &on);
            },
        );
        assert!(
            !effective.get(),
            "kapatılan rıza açılış yüklemesiyle geri açılmamalı"
        );

        // Senaryo 2: kullanıcı hizmet bağlanmadan önce rızayı kapattı; açılış yüklemesi hem
        // belleği açık yapmaz hem de kullanıcının kapalı seçimini depoya yazar.
        let gate2 = Mutex::new(AcceptGate::new());
        let effective2 = Cell::new(true);
        gate2
            .lock()
            .unwrap()
            .set_user(false, false, |on| effective2.set(on));
        assert!(!effective2.get());
        load_accept_with(
            &gate2,
            &store,
            |on| effective2.set(on),
            |st, on| {
                let _ = st.set(crate::lan_live::ACCEPT_KEY, &on);
            },
        );
        assert!(!effective2.get());
        assert_eq!(store.get::<bool>(crate::lan_live::ACCEPT_KEY), Some(false));

        // Senaryo 3: kullanıcı hiç dokunmadıysa depodaki kapalı değer yüklenir.
        let gate3 = Mutex::new(AcceptGate::new());
        let effective3 = Cell::new(true);
        load_accept_with(
            &gate3,
            &store,
            |on| effective3.set(on),
            |_, _| panic!("bekleyen yazma olmamalı"),
        );
        assert!(!effective3.get());
    }

    /// `devices::shutdown()` `CTL.service` boş olsa bile süreç genelindeki hizmeti kapatır.
    #[test]
    fn shutdown_stops_process_service_without_ctl() {
        let _g = SERVICE_TEST.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let st = Store::open(&dir.path().join("flowy.db")).unwrap();
        let svc = service_with_loopback(&st, dir.path());
        svc.enable(Ipv4Addr::LOCALHOST).unwrap();
        assert!(svc.running_addr().is_some());
        set_service(Some(svc.clone()));
        CTL.with(|c| *c.borrow_mut() = None);

        shutdown();
        assert!(svc.running_addr().is_none());
        set_service(None);
    }

    /// Arayüz yokken gelen onay isteği hemen reddedilir; `detach_ui()` eşleşme penceresini
    /// kapatır, bekleyen onayları reddeder ve hizmeti çalışır durumda bırakır.
    #[test]
    fn approval_is_rejected_without_ui_and_detach_leaves_service_running() {
        use flowy_lan::PairApprover as _;

        let _g = SERVICE_TEST.lock().unwrap_or_else(|e| e.into_inner());
        let info = flowy_lan::PairApproval {
            label: "Telefon".into(),
            peer: std::net::IpAddr::from([192, 168, 1, 9]),
            replaces: None,
        };

        // 1) Arayüz yokken `approval_in` zaman aşımını beklemeden reddeder.
        let (approver, rx) = ChannelApprover::new(Duration::from_secs(30));
        let info1 = info.clone();
        let h1 = std::thread::spawn(move || approver.decide(&info1));
        let req = rx.recv().unwrap();
        let mut ctl = test_ctl(1);
        let started = Instant::now();
        ctl.approval_in(req);
        let decision = h1.join().unwrap();
        assert!(!decision.approved, "arayüz yokken onay reddedilmeli");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "zaman aşımını beklememeli"
        );
        assert!(ctl.approvals.is_empty());

        // 2) `detach_ui` eşleşme penceresini kapatır, bekleyen onayları reddeder, hizmeti
        // kapatmaz.
        let dir = tempfile::tempdir().unwrap();
        let st = Store::open(&dir.path().join("flowy.db")).unwrap();
        let svc = service_with_loopback(&st, dir.path());
        svc.enable(Ipv4Addr::LOCALHOST).unwrap();
        svc.open_pairing().unwrap();
        assert!(svc.host().pairing_open());
        set_service(Some(svc.clone()));

        let (approver2, rx2) = ChannelApprover::new(Duration::from_secs(30));
        let h2 = std::thread::spawn(move || approver2.decide(&info));
        let req2 = rx2.recv().unwrap();
        let mut ctl2 = test_ctl(2);
        ctl2.service = Some(svc.clone());
        ctl2.approvals.push_back((req2, Instant::now()));
        CTL.with(|c| *c.borrow_mut() = Some(ctl2));

        let started2 = Instant::now();
        detach_ui();
        let decision2 = h2.join().unwrap();
        assert!(!decision2.approved, "bekleyen onay reddedilmeli");
        assert!(started2.elapsed() < Duration::from_secs(2));
        assert!(!svc.host().pairing_open(), "eşleşme penceresi kapanmalı");
        assert!(
            svc.running_addr().is_some(),
            "hizmet çalışmaya devam etmeli"
        );
        assert!(Arc::ptr_eq(&service().unwrap(), &svc));
        CTL.with(|c| {
            assert!(c.borrow().as_ref().unwrap().approvals.is_empty());
            *c.borrow_mut() = None;
        });
        svc.shutdown();
        set_service(None);
    }

    /// Etkinlik yeniden oluşunca hizmet kapatılıp yeniden kurulmaz; ikinci kurulum aynı hizmeti
    /// verir ve yeni bir hizmet kurmaz.
    #[test]
    fn a_second_install_reuses_the_one_process_service() {
        let _g = SERVICE_TEST.lock().unwrap_or_else(|e| e.into_inner());
        set_service(None);
        let dir = tempfile::tempdir().unwrap();
        let st = Store::open(&dir.path().join("flowy.db")).unwrap();
        let a = service_for_install(&st, || service_on(&st, dir.path()))
            .unwrap()
            .unwrap();
        // İkinci etkinlik aynı dosyayı kendi bağlantısıyla açar.
        let st2 = Store::open(&dir.path().join("flowy.db")).unwrap();
        let b = service_for_install(&st2, || panic!("ikinci hizmet kurulmamalı"))
            .unwrap()
            .unwrap();
        assert!(Arc::ptr_eq(&a, &b) && Arc::ptr_eq(&service().unwrap(), &a));
        // Kurulum hatası bayat hizmet bırakmaz.
        set_service(None);
        assert!(service_for_install(&st, || anyhow::bail!("olmadı")).is_err());
        assert!(service().is_none());
    }

    /// M-01: veritabanı ilk etkinlikte açılamadı (bellek içi yedek), ikincisinde açıldı. Süreç
    /// hizmeti yedeğe hiç bağlanmaz; ikinci etkinlikte kalıcı depoya kurulur.
    #[test]
    fn the_service_is_never_bound_to_the_in_memory_fallback() {
        let _g = SERVICE_TEST.lock().unwrap_or_else(|e| e.into_inner());
        set_service(None);
        let dir = tempfile::tempdir().unwrap();
        let fallback = Store::open_in_memory().unwrap();
        let none =
            service_for_install(&fallback, || panic!("yedek depoya hizmet kurulmamalı")).unwrap();
        assert!(none.is_none() && service().is_none());

        let st = Store::open(&dir.path().join("flowy.db")).unwrap();
        let s = service_for_install(&st, || service_on(&st, dir.path()))
            .unwrap()
            .unwrap();
        assert!(s.store().is_persistent() && s.receiver().store().is_persistent());
        assert!(Arc::ptr_eq(&service().unwrap(), &s));
        // Tersi: çalışan kalıcı hizmet, sonradan yedekle açılan bir arayüz yüzünden bırakılmaz.
        let same = service_for_install(&fallback, || panic!("yeniden kurulmamalı")).unwrap();
        assert!(Arc::ptr_eq(&same.unwrap(), &s));
        set_service(None);
    }

    /// 0.5.1 hatası: `service()` yalnız arayüz iş parçacığındaki thread-local'dan okuyordu;
    /// depo işçisinde (artı sayfası, "Listeye ekle") hep `None` dönüp bilgisayar listeleri
    /// ve ipucu hiç görünmüyordu. Hizmet kurulunca her iş parçacığından okunabilmeli.
    #[test]
    fn service_is_reachable_from_worker_thread_and_builds_account_pick() {
        let _g = SERVICE_TEST.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let st = Store::open_in_memory().unwrap();
        st.lan_host_put(&flowy_store::LanHostRecord {
            host_id: "11111111-1111-4111-8111-111111111111".into(),
            label: "PC".into(),
            address: "10.0.0.2".into(),
            port: 1,
            fingerprint: String::new(),
            device_id: "dev".into(),
            paired_at: 0,
            active_snapshot: None,
            catalog_revision: 0,
            refreshed_at: None,
            stale: false,
        })
        .unwrap();
        let lib = LocalLibrary::new(st.clone(), dir.path().join("covers"));
        let (approver, _requests) = ChannelApprover::new(APPROVE_FOR);
        let svc = LanService::new(
            st,
            lib,
            dir.path(),
            Arc::new(approver),
            ServiceConfig::default(),
        )
        .unwrap();
        set_service(Some(svc));
        let (rows, hint) = std::thread::spawn(|| {
            let s = service().expect("hizmet başka iş parçacığında da görünmeli");
            let pick = crate::account_edit::account_pick(s.receiver().store(), &[]);
            (pick.rows.len(), pick.hint)
        })
        .join()
        .unwrap();
        set_service(None);
        assert!(service().is_none());
        assert!(
            rows > 0 || !hint.is_empty(),
            "eşleşmiş bilgisayar varken satır ya da ipucu boş olmamalı"
        );
    }

    #[test]
    fn countdown_reads_minutes_and_seconds() {
        assert_eq!(countdown_text(120), "2:00");
        assert_eq!(countdown_text(107), "1:47");
        assert_eq!(countdown_text(5), "0:05");
        assert_eq!(countdown_text(0), "0:00");
    }

    /// F7: buttons on a hostile report (everything at its maximum) neither panic nor wrap.
    #[test]
    fn remote_buttons_survive_extreme_reports() {
        let mut r = flowy_lan::wire::PresenceReport::private_only(true);
        r.private = false;
        r.playing = true;
        r.position_ms = u64::MAX;
        r.duration_ms = None;
        r.volume_pct = u32::MAX;
        for op in 0..8 {
            let _ = op_from_button(op, &r, Duration::from_secs(u64::MAX / 4_000));
        }
        assert!(matches!(
            op_from_button(6, &r, Duration::ZERO),
            Some(flowy_lan::wire::LanRemoteOp::SetVolume { percent: 100 })
        ));
    }

    #[test]
    fn host_states_are_clear() {
        assert_eq!(host_status(false, true, false, None).0, 2);
        assert_eq!(host_status(false, false, false, None).0, 0);
        assert_eq!(host_status(true, true, false, None).0, 3);
        assert_eq!(host_status(false, true, true, None).0, 1);
        assert_eq!(
            host_status(false, true, false, Some(HostFailKind::Offline)).0,
            3
        );
        assert_eq!(
            host_status(false, true, false, Some(HostFailKind::Revoked)).0,
            4
        );
        // Meşgul her şeyin önüne geçer.
        assert_eq!(
            host_status(true, true, true, Some(HostFailKind::Revoked)).0,
            1
        );
    }

    #[test]
    fn failures_map_to_distinct_states() {
        assert_eq!(fail_of(&LanError::Unauthorized), HostFail::Revoked);
        assert_eq!(fail_of(&LanError::FingerprintMismatch), HostFail::Identity);
        assert_eq!(fail_of(&LanError::Network("x".into())), HostFail::Offline);
    }

    #[test]
    fn pairing_errors_have_their_own_messages() {
        let denied = connect_error_text(&LanError::Refused("denied".into()));
        let wrong = connect_error_text(&LanError::Refused("invalid_code".into()));
        let closed = connect_error_text(&LanError::Refused("pairing_closed".into()));
        let net = connect_error_text(&LanError::Network("x".into()));
        let all = [&denied, &wrong, &closed, &net];
        for (i, a) in all.iter().enumerate() {
            assert!(!a.is_empty());
            for b in &all[i + 1..] {
                assert_ne!(a, b);
            }
        }
    }

    #[test]
    fn the_qr_is_black_on_white_with_a_quiet_zone() {
        let text = "flowy-pair:v1:192.168.1.20:53211:0b2f7c1e-7a53-4f6e-9a41-0123456789ab:AbCdEfGhIjKlMnOpQrStUvWxYz0123456789_-AbCdE:12345678";
        let img = qr_image(text).unwrap();
        let (w, h) = (img.width() as usize, img.height() as usize);
        assert_eq!(w, h);
        // Okunabilir boyut: en az 150 piksel, modül başına tam sayı piksel.
        assert!(w >= 150, "{w}");
        let px = img.as_slice();
        // Boşluk bölgesi beyaz.
        assert!(px[..w * 20].iter().all(|p| p.r == 255 && p.a == 255));
        // Siyah piksel var.
        assert!(px.iter().any(|p| p.r == 0));
    }
}
