//! Android uygulama içi güncelleyici: GitHub'daki `v<sürüm>` ve eski `v<sürüm>-android.<N>` sürümlerini denetler,
//! cihazın ABI'sine uygun APK'yı indirir, doğrular ve sistem paket kurucusuna (PackageInstaller)
//! verir. Seçim, indirme ve özet doğrulaması `flowy_update::android`'dedir (ana makinede test
//! edilir); bu modül zamanlama, kullanıcı akışı ve arayüz durumudur. Platforma özgü işler
//! (ABI, imza denetimi, kurulum oturumu, izin ekranı) [`Platform`] ile Kotlin'e gider.
//!
//! Sessiz kurulum yoktur: kullanıcı sistem penceresinde bir kez "Yükle"ye dokunur.
//! Telemetri yoktur; tek ağ trafiği GitHub'a (https, izinli adresler) gider.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, unbounded};
use flowy_store::Store;
use flowy_update::android::{
    AndroidAbi, AndroidCheck, AndroidUpdate, AndroidUpdater, AndroidVersion, clear_dir,
};
use flowy_update::{CancelToken, UpdateError};
use slint::ComponentHandle;

use crate::android_update_record::{KEY_RECORD, Record, Restored, Verdict, same_version};
use crate::i18n::{t, tf};
use crate::{AppWindow, PhoneUpdate, warn};

/// Otomatik denetimler arasındaki en kısa süre.
pub const CHECK_INTERVAL_SECS: u64 = 24 * 60 * 60;
/// "Sonra" bu sürümü bu kadar süre susturur.
pub const SNOOZE_SECS: u64 = 24 * 60 * 60;
/// Son başarılı denetimin unix zamanı (`u64`).
pub const KEY_LAST_CHECK: &str = "android.update.last_check";
/// Susturulan sürüm: `"<sürüm>|<bitiş unix>"`.
pub const KEY_SNOOZE: &str = "android.update.snooze";
/// Bu kadar saniye "bilinmeyen kaynak" izninin verilmesi beklenir.
const PERMISSION_WAIT_SECS: u32 = 180;
/// Arayüzde gösterilen sürüm notu uzunluğu (karakter).
const NOTES_MAX_CHARS: usize = 240;
const NOTES_MAX_LINES: usize = 3;
/// İşçinin kendiliğinden uyanma aralığı (24 saat dolduysa yeniden denetler).
const TICK: Duration = Duration::from_secs(60 * 60);

/// İndirilen APK'nın denetiminde ret nedenleri.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApkCheck {
    /// APK veya beklenen sürüm bilgisi doğrulanamadı.
    Unreadable,
    /// Paket adı `app.flowy` değil.
    WrongPackage,
    /// İmza, çalışan uygulamanın imzasıyla aynı değil.
    WrongSignature,
    /// `versionCode`, yüklü olandan büyük değil.
    NotNewer,
    /// APK'nın imzası hiçbir yolla okunamadı (asla "geçti" sayılmaz).
    SignatureUnreadable,
}

/// Kotlin köprüsünün Rust'a sunduğu işler (`flowy-android`, JNI).
pub trait Platform: Send + Sync {
    /// `Build.SUPPORTED_ABIS`, öncelik sırasıyla, virgülle ayrılmış.
    fn abi(&self) -> String;
    /// Çalışan uygulamanın `versionName` değeri.
    fn version_name(&self) -> String;
    /// "Bilinmeyen uygulamaları yükle" izni Flowy'de açık mı.
    fn can_install(&self) -> bool;
    /// `Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES` ekranını `app.flowy` için açar.
    fn open_install_settings(&self) -> bool;
    /// Paket adı, imza ve `versionCode` denetimi geçerse arşivin `versionName` değeri.
    fn verify_apk(&self, path: &Path) -> Result<String, ApkCheck>;
    /// PackageInstaller oturumu açıp kurulumu başlatır; sonuç [`on_install_status`] ile gelir.
    /// `title`/`text`: onay arka plandayken gösterilen bildirimin (çevrilmiş) metni.
    /// Başarıda açılan oturumun kimliği; sonuç bildirimleri bu kimliği taşır.
    fn install(&self, path: &Path, title: &str, text: &str) -> Result<i32, String>;
    /// İndirme ön plan hizmeti (Android, arka planda ağı korur): `percent` 0..=100 ilerleme
    /// bildirimini açar/günceller, `< 0` hizmeti durdurur. `text`: çevrilmiş bildirim başlığı.
    fn download_notice(&self, _percent: i32, _text: &str) {}
}

static PLATFORM: OnceLock<Arc<dyn Platform>> = OnceLock::new();

/// Köprü bir kez kurulur (`flowy-android`).
pub fn set_platform(p: Arc<dyn Platform>) {
    let _ = PLATFORM.set(p);
}

/// PackageInstaller durum kodları (Kotlin `UpdateBridge` eşlemesi).
pub mod status {
    /// Kuruldu.
    pub const SUCCESS: i32 = 0;
    /// Kullanıcı sistem penceresinde onay verecek.
    pub const PENDING_USER: i32 = 1;
    /// Kullanıcı vazgeçti.
    pub const CANCELLED: i32 = 2;
    /// İzin ya da politika engelledi.
    pub const BLOCKED: i32 = 3;
    /// İmza ya da sürüm çakışması.
    pub const CONFLICT: i32 = 4;
    /// Cihazla uyumsuz.
    pub const INCOMPATIBLE: i32 = 5;
    /// Yer yok.
    pub const STORAGE: i32 = 6;
    /// Diğer hata.
    pub const OTHER: i32 = 8;
    /// Onay penceresi arka planda açılamadı: bildirime dokunulunca ya da Flowy öne gelince açılır.
    pub const PENDING_BACKGROUND: i32 = 9;
    /// Flowy ön plana döndü (kesilen indirme kaldığı yerden sürer).
    pub const FOREGROUND: i32 = 10;
}

/// Evreler; `PhoneUpdate.phase` ile aynı sayılar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Boşta.
    Idle = 0,
    /// Denetleniyor.
    Checking = 1,
    /// Yeni sürüm var.
    Offer = 2,
    /// "Bilinmeyen kaynak" izni gerekli.
    Permission = 3,
    /// İndiriliyor.
    Downloading = 4,
    /// Doğrulanıyor.
    Verifying = 5,
    /// Sistem kurulum penceresi bekleniyor.
    Installing = 6,
    /// Hata.
    Failed = 7,
}

/// Arayüze yansıyan durum.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct View {
    /// Evre.
    pub phase: Phase,
    /// Sunulan ya da indirilen sürüm.
    pub version: String,
    /// Kısa sürüm notları (düz metin).
    pub notes: String,
    /// Şerit metni.
    pub message: String,
    /// Ayarlar → Hakkında durum satırı.
    pub status: String,
    /// İndirme yüzdesi.
    pub percent: i32,
    /// Şerit görünür mü.
    pub banner: bool,
}

impl View {
    fn idle(status: String) -> Self {
        Self {
            phase: Phase::Idle,
            version: String::new(),
            notes: String::new(),
            message: String::new(),
            status,
            percent: 0,
            banner: false,
        }
    }

    fn banner(phase: Phase, version: &str, message: String) -> Self {
        Self {
            phase,
            version: version.to_owned(),
            notes: String::new(),
            status: message.clone(),
            message,
            percent: 0,
            banner: true,
        }
    }
}

/// "Yeni sürüm var" şeridi.
pub fn offer_view(version: &str, notes: &str) -> View {
    let mut v = View::banner(
        Phase::Offer,
        version,
        tf("Yeni sürüm var: {v}", &[("v", &version)]),
    );
    v.notes = notes_text(notes);
    v
}

/// Şerit kapalı ama sürüm bilinir: Ayarlar → Hakkında'daki "Güncelle" düğmesi görünür kalır.
fn snoozed_view(version: &str) -> View {
    let mut v = View::idle(offer_status(version));
    v.version = version.to_owned();
    v
}

/// Sunulan sürümün durum satırı (şerit kapalıyken: "Sonra" ya da otomatik denetimde susturulmuş).
pub fn offer_status(version: &str) -> String {
    tf("Yeni sürüm var: {v}", &[("v", &version)])
}

/// Sürüm notları: düz metin (`flowy-update` bağlantıları zaten siler). Başlık (`#`), liste
/// (`-`, `*`, `1.`), alıntı (`>`) ve vurgu (`**`, `__`, `` ` ``) imleri atılır, tablo satırları
/// düşer. Satır ve paragraf sonları korunur (her dolu satır ayrı satır olur, başlık sonraki
/// cümleye yapışmaz); en çok [`NOTES_MAX_LINES`] satır ve [`NOTES_MAX_CHARS`] karakter kalır.
pub fn notes_text(notes: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut cut = false;
    for raw in notes.lines() {
        let l = raw.trim();
        if l.is_empty()
            || l.starts_with('|')
            || l.chars().all(|c| matches!(c, '-' | '=' | '_' | '*' | ' '))
        {
            continue;
        }
        let l = l.trim_start_matches(['#', '>', ' ']);
        let l = strip_list_marker(l)
            .replace('`', "")
            .replace("**", "")
            .replace("__", "");
        let l = l.trim_matches(['*', ' ']).to_owned();
        if l.is_empty() {
            continue;
        }
        if lines.len() == NOTES_MAX_LINES {
            cut = true;
            break;
        }
        lines.push(l);
    }
    let mut text = lines.join("\n");
    if text.chars().count() > NOTES_MAX_CHARS {
        let i = text
            .char_indices()
            .nth(NOTES_MAX_CHARS)
            .map_or(text.len(), |(i, _)| i);
        text = text[..i].trim_end().to_owned();
        cut = true;
    }
    if cut {
        text.push('…');
    }
    text
}

/// `- madde`, `* madde`, `+ madde`, `1. madde` başındaki imi atar.
fn strip_list_marker(l: &str) -> &str {
    let t = l.trim_start();
    if let Some(r) = t
        .strip_prefix("- ")
        .or_else(|| t.strip_prefix("* "))
        .or_else(|| t.strip_prefix("+ "))
    {
        return r.trim_start();
    }
    let digits = t.chars().take_while(char::is_ascii_digit).count();
    if digits > 0
        && digits <= 3
        && let Some(r) = t[digits..]
            .strip_prefix(". ")
            .or_else(|| t[digits..].strip_prefix(") "))
    {
        return r.trim_start();
    }
    t
}

/// Güncel olma durumu.
pub fn up_to_date_status(current: &str) -> String {
    tf("Güncelsin. Yüklü sürüm: {v}", &[("v", &current)])
}

/// Platform denetiminin kullanıcı metni.
pub fn apk_check_text(c: ApkCheck) -> &'static str {
    match c {
        ApkCheck::Unreadable => t("İndirilen APK okunamadı; güncelleme reddedildi."),
        ApkCheck::WrongPackage => t("İndirilen dosya Flowy'ye ait değil; güncelleme reddedildi."),
        ApkCheck::WrongSignature => {
            t("İndirilen APK, Flowy'nin imzasıyla imzalanmamış; güncelleme reddedildi.")
        }
        ApkCheck::NotNewer => {
            t("İndirilen sürüm yüklü sürümden yeni değil; güncelleme reddedildi.")
        }
        ApkCheck::SignatureUnreadable => {
            t("İndirilen APK'nın imzası okunamadı; güvenlik için güncelleme reddedildi.")
        }
    }
}

/// Kurulum oturumunun sonuç kodunun kullanıcı metni.
pub fn install_status_text(code: i32) -> &'static str {
    match code {
        status::SUCCESS => t("Güncelleme kuruldu."),
        status::PENDING_USER => {
            t("Kurulum onayı bekleniyor: açılan sistem penceresinde “Yükle”ye dokun.")
        }
        status::PENDING_BACKGROUND => {
            t("Güncelleme hazır: onaylamak için bildirime dokun ya da Flowy'ye geri dön.")
        }
        status::CANCELLED => t("Kurulum iptal edildi. İstediğinde yeniden deneyebilirsin."),
        status::BLOCKED => {
            t("Kurulum engellendi: Ayarlar'dan Flowy için “Bu kaynaktan izin ver” iznini aç.")
        }
        status::CONFLICT => t("Sistem kurulumu reddetti: imza ya da sürüm uyuşmuyor."),
        status::INCOMPATIBLE => t("Bu güncelleme cihazınla uyumlu değil."),
        status::STORAGE => t("Kurulum için yeterli boş yer yok."),
        _ => t("Kurulum başarısız oldu."),
    }
}

/// Hatanın kullanıcı metni. Adres ve sunucu ayrıntısı arayüze çıkmaz.
pub fn error_text(e: &UpdateError) -> String {
    match e {
        UpdateError::InvalidMetadata(_) | UpdateError::InstallerMissing(_) => {
            t("Sürümün doğrulama bilgisi eksik ya da okunamadı; güncelleme reddedildi.").into()
        }
        other => crate::update::error_text(other),
    }
}

/// Susturma kaydı: `"<sürüm>|<bitiş>"`.
pub fn snooze_value(version: &str, until_unix: u64) -> String {
    format!("{version}|{until_unix}")
}

/// `version` kayıtlı susturmayla hâlâ susturulmuş mu.
pub fn is_snoozed(record: Option<&str>, version: &str, now: u64) -> bool {
    let Some((v, until)) = record.and_then(|r| r.rsplit_once('|')) else {
        return false;
    };
    same_version(v, version) && until.parse::<u64>().is_ok_and(|u| now < u)
}

/// Açılışta (ve saatlik uyanmada) otomatik denetim zamanı geldi mi.
pub fn check_due(last_check: Option<u64>, now: u64) -> bool {
    match last_check {
        Some(t) => now.saturating_sub(t) >= CHECK_INTERVAL_SECS || t > now + 60,
        None => true,
    }
}

// --- Paylaşılan durum ---

enum Cmd {
    SetupFinished,
    Check {
        manual: bool,
    },
    Update,
    OpenSettings,
    Cancel,
    Later,
    Dismiss,
    /// Kurulum oturumu sonucu: (kod, oturum kimliği).
    Installed(i32, i32),
    Foreground,
}

struct Shared {
    tx: Sender<Cmd>,
    view: Mutex<View>,
}

static SHARED: OnceLock<Shared> = OnceLock::new();
/// Yarım kalan indirme için ön plana dönüşte tek seferlik otomatik devam.
static INTERRUPTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Tek uçuş: her güncelleme girişi (kullanıcı dokunuşu, ön plana dönüşte otomatik devam, izin
/// sonrası sürdürme, "Ayarları aç") aynı rezervasyonu alır ve işlemin sonuna kadar tutar. Bayrak
/// doluyken gelen her istek (kuyruktaki ya da otomatik) temiz biçimde atılır.
static UPDATE_ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Rezervasyon: düşünce bayrak bırakılır.
struct ActiveGuard<'a>(&'a std::sync::atomic::AtomicBool);

impl Drop for ActiveGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// Bayrak boştaysa alır (`false`: zaten bir işlem var).
fn try_reserve(flag: &std::sync::atomic::AtomicBool) -> bool {
    flag.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
}
static LAST_PROGRESS: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static UI: RefCell<Option<slint::Weak<AppWindow>>> = const { RefCell::new(None) };
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn apply(ui: &AppWindow, v: &View) {
    let s = ui.global::<PhoneUpdate>();
    s.set_supported(true);
    s.set_phase(v.phase as i32);
    s.set_version(v.version.clone().into());
    s.set_notes(v.notes.clone().into());
    s.set_message(v.message.clone().into());
    s.set_status(v.status.clone().into());
    s.set_percent(v.percent);
    s.set_banner(v.banner);
}

/// Durumu kaydeder ve arayüze yansıtır (herhangi bir iş parçacığından).
fn publish(v: View) {
    let Some(sh) = SHARED.get() else { return };
    *lock(&sh.view) = v.clone();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(ui) = UI.with(|u| u.borrow().as_ref().and_then(|w| w.upgrade())) {
            apply(&ui, &v);
        }
    });
}

fn send(c: Cmd) {
    if let Some(sh) = SHARED.get() {
        let _ = sh.tx.send(c);
    }
}

/// Kotlin `UpdateBridge`'in kurulum sonucu bildirimi (herhangi bir iş parçacığı).
pub fn on_install_status(code: i32, session: i32) {
    if code == status::FOREGROUND {
        send(Cmd::Foreground);
    } else {
        send(Cmd::Installed(code, session));
    }
}

pub(crate) fn setup_finished() {
    send(Cmd::SetupFinished);
}

/// Arayüzü bağlar; ilk çağrıda işçiyi de başlatır. Etkinlik yeniden yaratılırsa yeniden çağrılır:
/// işçi ve durum süreç boyunca yaşar, yalnız arayüz bağlantısı yenilenir.
pub fn start(ui: &AppWindow, store: Store, cache_dir: PathBuf) {
    if PLATFORM.get().is_none() {
        return;
    }
    UI.with(|u| *u.borrow_mut() = Some(ui.as_weak()));
    let first = SHARED.get().is_none();
    if first {
        let (tx, rx) = unbounded();
        let shared = Shared {
            tx,
            view: Mutex::new(View::idle(String::new())),
        };
        if SHARED.set(shared).is_err() {
            return;
        }
        *lock(&RX) = Some(rx);
    }
    let sh = SHARED.get().expect("az önce kuruldu");
    let s = ui.global::<PhoneUpdate>();
    s.on_check(|| send(Cmd::Check { manual: true }));
    s.on_update(|| {
        // Rezervasyon arayüz tarafında alınır ve `Cmd::Update` ile işçiye devredilir.
        if try_reserve(&UPDATE_ACTIVE) {
            send(Cmd::Update);
        }
    });
    s.set_auto(crate::update::load_auto(&store));
    {
        let store = store.clone();
        let weak = ui.as_weak();
        s.on_set_auto(move |on| {
            if let Err(e) = store.set(crate::update::AUTO_KEY, &on) {
                warn(format!("otomatik denetim ayarı kaydedilemedi: {e}"));
            }
            if let Some(ui) = weak.upgrade() {
                ui.global::<PhoneUpdate>().set_auto(on);
            }
        });
    }
    s.on_later(|| send(Cmd::Later));
    s.on_open_settings(|| send(Cmd::OpenSettings));
    s.on_cancel(|| {
        // İndirme işçiyi meşgul eder: iptal doğrudan belirteçle de bildirilir.
        cancel_token().cancel();
        send(Cmd::Cancel);
    });
    s.on_dismiss(|| send(Cmd::Dismiss));
    apply(ui, &lock(&sh.view));
    let waiting = crate::update::waiting_for_setup(ui);
    if first {
        // Alıcı yalnız işçide yaşar; `start` ikinci kez çağrılırsa yeni kanal kurulmaz.
        let rx = take_rx();
        let _ = std::thread::Builder::new()
            .name("flowy-android-update".into())
            .spawn(move || worker(store, cache_dir, rx, waiting));
    } else if !waiting {
        setup_finished();
    }
}

static CANCEL: OnceLock<CancelToken> = OnceLock::new();

fn cancel_token() -> &'static CancelToken {
    CANCEL.get_or_init(CancelToken::new)
}

static RX: Mutex<Option<Receiver<Cmd>>> = Mutex::new(None);

fn take_rx() -> Receiver<Cmd> {
    lock(&RX).take().expect("alıcı yok")
}

// --- İşçi ---

struct Ctx {
    store: Store,
    dir: PathBuf,
    platform: Arc<dyn Platform>,
    updater: Option<AndroidUpdater>,
    cancel: CancelToken,
    offer: Option<AndroidUpdate>,
    /// Kalıcı kayıt: süreç ölse de akışın tek gerçek kaynağı.
    rec: Record,
}

impl Ctx {
    fn save(&self) {
        let _ = self.store.set(KEY_RECORD, &self.rec.to_json());
    }
}

fn worker(store: Store, cache_dir: PathBuf, rx: Receiver<Cmd>, mut waiting: bool) {
    let Some(platform) = PLATFORM.get().cloned() else {
        return;
    };
    let dir = cache_dir.join("apk-update");
    // Önceki oturumdan kalan tamamlanmış APK'lar silinir; yarım (`.part`) dosyalar, aynı sürüm
    // yeniden indirilirse kaldığı yerden sürsün diye kalır (bütünlük sonda SHA-256 ile denetlenir).
    prune_complete(&dir);
    let current = platform.version_name();
    let mut rec = Record::parse(store.get::<String>(KEY_RECORD).as_deref());
    let restored = rec.restore(&current, now_unix());
    let updater = match AndroidUpdater::new() {
        Ok(u) => Some(u),
        Err(e) => {
            warn(format!("android güncelleyici başlatılamadı: {e}"));
            None
        }
    };
    let mut cx = Ctx {
        store,
        dir,
        platform,
        updater,
        cancel: cancel_token().clone(),
        offer: None,
        rec,
    };
    if restored != Restored::Nothing {
        cx.save();
    }
    publish(View::idle(if restored == Restored::Installed {
        install_status_text(status::SUCCESS).into()
    } else {
        String::new()
    }));
    loop {
        // Ağ denetimi günde en çok bir kez (anahtar canlı okunur). Kayıtlı ama henüz ağdan
        // doğrulanmamış bir teklif (açılış, süreç ölümü) ise aralığa bakılmadan, otomatik
        // denetim kapalı olsa da bir kez denetlenir; çevrimdışıysa saatlik uyanma yeniden dener.
        // Teklif ya da hata şeridi açıkken de yeni sürüm aranır.
        let auto = crate::update::load_auto(&cx.store);
        let due = check_due(cx.store.get::<u64>(KEY_LAST_CHECK), now_unix());
        let restoring = cx.rec.has_offer() && cx.offer.is_none();
        let quiet = matches!(cx_phase(), Phase::Idle | Phase::Offer | Phase::Failed);
        if !waiting && quiet && ((auto && due) || restoring) {
            do_check(&mut cx, &current, false);
            maybe_resume(&mut cx, &rx);
        } else {
            resurface(&cx);
        }
        match rx.recv_timeout(TICK) {
            Ok(Cmd::SetupFinished) => waiting = false,
            Ok(Cmd::Check { manual }) => {
                do_check(&mut cx, &current, manual);
                if manual {
                    maybe_resume(&mut cx, &rx);
                }
            }
            Ok(Cmd::Update) => run_update(&mut cx, &rx, false, true),
            // Zaman aşımından sonra kalan izin şeridinin düğmeleri.
            Ok(Cmd::OpenSettings) => run_update(&mut cx, &rx, true, false),
            Ok(Cmd::Cancel) => {
                cx.cancel.reset();
                later(&mut cx);
            }
            Ok(Cmd::Later) => later(&mut cx),
            Ok(Cmd::Dismiss) => dismiss(&mut cx, &current),
            Ok(Cmd::Installed(code, sid)) => on_installed(&mut cx, code, sid),
            Ok(Cmd::Foreground) => resume_interrupted(&mut cx, &rx),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

fn cx_phase() -> Phase {
    SHARED
        .get()
        .map(|sh| lock(&sh.view).phase)
        .unwrap_or(Phase::Idle)
}

/// Kullanıcı izin ekranına gitmişti (süreç ölmüş olabilir): kayıt hâlâ "sürdür" diyor, teklif
/// aynı sürüm ve izin artık verilmişse akışı kaldığı yerden sürdür.
fn maybe_resume(cx: &mut Ctx, rx: &Receiver<Cmd>) {
    let Some(o) = &cx.offer else { return };
    let ver = o.version.to_string();
    if cx.rec.should_resume(&ver, cx.platform.can_install())
        && matches!(cx_phase(), Phase::Offer | Phase::Idle)
    {
        run_update(cx, rx, false, false);
    }
}

/// "Sonra" süresi dolunca (ağa gitmeden) şerit geri gelir.
fn resurface(cx: &Ctx) {
    let Some(o) = &cx.offer else { return };
    if cx_phase() != Phase::Idle {
        return;
    }
    let ver = o.version.to_string();
    let record = cx.store.get::<String>(KEY_SNOOZE);
    if !is_snoozed(record.as_deref(), &ver, now_unix()) {
        publish(offer_view(&ver, &o.notes));
    }
}

fn do_check(cx: &mut Ctx, current: &str, manual: bool) {
    let Some(updater) = cx.updater.as_ref() else {
        return;
    };
    let abis = cx.platform.abi();
    let Some(abi) = pick_abi(&abis) else {
        let msg = tf(
            "Bu cihazın işlemcisi ({abi}) için APK yok.",
            &[("abi", &abis)],
        );
        publish(View::idle(msg));
        return;
    };
    if manual {
        publish(View::banner_less(
            Phase::Checking,
            t("Denetleniyor…").into(),
        ));
    }
    match updater.check(current, abi) {
        Ok(out) => {
            // Ağ denetimi aralığı teklifin kalıcılığından ayrıdır: teklif kayıtta durur.
            let _ = cx.store.set(KEY_LAST_CHECK, &now_unix());
            match out {
                AndroidCheck::UpToDate { .. } => {
                    cx.offer = None;
                    cx.rec.clear(now_unix());
                    cx.save();
                    publish(View::idle(up_to_date_status(current)));
                }
                AndroidCheck::NotYetAvailable(v) => {
                    cx.offer = None;
                    cx.rec.clear(now_unix());
                    cx.save();
                    let msg = tf(
                        "{v} yayımlanıyor; APK henüz hazır değil. Sonra yeniden denenecek.",
                        &[("v", &v)],
                    );
                    publish(View::idle(msg));
                }
                AndroidCheck::Available(u) => {
                    let ver = u.version.to_string();
                    let prev = cx.offer.as_ref().map(|o| o.version.to_string());
                    // Açık teklif/hata şeridi aynı sürümse olduğu gibi kalır; yeni sürüm gelirse
                    // şerit onunla yer değiştirir.
                    let keep = !manual
                        && matches!(cx_phase(), Phase::Offer | Phase::Failed)
                        && prev.as_deref().is_some_and(|p| same_version(p, &ver));
                    let record = cx.store.get::<String>(KEY_SNOOZE);
                    let snoozed = !manual && is_snoozed(record.as_deref(), &ver, now_unix());
                    let view = if snoozed {
                        snoozed_view(&ver)
                    } else {
                        offer_view(&ver, &u.notes)
                    };
                    if manual {
                        let _ = cx.store.set(KEY_SNOOZE, &String::new());
                    }
                    prune_dir(&cx.dir, Some(&u.apk.name));
                    cx.rec.offer(&ver, &u.tag, now_unix());
                    cx.save();
                    cx.offer = Some(*u);
                    if !keep {
                        publish(view);
                    }
                }
            }
        }
        Err(e) => {
            warn(format!("android güncelleme denetimi başarısız: {e}"));
            // Otomatik denetimde sessiz kal; elle denetimde nedeni durum satırında göster.
            if manual {
                publish(View::idle(error_text(&e)));
            } else if cx_phase() == Phase::Idle {
                publish(View::idle(String::new()));
            }
        }
    }
}

impl View {
    /// Şeritsiz ara durum (yalnız Ayarlar satırı değişir).
    fn banner_less(phase: Phase, status: String) -> Self {
        Self {
            phase,
            version: String::new(),
            notes: String::new(),
            message: String::new(),
            status,
            percent: 0,
            banner: false,
        }
    }
}

fn later(cx: &mut Ctx) {
    // İptal, "Sonra" ve kapatma "izin verilince sürdür" bayrağını her zaman siler.
    cx.rec.abandon(now_unix());
    cx.save();
    if let Some(o) = &cx.offer {
        let ver = o.version.to_string();
        let _ = cx
            .store
            .set(KEY_SNOOZE, &snooze_value(&ver, now_unix() + SNOOZE_SECS));
        publish(snoozed_view(&ver));
    }
}

fn dismiss(cx: &mut Ctx, current: &str) {
    // Hata şeridini kapatan kullanıcıya aynı sürüm hemen yeniden sorulmaz.
    if cx.offer.is_some() {
        later(cx);
        return;
    }
    let status = match &cx.offer {
        Some(o) => offer_status(&o.version.to_string()),
        None => up_to_date_status(current),
    };
    publish(View::idle(status));
}

fn on_installed(cx: &mut Ctx, code: i32, session: i32) {
    let pending = matches!(code, status::PENDING_USER | status::PENDING_BACKGROUND);
    let verdict = cx
        .rec
        .on_result(session, pending, code == status::SUCCESS, now_unix());
    if verdict == Verdict::Stale {
        // Önceki (yeniden denemeyle terk edilmiş) oturumdan gecikmiş bildirim: durum ezilmez.
        return;
    }
    cx.save();
    let ver = cx
        .offer
        .as_ref()
        .map(|o| o.version.to_string())
        .unwrap_or_default();
    match verdict {
        Verdict::Pending => {
            publish(View::banner(
                Phase::Installing,
                &ver,
                install_status_text(code).into(),
            ));
        }
        Verdict::Success => {
            clear_dir(&cx.dir);
            cx.offer = None;
            publish(View::idle(install_status_text(code).into()));
        }
        _ => {
            clear_dir(&cx.dir);
            publish(View::banner(
                Phase::Failed,
                &ver,
                install_status_text(code).into(),
            ));
        }
    }
}

/// Açılışta yalnız tamamlanmış (`.part` olmayan) dosyaları siler; yarım indirmeler kalır.
fn prune_complete(dir: &std::path::Path) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        if !e.file_name().to_string_lossy().ends_with(".part") {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// Dizindeki her şeyi siler; yalnız `keep` adlı yarım indirme (`<ad>.part`) kalır.
fn prune_dir(dir: &std::path::Path, keep: Option<&str>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let keep_part = keep.map(|k| format!("{k}.part"));
    for e in rd.flatten() {
        if keep_part.as_deref() == e.file_name().to_str() {
            continue;
        }
        let _ = std::fs::remove_file(e.path());
    }
}

/// Kesilen indirme: ağ/disk/5xx hataları (yarım dosya kalır, devam edilir).
fn is_interruption(e: &UpdateError) -> bool {
    matches!(e, UpdateError::Network(_) | UpdateError::Io(_))
        || matches!(e, UpdateError::HttpStatus(c) if (500..=599).contains(c))
}

/// Flowy ön plana döndü: ağ kesintisiyle yarım kalan indirme bir kez kendiliğinden sürer.
fn resume_interrupted(cx: &mut Ctx, rx: &Receiver<Cmd>) {
    if INTERRUPTED.swap(false, Ordering::SeqCst) && cx_phase() == Phase::Failed {
        run_update(cx, rx, false, false);
    }
}

fn fail(cx: &Ctx, ver: &str, message: String) {
    clear_dir(&cx.dir);
    publish(View::banner(Phase::Failed, ver, message));
}

/// Güncelle: izin → indirme → doğrulama → kurulum oturumu.
/// `reserved`: rezervasyon çağıran tarafından zaten alınmıştı (arayüzdeki `Cmd::Update`); aksi
/// hâlde burada alınır ve başka bir işlem sürüyorsa istek atılır. Rezervasyon her çıkışta bırakılır.
fn run_update(cx: &mut Ctx, rx: &Receiver<Cmd>, open_now: bool, reserved: bool) {
    if !reserved && !try_reserve(&UPDATE_ACTIVE) {
        return;
    }
    let _active = ActiveGuard(&UPDATE_ACTIVE);
    // Denetim/indirme/doğrulama sürerken gelen ikinci istek yok sayılır. Kurulum onayı
    // beklenirken "Yeniden dene" yeni bir oturum açar; eski oturumun bildirimleri kimlikle atılır.
    if matches!(
        cx_phase(),
        Phase::Checking | Phase::Downloading | Phase::Verifying
    ) {
        return;
    }
    let Some(update) = cx.offer.clone() else {
        return;
    };
    let ver = update.version.to_string();
    cx.cancel.reset();
    if !cx.platform.can_install() && !wait_permission(cx, rx, &ver, open_now) {
        return;
    }
    cx.rec.begin_download(now_unix());
    cx.save();
    let Some(updater) = cx.updater.as_ref() else {
        return;
    };
    publish(downloading_view(&ver, 0));
    let platform = cx.platform.clone();
    platform.download_notice(0, &download_notice_text(0));
    LAST_PROGRESS.store(u64::MAX, Ordering::Relaxed);
    let mut on_progress = |done: u64, total: u64| {
        let pct = (done * 100).checked_div(total).unwrap_or(0).min(100);
        if LAST_PROGRESS.swap(pct, Ordering::Relaxed) != pct {
            publish(downloading_view(&ver, pct as i32));
            platform.download_notice(pct as i32, &download_notice_text(pct as i32));
        }
    };
    let downloaded = updater.download_verified(&update, &cx.dir, &cx.cancel, &mut on_progress);
    // Biten, başarısız ya da iptal edilen her indirmede ön plan hizmeti durur.
    platform.download_notice(-1, "");
    let path = match downloaded {
        Ok(p) => p,
        Err(UpdateError::Cancelled) => {
            clear_dir(&cx.dir);
            cx.rec.abandon(now_unix());
            cx.save();
            publish(View::idle(t("İndirme iptal edildi").into()));
            return;
        }
        Err(e) if is_interruption(&e) => {
            // Uygulama arka plana alınınca Android önbellekteki sürecin ağını keser; yarım dosya
            // kalır, Flowy öne gelince ya da "Yeniden dene" ile Range isteğiyle sürer.
            warn(format!("android indirme yarıda kaldı: {e}"));
            INTERRUPTED.store(true, Ordering::SeqCst);
            return publish(View::banner(
                Phase::Failed,
                &ver,
                t("İndirme yarıda kaldı. Flowy'ye dönünce kaldığı yerden devam eder.").into(),
            ));
        }
        Err(e) => {
            warn(format!("android güncelleme indirilemedi: {e}"));
            return fail(cx, &ver, error_text(&e));
        }
    };
    publish(View::banner(
        Phase::Verifying,
        &ver,
        tf("{v} doğrulanıyor…", &[("v", &ver)]),
    ));
    if let Err(check) = check_archive_version(&update.version, cx.platform.verify_apk(&path)) {
        warn(format!("android APK denetimi reddetti: {check:?}"));
        return fail(cx, &ver, apk_check_text(check).into());
    }
    // Doğrulama ile kurulum arasında izin geri alınmış olabilir.
    if !cx.platform.can_install() && !wait_permission(cx, rx, &ver, false) {
        clear_dir(&cx.dir);
        return;
    }
    let title = t("Güncelleme hazır");
    let text = t("Yüklemek için dokun");
    match cx.platform.install(&path, title, text) {
        Ok(session) => {
            // Oturum APK'nın kendi kopyasını tutar; dosya artık gerekmez.
            let _ = std::fs::remove_file(&path);
            cx.rec.start_install(session, now_unix());
            cx.save();
            publish(View::banner(
                Phase::Installing,
                &ver,
                install_status_text(status::PENDING_USER).into(),
            ));
        }
        Err(e) => {
            warn(format!("android kurulum başlatılamadı: {e}"));
            fail(cx, &ver, t("Kurulum başlatılamadı.").into());
        }
    }
}

fn check_archive_version(
    offered: &AndroidVersion,
    archive: Result<String, ApkCheck>,
) -> Result<(), ApkCheck> {
    let name = archive?;
    if AndroidVersion::parse(&name).as_ref() == Some(offered) {
        Ok(())
    } else {
        Err(ApkCheck::Unreadable)
    }
}

fn download_notice_text(pct: i32) -> String {
    tf(
        "Flowy güncellemesi indiriliyor %{percent}",
        &[("percent", &pct)],
    )
}

fn downloading_view(ver: &str, pct: i32) -> View {
    let mut v = View::banner(
        Phase::Downloading,
        ver,
        tf(
            "{version} indiriliyor %{percent}",
            &[("version", &ver), ("percent", &pct)],
        ),
    );
    v.percent = pct;
    v
}

/// İzin açıklamasını gösterir; kullanıcı "Ayarları aç"a dokununca sistem ekranını açar ve izin
/// verilene kadar bekler. `true`: izin verildi, devam et.
fn wait_permission(cx: &mut Ctx, rx: &Receiver<Cmd>, ver: &str, open_now: bool) -> bool {
    cx.rec.await_permission(now_unix());
    cx.save();
    publish(View::banner(
        Phase::Permission,
        ver,
        t("Güncellemeyi kurabilmek için Flowy'ye “Bu kaynaktan izin ver” izni vermelisin. “Ayarları aç”a dokun, izni aç ve buraya dön; güncelleme kendiliğinden sürer.")
            .into(),
    ));
    // Önce kullanıcının "Ayarları aç"a dokunması beklenir (şeritte okuyabilsin); şerit zaten
    // zaman aşımından kalmışsa dokunuş ana döngüden geldiği için hemen açılır.
    let mut opened = open_now;
    while !opened {
        match rx.recv_timeout(Duration::from_secs(1)) {
            Ok(Cmd::OpenSettings) => opened = true,
            Ok(Cmd::Cancel) | Ok(Cmd::Dismiss) | Ok(Cmd::Later) => {
                cx.cancel.reset();
                later(cx);
                return false;
            }
            Ok(Cmd::Installed(c, sid)) => on_installed(cx, c, sid),
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout) => {
                if cx.platform.can_install() {
                    return true;
                }
            }
            Err(RecvTimeoutError::Disconnected) => return false,
        }
    }
    cx.rec.open_settings(now_unix());
    cx.save();
    if !cx.platform.open_install_settings() {
        fail(
            cx,
            ver,
            t("Ayarlar ekranı açılamadı; Android ayarlarından Flowy için “Bu kaynaktan izin ver” iznini elle aç.").into(),
        );
        cx.rec.abandon(now_unix());
        cx.save();
        return false;
    }
    for _ in 0..PERMISSION_WAIT_SECS {
        match rx.recv_timeout(Duration::from_secs(1)) {
            Ok(Cmd::Cancel) | Ok(Cmd::Dismiss) | Ok(Cmd::Later) => {
                cx.cancel.reset();
                later(cx);
                return false;
            }
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return false,
        }
        if cx.platform.can_install() {
            return true;
        }
    }
    // İzin verilmedi: şerit "Ayarları aç" düğmesiyle kalır, kullanıcı yeniden deneyebilir.
    publish(View::banner(
        Phase::Permission,
        ver,
        t("İzin hâlâ verilmedi. Güncellemeyi kurmak için Flowy'ye “Bu kaynaktan izin ver” iznini ver.")
            .into(),
    ));
    false
}

/// Cihazın ABI listesinden (virgülle ayrılmış, öncelik sırasıyla) APK'sı olan ilkini seçer.
pub fn pick_abi(list: &str) -> Option<AndroidAbi> {
    list.split(',').find_map(AndroidAbi::from_abi)
}

/// `versionName` düzgün bir Android sürümü mü (denetim bunu ister).
pub fn is_android_version(name: &str) -> bool {
    AndroidVersion::parse(name).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_runs_at_most_once_a_day() {
        let now = 2_000_000_000;
        assert!(check_due(None, now));
        assert!(!check_due(Some(now - 60), now));
        assert!(!check_due(Some(now - CHECK_INTERVAL_SECS + 1), now));
        assert!(check_due(Some(now - CHECK_INTERVAL_SECS), now));
        // Saat geri alınmışsa (kayıt gelecekte) yeniden denetle.
        assert!(check_due(Some(now + 3600), now));
    }

    #[test]
    fn snooze_holds_only_that_version_for_24h() {
        let now = 1_000;
        let rec = snooze_value("0.4.1-android.2", now + SNOOZE_SECS);
        assert!(is_snoozed(Some(&rec), "0.4.1-android.2", now));
        assert!(is_snoozed(
            Some(&rec),
            "0.4.1-android.2",
            now + SNOOZE_SECS - 1
        ));
        assert!(!is_snoozed(
            Some(&rec),
            "0.4.1-android.2",
            now + SNOOZE_SECS
        ));
        assert!(!is_snoozed(Some(&rec), "0.4.1-android.3", now));
        assert!(is_snoozed(Some("0.5.12-android.1|100"), "0.5.12", 99));
        assert!(is_snoozed(Some("0.5.12|100"), "0.5.12-android.1", 99));
        assert!(!is_snoozed(Some("0.5.12|100"), "0.5.12-android.2", 99));
        assert!(!is_snoozed(Some("0.5.12|100"), "0.5.12-android.1", 100));
        assert!(!is_snoozed(None, "0.4.1-android.2", now));
        assert!(!is_snoozed(Some(""), "0.4.1-android.2", now));
        assert!(!is_snoozed(Some("x|abc"), "x", now));
    }

    #[test]
    fn offer_view_is_a_short_plain_banner() {
        let long = "ş".repeat(1000);
        let v = offer_view("0.4.1-android.2", &long);
        assert_eq!(v.phase, Phase::Offer);
        assert!(v.banner);
        assert!(v.message.contains("0.4.1-android.2"));
        assert!(v.notes.chars().count() <= NOTES_MAX_CHARS + 1);
        assert!(!View::idle(String::new()).banner);
    }

    #[test]
    fn every_refusal_has_a_message() {
        for c in [
            ApkCheck::Unreadable,
            ApkCheck::WrongPackage,
            ApkCheck::WrongSignature,
            ApkCheck::NotNewer,
            ApkCheck::SignatureUnreadable,
        ] {
            assert!(!apk_check_text(c).is_empty(), "{c:?}");
        }
        for code in [
            status::SUCCESS,
            status::PENDING_USER,
            status::CANCELLED,
            status::BLOCKED,
            status::CONFLICT,
            status::INCOMPATIBLE,
            status::STORAGE,
            status::OTHER,
            status::PENDING_BACKGROUND,
            99,
        ] {
            assert!(!install_status_text(code).is_empty(), "{code}");
        }
        assert!(error_text(&UpdateError::HashMismatch).contains("SHA-256"));
        assert!(!error_text(&UpdateError::InvalidMetadata("x".into())).contains('x'));
    }

    #[test]
    fn notes_keep_line_breaks_and_lose_markdown_markers() {
        // Başlık sonraki cümleye yapışmaz; imler gider; en çok 3 satır.
        let n = notes_text(
            "**Önizleme.** Deneme.\n\n## İndir\n\n| a | b |\n|---|---|\n- madde `kod`\n1. bir\n* fazla",
        );
        assert_eq!(n, "Önizleme. Deneme.\nİndir\nmadde kod…");
        assert_eq!(
            notes_text("# Download\nRequires Android 8.0"),
            "Download\nRequires Android 8.0"
        );
        assert_eq!(notes_text("---\n  \n"), "");
        let long = format!("{}\nikinci", "ş".repeat(500));
        let n = notes_text(&long);
        assert!(n.chars().count() <= NOTES_MAX_CHARS + 1 && n.ends_with('…'));
    }

    #[test]
    fn abi_list_falls_back_in_order() {
        assert_eq!(
            pick_abi("arm64-v8a,armeabi-v7a"),
            Some(AndroidAbi::Arm64V8a)
        );
        // Birincil ABI'nin APK'sı yoksa sıradakine düşülür.
        assert_eq!(
            pick_abi("armeabi-v7a,x86_64,arm64-v8a"),
            Some(AndroidAbi::X86_64)
        );
        assert_eq!(pick_abi("armeabi-v7a,x86"), None);
        assert_eq!(pick_abi(""), None);
    }

    #[test]
    fn every_update_entry_shares_one_reservation() {
        use std::sync::atomic::AtomicBool;
        let flag = AtomicBool::new(false);
        // Kullanıcı dokunuşu rezervasyonu alır ve işçiye devreder.
        assert!(try_reserve(&flag));
        // Otomatik devam / izin sonrası sürdürme aynı bayrağı alamaz: temiz biçimde atılır.
        assert!(!try_reserve(&flag));
        // Devralan işlem (reserved=true) bayrağı tutar, çıkışta bırakır.
        {
            let _g = ActiveGuard(&flag);
            assert!(!try_reserve(&flag));
        }
        assert!(try_reserve(&flag));
        let g = ActiveGuard(&flag);
        drop(g);
        // Bırakıldıktan sonra yeni giriş alabilir.
        assert!(try_reserve(&flag));
    }

    #[test]
    fn archive_version_must_match_the_offer() {
        let offered = AndroidVersion::parse("0.6.0").unwrap();
        for name in ["0.6.0", "0.6.0-android.1"] {
            assert_eq!(check_archive_version(&offered, Ok(name.into())), Ok(()));
        }
        for name in [
            "0.5.11",
            "0.6.0-android.2",
            "",
            "0.6.0-android.0",
            "garbage",
        ] {
            assert_eq!(
                check_archive_version(&offered, Ok(name.into())),
                Err(ApkCheck::Unreadable)
            );
        }
        for error in [
            ApkCheck::Unreadable,
            ApkCheck::WrongPackage,
            ApkCheck::WrongSignature,
            ApkCheck::NotNewer,
            ApkCheck::SignatureUnreadable,
        ] {
            assert_eq!(check_archive_version(&offered, Err(error)), Err(error));
        }
    }

    #[test]
    fn version_names() {
        assert!(is_android_version("0.4.1-android.2"));
        assert!(is_android_version("0.4.1"));
        assert!(!is_android_version("0.4.1-beta.1"));
    }
}
