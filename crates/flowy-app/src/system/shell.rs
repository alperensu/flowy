//! Bildirim alanı simgesi, tepsiye küçültme, genel kısayollar ve pencere durumu izleme.
//! Hepsi tek bir pencere alt sınıfında (SetWindowSubclass) çalışır; ileti işleme UI
//! iş parçacığındadır ve ağır işler olay döngüsüne bırakılır.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use flowy_app::i18n::{t, tf};
use flowy_app::window::{
    HOTKEY_MODIFIERS, HOTKEYS, HotkeyAction, NavDirection, hotkey_for_id, nav_from_appcommand,
    nav_from_xbutton,
};
use flowy_app::{keys, warn};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey,
};
use windows::Win32::UI::Shell::{
    DefSubclassProc, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NIM_SETVERSION, NOTIFYICON_VERSION_4, NOTIFYICONDATAW, RemoveWindowSubclass,
    SetWindowSubclass, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyIcon, DestroyMenu, GetCursorPos, GetSystemMetrics,
    GetWindowThreadProcessId, HICON, IDI_APPLICATION, IMAGE_ICON, IsIconic, IsWindow,
    LR_DEFAULTCOLOR, LoadIconW, LoadImageW, MF_GRAYED, MF_SEPARATOR, MF_STRING, PostMessageW,
    RegisterWindowMessageW, SM_CXSMICON, SM_CYSMICON, SW_HIDE, SW_RESTORE, SW_SHOW,
    SetForegroundWindow, ShowWindow, TPM_BOTTOMALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    TrackPopupMenu, WM_ACTIVATE, WM_ACTIVATEAPP, WM_APPCOMMAND, WM_CLIPBOARDUPDATE, WM_CLOSE,
    WM_CONTEXTMENU, WM_DISPLAYCHANGE, WM_ENDSESSION, WM_HOTKEY, WM_LBUTTONUP, WM_NCDESTROY,
    WM_NULL, WM_QUERYENDSESSION, WM_RBUTTONUP, WM_SHOWWINDOW, WM_SIZE, WM_WINDOWPOSCHANGED,
    WM_XBUTTONDOWN, WM_XBUTTONUP,
};
use windows::core::{PCWSTR, w};

use super::{Action, placement, spotify, with_integration};

const SUBCLASS_ID: usize = 2;
const TRAY_UID: u32 = 1;
const WM_TRAY: u32 = 0x8000 + 0x31; // WM_APP + 0x31
const NIN_SELECT: u32 = 0x400;
const NIN_KEYSELECT: u32 = 0x401;
const VOLUME_STEP: f32 = 0.05;

static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
/// Ana pencere (ikinci başlatma etkinleştirmesi için); 0 = henüz yok.
static MAIN_HWND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
/// Etkinleştirme istendi ama henüz uygulanmadı.
pub(super) static ACTIVATE_PENDING: AtomicBool = AtomicBool::new(false);
/// Bildirim alanı simgesi gerçekten eklendi (yoksa pencere asla gizlenmez).
static TRAY_OK: AtomicBool = AtomicBool::new(false);
static MENU_OPEN: AtomicBool = AtomicBool::new(false);
/// Oturum kapanıyor: WM_CLOSE tepsiye gizlemesin.
static ENDING: AtomicBool = AtomicBool::new(false);
static HOTKEY_REPORTED: AtomicBool = AtomicBool::new(false);
static NOTICE_SHOWN: AtomicBool = AtomicBool::new(false);

pub(super) fn set_notice_shown(shown: bool) {
    NOTICE_SHOWN.store(shown, Ordering::Relaxed);
}

pub(super) struct Shell {
    hwnd: HWND,
    icon: Option<(HICON, bool)>, // (simge, bize ait mi)
    tip: String,
    registered: [bool; HOTKEYS.len()],
    subclassed: bool,
}

fn utf16<const N: usize>(s: &str) -> [u16; N] {
    let mut out = [0u16; N];
    for (dst, unit) in out.iter_mut().take(N - 1).zip(s.encode_utf16()) {
        *dst = unit;
    }
    out
}

fn load_icon() -> Option<(HICON, bool)> {
    // SAFETY: kaynak simgesi (exe, kimlik 1) yüklenir; başarısızsa paylaşılan sistem simgesi.
    unsafe {
        if let Ok(module) = GetModuleHandleW(None)
            && let Ok(handle) = LoadImageW(
                Some(module.into()),
                PCWSTR(std::ptr::without_provenance::<u16>(1)),
                IMAGE_ICON,
                GetSystemMetrics(SM_CXSMICON),
                GetSystemMetrics(SM_CYSMICON),
                LR_DEFAULTCOLOR,
            )
            && !handle.is_invalid()
        {
            return Some((HICON(handle.0), true));
        }
        LoadIconW(None, IDI_APPLICATION).ok().map(|i| (i, false))
    }
}

impl Shell {
    pub(super) fn is_subclassed(&self) -> bool {
        self.subclassed
    }

    pub(super) fn new(hwnd: HWND) -> Self {
        // SAFETY: sabit, NUL sonlu ileti adı.
        let created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
        TASKBAR_CREATED.store(created, Ordering::Relaxed);
        // SAFETY: pencereyi oluşturan iş parçacığındayız; alt sınıf veri taşımaz (refdata 0).
        let subclassed =
            unsafe { SetWindowSubclass(hwnd, Some(subclass), SUBCLASS_ID, 0) }.as_bool();
        if !subclassed {
            warn("tepsi ve kısayollar için pencere kancası kurulamadı");
        }
        let mut shell = Self {
            hwnd,
            icon: load_icon(),
            tip: "Flowy".into(),
            registered: [false; HOTKEYS.len()],
            subclassed,
        };
        if subclassed {
            shell.add_tray();
        }
        placement::track(hwnd);
        MAIN_HWND.store(hwnd.0 as isize, Ordering::Relaxed);
        post(apply_pending_activation);
        shell
    }

    fn data(&self, flags: windows::Win32::UI::Shell::NOTIFY_ICON_DATA_FLAGS) -> NOTIFYICONDATAW {
        // SAFETY: NOTIFYICONDATAW düz veri; sıfırlanmış hâli geçerlidir.
        let mut d: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        d.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        d.hWnd = self.hwnd;
        d.uID = TRAY_UID;
        d.uFlags = flags;
        d
    }

    fn add_tray(&mut self) {
        let mut d = self.data(NIF_MESSAGE | NIF_ICON | NIF_TIP);
        d.uCallbackMessage = WM_TRAY;
        if let Some((icon, _)) = self.icon {
            d.hIcon = icon;
        }
        d.szTip = utf16(&self.tip);
        // SAFETY: geçerli NOTIFYICONDATAW. Simge zaten varsa (TaskbarCreated başka nedenle
        // yayınlandıysa) önce sil; başarısızlık yok sayılır. Ekleme olmazsa değiştirmeyi dene.
        let ok = unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &d);
            Shell_NotifyIconW(NIM_ADD, &d).as_bool() || Shell_NotifyIconW(NIM_MODIFY, &d).as_bool()
        };
        if ok {
            let mut v = self.data(windows::Win32::UI::Shell::NOTIFY_ICON_DATA_FLAGS(0));
            v.Anonymous.uVersion = NOTIFYICON_VERSION_4;
            // SAFETY: geçerli NOTIFYICONDATAW.
            let _ = unsafe { Shell_NotifyIconW(NIM_SETVERSION, &v) };
        } else {
            warn("bildirim alanı simgesi eklenemedi");
        }
        TRAY_OK.store(ok, Ordering::Relaxed);
    }

    /// Explorer yeniden başlayınca simgeyi yeniden ekler.
    pub(super) fn readd_tray(&mut self) {
        self.add_tray();
    }

    pub(super) fn set_tooltip(&mut self, tip: &str) {
        if self.tip == tip {
            return;
        }
        self.tip = tip.to_string();
        if !TRAY_OK.load(Ordering::Relaxed) {
            return;
        }
        let mut d = self.data(NIF_TIP);
        d.szTip = utf16(tip);
        // SAFETY: geçerli NOTIFYICONDATAW.
        if !unsafe { Shell_NotifyIconW(NIM_MODIFY, &d) }.as_bool() {
            warn("bildirim alanı ipucu güncellenemedi");
        }
    }

    fn balloon(&self, title: &str, text: &str) {
        if !TRAY_OK.load(Ordering::Relaxed) {
            return;
        }
        let mut d = self.data(NIF_INFO);
        d.szInfoTitle = utf16(title);
        d.szInfo = utf16(text);
        d.dwInfoFlags = NIIF_INFO;
        // SAFETY: geçerli NOTIFYICONDATAW.
        let _ = unsafe { Shell_NotifyIconW(NIM_MODIFY, &d) };
    }

    /// Genel kısayolları kaydeder/kaldırır. Kaydedilemeyenler (başka uygulama kullanıyor)
    /// oturum başına bir kez Türkçe bildirilir.
    pub(super) fn set_hotkeys(&mut self, enabled: bool) {
        let mut failed = Vec::new();
        for (i, hk) in HOTKEYS.iter().enumerate() {
            if enabled && !self.registered[i] {
                let mut mods = HOT_KEY_MODIFIERS(HOTKEY_MODIFIERS);
                if !hk.repeat {
                    mods |= MOD_NOREPEAT;
                }
                // SAFETY: geçerli HWND, sabit kimlik ve tuş.
                match unsafe { RegisterHotKey(Some(self.hwnd), hk.id, mods, hk.vk) } {
                    Ok(()) => self.registered[i] = true,
                    Err(_) => failed.push(t(hk.label)),
                }
            } else if !enabled && self.registered[i] {
                // SAFETY: bu pencereye kaydettiğimiz kimlik.
                let _ = unsafe { UnregisterHotKey(Some(self.hwnd), hk.id) };
                self.registered[i] = false;
            }
        }
        if !failed.is_empty() && !HOTKEY_REPORTED.swap(true, Ordering::Relaxed) {
            let msg = tf(
                "Bazı genel kısayollar başka bir uygulama tarafından kullanıldığı için kaydedilemedi: {keys}",
                &[("keys", &failed.join(", "))],
            );
            warn(&msg);
            flowy_app::bridge::post(move |sh| sh.show_toast(&msg));
        }
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        self.set_hotkeys(false);
        TRAY_OK.store(false, Ordering::Relaxed);
        let d = self.data(windows::Win32::UI::Shell::NOTIFY_ICON_DATA_FLAGS(0));
        // SAFETY: bu pencereye ait simge; yoksa çağrı zararsızca başarısız olur.
        let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &d) };
        if self.subclassed {
            // SAFETY: aynı iş parçacığı ve aynı (işlev, kimlik) çifti; pencere yoksa başarısız olur.
            let _ = unsafe { RemoveWindowSubclass(self.hwnd, Some(subclass), SUBCLASS_ID) };
        }
        if let Some((icon, true)) = self.icon.take() {
            // SAFETY: LoadImageW ile yüklediğimiz paylaşımsız simge.
            let _ = unsafe { DestroyIcon(icon) };
        }
    }
}

unsafe extern "system" fn subclass(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    let handled = std::panic::catch_unwind(|| handle(hwnd, msg, wparam, lparam));
    match handled {
        Ok(Some(result)) => return result,
        Ok(None) => {}
        Err(_) => {
            let _ = std::panic::catch_unwind(|| warn("tepsi iletisi işlenemedi"));
        }
    }
    // SAFETY: işlenmeyen iletiler zincirdeki sonraki yordama gider.
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

/// Bu ileti pencereyi gizliyor, küçültüyor ya da kapatıyor mu (pano dinlemesi biter).
fn hides_window(msg: u32, wparam: usize) -> bool {
    const SIZE_MINIMIZED: usize = 1;
    msg == WM_CLOSE
        || (msg == WM_SHOWWINDOW && wparam == 0)
        || (msg == WM_SIZE && wparam == SIZE_MINIMIZED)
}

fn handle(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    if hides_window(msg, wparam.0) {
        spotify::window_hidden();
    }
    match msg {
        WM_WINDOWPOSCHANGED | WM_SIZE => {
            placement::track(hwnd);
            if msg == WM_SIZE {
                post(spotify::refresh_detection);
            }
            None
        }
        WM_ACTIVATE | WM_SHOWWINDOW => {
            if msg == WM_SHOWWINDOW {
                // Tepsiye gizleme de küçültme gibi sayılır (Resized gelmez): arka plan
                // yoklamaları (Bağlantılar durumu, geçişler) dursun, geri gelince sürsün.
                // SAFETY: yalnız sorgu; geçerli HWND.
                let iconic = unsafe { IsIconic(hwnd) }.as_bool();
                let hidden = wparam.0 == 0 || iconic;
                flowy_app::bridge::post(move |sh| sh.set_minimized(hidden));
            }
            post(spotify::refresh_detection);
            None
        }
        WM_ACTIVATEAPP => {
            // Odak bilgisi kendi iletimizden gelir (algılayıcıya bağlı değil).
            let active = wparam.0 != 0;
            post(move || super::game::own_focus(active));
            None
        }
        WM_CLIPBOARDUPDATE => {
            spotify::queue_clipboard_update();
            None
        }
        WM_DISPLAYCHANGE => {
            // Çözünürlük/ekran değişti: tam ekran kararı yeniden verilir.
            post(super::game::evaluate);
            None
        }
        WM_NCDESTROY => {
            spotify::uninstall();
            // Pencere ölüyor: kayıtları bırak (Drop yeniden denerse zararsızdır).
            // SAFETY: aynı iş parçacığı.
            unsafe {
                let _ = RemoveWindowSubclass(hwnd, Some(subclass), SUBCLASS_ID);
            }
            None
        }
        WM_QUERYENDSESSION => {
            ENDING.store(true, Ordering::Relaxed);
            placement::save_registered();
            None
        }
        WM_ENDSESSION => {
            if wparam.0 != 0 {
                placement::save_registered();
            } else {
                ENDING.store(false, Ordering::Relaxed);
            }
            None
        }
        WM_CLOSE
            if flowy_app::window::close_to_tray()
                && TRAY_OK.load(Ordering::Relaxed)
                && !ENDING.load(Ordering::Relaxed) =>
        {
            // SAFETY: geçerli HWND.
            unsafe {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            // Tepsideki pencere görünmez: ortam hareketi ve ritim nabzı durur.
            post(|| flowy_app::bridge::with_shell(|sh| sh.set_minimized(true)));
            post(first_time_notice);
            Some(LRESULT(0))
        }
        // Fare yan tuşları (XBUTTON1 geri, XBUTTON2 ileri). winit bu iletiyi tüketir ve
        // DefWindowProc'a vermez; WM_APPCOMMAND'a dönüşemediği için burada yakalanır.
        WM_XBUTTONUP | WM_XBUTTONDOWN => {
            let dir = nav_from_xbutton(wparam.0)?;
            if msg == WM_XBUTTONUP {
                post(move || run_nav(dir));
            }
            Some(LRESULT(1))
        }
        // Klavyedeki tarayıcı geri/ileri tuşları ve yan tuşu APPCOMMAND olarak gönderen aygıtlar.
        WM_APPCOMMAND => {
            let dir = nav_from_appcommand(lparam.0)?;
            post(move || run_nav(dir));
            Some(LRESULT(1))
        }
        WM_HOTKEY => {
            let hk = hotkey_for_id(wparam.0 as i32)?;
            post(move || run_hotkey(hk.action));
            Some(LRESULT(0))
        }
        WM_TRAY => {
            // NOTIFYICON_VERSION_4: LOWORD(lParam) olay, HIWORD(lParam) simge kimliği.
            if ((lparam.0 >> 16) & 0xffff) as u32 != TRAY_UID {
                return Some(LRESULT(0));
            }
            let raw = hwnd.0 as isize;
            match (lparam.0 & 0xffff) as u32 {
                WM_LBUTTONUP | NIN_SELECT | NIN_KEYSELECT => post(move || restore(HWND(raw as _))),
                WM_RBUTTONUP | WM_CONTEXTMENU => post(move || show_menu(HWND(raw as _))),
                _ => {}
            }
            Some(LRESULT(0))
        }
        m if m != 0 && m == TASKBAR_CREATED.load(Ordering::Relaxed) => {
            post(|| with_integration(|i| i.readd_tray()));
            None
        }
        _ => None,
    }
}

/// Pencereye WM_CLOSE kuyruğa atar (özel kapat düğmesi); `handle` aynı politikayı uygular.
pub(super) fn post_close(hwnd: HWND) -> bool {
    // SAFETY: HWND bu sürece ait ana pencere; başarısızlık `Err` döner.
    unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) }.is_ok()
}

fn post(f: impl FnOnce() + Send + 'static) {
    let _ = slint::invoke_from_event_loop(f);
}

fn first_time_notice() {
    if NOTICE_SHOWN.swap(true, Ordering::Relaxed) {
        return;
    }
    with_integration(|i| {
        if let Some(shell) = &i.shell {
            shell.balloon(
                t("Flowy arka planda çalışıyor"),
                t("Pencere tepsiye küçültüldü. Geri açmak için simgeye tıkla; kapatmak için sağ tıklayıp Çıkış'ı seç."),
            );
        }
        if let Some(tx) = &i.persist {
            super::persist_bool(tx, keys::TRAY_NOTICE_SHOWN, true);
        }
    });
}

/// İkinci başlatma isteği bekliyorsa ana pencereyi gösterir (pencere hazır değilse bekler).
pub(super) fn apply_pending_activation() {
    let raw = MAIN_HWND.load(Ordering::Relaxed);
    if raw != 0 && ACTIVATE_PENDING.swap(false, Ordering::Relaxed) {
        restore(HWND(raw as _));
    }
}

/// Pencereyi koşulsuz gösterir ve öne alır (tepsiye küçültülmüşse geri getirir). Discord "Katıl"
/// gibi kullanıcının açıkça başlattığı eylemler içindir; UI iş parçacığından çağrılır.
pub(crate) fn show_main_window() {
    let raw = MAIN_HWND.load(Ordering::Relaxed);
    if raw != 0 {
        restore(HWND(raw as _));
    } else {
        // Pencere henüz yok (erken başlangıç): hazır olunca öne alınır.
        ACTIVATE_PENDING.store(true, Ordering::Relaxed);
    }
}

/// HWND bu sürecin canlı penceresi mi (ertelenen tutamaç yeniden kullanılmış olabilir).
fn owned_window(hwnd: HWND) -> bool {
    let mut pid = 0u32;
    // SAFETY: yalnız sorgu; geçersiz HWND için 0 döner.
    unsafe {
        IsWindow(Some(hwnd)).as_bool()
            && GetWindowThreadProcessId(hwnd, Some(&mut pid)) != 0
            && pid == std::process::id()
    }
}

pub(super) fn restore(hwnd: HWND) {
    // SAFETY: HWND ertelenmiş çağrıda ölmüş olabilir; IsWindow ile doğrulanır.
    unsafe {
        if !owned_window(hwnd) {
            return;
        }
        let _ = ShowWindow(hwnd, SW_SHOW);
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
    }
    post(|| flowy_app::bridge::with_shell(|sh| sh.set_minimized(false)));
}

fn run_hotkey(action: HotkeyAction) {
    match action {
        HotkeyAction::PlayPause => with_integration(|i| i.command(Action::Toggle)),
        HotkeyAction::Next => with_integration(|i| i.command(Action::Next)),
        HotkeyAction::Previous => with_integration(|i| i.command(Action::Previous)),
        HotkeyAction::VolumeUp => nudge_volume(VOLUME_STEP),
        HotkeyAction::VolumeDown => nudge_volume(-VOLUME_STEP),
    }
}

/// Geri/ileri komutu; Slint'in `go-back`/`go-forward` geri çağrıları yönlendirmeyi yürütür.
fn run_nav(dir: NavDirection) {
    use crate::AppState;
    use slint::ComponentHandle;
    let Some(ui) = crate::sh_ui() else { return };
    let state = ui.global::<AppState>();
    let modal = ui.global::<flowy_app::ModalState>().get_open();
    match dir {
        NavDirection::Back if nav_allowed(modal, state.get_can_go_back()) => state.invoke_go_back(),
        NavDirection::Forward if nav_allowed(modal, state.get_can_go_forward()) => {
            state.invoke_go_forward()
        }
        _ => {}
    }
}

/// Fare yan tuşu ve APPCOMMAND gezintisi Alt+←/→ ile aynı geçide tabidir: modal açıkken
/// (palet, menü, iletişim, aktarma) sayfa arkada değişmez.
fn nav_allowed(modal_open: bool, can_go: bool) -> bool {
    !modal_open && can_go
}

fn nudge_volume(delta: f32) {
    use crate::AppState;
    use slint::ComponentHandle;
    let Some(ui) = crate::sh_ui() else { return };
    let state = ui.global::<AppState>();
    let v = (state.get_volume() + delta).clamp(0.0, 1.0);
    state.invoke_set_volume(v);
    state.invoke_commit_volume(v);
}

const ID_TOGGLE: usize = 1;
const ID_NEXT: usize = 2;
const ID_PREV: usize = 3;
const ID_SHOW: usize = 4;
const ID_QUIT: usize = 5;
const ID_MINI: usize = 6;

fn show_menu(hwnd: HWND) {
    if MENU_OPEN.swap(true, Ordering::Relaxed) {
        return;
    }
    let (playing, has_track) = {
        let mut state = (false, false);
        with_integration(|i| state = i.tray_state());
        state
    };
    // SAFETY: menü bu işlevde oluşturulup yok edilir; HWND ertelenmişti, IsWindow ile doğrulanır.
    unsafe {
        if !owned_window(hwnd) {
            MENU_OPEN.store(false, Ordering::Relaxed);
            return;
        }
        if let Ok(menu) = CreatePopupMenu() {
            let gray = if has_track {
                MF_STRING
            } else {
                MF_STRING | MF_GRAYED
            };
            let append = |flags, id, label: &str| {
                let wide: Vec<u16> = label.encode_utf16().chain([0]).collect();
                let _ = AppendMenuW(menu, flags, id, PCWSTR(wide.as_ptr()));
            };
            append(
                gray,
                ID_TOGGLE,
                if playing { t("Duraklat") } else { t("Oynat") },
            );
            append(gray, ID_NEXT, t("Sonraki"));
            append(gray, ID_PREV, t("Önceki"));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            append(MF_STRING, ID_MINI, t("Mini oynatıcı"));
            append(MF_STRING, ID_SHOW, t("Flowy'yi göster"));
            append(MF_STRING, ID_QUIT, t("Çıkış"));
            let mut at = POINT::default();
            let _ = GetCursorPos(&mut at);
            // Menünün dışına tıklayınca kapanması için pencere öne alınmalı.
            let _ = SetForegroundWindow(hwnd);
            let cmd = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN,
                at.x,
                at.y,
                None,
                hwnd,
                None,
            );
            let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(menu);
            match cmd.0 as usize {
                ID_TOGGLE => with_integration(|i| i.command(Action::Toggle)),
                ID_NEXT => with_integration(|i| i.command(Action::Next)),
                ID_PREV => with_integration(|i| i.command(Action::Previous)),
                ID_MINI => post(|| {
                    use slint::ComponentHandle;
                    if let Some(ui) = crate::sh_ui() {
                        ui.global::<flowy_app::AppState>().invoke_toggle_mini();
                    }
                }),
                ID_SHOW => restore(hwnd),
                ID_QUIT => {
                    let _ = slint::quit_event_loop();
                }
                _ => {}
            }
        }
    }
    MENU_OPEN.store(false, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_hiding_or_minimizing_ends_clipboard_listening() {
        assert!(hides_window(WM_CLOSE, 0));
        assert!(hides_window(WM_SHOWWINDOW, 0));
        assert!(hides_window(WM_SIZE, 1));
        assert!(!hides_window(WM_SHOWWINDOW, 1));
        assert!(!hides_window(WM_SIZE, 0));
        assert!(!hides_window(WM_CLIPBOARDUPDATE, 0));
    }

    #[test]
    fn nav_is_blocked_while_a_modal_is_open() {
        assert!(nav_allowed(false, true));
        assert!(!nav_allowed(true, true));
        assert!(!nav_allowed(false, false));
    }
}
