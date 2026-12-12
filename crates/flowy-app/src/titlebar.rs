//! Flowy üst barı (Windows): yerel başlık çubuğu istemci alanına alınır, üç pencere
//! düğmesi Slint'te çizilir. Pencere çerçevesi (kenardan boyutlandırma, yaslama, Snap
//! Layouts, gölge, Mica) Windows'ta kalır:
//! - WM_NCCALCSIZE: üst çerçeve istemciye katılır; büyütülünce ekran dışına taşan kalınlık
//!   kadar içerik aşağı itilir.
//! - WM_NCHITTEST: barın boş kısmı HTCAPTION (sürükleme, çift tıkla büyütme, sağ tıkla
//!   sistem menüsü), büyüt düğmesi HTMAXBUTTON (Windows 11 Snap Layouts), üst kenar HTTOP.
//! - Büyüt düğmesinin tıklaması yerel (NC) iletilerden alınır; küçült ve kapat Slint'te.
//!
//! Düzen sabitleri Slint ile ortaktır (`Settings.tb-*`); vuruş bölgesi saf işlevle hesaplanır.

/// Bar yüksekliği (mantıksal px).
pub const BAR_H: f32 = 40.0;
/// Düğme genişliği, yüksekliği, aralığı ve sağ kenar boşluğu (mantıksal px).
pub const BTN_W: f32 = 40.0;
pub const BTN_H: f32 = 28.0;
pub const BTN_GAP: f32 = 4.0;
pub const MARGIN_R: f32 = 8.0;

/// Ayar değeri: `"windows"` dışındaki her şey Flowy barı.
pub fn uses_flowy_bar(setting: Option<&str>) -> bool {
    setting != Some("windows")
}

/// İstemci içindeki bir noktanın anlamı.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Zone {
    /// Slint işler (küçült, kapat düğmeleri ve barın altı).
    Client,
    /// Sürükleme alanı.
    Caption,
    /// Büyüt düğmesi (Snap Layouts).
    Max,
    Top,
    TopLeft,
    TopRight,
}

/// Sağdan `i`. düğmenin (0 = kapat, 1 = büyüt, 2 = küçült) yatay aralığı, mantıksal px.
pub fn button_x(width: f32, i: u32) -> (f32, f32) {
    let right = width - MARGIN_R - i as f32 * (BTN_W + BTN_GAP);
    (right - BTN_W, right)
}

/// `x`, `y`, `width` mantıksal px; `border` üst kenar boyutlandırma kalınlığı (mantıksal px).
pub fn hit_zone(x: f32, y: f32, width: f32, border: f32, maximized: bool) -> Zone {
    if y >= BAR_H || y < 0.0 {
        return Zone::Client;
    }
    if !maximized && y < border {
        if x < border * 2.0 {
            return Zone::TopLeft;
        }
        if x >= width - border * 2.0 {
            return Zone::TopRight;
        }
        return Zone::Top;
    }
    let inside = |i: u32| {
        let (l, r) = button_x(width, i);
        x >= l && x < r
    };
    if inside(1) {
        Zone::Max
    } else if inside(0) || inside(2) {
        Zone::Client
    } else {
        Zone::Caption
    }
}

#[cfg(target_os = "windows")]
mod imp {
    use super::{Zone, hit_zone};
    use std::cell::RefCell;
    use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

    use slint::winit_030::WinitWindowAccessor;
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
    use windows_sys::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT, TrackMouseEvent,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CallWindowProcW, GWLP_WNDPROC, GetClientRect, HTCAPTION, HTCLIENT, HTMAXBUTTON, HTTOP,
        HTTOPLEFT, HTTOPRIGHT, IsZoomed, NCCALCSIZE_PARAMS, SM_CXPADDEDBORDER, SM_CYSIZEFRAME,
        SW_MAXIMIZE, SW_RESTORE, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER,
        SWP_NOSIZE, SWP_NOZORDER, SetWindowLongPtrW, SetWindowPos, ShowWindow, WM_MOUSEMOVE,
        WM_NCCALCSIZE, WM_NCHITTEST, WM_NCLBUTTONDBLCLK, WM_NCLBUTTONDOWN, WM_NCLBUTTONUP,
        WM_NCMOUSELEAVE, WM_NCMOUSEMOVE, WM_SIZE, WNDPROC,
    };

    static OLD_PROC: AtomicIsize = AtomicIsize::new(0);
    static INSTALLED: AtomicBool = AtomicBool::new(false);
    static MAX_PRESSED: AtomicBool = AtomicBool::new(false);
    static MAX_HOVER: AtomicBool = AtomicBool::new(false);

    /// Barın durumu Slint'e (hover, basılı, büyütülmüş) olay döngüsünde bildirilir.
    pub type Notify = Box<dyn Fn(super::BarState)>;
    thread_local! {
        static NOTIFY: RefCell<Option<std::rc::Rc<Notify>>> = const { RefCell::new(None) };
    }

    fn notify(hwnd: HWND) {
        // SAFETY: geçerli pencere tutamacı.
        let maximized = unsafe { IsZoomed(hwnd) } != 0;
        let state = super::BarState {
            max_hover: MAX_HOVER.load(Ordering::Relaxed),
            max_pressed: MAX_PRESSED.load(Ordering::Relaxed),
            maximized,
        };
        let cb = NOTIFY.with(|n| n.borrow().clone());
        if let Some(cb) = cb {
            // Pencere iletisinin içinde Slint özelliklerine dokunulmaz: sonraki turda.
            slint::Timer::single_shot(std::time::Duration::ZERO, move || cb(state));
        }
    }

    fn scale(hwnd: HWND) -> (u32, f32) {
        // SAFETY: geçerli pencere tutamacı.
        let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
        (dpi, dpi as f32 / 96.0)
    }

    /// Üst kenar boyutlandırma kalınlığı (fiziksel px).
    fn frame_y(dpi: u32) -> i32 {
        // SAFETY: yalnız sistem ölçüsü okur.
        unsafe {
            GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi)
                + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi)
        }
    }

    fn zone_at(hwnd: HWND, lparam: LPARAM) -> Zone {
        let mut pt = POINT {
            x: (lparam & 0xFFFF) as i16 as i32,
            y: ((lparam >> 16) & 0xFFFF) as i16 as i32,
        };
        let mut rc = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        // SAFETY: geçerli tutamaç ve yerel yapılar.
        unsafe {
            ScreenToClient(hwnd, &mut pt);
            GetClientRect(hwnd, &mut rc);
        }
        let (dpi, s) = scale(hwnd);
        // SAFETY: geçerli pencere tutamacı.
        let maximized = unsafe { IsZoomed(hwnd) } != 0;
        hit_zone(
            pt.x as f32 / s,
            pt.y as f32 / s,
            rc.right as f32 / s,
            frame_y(dpi) as f32 / s,
            maximized,
        )
    }

    fn call_old(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        let old = OLD_PROC.load(Ordering::Relaxed);
        // SAFETY: OLD_PROC, SetWindowLongPtrW'nin döndürdüğü önceki pencere işlevidir.
        unsafe {
            let old: WNDPROC = std::mem::transmute::<isize, WNDPROC>(old);
            CallWindowProcW(old, hwnd, msg, wparam, lparam)
        }
    }

    fn set_hover(hwnd: HWND, on: bool) {
        if MAX_HOVER.swap(on, Ordering::Relaxed) != on {
            if !on {
                MAX_PRESSED.store(false, Ordering::Relaxed);
            }
            notify(hwnd);
        }
    }

    unsafe extern "system" fn wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_NCCALCSIZE if wparam != 0 => {
                // SAFETY: wparam TRUE iken lparam NCCALCSIZE_PARAMS gösterir.
                let params = unsafe { &mut *(lparam as *mut NCCALCSIZE_PARAMS) };
                let top = params.rgrc[0].top;
                let r = call_old(hwnd, msg, wparam, lparam);
                if r != 0 {
                    return r;
                }
                let mut new_top = top;
                // SAFETY: geçerli pencere tutamacı.
                if unsafe { IsZoomed(hwnd) } != 0 {
                    new_top += frame_y(scale(hwnd).0);
                }
                params.rgrc[0].top = new_top;
                0
            }
            WM_NCHITTEST => {
                let r = call_old(hwnd, msg, wparam, lparam);
                if r != HTCLIENT as LRESULT {
                    return r;
                }
                (match zone_at(hwnd, lparam) {
                    Zone::Client => HTCLIENT,
                    Zone::Caption => HTCAPTION,
                    Zone::Max => HTMAXBUTTON,
                    Zone::Top => HTTOP,
                    Zone::TopLeft => HTTOPLEFT,
                    Zone::TopRight => HTTOPRIGHT,
                }) as LRESULT
            }
            WM_NCMOUSEMOVE => {
                let on = wparam == HTMAXBUTTON as WPARAM;
                if on {
                    let mut t = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE | TME_NONCLIENT,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    // SAFETY: doğru boyutta yerel yapı.
                    unsafe { TrackMouseEvent(&mut t) };
                }
                set_hover(hwnd, on);
                call_old(hwnd, msg, wparam, lparam)
            }
            WM_NCMOUSELEAVE => {
                set_hover(hwnd, false);
                call_old(hwnd, msg, wparam, lparam)
            }
            WM_MOUSEMOVE => {
                set_hover(hwnd, false);
                call_old(hwnd, msg, wparam, lparam)
            }
            // Büyüt düğmesinde Windows'un klasik düğme izlemesi başlamasın.
            WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if wparam == HTMAXBUTTON as WPARAM => {
                MAX_PRESSED.store(true, Ordering::Relaxed);
                notify(hwnd);
                0
            }
            WM_NCLBUTTONUP if wparam == HTMAXBUTTON as WPARAM => {
                if MAX_PRESSED.swap(false, Ordering::Relaxed) {
                    toggle_maximize_hwnd(hwnd);
                }
                notify(hwnd);
                0
            }
            WM_SIZE => {
                let r = call_old(hwnd, msg, wparam, lparam);
                notify(hwnd);
                r
            }
            _ => call_old(hwnd, msg, wparam, lparam),
        }
    }

    fn toggle_maximize_hwnd(hwnd: HWND) {
        // SAFETY: geçerli pencere tutamacı.
        unsafe {
            if IsZoomed(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            } else {
                ShowWindow(hwnd, SW_MAXIMIZE);
            }
        }
    }

    fn hwnd_of(window: &slint::Window) -> Option<HWND> {
        window
            .with_winit_window(|w| {
                let handle = w.window_handle().ok()?;
                match handle.as_raw() {
                    RawWindowHandle::Win32(h) => Some(h.hwnd.get() as HWND),
                    _ => None,
                }
            })
            .flatten()
    }

    /// Pencere işlevini bir kez sarar. Pencere henüz yoksa `false`.
    pub fn install(window: &slint::Window, on_state: Notify) -> bool {
        if INSTALLED.load(Ordering::Relaxed) {
            return true;
        }
        let Some(hwnd) = hwnd_of(window) else {
            return false;
        };
        NOTIFY.with(|n| *n.borrow_mut() = Some(std::rc::Rc::new(on_state)));
        // SAFETY: geçerli tutamaç; yeni işlev önceki işlevi CallWindowProcW ile çağırır.
        unsafe {
            let old = SetWindowLongPtrW(hwnd, GWLP_WNDPROC, wndproc as *const () as usize as isize);
            OLD_PROC.store(old, Ordering::Relaxed);
            INSTALLED.store(true, Ordering::Relaxed);
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED
                    | SWP_NOMOVE
                    | SWP_NOSIZE
                    | SWP_NOZORDER
                    | SWP_NOOWNERZORDER
                    | SWP_NOACTIVATE,
            );
        }
        notify(hwnd);
        true
    }

    pub fn toggle_maximize(window: &slint::Window) {
        if let Some(h) = hwnd_of(window) {
            toggle_maximize_hwnd(h);
        }
    }
}

/// Barın Slint'e bildirilen durumu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BarState {
    pub max_hover: bool,
    pub max_pressed: bool,
    pub maximized: bool,
}

#[cfg(target_os = "windows")]
pub use imp::{install, toggle_maximize};

#[cfg(not(target_os = "windows"))]
pub fn install(_window: &slint::Window, _on_state: Box<dyn Fn(BarState)>) -> bool {
    false
}

#[cfg(not(target_os = "windows"))]
pub fn toggle_maximize(window: &slint::Window) {
    window.set_maximized(!window.is_maximized());
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: f32 = 1440.0;

    #[test]
    fn setting_defaults_to_flowy() {
        assert!(uses_flowy_bar(None));
        assert!(uses_flowy_bar(Some("flowy")));
        assert!(!uses_flowy_bar(Some("windows")));
    }

    #[test]
    fn buttons_are_right_aligned() {
        assert_eq!(button_x(W, 0), (W - 48.0, W - 8.0));
        assert_eq!(button_x(W, 1), (W - 92.0, W - 52.0));
        assert_eq!(button_x(W, 2), (W - 136.0, W - 96.0));
    }

    #[test]
    fn zones() {
        // Barın boş kısmı sürükleme, altı istemci.
        assert_eq!(hit_zone(600.0, 20.0, W, 8.0, false), Zone::Caption);
        assert_eq!(hit_zone(600.0, 41.0, W, 8.0, false), Zone::Client);
        // Büyüt düğmesi Snap Layouts için, diğerleri Slint'te.
        assert_eq!(hit_zone(W - 70.0, 20.0, W, 8.0, false), Zone::Max);
        assert_eq!(hit_zone(W - 20.0, 20.0, W, 8.0, false), Zone::Client);
        assert_eq!(hit_zone(W - 110.0, 20.0, W, 8.0, false), Zone::Client);
        // Düğme aralığı sürükleme.
        assert_eq!(hit_zone(W - 50.0, 20.0, W, 8.0, false), Zone::Caption);
        // Üst kenar boyutlandırma; büyütülünce yok.
        assert_eq!(hit_zone(600.0, 3.0, W, 8.0, false), Zone::Top);
        assert_eq!(hit_zone(5.0, 3.0, W, 8.0, false), Zone::TopLeft);
        assert_eq!(hit_zone(W - 5.0, 3.0, W, 8.0, false), Zone::TopRight);
        assert_eq!(hit_zone(600.0, 3.0, W, 8.0, true), Zone::Caption);
        assert_eq!(hit_zone(W - 70.0, 3.0, W, 8.0, true), Zone::Max);
    }
}
