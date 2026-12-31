//! Windows 11 Mica/Acrylic pencere zemini (window-vibrancy). Pencere ancak olay döngüsü
//! başladıktan sonra var olduğundan uygulama bir `Timer` ile denenir.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use slint::ComponentHandle;
#[cfg(not(target_os = "android"))]
use slint::winit_030::WinitWindowAccessor;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Backdrop {
    #[default]
    None,
    Mica,
    Acrylic,
}

impl Backdrop {
    /// Ayar değeri: `"mica"`, `"acrylic"`, diğer her şey `None`.
    pub fn parse(s: &str) -> Backdrop {
        match s {
            "mica" => Backdrop::Mica,
            "acrylic" => Backdrop::Acrylic,
            _ => Backdrop::None,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum BackdropResult {
    Applied,
    /// winit penceresi henüz yok; daha sonra yeniden denenmeli.
    NotReady,
    Failed(String),
}

#[cfg(windows)]
pub fn win32_hwnd(window: &slint::Window) -> Option<windows::Win32::Foundation::HWND> {
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::Foundation::HWND;

    window.with_winit_window(|w| match w.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(HWND(h.hwnd.get() as _)),
        _ => None,
    })?
}

/// Ana pencereyi öne getirir: tepsiye küçültülmüşse gösterir, simge durumundaysa geri yükler.
#[cfg(windows)]
pub fn show_main(window: &slint::Window) {
    use windows::Win32::UI::WindowsAndMessaging::{
        IsIconic, SW_RESTORE, SW_SHOW, SetForegroundWindow, ShowWindow,
    };
    let Some(hwnd) = win32_hwnd(window) else {
        return;
    };
    // SAFETY: HWND bu sürecin ana penceresi, UI iş parçacığında.
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
    }
    // `SW_SHOW` boyutu değiştirmediği için `Resized` gelmez: tepsiye gizlenirken yazılan
    // "simge durumunda" bayrağı burada sıfırlanmazsa animasyonlar ve zemin zamanlayıcıları durur.
    crate::bridge::with_shell(|sh| sh.set_minimized(false));
}

#[cfg(not(windows))]
pub fn show_main(window: &slint::Window) {
    window.set_minimized(false);
    #[cfg(target_os = "linux")]
    window.with_winit_window(|w| w.focus_window());
    crate::bridge::with_shell(|sh| sh.set_minimized(false));
}

/// Zemin efektini uygular. Pencere arka planı (Slint `Settings.backdrop-active`) gösterimden
/// önce saydam yapılmış olmalıdır.
#[cfg(target_os = "android")]
pub fn apply_backdrop(_window: &slint::Window, _kind: Backdrop) -> BackdropResult {
    // Android'de pencere zemini efekti yok.
    BackdropResult::Applied
}

#[cfg(not(target_os = "android"))]
pub fn apply_backdrop(window: &slint::Window, kind: Backdrop) -> BackdropResult {
    if !window.has_winit_window() {
        return BackdropResult::NotReady;
    }
    hide_caption_brand(window);
    if kind == Backdrop::None {
        return BackdropResult::Applied;
    }
    let res = window.with_winit_window(|w| {
        #[cfg(target_os = "windows")]
        {
            match kind {
                Backdrop::Mica => window_vibrancy::apply_mica(w, Some(true)),
                Backdrop::Acrylic => window_vibrancy::apply_acrylic(w, Some((14, 15, 19, 140))),
                Backdrop::None => Ok(()),
            }
            .map_err(|e| e.to_string())
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = w;
            Err("bu işletim sisteminde desteklenmiyor".to_string())
        }
    });
    match res {
        Some(Ok(())) => BackdropResult::Applied,
        Some(Err(e)) => BackdropResult::Failed(e),
        None => BackdropResult::NotReady,
    }
}

/// Çalışan pencerede zemini değiştirir (yeniden başlatma gerekmez): önce DWM sistem zemini
/// (`DWMWA_SYSTEMBACKDROP_TYPE`, winit `set_system_backdrop`) ayarlanır; Mica/Acrylic için
/// window-vibrancy yedek yoluyla desteklenmeyen Windows sürümü de saptanır. Pencere saydam
/// oluşturulmuş olmalıdır (`Settings.backdrop-active` başlangıçta açıktır).
#[cfg(target_os = "windows")]
pub fn apply_backdrop_live(window: &slint::Window, kind: Backdrop) -> BackdropResult {
    use slint::winit_030::winit::platform::windows::{BackdropType, WindowExtWindows};
    if !window.has_winit_window() {
        return BackdropResult::NotReady;
    }
    let dwm = match kind {
        Backdrop::None => BackdropType::None,
        Backdrop::Mica => BackdropType::MainWindow,
        Backdrop::Acrylic => BackdropType::TransientWindow,
    };
    window.with_winit_window(|w| w.set_system_backdrop(dwm));
    if kind == Backdrop::None {
        // Eski yedek efekt (window-vibrancy) açılışta uygulanmış olabilir.
        window.with_winit_window(|w| {
            let _ = window_vibrancy::clear_mica(w);
            let _ = window_vibrancy::clear_acrylic(w);
        });
        return BackdropResult::Applied;
    }
    apply_backdrop(window, kind)
}

#[cfg(not(target_os = "windows"))]
pub fn apply_backdrop_live(window: &slint::Window, kind: Backdrop) -> BackdropResult {
    apply_backdrop(window, kind)
}

/// Yerel başlık çubuğundaki simgeyi ve başlık metnini çizdirmez (kenar çubuğunda marka zaten
/// var). Pencere başlığı ("Flowy") değişmez: görev çubuğu, Alt+Tab ve erişilebilirlik kullanır;
/// küçült/büyüt/kapat düğmeleri, sürükleme ve yaslama etkilenmez.
#[cfg(target_os = "windows")]
fn hide_caption_brand(window: &slint::Window) {
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::UI::Controls::{
        SetWindowThemeAttribute, WTA_NONCLIENT, WTA_OPTIONS, WTNCA_NODRAWCAPTION, WTNCA_NODRAWICON,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateIcon, ICON_SMALL, SendMessageW, WM_SETICON,
    };
    window.with_winit_window(|w| {
        let Ok(handle) = w.window_handle() else {
            return;
        };
        let RawWindowHandle::Win32(h) = handle.as_raw() else {
            return;
        };
        let opts = WTA_OPTIONS {
            dwFlags: WTNCA_NODRAWCAPTION | WTNCA_NODRAWICON,
            dwMask: WTNCA_NODRAWCAPTION | WTNCA_NODRAWICON,
        };
        // SAFETY: geçerli pencere tutamacı ve doğru boyutta WTA_OPTIONS.
        unsafe {
            let hr = SetWindowThemeAttribute(
                h.hwnd.get() as _,
                WTA_NONCLIENT,
                &opts as *const _ as *const _,
                std::mem::size_of::<WTA_OPTIONS>() as u32,
            );
            if hr < 0 {
                crate::warn(format!("başlık çubuğu metni gizlenemedi (HRESULT {hr:#x})"));
            }
            // Başlıktaki küçük simge NODRAWICON ile gizlenmiyor: saydam 16x16 küçük simge ata
            // (görev çubuğu ve Alt+Tab büyük simgeyi kullanır, o değişmez).
            // Süreç başına bir kez oluşturulur; WM_SETICON'un döndürdüğü eski simge yok edilmez.
            static ICON: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
            let icon = *ICON.get_or_init(|| {
                let and_mask = [0xFFu8; 32];
                let xor_mask = [0u8; 16 * 16 * 4];
                CreateIcon(
                    std::ptr::null_mut(),
                    16,
                    16,
                    1,
                    32,
                    and_mask.as_ptr(),
                    xor_mask.as_ptr(),
                ) as usize
            });
            if icon == 0 {
                crate::warn("saydam başlık simgesi oluşturulamadı");
            } else {
                SendMessageW(h.hwnd.get() as _, WM_SETICON, ICON_SMALL as _, icon as _);
            }
        }
    });
}

#[cfg(not(target_os = "windows"))]
fn hide_caption_brand(_window: &slint::Window) {}

/// İlk deneme olay döngüsü başlar başlamaz, sonra her karede (~16 ms), en çok ~3 sn.
const RETRY: Duration = Duration::from_millis(16);
const MAX_TRIES: u32 = 180;

/// Pencere hazır olana kadar (en çok ~3 sn) tek seferlik zamanlayıcılarla dener; sonuç
/// `done` ile bildirilir. Kalıcı zamanlayıcı bırakmaz.
pub fn schedule_backdrop<C: ComponentHandle + 'static>(
    weak: slint::Weak<C>,
    kind: Backdrop,
    done: impl FnOnce(BackdropResult) + 'static,
) {
    fn attempt<C: ComponentHandle + 'static>(
        weak: slint::Weak<C>,
        kind: Backdrop,
        tries: u32,
        done: Box<dyn FnOnce(BackdropResult)>,
    ) {
        let delay = if tries == 0 { Duration::ZERO } else { RETRY };
        slint::Timer::single_shot(delay, move || {
            let Some(ui) = weak.upgrade() else { return };
            match apply_backdrop(ui.window(), kind) {
                BackdropResult::NotReady if tries < MAX_TRIES => {
                    attempt(weak, kind, tries + 1, done)
                }
                BackdropResult::NotReady => {
                    done(BackdropResult::Failed("pencere hazır olmadı".into()))
                }
                r => done(r),
            }
        });
    }
    attempt(weak, kind, 0, Box::new(done));
}

/// Klasörü Dosya Gezgini'nde açar. Yalnız var olan mutlak bir klasör kabul edilir;
/// `explorer.exe` PATH'te aranmaz (kabuk "open" fiili doğrudan klasöre uygulanır).
pub fn open_folder(dir: &std::path::Path) -> bool {
    if !dir.is_absolute() || !dir.is_dir() {
        return false;
    }
    let Ok(dir) = dir.canonicalize() else {
        return false;
    };
    open_folder_impl(&dir)
}

/// Metin dosyasını (çökme raporu) varsayılan düzenleyicide açar. Yalnız var olan, mutlak
/// yollu bir `.txt` dosyası kabul edilir.
pub fn open_text_file(path: &std::path::Path) -> bool {
    if !path.is_absolute() || !path.is_file() || path.extension().is_none_or(|e| e != "txt") {
        return false;
    }
    let Ok(path) = path.canonicalize() else {
        return false;
    };
    open_folder_impl(&path)
}

/// Kabuğun "open" fiilini klasöre ya da dosyaya uygular.
#[cfg(target_os = "windows")]
fn open_folder_impl(dir: &std::path::Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let wide = |s: &std::ffi::OsStr| s.encode_wide().chain(Some(0)).collect::<Vec<u16>>();
    let path = wide(dir.as_os_str());
    let verb = wide(std::ffi::OsStr::new("open"));
    // SAFETY: sıfırla biten UTF-16 dizgiler çağrı boyunca yaşar; diğer işaretçiler boş.
    let r = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            path.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    // 32'den büyük değer başarı demektir.
    r as isize > 32
}

#[cfg(target_os = "linux")]
fn open_folder_impl(path: &std::path::Path) -> bool {
    crate::linux_desktop::open(path)
}

#[cfg(not(any(windows, target_os = "linux")))]
fn open_folder_impl(_dir: &std::path::Path) -> bool {
    false
}

// ---------------------------------------------------------------------------------------------
// Sistem tepsisi / genel kısayol ayarları (ayarlar sayfası bunları bağlar).

static CLOSE_TO_TRAY: AtomicBool = AtomicBool::new(false);
static GLOBAL_HOTKEYS: AtomicBool = AtomicBool::new(false);

type HotkeysListener = Box<dyn Fn(bool)>;

thread_local! {
    static HOTKEYS_LISTENER: RefCell<Option<HotkeysListener>> = const { RefCell::new(None) };
}

/// "Kapatınca tepsiye küçült" açık mı.
pub fn close_to_tray() -> bool {
    CLOSE_TO_TRAY.load(Ordering::Relaxed)
}

/// "Kapatınca tepsiye küçült" ayarını anında uygular. Kalıcılık çağıranındır
/// (`keys::CLOSE_TO_TRAY`).
pub fn set_close_to_tray(on: bool) {
    CLOSE_TO_TRAY.store(on, Ordering::Relaxed);
}

/// Genel kısayollar açık mı.
pub fn global_hotkeys() -> bool {
    GLOBAL_HOTKEYS.load(Ordering::Relaxed)
}

/// Genel kısayolları açar/kapatır (UI iş parçacığında çağrılmalı): kısayollar anında
/// kaydedilir ya da kaldırılır. Kalıcılık çağıranındır (`keys::GLOBAL_HOTKEYS`).
pub fn set_global_hotkeys(on: bool) {
    GLOBAL_HOTKEYS.store(on, Ordering::Relaxed);
    HOTKEYS_LISTENER.with_borrow(|l| {
        if let Some(l) = l {
            l(on);
        }
    });
}

/// Windows entegrasyonu `set_global_hotkeys` değişimini bununla izler.
pub fn set_hotkeys_listener(listener: Box<dyn Fn(bool)>) {
    HOTKEYS_LISTENER.with_borrow_mut(|l| *l = Some(listener));
}

// ---------------------------------------------------------------------------------------------
// Saf mantık: tepsi ipucu, kısayol tablosu, pencere konumu.

/// Fare yan tuşlarından ve tarayıcı medya tuşlarından gelen gezinme yönü.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavDirection {
    Back,
    Forward,
}

/// `WM_XBUTTON*` `wParam` üst sözcüğü: 1 = XBUTTON1 (geri), 2 = XBUTTON2 (ileri).
pub fn nav_from_xbutton(wparam: usize) -> Option<NavDirection> {
    match (wparam >> 16) & 0xffff {
        1 => Some(NavDirection::Back),
        2 => Some(NavDirection::Forward),
        _ => None,
    }
}

/// `WM_APPCOMMAND` `lParam`: komut = HIWORD & 0x0fff; 1 = APPCOMMAND_BROWSER_BACKWARD,
/// 2 = APPCOMMAND_BROWSER_FORWARD (tarayıcı tuşları, bazı fareler ve dokunmatik yüzeyler).
pub fn nav_from_appcommand(lparam: isize) -> Option<NavDirection> {
    match (lparam >> 16) & 0x0fff {
        1 => Some(NavDirection::Back),
        2 => Some(NavDirection::Forward),
        _ => None,
    }
}
/// `NOTIFYICONDATAW.szTip` 128 UTF-16 birimdir (sonda NUL).
pub const TRAY_TIP_MAX_UNITS: usize = 127;

/// `max_units` UTF-16 birimini aşarsa sondan keser ve `…` ekler (vekil çiftleri bölünmez).
pub fn truncate_utf16(s: &str, max_units: usize) -> String {
    if s.encode_utf16().count() <= max_units {
        return s.to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in s.chars() {
        let n = c.len_utf16();
        if used + n + 1 > max_units {
            break;
        }
        used += n;
        out.push(c);
    }
    out.push('…');
    out
}

/// Denetim ve yön değiştirme karakterlerini boşlukla değiştirir, ardışık boşlukları teke
/// indirir (şarkı verisi ipucuna filtrelenmeden girmesin).
pub fn sanitize_display(s: &str) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| {
            let bidi = matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200E}' | '\u{200F}' | '\u{061C}');
            if c.is_control() || bidi { ' ' } else { c }
        })
        .collect();
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Tepsi ipucu: "Sanatçı – Şarkı"; çalan yoksa "Flowy".
pub fn tray_tooltip(artists: &[&str], title: &str) -> String {
    let artist = artists
        .iter()
        .map(|a| sanitize_display(a))
        .filter(|a| !a.is_empty())
        .collect::<Vec<_>>()
        .join(", ");
    let title = sanitize_display(title);
    let title = title.as_str();
    let text = match (artist.is_empty(), title.is_empty()) {
        (true, true) => "Flowy".to_string(),
        (true, false) => title.to_string(),
        (false, true) => artist,
        (false, false) => format!("{artist} – {title}"),
    };
    truncate_utf16(&text, TRAY_TIP_MAX_UNITS)
}

/// İpucuna ek koyar (oyun modu " · Oyun modu"); önce metin kısaltılır, ek her zaman sığar.
pub fn tray_tooltip_with_suffix(tip: &str, suffix: &str) -> String {
    let room = TRAY_TIP_MAX_UNITS.saturating_sub(suffix.encode_utf16().count());
    format!("{}{suffix}", truncate_utf16(tip, room))
}

/// `.exe` seçtirir (Windows dosya açma penceresi). Pencere ayrı bir iş parçacığında açılır,
/// arayüz döngüsü beklemez; sonuç (iptalde `None`) `done` ile o iş parçacığından bildirilir.
/// İş parçacığı başlatılamazsa `false`.
pub fn pick_exe(
    window: &slint::Window,
    title: &str,
    done: impl FnOnce(Option<std::path::PathBuf>) + Send + 'static,
) -> bool {
    pick_file(window, title, "Programlar (*.exe)", "*.exe", done)
}

pub fn pick_file(
    window: &slint::Window,
    title: &str,
    label: &'static str,
    pattern: &'static str,
    done: impl FnOnce(Option<std::path::PathBuf>) + Send + 'static,
) -> bool {
    #[cfg(target_os = "windows")]
    {
        let owner = win32_hwnd(window).map_or(0, |h| h.0 as isize);
        let title = title.to_string();
        std::thread::Builder::new()
            .name("flowy-file-dialog".into())
            .spawn(move || done(pick_file_blocking(owner, &title, label, pattern, None)))
            .is_ok()
    }
    #[cfg(target_os = "android")]
    {
        // Sistem belge seçicisi (SAF ACTION_OPEN_DOCUMENT): seçilen belge uygulama önbelleğine
        // kopyalanır ve normal bir dosya yolu olarak verilir. Tür filtresi yok (sağlayıcılar
        // `.flowy-share` için tür bilmez); içe aktarıcı içeriği doğrular.
        let _ = (window, title, label, pattern);
        crate::android_platform::pick_document(move |pick| match pick {
            crate::android_platform::DocPick::Picked(path) => done(Some(path)),
            crate::android_platform::DocPick::Cancelled => done(None),
            // Kopyalanamadı: var olmayan bir yol ver; içe aktarıcı "okunamadı" hatasını gösterir
            // (sessiz iptal gibi görünmesin).
            crate::android_platform::DocPick::Failed => done(Some(std::path::PathBuf::from(
                "/nonexistent/flowy-doc-import",
            ))),
        })
    }
    #[cfg(target_os = "linux")]
    {
        let _ = (window, label, pattern);
        let title = title.to_string();
        std::thread::Builder::new()
            .name("flowy-file-dialog".into())
            .spawn(move || {
                done(
                    crate::linux_desktop::choose(&title, false, None)
                        .ok()
                        .flatten(),
                )
            })
            .is_ok()
    }
    #[cfg(not(any(target_os = "windows", target_os = "android", target_os = "linux")))]
    {
        let _ = (window, title, label, pattern, done);
        false
    }
}

/// Klasör seçtirir (Windows klasör seçici). Pencere ayrı bir iş parçacığında açılır, arayüz
/// döngüsü beklemez; sonuç (iptalde `None`) `done` ile o iş parçacığından bildirilir.
/// İş parçacığı başlatılamazsa `false`.
pub fn pick_folder(
    window: &slint::Window,
    title: &str,
    done: impl FnOnce(Option<std::path::PathBuf>) + Send + 'static,
) -> bool {
    #[cfg(target_os = "windows")]
    {
        let owner = win32_hwnd(window).map_or(0, |h| h.0 as isize);
        let title = title.to_string();
        std::thread::Builder::new()
            .name("flowy-folder-dialog".into())
            .spawn(move || done(pick_folder_blocking(owner, &title)))
            .is_ok()
    }
    #[cfg(target_os = "android")]
    {
        // Sistem belge ağacı seçicisi (SAF); sonuç `content://` adresidir.
        let _ = (window, title);
        flowy_local::saf::provider().is_some_and(|p| {
            p.pick_folder(Box::new(move |uri| done(uri.map(std::path::PathBuf::from))))
        })
    }
    #[cfg(target_os = "linux")]
    {
        let _ = window;
        let title = title.to_string();
        std::thread::Builder::new()
            .name("flowy-folder-dialog".into())
            .spawn(move || {
                done(
                    crate::linux_desktop::choose(&title, true, None)
                        .ok()
                        .flatten(),
                )
            })
            .is_ok()
    }
    #[cfg(not(any(target_os = "windows", target_os = "android", target_os = "linux")))]
    {
        let _ = (window, title, done);
        false
    }
}

#[cfg(target_os = "windows")]
fn pick_folder_blocking(owner: isize, title: &str) -> Option<std::path::PathBuf> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance,
        CoInitializeEx, CoTaskMemFree, CoUninitialize,
    };
    use windows::Win32::UI::Shell::{
        FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, FileOpenDialog,
        IFileOpenDialog, SIGDN_FILESYSPATH,
    };
    use windows::core::HSTRING;

    // SAFETY: `pick_file_blocking` ile aynı kurallar: COM bu iş parçacığında tek iş
    // parçacıklı daire olarak açılıp kapanır; dönen yol CoTaskMemFree ile bir kez bırakılır.
    unsafe {
        let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        let result = (|| -> windows::core::Result<Option<std::path::PathBuf>> {
            let dlg: IFileOpenDialog =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
            dlg.SetTitle(&HSTRING::from(title))?;
            let opts = dlg.GetOptions()?;
            dlg.SetOptions(
                opts | FOS_PICKFOLDERS | FOS_PATHMUSTEXIST | FOS_FORCEFILESYSTEM | FOS_NOCHANGEDIR,
            )?;
            let owner = (owner != 0).then_some(HWND(owner as _));
            if dlg.Show(owner).is_err() {
                // İptal (ERROR_CANCELLED) ya da açılamadı.
                return Ok(None);
            }
            let item = dlg.GetResult()?;
            let raw = item.GetDisplayName(SIGDN_FILESYSPATH)?;
            let path = raw.to_string();
            CoTaskMemFree(Some(raw.0 as *const _));
            Ok(path.ok().map(std::path::PathBuf::from))
        })();
        if init.is_ok() {
            CoUninitialize();
        }
        match result {
            Ok(p) => p,
            Err(e) => {
                crate::warn(format!("klasör seçici açılamadı: {e}"));
                None
            }
        }
    }
}

pub fn save_png(
    window: &slint::Window,
    title: &str,
    done: impl FnOnce(Option<std::path::PathBuf>) + Send + 'static,
) -> bool {
    save_png_as(window, title, "Flowy-yilin-ozeti.png", done)
}

/// [`save_png`] gibi; pencerede önerilen dosya adı `name`.
pub fn save_png_as(
    window: &slint::Window,
    title: &str,
    name: &str,
    done: impl FnOnce(Option<std::path::PathBuf>) + Send + 'static,
) -> bool {
    #[cfg(windows)]
    {
        let owner = win32_hwnd(window).map_or(0, |h| h.0 as isize);
        let (title, name) = (title.to_string(), name.to_string());
        std::thread::Builder::new()
            .name("flowy-png-dialog".into())
            .spawn(move || {
                done(pick_file_blocking(
                    owner,
                    &title,
                    "PNG görüntüsü",
                    "*.png",
                    Some(&name),
                ));
            })
            .is_ok()
    }
    #[cfg(target_os = "linux")]
    {
        let _ = window;
        let (title, name) = (title.to_string(), name.to_string());
        std::thread::Builder::new()
            .name("flowy-png-dialog".into())
            .spawn(move || {
                done(
                    crate::linux_desktop::choose(&title, false, Some(&name))
                        .ok()
                        .flatten(),
                )
            })
            .is_ok()
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = (window, title, name, done);
        false
    }
}

#[cfg(target_os = "windows")]
fn pick_file_blocking(
    owner: isize,
    title: &str,
    label: &str,
    pattern: &str,
    save: Option<&str>,
) -> Option<std::path::PathBuf> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance,
        CoInitializeEx, CoTaskMemFree, CoUninitialize,
    };
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{
        FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR, FileOpenDialog, FileSaveDialog,
        IFileDialog, IFileSaveDialog, SIGDN_FILESYSPATH,
    };
    use windows::core::{HSTRING, Interface, PCWSTR};

    // SAFETY: bu iş parçacığında COM tek iş parçacıklı daire olarak açılır ve aynı iş
    // parçacığında kapatılır; dizgiler (HSTRING) çağrılar boyunca yaşar; dönen yol
    // CoTaskMemFree ile bir kez bırakılır.
    unsafe {
        let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        let result = (|| -> windows::core::Result<Option<std::path::PathBuf>> {
            let dlg: IFileDialog = if let Some(name) = save {
                let dlg: IFileSaveDialog =
                    CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER)?;
                dlg.SetDefaultExtension(windows::core::w!("png"))?;
                dlg.SetFileName(&HSTRING::from(name))?;
                dlg.cast()?
            } else {
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?
            };
            let name = HSTRING::from(label);
            let spec = HSTRING::from(pattern);
            dlg.SetFileTypes(&[COMDLG_FILTERSPEC {
                pszName: PCWSTR(name.as_ptr()),
                pszSpec: PCWSTR(spec.as_ptr()),
            }])?;
            dlg.SetTitle(&HSTRING::from(title))?;
            let opts = dlg.GetOptions()?;
            let mode = if save.is_some() {
                windows::Win32::UI::Shell::FOS_OVERWRITEPROMPT
            } else {
                FOS_FILEMUSTEXIST
            };
            dlg.SetOptions(opts | mode | FOS_FORCEFILESYSTEM | FOS_NOCHANGEDIR)?;
            let owner = (owner != 0).then_some(HWND(owner as _));
            if dlg.Show(owner).is_err() {
                // İptal (ERROR_CANCELLED) ya da açılamadı.
                return Ok(None);
            }
            let item = dlg.GetResult()?;
            let raw = item.GetDisplayName(SIGDN_FILESYSPATH)?;
            let path = raw.to_string();
            CoTaskMemFree(Some(raw.0 as *const _));
            Ok(path.ok().map(std::path::PathBuf::from))
        })();
        if init.is_ok() {
            CoUninitialize();
        }
        match result {
            Ok(p) => p,
            Err(e) => {
                crate::warn(format!("dosya seçici açılamadı: {e}"));
                None
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyAction {
    PlayPause,
    Next,
    Previous,
    VolumeUp,
    VolumeDown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hotkey {
    /// `RegisterHotKey` kimliği.
    pub id: i32,
    pub action: HotkeyAction,
    /// Sanal tuş kodu (VK_*).
    pub vk: u32,
    /// Kullanıcıya gösterilen ad.
    pub label: &'static str,
    /// Basılı tutmada yinelensin mi (ses düzeyi için evet).
    pub repeat: bool,
}

/// Ctrl+Alt (MOD_CONTROL | MOD_ALT).
pub const HOTKEY_MODIFIERS: u32 = 0x0002 | 0x0001;

pub const HOTKEYS: [Hotkey; 5] = [
    Hotkey {
        id: 0x7101,
        action: HotkeyAction::PlayPause,
        vk: 0x20,
        label: crate::i18n::mark("Ctrl+Alt+Boşluk"),
        repeat: false,
    },
    Hotkey {
        id: 0x7102,
        action: HotkeyAction::Next,
        vk: 0x27,
        label: crate::i18n::mark("Ctrl+Alt+→"),
        repeat: false,
    },
    Hotkey {
        id: 0x7103,
        action: HotkeyAction::Previous,
        vk: 0x25,
        label: crate::i18n::mark("Ctrl+Alt+←"),
        repeat: false,
    },
    Hotkey {
        id: 0x7104,
        action: HotkeyAction::VolumeUp,
        vk: 0x26,
        label: crate::i18n::mark("Ctrl+Alt+↑"),
        repeat: true,
    },
    Hotkey {
        id: 0x7105,
        action: HotkeyAction::VolumeDown,
        vk: 0x28,
        label: crate::i18n::mark("Ctrl+Alt+↓"),
        repeat: true,
    },
];

pub fn hotkey_for_id(id: i32) -> Option<Hotkey> {
    HOTKEYS.iter().copied().find(|h| h.id == id)
}

/// Ekran koordinatlarında dikdörtgen (sol/üst dahil, sağ/alt hariç).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }
    pub fn width(&self) -> i32 {
        self.right - self.left
    }
    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }
    fn intersect(&self, o: &Rect) -> Option<Rect> {
        let r = Rect::new(
            self.left.max(o.left),
            self.top.max(o.top),
            self.right.min(o.right),
            self.bottom.min(o.bottom),
        );
        (r.width() > 0 && r.height() > 0).then_some(r)
    }
}

/// Kalıcı pencere durumu: dış sol/üst köşe ve istemci boyutu (fiziksel piksel). Büyütülmüşse
/// konum/boyut büyütmeden önceki normal konumdur.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowState {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub maximized: bool,
}

pub const MIN_WINDOW_W: i32 = 640;
pub const MIN_WINDOW_H: i32 = 320;
/// Başlık çubuğu şeridinin kullanıcının tutabileceği kadar görünür olması için gereken en az
/// genişlik ve yükseklik.
const GRAB_W: i32 = 160;
const GRAB_H: i32 = 24;
const TITLE_STRIP: i32 = 48;

/// Kaydedilmiş durumu mevcut ekranların çalışma alanlarına (`areas[0]` birincil) oturtur.
/// Başlık şeridi hiçbir ekranda yeterince görünmüyorsa (ekran çıkarıldı) pencere birincil
/// çalışma alanının ortasına alınır. Çalışma alanı yoksa `None`.
pub fn clamp_window_state(saved: WindowState, areas: &[Rect]) -> Option<WindowState> {
    let primary = areas.first()?;
    let w = i32::try_from(saved.width).unwrap_or(i32::MAX);
    let h = i32::try_from(saved.height).unwrap_or(i32::MAX);
    let strip = Rect::new(
        saved.x,
        saved.y,
        saved.x.saturating_add(w),
        saved.y.saturating_add(TITLE_STRIP),
    );
    let best = areas
        .iter()
        .filter_map(|a| {
            let i = strip.intersect(a)?;
            (i.width() >= GRAB_W.min(w) && i.height() >= GRAB_H).then_some((a, i.width()))
        })
        .max_by_key(|(_, width)| *width)
        .map(|(a, _)| a);
    let (area, centered) = match best {
        Some(a) => (a, false),
        None => (primary, true),
    };
    let aw = area.width();
    let ah = area.height();
    let w = w.max(MIN_WINDOW_W).min(aw);
    let h = h
        .max(MIN_WINDOW_H)
        .min((ah - TITLE_STRIP).max(MIN_WINDOW_H.min(ah)));
    let (x, y) = if centered {
        (area.left + (aw - w) / 2, area.top + (ah - h) / 2)
    } else {
        (
            saved.x.clamp(area.left, (area.right - w).max(area.left)),
            saved.y.clamp(area.top, (area.bottom - h).max(area.top)),
        )
    };
    Some(WindowState {
        x,
        y,
        width: w as u32,
        height: h as u32,
        maximized: saved.maximized,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nav_messages_map_to_directions() {
        // WM_XBUTTONUP: XBUTTON1 = geri, XBUTTON2 = ileri; düşük sözcük (tuş bayrakları) önemsiz.
        assert_eq!(nav_from_xbutton(1 << 16), Some(NavDirection::Back));
        assert_eq!(
            nav_from_xbutton((2 << 16) | 0x0020),
            Some(NavDirection::Forward)
        );
        assert_eq!(nav_from_xbutton(3 << 16), None);
        assert_eq!(nav_from_xbutton(0), None);
        // WM_APPCOMMAND: HIWORD'ün üst 4 biti aygıt bayraklarıdır (fare = 0x8000).
        assert_eq!(nav_from_appcommand(1 << 16), Some(NavDirection::Back));
        assert_eq!(
            nav_from_appcommand((0x8000 | 2) << 16),
            Some(NavDirection::Forward)
        );
        // Ses komutları (APPCOMMAND_VOLUME_UP = 10) gezinme değildir.
        assert_eq!(nav_from_appcommand(10 << 16), None);
    }

    fn primary() -> Rect {
        Rect::new(0, 0, 1920, 1040)
    }
    fn right_monitor() -> Rect {
        Rect::new(1920, 0, 3840, 1040)
    }
    fn state(x: i32, y: i32, w: u32, h: u32) -> WindowState {
        WindowState {
            x,
            y,
            width: w,
            height: h,
            maximized: false,
        }
    }

    #[test]
    fn visible_window_is_unchanged() {
        let s = state(100, 80, 1200, 800);
        assert_eq!(clamp_window_state(s, &[primary()]), Some(s));
    }

    #[test]
    fn removed_monitor_recenters_on_primary() {
        let s = state(2500, 100, 1200, 800);
        let r = clamp_window_state(s, &[primary()]).unwrap();
        assert_eq!((r.x, r.y, r.width, r.height), (360, 120, 1200, 800));
        assert!(r.x >= 0 && r.x + r.width as i32 <= 1920);
    }

    #[test]
    fn window_on_second_monitor_stays_when_present() {
        let s = state(2100, 100, 1200, 800);
        let r = clamp_window_state(s, &[primary(), right_monitor()]).unwrap();
        assert_eq!(r, s);
    }

    #[test]
    fn negative_coordinate_monitor_is_supported() {
        let left = Rect::new(-1920, 0, 0, 1040);
        let s = state(-1800, 50, 1000, 700);
        assert_eq!(clamp_window_state(s, &[primary(), left]), Some(s));
        // Aynı konum, sol ekran yokken birincile taşınır.
        let r = clamp_window_state(s, &[primary()]).unwrap();
        assert!(r.x >= 0);
    }

    #[test]
    fn partially_offscreen_is_pulled_inside() {
        let s = state(1500, 900, 1200, 800);
        let r = clamp_window_state(s, &[primary()]).unwrap();
        assert!(r.x + r.width as i32 <= 1920 && r.y + r.height as i32 <= 1040);
        assert!(r.x >= 0 && r.y >= 0);
    }

    #[test]
    fn oversize_is_shrunk_and_tiny_is_grown() {
        let r = clamp_window_state(state(0, 0, 5000, 4000), &[primary()]).unwrap();
        assert!(r.width <= 1920 && r.height <= 1040);
        let r = clamp_window_state(state(10, 10, 10, 10), &[primary()]).unwrap();
        assert_eq!(
            (r.width as i32, r.height as i32),
            (MIN_WINDOW_W, MIN_WINDOW_H)
        );
    }

    #[test]
    fn title_strip_above_screen_recenters() {
        let r = clamp_window_state(state(100, -3000, 1000, 700), &[primary()]).unwrap();
        assert!(r.y >= 0);
    }

    #[test]
    fn maximized_flag_survives_and_no_areas_is_none() {
        let mut s = state(100, 100, 1000, 700);
        s.maximized = true;
        assert!(clamp_window_state(s, &[primary()]).unwrap().maximized);
        assert_eq!(clamp_window_state(s, &[]), None);
    }

    #[test]
    fn state_roundtrips_as_json() {
        let s = state(-5, 7, 900, 600);
        let j = serde_json::to_string(&s).unwrap();
        assert_eq!(serde_json::from_str::<WindowState>(&j).unwrap(), s);
    }

    #[test]
    fn sanitize_strips_control_and_bidi() {
        assert_eq!(sanitize_display("a\u{202E}b\0c\n d"), "a b c d");
        assert_eq!(tray_tooltip(&["X\u{202E}"], "T\r\nU"), "X – T U");
    }

    #[test]
    fn tooltip_formats_and_falls_back() {
        assert_eq!(tray_tooltip(&["Sezen Aksu"], "Hey"), "Sezen Aksu – Hey");
        assert_eq!(tray_tooltip(&["A", "B"], "T"), "A, B – T");
        assert_eq!(tray_tooltip(&[], "T"), "T");
        assert_eq!(tray_tooltip(&[], ""), "Flowy");
    }

    #[test]
    fn tooltip_truncates_to_127_utf16_units() {
        let long = "ş".repeat(300);
        let t = tray_tooltip(&["A"], &long);
        assert_eq!(t.encode_utf16().count(), TRAY_TIP_MAX_UNITS);
        assert!(t.ends_with('…'));
        // Oyun modu eki her zaman sığar, metin önce kısalır.
        let long = "a".repeat(300);
        let tip = tray_tooltip_with_suffix(&long, crate::game::TRAY_SUFFIX);
        assert!(tip.ends_with(" · Oyun modu"));
        assert!(tip.encode_utf16().count() <= TRAY_TIP_MAX_UNITS);
        assert_eq!(
            tray_tooltip_with_suffix("Flowy", crate::game::TRAY_SUFFIX),
            "Flowy · Oyun modu"
        );
        // Vekil çifti (2 birim) bölünmez.
        let emoji = "😀".repeat(100);
        let t = truncate_utf16(&emoji, 127);
        assert!(t.encode_utf16().count() <= 127);
        assert!(t.ends_with('…'));
        assert_eq!(truncate_utf16("kısa", 127), "kısa");
    }

    #[test]
    fn hotkey_table_is_unique_and_ctrl_alt() {
        for (i, a) in HOTKEYS.iter().enumerate() {
            for b in &HOTKEYS[i + 1..] {
                assert_ne!(a.id, b.id);
                assert_ne!(a.vk, b.vk);
                assert_ne!(a.action, b.action);
            }
            assert_eq!(hotkey_for_id(a.id), Some(*a));
        }
        assert_eq!(HOTKEY_MODIFIERS, 0x3);
        let vk = |a| HOTKEYS.iter().find(|h| h.action == a).unwrap().vk;
        assert_eq!(vk(HotkeyAction::PlayPause), 0x20);
        assert_eq!(vk(HotkeyAction::Next), 0x27);
        assert_eq!(vk(HotkeyAction::Previous), 0x25);
        assert_eq!(vk(HotkeyAction::VolumeUp), 0x26);
        assert_eq!(vk(HotkeyAction::VolumeDown), 0x28);
        assert_eq!(hotkey_for_id(1), None);
    }

    #[test]
    fn prefs_toggle_and_notify_listener() {
        use std::rc::Rc;
        let seen = Rc::new(std::cell::Cell::new(None));
        let s2 = seen.clone();
        set_hotkeys_listener(Box::new(move |on| s2.set(Some(on))));
        set_global_hotkeys(false);
        assert_eq!(seen.get(), Some(false));
        assert!(!global_hotkeys());
        set_close_to_tray(true);
        assert!(close_to_tray());
        set_close_to_tray(false);
    }

    #[test]
    fn open_folder_rejects_relative_and_missing_paths() {
        assert!(!super::open_folder(std::path::Path::new("relative\\dir")));
        assert!(!super::open_folder(std::path::Path::new(
            "C:\\flowy-yok-boyle-bir-klasor-9f3c"
        )));
    }
}
