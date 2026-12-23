//! Mini pencerenin Windows'a özgü yanı: odak almayan, görev çubuğunda görünmeyen araç
//! penceresi; Windows 11'de sistem köşesi ve gölgesi; ekran bilgisi ve yerel sağ tık menüsü.
//!
//! winit her gösterme/gizlemede genişletilmiş stili baştan yazar ve pencereyi etkinleştirerek
//! gösterir. Bu yüzden stil bir kez yazılıp bırakılmaz: alt sınıf `WM_STYLECHANGING` ve
//! `WM_WINDOWPOSCHANGING` iletilerinde aynı kuralı her seferinde uygular.

use std::cell::Cell;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute,
};
use windows_sys::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO,
};
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_ESCAPE, VK_LBUTTON, VK_RBUTTON, VK_RETURN, VK_SHIFT, VK_SPACE,
};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, EndMenu, GWL_EXSTYLE, GWL_STYLE, GetClassNameW,
    GetCursorPos, GetForegroundWindow, GetWindowLongPtrW, GetWindowRect, KillTimer, MA_NOACTIVATE,
    MF_CHECKED, MF_SEPARATOR, MF_STRING, MONITORINFOF_PRIMARY, SPI_SETWORKAREA, STYLESTRUCT,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER,
    SWP_SHOWWINDOW, SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, TrackPopupMenu, WINDOWPOS, WM_DISPLAYCHANGE, WM_MOUSEACTIVATE,
    WM_SETTINGCHANGE, WM_STYLECHANGING, WM_WINDOWPOSCHANGING, WS_EX_APPWINDOW, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_THICKFRAME, WindowFromPoint,
};

use super::geom::{Area, Rect};
use crate::cards::color::Rgb;

const SUBCLASS_ID: usize = 0x466D;
const MENU_TIMER: usize = 0x466E;

thread_local! {
    /// Ekran düzeni ya da çalışma alanı değişince çağrılır.
    static ON_SCREENS: Cell<Option<fn()>> = const { Cell::new(None) };
}

fn ex_style(style: u32) -> u32 {
    (style | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW) & !WS_EX_APPWINDOW
}

fn base_style(style: u32) -> u32 {
    style & !(WS_THICKFRAME | WS_MAXIMIZEBOX | WS_MINIMIZEBOX)
}

unsafe extern "system" fn subclass(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    match msg {
        WM_STYLECHANGING => {
            // SAFETY: bu iletide lparam geçerli bir STYLESTRUCT gösterir.
            let s = unsafe { &mut *(lparam as *mut STYLESTRUCT) };
            match wparam as i32 {
                GWL_EXSTYLE => s.styleNew = ex_style(s.styleNew),
                GWL_STYLE => s.styleNew = base_style(s.styleNew),
                _ => {}
            }
        }
        // Gösterme pencereyi öne alıp oyundan odağı çalmasın.
        WM_WINDOWPOSCHANGING => {
            // SAFETY: bu iletide lparam geçerli bir WINDOWPOS gösterir.
            let p = unsafe { &mut *(lparam as *mut WINDOWPOS) };
            if p.flags & SWP_SHOWWINDOW != 0 {
                p.flags |= SWP_NOACTIVATE;
            }
        }
        WM_MOUSEACTIVATE => return MA_NOACTIVATE as LRESULT,
        WM_DISPLAYCHANGE => screens_changed(),
        WM_SETTINGCHANGE if wparam as u32 == SPI_SETWORKAREA => screens_changed(),
        _ => {}
    }
    // SAFETY: ileti olduğu gibi sıradaki pencere işlevine geçer.
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

fn screens_changed() {
    if let Some(f) = ON_SCREENS.with(Cell::get) {
        f();
    }
}

/// Pencereyi odak almayan araç penceresine çevirir. Bir kez, pencere oluşunca çağrılır.
pub fn attach(hwnd: HWND, on_screens: fn()) {
    ON_SCREENS.with(|c| c.set(Some(on_screens)));
    // SAFETY: hwnd bu iş parçacığının canlı penceresidir.
    unsafe {
        if SetWindowSubclass(hwnd, Some(subclass), SUBCLASS_ID, 0) == 0 {
            crate::warn("mini oynatıcı penceresi hazırlanamadı");
        }
        for (index, value) in [
            (
                GWL_STYLE,
                base_style(GetWindowLongPtrW(hwnd, GWL_STYLE) as u32),
            ),
            (
                GWL_EXSTYLE,
                ex_style(GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32),
            ),
        ] {
            SetWindowLongPtrW(hwnd, index, value as isize);
        }
        SetWindowPos(
            hwnd,
            null_mut(),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
}

/// Yuvarlak köşe ve gölgeyi Windows 11'den ister. Sistem desteklemiyorsa `false` (kare pencere).
pub fn round_corners(hwnd: HWND) -> bool {
    let corner = DWMWCP_ROUND;
    // SAFETY: geçerli pencere ve doğru boyutta değer.
    let hr = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE as u32,
            (&raw const corner).cast(),
            size_of_val(&corner) as u32,
        )
    };
    hr >= 0
}

/// Sistem kenarlığının rengi (yalnız Windows 11).
pub fn border_color(hwnd: HWND, [r, g, b]: Rgb) {
    let color = u32::from_le_bytes([r, g, b, 0]);
    // SAFETY: geçerli pencere ve doğru boyutta COLORREF.
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR as u32,
            (&raw const color).cast(),
            size_of_val(&color) as u32,
        );
    }
}

/// Ekranların çalışma alanları ve ölçekleri; ana ekran başta.
pub fn areas() -> Vec<Area> {
    unsafe extern "system" fn collect(
        monitor: HMONITOR,
        _dc: HDC,
        _rc: *mut RECT,
        data: LPARAM,
    ) -> i32 {
        // SAFETY: `data` aşağıdaki yerel Vec'i gösterir ve sayım boyunca canlıdır.
        let out = unsafe { &mut *(data as *mut Vec<(bool, Area)>) };
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let (mut dpi_x, mut dpi_y) = (96, 96);
        // SAFETY: geçerli ekran tutamacı ve doğru boyutta yerel yapılar.
        unsafe {
            if GetMonitorInfoW(monitor, &mut info) == 0 {
                return 1;
            }
            GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
        }
        let w = info.rcWork;
        out.push((
            info.dwFlags & MONITORINFOF_PRIMARY != 0,
            Area {
                work: Rect::new(w.left, w.top, w.right - w.left, w.bottom - w.top),
                scale: dpi_x.max(48) as f32 / 96.0,
            },
        ));
        1
    }
    let mut found: Vec<(bool, Area)> = Vec::new();
    // SAFETY: geri çağrı yalnız `found`'a yazar; işlev dönmeden önce biter.
    unsafe {
        EnumDisplayMonitors(null_mut(), null(), Some(collect), &raw mut found as LPARAM);
    }
    found.sort_by_key(|(primary, _)| !*primary);
    found.into_iter().map(|(_, a)| a).collect()
}

pub fn rect(hwnd: HWND) -> Option<Rect> {
    let mut r = RECT::default();
    // SAFETY: yerel yapıya yazar.
    (unsafe { GetWindowRect(hwnd, &mut r) } != 0)
        .then(|| Rect::new(r.left, r.top, r.right - r.left, r.bottom - r.top))
}

/// Konum ve boyu tek adımda uygular; sırayı ve odağı değiştirmez.
pub fn set_rect(hwnd: HWND, r: Rect) {
    // SAFETY: bu iş parçacığının penceresi.
    unsafe {
        SetWindowPos(
            hwnd,
            null_mut(),
            r.x,
            r.y,
            r.w,
            r.h,
            SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_NOACTIVATE,
        );
    }
}

pub fn cursor() -> Option<(i32, i32)> {
    let mut p = POINT::default();
    // SAFETY: yerel yapıya yazar.
    (unsafe { GetCursorPos(&mut p) } != 0).then_some((p.x, p.y))
}

fn down(key: u16) -> bool {
    // SAFETY: yalnız tuş durumunu okur.
    unsafe { GetAsyncKeyState(i32::from(key)) < 0 }
}

pub fn shift_down() -> bool {
    down(VK_SHIFT)
}

/// `main` öndeyken Enter ya da Boşluk basılı: mini oynatıcı klavyeyle açılıyor.
pub fn opened_by_keyboard(main: HWND) -> bool {
    // SAFETY: yalnız sorgular.
    unsafe { GetForegroundWindow() == main && (down(VK_RETURN) || down(VK_SPACE)) }
}

/// Klavye odağını verir (yalnız klavyeyle açılınca; fare tıklaması odağı hiç almaz).
pub fn focus(hwnd: HWND) {
    // SAFETY: bu iş parçacığının penceresi.
    unsafe {
        SetForegroundWindow(hwnd);
    }
}

/// Menü satırı: `None` ayırıcı.
pub struct Item<'a> {
    pub label: &'a str,
    pub checked: bool,
}

/// Menü döngüsü sürerken: pencere odak almadığı için dışarı tıklamayı ve Esc'yi sistem menüye
/// bildirmez; burada izlenip menü kapatılır.
unsafe extern "system" fn menu_tick(_h: HWND, _msg: u32, _id: usize, _time: u32) {
    let clicked = down(VK_LBUTTON) || down(VK_RBUTTON);
    let outside = || {
        let Some((x, y)) = cursor() else { return false };
        let mut name = [0u16; 16];
        // SAFETY: yerel arabelleğe yazar; pencere tutamacı yalnız sorgulanır.
        let n = unsafe { GetClassNameW(WindowFromPoint(POINT { x, y }), name.as_mut_ptr(), 16) };
        // "#32768": sistemin menü penceresi.
        String::from_utf16_lossy(&name[..n.max(0) as usize]) != "#32768"
    };
    if down(VK_ESCAPE) || (clicked && outside()) {
        // SAFETY: bu iş parçacığının etkin menüsünü kapatır.
        unsafe {
            EndMenu();
        }
    }
}

/// Sağ tık menüsünü imlecin yerinde açar, seçilen satırın sırasını döner. Odağı almaz.
pub fn menu(hwnd: HWND, items: &[Option<Item<'_>>]) -> Option<usize> {
    let (x, y) = cursor()?;
    // SAFETY: menü bu işlevde oluşturulup yok edilir; dizgiler çağrı boyunca yaşar.
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return None;
        }
        for (i, item) in items.iter().enumerate() {
            match item {
                Some(item) => {
                    let wide: Vec<u16> = item.label.encode_utf16().chain([0]).collect();
                    let flags = MF_STRING | if item.checked { MF_CHECKED } else { 0 };
                    AppendMenuW(menu, flags, i + 1, wide.as_ptr());
                }
                None => {
                    AppendMenuW(menu, MF_SEPARATOR, 0, null());
                }
            }
        }
        // Menüyü açan sağ tuş bırakılana dek tıklama sayılmasın diye ilk denetim gecikmeli.
        SetTimer(hwnd, MENU_TIMER, 60, Some(menu_tick));
        let picked = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, x, y, 0, hwnd, null());
        KillTimer(hwnd, MENU_TIMER);
        DestroyMenu(menu);
        usize::try_from(picked).ok()?.checked_sub(1)
    }
}
