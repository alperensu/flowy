//! Otomatik güncelleme: arka plan işçisi, Ayarlar → Güncellemeler köprüsü ve
//! durumdan metne saf eşleme.
//!
//! Açılış sırası (update-report.md): `main` başında `apply_pending_update_and_exit`,
//! sonra bu modülün işçisi `Updater::new` → `resume_pending` →
//! `cleanup_stale_downloads` → önbellek → denetim. Her şey ayrı bir iş
//! parçacığında çalışır; arayüz iş parçacığı hiçbir ağ ya da dosya işini beklemez.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, unbounded};
use flowy_store::Store;
#[cfg_attr(not(windows), allow(unused_imports))]
use flowy_update::policy::{SETTING_CACHE, SETTING_CHECK_FAILURES, SETTING_LAST_CHECK};
use flowy_update::{
    CancelToken, CheckOutcome, InstallerUi, LaunchedInstaller, UpdateError, UpdatePolicy, Updater,
    VerifiedInstaller,
};
#[cfg(not(target_os = "linux"))]
use flowy_update::{DownloadEvent, InstallKind, UpdateInfo};
use slint::ComponentHandle;

use crate::i18n::{t, tf};
use crate::{AppWindow, UpdateState, warn};

/// `bool`, varsayılan açık: yeni sürümü kendiliğinden denetle ve indir.
pub const AUTO_KEY: &str = "update.auto";
/// Arayüzde gösterilen sürüm notlarının en fazla karakter sayısı.
pub const NOTES_MAX_CHARS: usize = 600;
/// Zamanlama denetimi aralığı; asıl sıklığı `UpdatePolicy` belirler (6 sa, hata sonrası geri çekilme).
const TICK: Duration = Duration::from_secs(15 * 60);
/// Gizli bayrak (yalnız geliştirme derlemesi): `--demo-update <durum>` ekran görüntüsü için
/// durumu gösterir, ağa çıkmaz.
pub const DEMO_FLAG: &str = "--demo-update";

const PORTABLE_TEXT: &str =
    "Taşınabilir sürümde otomatik güncelleme yok; yeni sürümü GitHub sayfasından indir.";

/// Güncelleyicinin bu kopyada ne yapabildiği.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Kurulu kopya: denetler, indirir, kurar.
    Installed,
    /// Taşınabilir kopya: yalnız denetler.
    Portable,
    /// Derlemede gerçek imza anahtarı yok: hiçbir şey yapılmaz.
    NotConfigured,
}

/// Ayarlar sayfasındaki durum satırı.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Idle,
    Checking,
    UpToDate,
    /// GitHub'da yayımlanmış kararlı sürüm yok (ya da depo henüz yok).
    NoRelease,
    /// Etiket var, kurulum dosyası henüz yüklenmemiş.
    NotYetAvailable(String),
    /// Sürüm yakın zamanda kurulamadı; bir süre önerilmez.
    Deferred(String),
    /// Taşınabilir kopya: yeni sürüm var ama burada kurulmaz.
    PortableNewer(String),
    Downloading {
        version: String,
        percent: u8,
    },
    Verifying(String),
    Ready(String),
    InstallOnExit(String),
    Launching(String),
    NotConfigured,
    /// Kullanıcıya gösterilecek (sabit, Türkçe) hata metni.
    Failed(String),
}

/// Durum satırı metni.
pub fn status_text(s: &Status) -> String {
    match s {
        Status::Idle => t("Henüz denetlenmedi.").into(),
        Status::Checking => t("Denetleniyor…").into(),
        Status::UpToDate => t("Güncelsin.").into(),
        Status::NoRelease => t("Güncelsin. GitHub'da henüz yayımlanmış bir sürüm yok.").into(),
        Status::NotYetAvailable(v) => tf(
            "{v} yayımlanıyor; kurulum dosyası henüz hazır değil. Sonra yeniden denenecek.",
            &[("v", &v)],
        ),
        Status::Deferred(v) => tf(
            "{v} yakın zamanda kurulamadı; bir süre sonra yeniden denenecek.",
            &[("v", &v)],
        ),
        Status::PortableNewer(v) => tf("Yeni sürüm var: {v}.", &[("v", &v)]),
        Status::Downloading { version, percent } => tf(
            "{version} indiriliyor %{percent}",
            &[("version", &version), ("percent", &percent)],
        ),
        Status::Verifying(v) => tf("{v} doğrulanıyor…", &[("v", &v)]),
        Status::Ready(v) => tf("{v} kurulmaya hazır.", &[("v", &v)]),
        Status::InstallOnExit(v) => tf("{v}, Flowy kapanınca kurulacak.", &[("v", &v)]),
        Status::Launching(v) => tf("{v} kuruluyor; Flowy yeniden açılacak.", &[("v", &v)]),
        Status::NotConfigured => t("Bu derlemede otomatik güncelleme yapılandırılmadı.").into(),
        Status::Failed(t) => t.clone(),
    }
}

/// Kipin açıklaması (Ayarlar'daki ilk satırın alt metni).
pub fn mode_hint(m: Mode) -> &'static str {
    match m {
        Mode::Installed => {
            t("Yeni sürüm arka planda indirilir, imzası doğrulanır; kurmadan önce sorulur.")
        }
        Mode::Portable => t(PORTABLE_TEXT),
        Mode::NotConfigured => t("Güncelleme imza anahtarı bu derlemede yok; denetim yapılmaz."),
    }
}

/// Hatanın kullanıcı metni. Ağ ve sunucu ayrıntısı (adres, reqwest iletisi) arayüze
/// çıkmaz; yalnız `warn` kaydına yazılır.
pub fn error_text(e: &UpdateError) -> String {
    match e {
        UpdateError::Network(_) => {
            t("Güncelleme sunucusuna ulaşılamadı. İnternet bağlantını kontrol et; sonra yeniden denenecek.").into()
        }
        UpdateError::RateLimited { .. } => {
            t("GitHub şu an çok fazla istek alıyor; daha sonra yeniden denenecek.").into()
        }
        UpdateError::HttpStatus(code) => {
            tf("Güncelleme bilgisi alınamadı (HTTP {code}); daha sonra yeniden denenecek.", &[("code", &code)])
        }
        UpdateError::InvalidMetadata(_) => {
            t("Sürüm bilgisi okunamadı; daha sonra yeniden denenecek.").into()
        }
        UpdateError::DisallowedUrl(_) => {
            t("Güncelleme izin verilmeyen bir adresten geldi; reddedildi.").into()
        }
        UpdateError::InstallerMissing(_) => {
            t("Sürümde Windows kurulum dosyası bulunamadı.").into()
        }
        UpdateError::Io(_) => t("Güncelleme dosyası diske yazılamadı.").into(),
        UpdateError::Launch(_) => t("Kurulum başlatılamadı.").into(),
        UpdateError::KeyNotConfigured => t("Güncelleme imza anahtarı yapılandırılmadı").into(),
        UpdateError::KeyRevoked => {
            t("Güncelleme imza anahtarı iptal edilmiş; güncelleme reddedildi").into()
        }
        UpdateError::SignatureMissing => {
            t("Kurulum dosyasının imzası bulunamadı; güncelleme reddedildi").into()
        }
        UpdateError::SignatureInvalid => {
            t("Güncelleme imzası geçersiz; indirilen dosya silindi").into()
        }
        UpdateError::SignatureWrongFile => {
            t("İmza bu sürümün kurulum dosyasına ait değil; indirilen dosya silindi").into()
        }
        UpdateError::HashMismatch => {
            t("Kurulum dosyasının SHA-256 özeti uyuşmuyor; indirilen dosya silindi").into()
        }
        UpdateError::TooLarge { limit } => tf(
            "Dosya izin verilen boyutu aşıyor (en fazla {limit} bayt)",
            &[("limit", limit)],
        ),
        UpdateError::SizeMismatch => t("İndirilen dosyanın boyutu beklenenle uyuşmuyor").into(),
        UpdateError::Cancelled => t("İndirme iptal edildi").into(),
        UpdateError::ElevationRequired => {
            t("Güncelleme yönetici izni istiyor; Flowy'yi siteden yeniden indir").into()
        }
        UpdateError::PortableUnsupported => {
            t("Taşınabilir sürümde otomatik güncelleme yok; yeni sürümü GitHub sayfasından indir.")
                .into()
        }
        UpdateError::InvalidDataDir => t(
            "Güncelleme klasörü kullanıcı profilinin dışında ya da bir bağlantı; güvenlik nedeniyle reddedildi",
        )
        .into(),
        UpdateError::Unsupported => t("Otomatik kurulum yalnızca Windows'ta destekleniyor").into(),
    }
}

/// Sürüm notları: düz metin (flowy-update bağlantıları zaten temizler), baştaki ve
/// sondaki boşluk atılır, en fazla [`NOTES_MAX_CHARS`] karakter.
pub fn notes_text(notes: &str) -> String {
    let t = notes.trim();
    match t.char_indices().nth(NOTES_MAX_CHARS) {
        Some((i, _)) => format!("{}…", t[..i].trim_end()),
        None => t.to_string(),
    }
}

/// `update.auto` (varsayılan açık).
pub fn load_auto(st: &Store) -> bool {
    st.get(AUTO_KEY).unwrap_or(true)
}

/// Kalıcı zamanlama durumu; `auto` hem denetimi hem indirmeyi yönetir.
pub fn load_policy(st: &Store, auto: bool) -> UpdatePolicy {
    UpdatePolicy {
        auto_check: auto,
        auto_download: auto,
        last_check_unix: st.get(SETTING_LAST_CHECK),
        failed_checks: st.get(SETTING_CHECK_FAILURES).unwrap_or(0),
        ..UpdatePolicy::default()
    }
}

/// Son denetim zamanı ve ardışık hata sayısı.
pub fn save_policy(st: &Store, p: &UpdatePolicy) -> anyhow::Result<()> {
    if let Some(t) = p.last_check_unix {
        st.set(SETTING_LAST_CHECK, &t)?;
    }
    st.set(SETTING_CHECK_FAILURES, &p.failed_checks)
}

/// Güncelleme klasörü: `FLOWY_DATA_DIR` verilmişse o, yoksa `%LOCALAPPDATA%\Flowy`.
/// `apply_pending_update_and_exit` ve `Updater::new` aynı klasörü almalı.
pub fn update_dir(override_dir: Option<PathBuf>, local: &Path) -> PathBuf {
    override_dir.unwrap_or_else(|| local.join("Flowy"))
}

/// Arayüze yansıyan görünüm (saf; testlerde doğrulanır).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct View {
    pub status: String,
    pub hint: &'static str,
    pub busy: bool,
    pub ready: bool,
    pub on_exit: bool,
}

pub fn view(status: &Status, mode: Mode, has_pending: bool, on_exit: bool) -> View {
    let busy = matches!(
        status,
        Status::Checking | Status::Downloading { .. } | Status::Verifying(_) | Status::Launching(_)
    );
    View {
        status: status_text(status),
        hint: mode_hint(mode),
        busy,
        ready: mode == Mode::Installed && has_pending && !matches!(status, Status::Launching(_)),
        on_exit,
    }
}

// --- Paylaşılan durum ---

enum Cmd {
    SetupFinished,
    CheckNow,
    SetAuto(bool),
}

struct Shared {
    tx: Sender<Cmd>,
    pending: Mutex<Option<VerifiedInstaller>>,
    launched: Mutex<Option<LaunchedInstaller>>,
    on_exit: AtomicBool,
    cancel: CancelToken,
    mode: Mutex<Mode>,
    status: Mutex<Status>,
    notes: Mutex<String>,
    /// Ekran görüntüsü kipi: işçi yok, düğmeler bir şey yapmaz.
    demo: bool,
}

static SHARED: OnceLock<Shared> = OnceLock::new();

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

/// Durumu kaydeder ve arayüze yansıtır (herhangi bir iş parçacığından).
fn publish(status: Status, banner: Option<bool>) {
    let Some(sh) = SHARED.get() else { return };
    *lock(&sh.status) = status.clone();
    let mode = *lock(&sh.mode);
    let demo_ready = sh.demo && matches!(status, Status::Ready(_));
    let has_pending = demo_ready || lock(&sh.pending).is_some();
    let mut v = view(
        &status,
        mode,
        has_pending,
        sh.on_exit.load(Ordering::SeqCst),
    );
    let appimage = cfg!(target_os = "linux") && mode == Mode::Portable;
    if appimage {
        v.ready = matches!(status, Status::PortableNewer(_));
    }
    let notes = lock(&sh.notes).clone();
    let banner_version = match &status {
        Status::Ready(v) => Some(v.clone()),
        Status::PortableNewer(v) if appimage => Some(v.clone()),
        _ => None,
    };
    let _ = slint::invoke_from_event_loop(move || {
        let Some(ui) = UI.with(|u| u.borrow().as_ref().and_then(|w| w.upgrade())) else {
            return;
        };
        let s = ui.global::<UpdateState>();
        s.set_status(v.status.into());
        s.set_hint(v.hint.into());
        s.set_busy(v.busy);
        s.set_ready(v.ready);
        s.set_on_exit(v.on_exit);
        s.set_portable(mode == Mode::Portable);
        s.set_appimage(appimage);
        s.set_configured(mode != Mode::NotConfigured);
        s.set_notes(notes.into());
        if let Some(b) = banner {
            if let Some(ver) = banner_version {
                s.set_banner_version(ver.into());
            }
            s.set_banner(b && v.ready);
        }
        if !v.ready {
            s.set_banner(false);
        }
    });
}

fn set_notes(n: &str) {
    if let Some(sh) = SHARED.get() {
        *lock(&sh.notes) = notes_text(n);
    }
}

pub(crate) fn waiting_for_setup(ui: &AppWindow) -> bool {
    let state = ui.global::<crate::SetupState>();
    state.get_waiting() || (state.get_active() && state.get_fresh())
}

pub(crate) fn setup_finished() {
    if let Some(sh) = SHARED.get() {
        let _ = sh.tx.send(Cmd::SetupFinished);
    }
    crate::android_update::setup_finished();
}

/// Arayüzü bağlar ve işçiyi başlatır. `ui` iş parçacığından bir kez çağrılır.
pub fn start(ui: &AppWindow, store: Store, data_dir: PathBuf) {
    UI.with(|u| *u.borrow_mut() = Some(ui.as_weak()));
    let auto = load_auto(&store);
    let waiting = waiting_for_setup(ui);
    let demo = demo_state();
    let (tx, rx) = unbounded();
    let shared = Shared {
        tx,
        pending: Mutex::new(None),
        launched: Mutex::new(None),
        on_exit: AtomicBool::new(false),
        cancel: CancelToken::new(),
        mode: Mutex::new(Mode::Installed),
        status: Mutex::new(Status::Idle),
        notes: Mutex::new(String::new()),
        demo: demo.is_some(),
    };
    if SHARED.set(shared).is_err() {
        return;
    }
    let s = ui.global::<UpdateState>();
    s.set_auto(auto);
    s.set_status(status_text(&Status::Idle).into());
    s.set_hint(mode_hint(Mode::Installed).into());
    wire(ui, store.clone());

    if let Some((mode, status, notes)) = demo {
        let sh = SHARED.get().expect("az önce kuruldu");
        *lock(&sh.mode) = mode;
        set_notes(notes);
        publish(status, Some(true));
        return;
    }
    let _ = std::thread::Builder::new()
        .name("flowy-update".into())
        .spawn(move || worker(store, data_dir, rx, auto, waiting));
}

fn wire(ui: &AppWindow, store: Store) {
    let s = ui.global::<UpdateState>();
    s.on_set_auto(move |on| {
        if let Some(ui) = UI.with(|u| u.borrow().as_ref().and_then(|w| w.upgrade())) {
            ui.global::<UpdateState>().set_auto(on);
        }
        if SHARED.get().is_some_and(|sh| sh.demo) {
            return;
        }
        // Hemen kaydedilir: işçi uzun bir indirmedeyken uygulama kapanırsa ayar kaybolmasın.
        if let Err(e) = store.set(AUTO_KEY, &on) {
            warn(format!("ayar kaydedilemedi ({AUTO_KEY}): {e:#}"));
        }
        if let Some(sh) = SHARED.get() {
            let _ = sh.tx.send(Cmd::SetAuto(on));
        }
    });
    s.on_check(|| {
        let Some(sh) = SHARED.get() else { return };
        if sh.demo {
            return;
        }
        let _ = sh.tx.send(Cmd::CheckNow);
    });
    s.on_install_now(install_now);
    #[cfg(target_os = "linux")]
    s.on_open_release(|| {
        let _ = std::thread::Builder::new()
            .name("flowy-release-page".into())
            .spawn(|| {
                if !crate::pages::account_library::launch_browser(flowy_update::RELEASE_PAGE_PREFIX)
                {
                    crate::bridge::post(|sh| sh.show_toast(t("Bağlantı açılamadı.")));
                }
            });
    });
    s.on_install_on_exit(|| {
        let Some(sh) = SHARED.get() else { return };
        if sh.demo {
            return;
        }
        let version = lock(&sh.pending).as_ref().map(|i| i.version().to_string());
        if let Some(v) = version {
            sh.on_exit.store(true, Ordering::SeqCst);
            publish(Status::InstallOnExit(v), Some(false));
        }
    });
    s.on_dismiss_banner(|| {
        if let Some(ui) = UI.with(|u| u.borrow().as_ref().and_then(|w| w.upgrade())) {
            ui.global::<UpdateState>().set_banner(false);
        }
    });
}

/// "Şimdi kur ve yeniden başlat": yardımcıyı arka planda başlatır; başarılıysa uygulama
/// kapanır (yardımcı kurulumdan sonra Flowy'yi yeniden açar), değilse kurulum geri saklanır.
fn install_now() {
    let Some(sh) = SHARED.get() else { return };
    if sh.demo {
        return;
    }
    // Kilit, `publish` (aynı kilidi alır) çağrılmadan önce bırakılsın.
    let taken = lock(&sh.pending).take();
    let Some(inst) = taken else {
        publish(
            Status::Failed(t("Kurulum dosyası bulunamadı; yeniden denetle.").into()),
            None,
        );
        return;
    };
    let version = inst.version().to_string();
    publish(Status::Launching(version.clone()), Some(false));
    let _ = std::thread::Builder::new()
        .name("flowy-update-launch".into())
        .spawn(
            move || match inst.launch_after_exit(InstallerUi::Passive, true) {
                Ok(launched) => {
                    *lock(&sh.launched) = Some(launched);
                    let _ = slint::invoke_from_event_loop(|| {
                        let _ = slint::quit_event_loop();
                    });
                }
                Err(e) => {
                    warn(format!("kurulum başlatılamadı: {}", e.error));
                    let text = error_text(&e.error);
                    *lock(&sh.pending) = Some(e.installer);
                    publish(Status::Failed(text), None);
                }
            },
        );
}

/// Ayarlar'daki "Şimdi yeniden başlat" isteği. "Kapatınca kur" seçiliyse ayrı bir yeni süreç
/// açılmaz (kurulum onu kapatabilir ve uygulama kapalı kalırdı); bunun yerine "Şimdi kur"
/// yoluna geçilir, yardımcı kurulumdan sonra Flowy'yi yeniden açar. `true`: istek üstlenildi.
///
/// Kural: "Kapatınca kur" asla yeniden başlatmaz (kullanıcı çıkmayı seçti), "Şimdi kur"
/// her zaman yeniden başlatır.
pub fn restart_via_installer() -> bool {
    let Some(sh) = SHARED.get() else { return false };
    if sh.demo || !sh.on_exit.load(Ordering::SeqCst) || lock(&sh.pending).is_none() {
        return false;
    }
    sh.on_exit.store(false, Ordering::SeqCst);
    install_now();
    true
}

/// Kapanışın ilk adımı: süren indirmeyi keser.
pub fn begin_shutdown() {
    if let Some(sh) = SHARED.get() {
        sh.cancel.cancel();
    }
}

/// Kapanışın son adımı (çekirdek kapandıktan sonra): "Kapatınca kur" seçildiyse yardımcıyı
/// başlatır. Dönüşten sonra süreç hemen çıkmalı (`EXIT_DEADLINE`).
pub fn finish_shutdown() {
    let Some(sh) = SHARED.get() else { return };
    if sh.demo || lock(&sh.launched).is_some() {
        return;
    }
    if !sh.on_exit.load(Ordering::SeqCst) {
        return;
    }
    let Some(inst) = lock(&sh.pending).take() else {
        return;
    };
    // "Kapatınca kur": kullanıcı çıkmayı seçti, kurulumdan sonra yeniden açılmaz.
    match inst.launch_after_exit(InstallerUi::Passive, false) {
        Ok(launched) => *lock(&sh.launched) = Some(launched),
        Err(e) => warn(format!("kapanışta kurulum başlatılamadı: {}", e.error)),
    }
}

// --- İşçi ---

#[cfg(not(target_os = "linux"))]
fn worker(store: Store, data_dir: PathBuf, rx: Receiver<Cmd>, auto: bool, mut waiting: bool) {
    let Some(sh) = SHARED.get() else { return };
    if !flowy_update::signing_key_configured() {
        *lock(&sh.mode) = Mode::NotConfigured;
        publish(Status::NotConfigured, None);
        return idle(&rx, Status::NotConfigured);
    }
    let updater = match Updater::new(env!("CARGO_PKG_VERSION"), &data_dir) {
        Ok(u) => u,
        Err(e) => {
            warn(format!("güncelleyici başlatılamadı: {e}"));
            let st = Status::Failed(error_text(&e));
            publish(st.clone(), None);
            return idle(&rx, st);
        }
    };
    let portable = updater.install_kind() == InstallKind::Portable;
    *lock(&sh.mode) = if portable {
        Mode::Portable
    } else {
        Mode::Installed
    };
    // Taşınabilir kopya güncelleme durumunu yazmaz: zamanlama yalnız bellekte.
    let mut policy = if portable {
        UpdatePolicy {
            auto_check: auto,
            auto_download: auto,
            ..UpdatePolicy::default()
        }
    } else {
        load_policy(&store, auto)
    };
    publish(Status::Idle, None);

    if !portable {
        match updater.resume_pending() {
            Ok(Some(inst)) => {
                let v = inst.version().to_string();
                *lock(&sh.pending) = Some(inst);
                publish(Status::Ready(v), Some(true));
            }
            Ok(None) => {}
            Err(e) => warn(format!("bekleyen güncelleme okunamadı: {e}")),
        }
        flowy_update::cleanup_stale_downloads(&data_dir);
        if let Some(c) = store.get::<String>(SETTING_CACHE) {
            updater.restore_cache(&c);
        }
    }

    let mut at_startup = true;
    loop {
        if !waiting {
            if policy.should_check(now_unix(), at_startup) && !installing() {
                run_check(&updater, &store, &mut policy, portable, false);
            }
            at_startup = false;
        }
        match rx.recv_timeout(TICK) {
            Ok(Cmd::SetupFinished) => waiting = false,
            Ok(Cmd::CheckNow) => run_check(&updater, &store, &mut policy, portable, true),
            Ok(Cmd::SetAuto(on)) => {
                // Ayar arayüz iş parçacığında kaydedildi; burada yalnız zamanlama güncellenir.
                policy.auto_check = on;
                policy.auto_download = on;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

#[cfg(target_os = "linux")]
fn worker(_: Store, _: PathBuf, rx: Receiver<Cmd>, auto: bool, mut waiting: bool) {
    let Some(sh) = SHARED.get() else { return };
    *lock(&sh.mode) = Mode::Portable;
    publish(Status::Idle, None);
    let mut policy = UpdatePolicy {
        auto_check: auto,
        auto_download: false,
        ..UpdatePolicy::default()
    };
    let mut startup = true;
    let mut manual = false;
    loop {
        if sh.cancel.is_cancelled() {
            return;
        }
        if manual || (!waiting && policy.should_check(now_unix(), startup)) {
            manual = false;
            startup = false;
            publish(Status::Checking, None);
            let result = Updater::appimage(env!("CARGO_PKG_VERSION"))
                .and_then(|updater| updater.check_appimage());
            policy.record_check(now_unix(), result.is_ok());
            let status = match result {
                Ok(CheckOutcome::NotYetAvailable { version }) => {
                    Status::PortableNewer(version.to_string())
                }
                Ok(CheckOutcome::UpToDate { latest: None }) => Status::NoRelease,
                Ok(_) => Status::UpToDate,
                Err(e) => Status::Failed(error_text(&e)),
            };
            publish(status, Some(true));
        }
        match rx.recv_timeout(TICK) {
            Ok(Cmd::SetupFinished) => waiting = false,
            Ok(Cmd::CheckNow) => manual = true,
            Ok(Cmd::SetAuto(on)) => policy.auto_check = on,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

/// Güncelleyici kullanılamıyorsa "Şimdi denetle"ye aynı durumu gösterir (ayarı arayüz kaydeder).
#[cfg(not(target_os = "linux"))]
fn idle(rx: &Receiver<Cmd>, status: Status) {
    while let Ok(cmd) = rx.recv() {
        if let Cmd::CheckNow = cmd {
            publish(status.clone(), None);
        }
    }
}

/// Kurulum başlatıldı ya da başlatılıyor: yeni denetim ve indirme yapılmaz. Yalnız indirilmiş
/// (bekleyen) bir kurulum denetimi engellemez; daha yeni sürüm çıkarsa o indirilir.
#[cfg(not(target_os = "linux"))]
fn installing() -> bool {
    SHARED.get().is_some_and(|sh| {
        lock(&sh.launched).is_some() || matches!(*lock(&sh.status), Status::Launching(_))
    })
}

/// Bulunan sürüm karşısında bekleyen kurulumla ne yapılacağı.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingAction {
    /// Bekleyen yok: indir.
    Download,
    /// Bekleyen aynı ya da daha yeni: yeniden indirme.
    Keep,
    /// Bekleyen daha eski: onu sil, yenisini indir.
    Replace,
}

pub fn pending_action(
    pending: Option<&flowy_update::Version>,
    found: &flowy_update::Version,
) -> PendingAction {
    match pending {
        None => PendingAction::Download,
        Some(p) if p >= found => PendingAction::Keep,
        Some(_) => PendingAction::Replace,
    }
}

/// Bekleyen kurulum varsa onun durumu ("hazır" ya da "kapanınca kurulacak").
#[cfg(not(target_os = "linux"))]
fn pending_status() -> Option<Status> {
    let sh = SHARED.get()?;
    let v = lock(&sh.pending).as_ref()?.version().to_string();
    Some(if sh.on_exit.load(Ordering::SeqCst) {
        Status::InstallOnExit(v)
    } else {
        Status::Ready(v)
    })
}

#[cfg(not(target_os = "linux"))]
fn run_check(
    updater: &Updater,
    store: &Store,
    policy: &mut UpdatePolicy,
    portable: bool,
    manual: bool,
) {
    let Some(sh) = SHARED.get() else { return };
    if sh.cancel.is_cancelled() {
        return;
    }
    if installing() {
        let st = lock(&sh.status).clone();
        publish(st, None);
        return;
    }
    let had_pending = pending_status();
    publish(Status::Checking, None);
    let result = updater.check();
    policy.record_check(now_unix(), result.is_ok());
    if !portable {
        if let Err(e) = save_policy(store, policy) {
            warn(format!("güncelleme zamanı kaydedilemedi: {e:#}"));
        }
        if let Some(c) = updater.cache_snapshot()
            && let Err(e) = store.set(SETTING_CACHE, &c)
        {
            warn(format!("güncelleme önbelleği kaydedilemedi: {e:#}"));
        }
    }
    let status = match result {
        Ok(CheckOutcome::UpToDate { latest: Some(_) }) => Status::UpToDate,
        Ok(CheckOutcome::UpToDate { latest: None }) => Status::NoRelease,
        Ok(CheckOutcome::NotYetAvailable { version }) => {
            Status::NotYetAvailable(version.to_string())
        }
        Ok(CheckOutcome::Deferred { version, .. }) => Status::Deferred(version.to_string()),
        Ok(CheckOutcome::Available(info)) => {
            set_notes(&info.notes);
            if portable {
                Status::PortableNewer(info.version.to_string())
            } else {
                // Otomatik açıkken ya da kullanıcı "Şimdi denetle" dediğinde indirilir;
                // otomatik kapalıyken kendiliğinden denetim zaten yapılmaz.
                debug_assert!(policy.auto_download || manual);
                let pending_version = lock(&sh.pending).as_ref().map(|i| i.version().clone());
                match pending_action(pending_version.as_ref(), &info.version) {
                    PendingAction::Keep => had_pending.unwrap_or(Status::UpToDate),
                    action => {
                        if action == PendingAction::Replace {
                            let old = lock(&sh.pending).take();
                            if let Some(old) = old {
                                old.discard();
                            }
                            publish(Status::Checking, Some(false));
                        }
                        return download(updater, &info);
                    }
                }
            }
        }
        Err(UpdateError::KeyNotConfigured) => Status::NotConfigured,
        Err(e) => {
            warn(format!("güncelleme denetimi başarısız: {e}"));
            Status::Failed(error_text(&e))
        }
    };
    // Bekleyen kurulum hâlâ duruyorsa durum satırı onu göstersin (hata metni hariç).
    let status = match (&status, pending_status()) {
        (Status::Failed(_), _) | (_, None) => status,
        (_, Some(p)) => p,
    };
    publish(status, None);
}

#[cfg(not(target_os = "linux"))]
fn download(updater: &Updater, info: &UpdateInfo) {
    let Some(sh) = SHARED.get() else { return };
    let version = info.version.to_string();
    let mut last = u8::MAX;
    let result = updater.download(info, &sh.cancel, |ev| match ev {
        DownloadEvent::Downloading { downloaded, total } => {
            let percent = downloaded
                .saturating_mul(100)
                .checked_div(total)
                .map_or(0, |p| p.min(100) as u8);
            if percent != last {
                last = percent;
                publish(
                    Status::Downloading {
                        version: version.clone(),
                        percent,
                    },
                    None,
                );
            }
        }
        DownloadEvent::Verifying => publish(Status::Verifying(version.clone()), None),
    });
    match result {
        Ok(inst) => {
            *lock(&sh.pending) = Some(inst);
            // "Kapatınca kur" seçiliyse yeni sürüm de kapanışta kurulur; bildirim gerekmez.
            let on_exit = sh.on_exit.load(Ordering::SeqCst);
            let status = pending_status().unwrap_or(Status::Ready(version));
            publish(status, Some(!on_exit));
        }
        Err(UpdateError::Cancelled) => {}
        Err(e) => {
            warn(format!("güncelleme indirilemedi: {e}"));
            publish(Status::Failed(error_text(&e)), None);
        }
    }
}

// --- Ekran görüntüsü kipi ---

/// `--demo-update <ad>`: ağa çıkmadan bir durumu gösterir (yalnız ekran görüntüsü için).
fn demo_state() -> Option<(Mode, Status, &'static str)> {
    // Yalnız geliştirme derlemesinde; dağıtımda yok sayılır.
    if cfg!(not(debug_assertions)) {
        return None;
    }
    let args: Vec<String> = std::env::args().collect();
    let name = args
        .iter()
        .position(|a| a == DEMO_FLAG)
        .and_then(|i| args.get(i + 1))?;
    const NOTES: &str = "Bu bir örnek sürüm notudur (ekran görüntüsü kipi).\n\n- Arama daha hızlı\n- Ayarlar'a Güncellemeler bölümü eklendi";
    let v = "0.2.0".to_string();
    Some(match name.as_str() {
        "downloading" => (
            Mode::Installed,
            Status::Downloading {
                version: v,
                percent: 42,
            },
            "",
        ),
        "ready" => (Mode::Installed, Status::Ready(v), NOTES),
        "portable" => (Mode::Portable, Status::PortableNewer(v), NOTES),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_setup_defers_automatic_checks_until_ready_or_finished() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = AppWindow::new().unwrap();
        slint::select_bundled_translation("tr").unwrap();
        let setup = ui.global::<crate::SetupState>();
        setup.set_waiting(true);
        assert!(waiting_for_setup(&ui));
        setup.set_waiting(false);
        setup.set_fresh(true);
        setup.set_active(true);
        assert!(waiting_for_setup(&ui));
        setup.set_active(false);
        assert!(!waiting_for_setup(&ui));
        setup.set_fresh(false);
        setup.set_active(true);
        assert!(!waiting_for_setup(&ui));
    }

    #[test]
    fn status_texts_are_turkish_and_formatted() {
        assert_eq!(status_text(&Status::Checking), "Denetleniyor…");
        assert_eq!(status_text(&Status::UpToDate), "Güncelsin.");
        assert!(status_text(&Status::NoRelease).starts_with("Güncelsin."));
        assert_eq!(
            status_text(&Status::Downloading {
                version: "1.2.3".into(),
                percent: 7
            }),
            "1.2.3 indiriliyor %7"
        );
        assert_eq!(
            status_text(&Status::Ready("1.2.3".into())),
            "1.2.3 kurulmaya hazır."
        );
        assert_eq!(status_text(&Status::Failed("x".into())), "x");
        assert_eq!(mode_hint(Mode::Portable), PORTABLE_TEXT);
    }

    #[test]
    fn errors_hide_server_detail() {
        let net = error_text(&UpdateError::Network(
            "error sending request for url (https://api.github.com/...)".into(),
        ));
        assert!(!net.contains("http") && !net.contains("request"));
        let meta = error_text(&UpdateError::InvalidMetadata(
            "expected value at line 1".into(),
        ));
        assert!(!meta.contains("line"));
        assert!(error_text(&UpdateError::HttpStatus(502)).contains("HTTP 502"));
        let rl = error_text(&UpdateError::RateLimited {
            reset_unix: None,
            retry_after_secs: None,
        });
        assert!(rl.contains("daha sonra"));
        assert_eq!(
            error_text(&UpdateError::PortableUnsupported),
            UpdateError::PortableUnsupported.to_string()
        );
    }

    #[test]
    fn notes_are_capped_by_chars() {
        assert_eq!(notes_text("  merhaba \n"), "merhaba");
        let long = "ş".repeat(NOTES_MAX_CHARS + 50);
        let out = notes_text(&long);
        assert_eq!(out.chars().count(), NOTES_MAX_CHARS + 1);
        assert!(out.ends_with('…'));
        let exact = "a".repeat(NOTES_MAX_CHARS);
        assert_eq!(notes_text(&exact), exact);
    }

    #[test]
    fn view_flags() {
        let v = view(&Status::Checking, Mode::Installed, false, false);
        assert!(v.busy && !v.ready);
        let v = view(&Status::Ready("1.0.1".into()), Mode::Installed, true, false);
        assert!(!v.busy && v.ready);
        // Taşınabilir ya da yapılandırılmamış kopyada kurulum düğmesi yok.
        let v = view(&Status::Ready("1.0.1".into()), Mode::Portable, true, false);
        assert!(!v.ready);
        let v = view(
            &Status::Launching("1.0.1".into()),
            Mode::Installed,
            true,
            false,
        );
        assert!(v.busy && !v.ready);
        // Kurulum hatasında kurulum geri saklanır: düğmeler kalır.
        let v = view(&Status::Failed("x".into()), Mode::Installed, true, false);
        assert!(v.ready && !v.busy);
        assert_eq!(
            view(&Status::Idle, Mode::NotConfigured, false, false).hint,
            mode_hint(Mode::NotConfigured)
        );
    }

    #[test]
    fn settings_round_trip() {
        let st = Store::open_in_memory().unwrap();
        assert!(load_auto(&st), "varsayılan açık");
        st.set(AUTO_KEY, &false).unwrap();
        assert!(!load_auto(&st));
        let p = load_policy(&st, false);
        assert!(!p.auto_check && !p.auto_download);
        assert_eq!(p.last_check_unix, None);
        assert_eq!(p.failed_checks, 0);

        let mut p = load_policy(&st, true);
        p.record_check(1_000, false);
        p.record_check(2_000, false);
        save_policy(&st, &p).unwrap();
        let back = load_policy(&st, true);
        assert_eq!(back.last_check_unix, Some(2_000));
        assert_eq!(back.failed_checks, 2);
        assert!(back.auto_check && back.auto_download);
    }

    #[test]
    fn newer_release_replaces_older_pending() {
        use flowy_update::Version;
        let v = |s: &str| Version::parse(s).unwrap();
        assert_eq!(pending_action(None, &v("0.1.1")), PendingAction::Download);
        assert_eq!(
            pending_action(Some(&v("0.1.1")), &v("0.1.1")),
            PendingAction::Keep
        );
        assert_eq!(
            pending_action(Some(&v("0.1.2")), &v("0.1.1")),
            PendingAction::Keep
        );
        assert_eq!(
            pending_action(Some(&v("0.1.1")), &v("0.2.0")),
            PendingAction::Replace
        );
    }

    #[test]
    fn update_dir_follows_override() {
        let local = PathBuf::from("L:/local");
        assert_eq!(update_dir(None, &local), PathBuf::from("L:/local/Flowy"));
        assert_eq!(
            update_dir(Some(PathBuf::from("X:/tmp/f")), &local),
            PathBuf::from("X:/tmp/f")
        );
    }
}
