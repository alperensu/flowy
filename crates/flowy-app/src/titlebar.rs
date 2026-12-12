//! Flowy üst barı (Windows): yerel başlık çubuğu istemci alanına alınır, üç pencere
//! düğmesi Slint'te çizilir. Pencere çerçevesi (kenardan boyutlandırma, yaslama, Snap
//! Layouts, gölge, Mica) Windows'ta kalır:
//! - WM_NCCALCSIZE: üst çerçeve istemciye katılır; büyütülünce ekran dışına taşan kalınlık
//!   kadar içerik aşağı itilir.
//! - WM_NCHITTEST: barın boş kısmı HTCAPTION (sürükleme, çift tıkla büyütme, sağ tıkla
//!   sistem menüsü), büyüt düğmesi HTMAXBUTTON (Windows 11 Snap Layouts), üst kenar HTTOP.
//! - Sol baştaki geri ve ileri düğmeleri (Spotify gibi) istemci bölgesidir: sürükleme
//!   alanından çıkarılır, böylece tıklamaları pencereyi sürüklemez ya da çift tıkla büyütmez.
//! - Büyüt düğmesinin tıklaması yerel (NC) iletilerden alınır; küçült ve kapat Slint'te.
//!
//! Düzen sabitleri Slint ile ortaktır (`Settings.tb-*`); vuruş bölgesi saf işlevle hesaplanır.

/// Slint'teki `Settings.tb-*` ölçüleri, mantıksal piksel.
#[derive(Clone, Copy)]
pub struct Layout {
    pub bar_h: f32,
    pub btn_w: f32,
    pub btn_h: f32,
    pub gap: f32,
    pub margin: f32,
}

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

impl Layout {
    /// Sağdan `i`. düğmenin (0 = kapat, 1 = büyüt, 2 = küçült) tam dikdörtgeni.
    fn button_rect(self, width: f32, i: u32) -> (f32, f32, f32, f32) {
        let right = width - self.margin - i as f32 * (self.btn_w + self.gap);
        let top = (self.bar_h - self.btn_h) / 2.0;
        (right - self.btn_w, top, right, top + self.btn_h)
    }

    /// Soldan `i`. gezinme düğmesinin (0 = geri, 1 = ileri) tam dikdörtgeni.
    fn nav_rect(self, i: u32) -> (f32, f32, f32, f32) {
        let left = self.margin + i as f32 * (self.btn_w + self.gap);
        let top = (self.bar_h - self.btn_h) / 2.0;
        (left, top, left + self.btn_w, top + self.btn_h)
    }

    /// `resize_band`: üst kenar boyutlandırma şeridi (büyütülmüşken ya da şerit dışında false).
    /// Gezinme düğmeleri şeride girmez: sol üst köşe tutamacı birkaç pikselde bile kaybolmasın.
    fn button_zone(self, x: f32, y: f32, width: f32, resize_band: bool) -> Option<Zone> {
        let nav = !resize_band
            && (0..2).any(|i| {
                let (left, top, right, bottom) = self.nav_rect(i);
                x >= left && x < right && y >= top && y < bottom
            });
        if nav {
            return Some(Zone::Client);
        }
        (0..3).find_map(|i| {
            let (left, top, right, bottom) = self.button_rect(width, i);
            if !(x >= left && x < right && y >= top && y < bottom) {
                return None;
            }
            match i {
                // Büyüt düğmesi şeritte bile Snap Layouts için kalır.
                1 => Some(Zone::Max),
                // Kapat ve küçült: üst kenar boyutlandırma şeridi düğmeden önce gelir.
                _ if resize_band => None,
                _ => Some(Zone::Client),
            }
        })
    }

    /// `border` üst kenar boyutlandırma kalınlığı, mantıksal piksel.
    pub fn hit_zone(self, x: f32, y: f32, width: f32, border: f32, maximized: bool) -> Zone {
        if y >= self.bar_h || y < 0.0 {
            return Zone::Client;
        }
        if let Some(zone) = self.button_zone(x, y, width, !maximized && y < border) {
            return zone;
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
        Zone::Caption
    }
}

#[cfg(target_os = "windows")]
mod imp {
    use super::{Layout, Zone};
    use std::cell::{Cell, RefCell};
    use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

    use slint::winit_030::WinitWindowAccessor;
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::Foundation::{
        GetLastError, HWND, LPARAM, LRESULT, POINT, RECT, SetLastError, WPARAM,
    };
    use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
    use windows_sys::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT, TrackMouseEvent,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CallWindowProcW, DefWindowProcW, GWLP_WNDPROC, GetClientRect, HTCAPTION, HTCLIENT,
        HTMAXBUTTON, HTTOP, HTTOPLEFT, HTTOPRIGHT, IsZoomed, NCCALCSIZE_PARAMS, SM_CXPADDEDBORDER,
        SM_CYSIZEFRAME, SW_MAXIMIZE, SW_RESTORE, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE,
        SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER, SetWindowLongPtrW, SetWindowPos, ShowWindow,
        WM_MOUSEMOVE, WM_NCCALCSIZE, WM_NCHITTEST, WM_NCLBUTTONDBLCLK, WM_NCLBUTTONDOWN,
        WM_NCLBUTTONUP, WM_NCMOUSELEAVE, WM_NCMOUSEMOVE, WM_SIZE, WNDPROC,
    };

    static OLD_PROC: AtomicIsize = AtomicIsize::new(0);
    static MAX_PRESSED: AtomicBool = AtomicBool::new(false);
    static MAX_HOVER: AtomicBool = AtomicBool::new(false);

    /// Barın durumu Slint'e (hover, basılı, büyütülmüş) olay döngüsünde bildirilir.
    pub type Notify = Box<dyn Fn(super::BarState)>;
    thread_local! {
        static LAYOUT: Cell<Option<Layout>> = const { Cell::new(None) };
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

    fn zone_at(layout: Layout, hwnd: HWND, lparam: LPARAM, buttons_only: bool) -> Option<Zone> {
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
        if unsafe { ScreenToClient(hwnd, &mut pt) == 0 || GetClientRect(hwnd, &mut rc) == 0 } {
            return None;
        }
        let (dpi, s) = scale(hwnd);
        let (x, y, width) = (pt.x as f32 / s, pt.y as f32 / s, rc.right as f32 / s);
        // SAFETY: geçerli pencere tutamacı.
        let maximized = unsafe { IsZoomed(hwnd) } != 0;
        let border = frame_y(dpi) as f32 / s;
        if buttons_only {
            // Sistem zaten boyutlandırma bölgesi döndürdü: şerit düğmelerden önce gelir.
            return layout.button_zone(x, y, width, !maximized && y < border);
        }
        Some(layout.hit_zone(x, y, width, border, maximized))
    }

    fn call_old(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        let old = OLD_PROC.load(Ordering::Relaxed);
        // SAFETY: OLD_PROC, SetWindowLongPtrW'nin döndürdüğü önceki pencere işlevidir.
        unsafe {
            if old == 0 {
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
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
        let Some(layout) = LAYOUT.with(Cell::get) else {
            return call_old(hwnd, msg, wparam, lparam);
        };
        match msg {
            WM_NCCALCSIZE if wparam != 0 => {
                let params = lparam as *mut NCCALCSIZE_PARAMS;
                // SAFETY: wparam TRUE iken lparam geçerli NCCALCSIZE_PARAMS gösterir.
                let top = unsafe { (*params).rgrc[0].top };
                let r = call_old(hwnd, msg, wparam, lparam);
                if r != 0 {
                    return r;
                }
                let mut new_top = top;
                // SAFETY: geçerli pencere tutamacı.
                if unsafe { IsZoomed(hwnd) } != 0 {
                    new_top += frame_y(scale(hwnd).0);
                }
                // SAFETY: önceki pencere işlevi döndü, yapı hâlâ bu ileti için geçerli.
                unsafe { (*params).rgrc[0].top = new_top };
                0
            }
            WM_NCHITTEST => {
                let r = call_old(hwnd, msg, wparam, lparam);
                let buttons_only = match r as u32 {
                    HTCLIENT => false,
                    HTTOP | HTTOPLEFT | HTTOPRIGHT => true,
                    _ => return r,
                };
                let Some(zone) = zone_at(layout, hwnd, lparam, buttons_only) else {
                    return r;
                };
                (match zone {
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

    fn refresh_frame(hwnd: HWND) -> std::io::Result<()> {
        // SAFETY: geçerli tutamaç, bayraklar boyut ve konumu korur.
        let ok = unsafe {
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
            )
        };
        if ok == 0 {
            return Err(std::io::Error::other(format!(
                "SetWindowPos: {}",
                std::io::Error::last_os_error()
            )));
        }
        Ok(())
    }

    fn replace_proc(hwnd: HWND, proc: isize) -> std::io::Result<isize> {
        // SAFETY: geçerli tutamaç, proc aynı iş parçacığına ait pencere işlevi.
        unsafe {
            SetLastError(0);
            let old = SetWindowLongPtrW(hwnd, GWLP_WNDPROC, proc);
            if old == 0 {
                let error = GetLastError();
                if error != 0 {
                    return Err(std::io::Error::other(format!(
                        "SetWindowLongPtrW: {}",
                        std::io::Error::from_raw_os_error(error as i32)
                    )));
                }
            }
            Ok(old)
        }
    }

    /// `Ok(false)`: pencere henüz hazır değil, `Err`: sistem çubuğuna dön.
    pub fn install(
        window: &slint::Window,
        layout: Layout,
        on_state: Notify,
    ) -> std::io::Result<bool> {
        if LAYOUT.with(Cell::get).is_some() {
            return Ok(true);
        }
        let Some(hwnd) = hwnd_of(window) else {
            return Ok(false);
        };
        // Çalışırken kapatılıp yeniden açılabilir: yordam bir kez takılır, `uninstall` yalnız
        // düzeni kaldırır (yordam sistem işlevine iletir).
        let old = if OLD_PROC.load(Ordering::Relaxed) != 0 {
            OLD_PROC.load(Ordering::Relaxed)
        } else {
            let old = replace_proc(hwnd, wndproc as *const () as isize)?;
            OLD_PROC.store(old, Ordering::Relaxed);
            old
        };
        LAYOUT.with(|l| l.set(Some(layout)));
        if let Err(e) = refresh_frame(hwnd) {
            // Kurulum geri alınamasa bile yordam sistem işlevine doğrudan iletir.
            LAYOUT.with(|l| l.set(None));
            if let Err(rollback) = replace_proc(hwnd, old).and_then(|_| refresh_frame(hwnd)) {
                crate::warn(format!(
                    "Windows başlık çubuğu geri yüklenemedi: {rollback}"
                ));
            }
            return Err(e);
        }
        NOTIFY.with(|n| *n.borrow_mut() = Some(std::rc::Rc::new(on_state)));
        notify(hwnd);
        Ok(true)
    }

    /// Flowy üst barını kaldırır: Windows başlık çubuğu geri gelir. Yaslama, kapatma ve
    /// tepsiye küçültme Windows'un kendi iletileriyle (WM_CLOSE) çalışmayı sürdürür.
    pub fn uninstall(window: &slint::Window) -> std::io::Result<()> {
        if LAYOUT.with(Cell::get).is_none() {
            return Ok(());
        }
        LAYOUT.with(|l| l.set(None));
        NOTIFY.with(|n| *n.borrow_mut() = None);
        MAX_HOVER.store(false, Ordering::Relaxed);
        MAX_PRESSED.store(false, Ordering::Relaxed);
        match hwnd_of(window) {
            Some(hwnd) => refresh_frame(hwnd),
            None => Ok(()),
        }
    }

    pub fn toggle_maximize(window: &slint::Window) {
        if let Some(h) = hwnd_of(window) {
            toggle_maximize_hwnd(h);
        }
    }
}

/// Flowy üst barını pencere hazır olunca (en çok ~3 sn) kurar; kurulamazsa Windows başlık
/// çubuğu kalır ve içerik eski yerine döner.
pub fn schedule_install(weak: slint::Weak<crate::AppWindow>, tries: u32) {
    use slint::ComponentHandle;
    let delay = if tries == 0 {
        std::time::Duration::ZERO
    } else {
        std::time::Duration::from_millis(16)
    };
    slint::Timer::single_shot(delay, move || {
        let Some(ui) = weak.upgrade() else { return };
        let target = ui.as_weak();
        let g = ui.global::<crate::Settings>();
        let result = install(
            ui.window(),
            Layout {
                bar_h: g.get_tb_h(),
                btn_w: g.get_tb_btn_w(),
                btn_h: g.get_tb_btn_h(),
                gap: g.get_tb_gap(),
                margin: g.get_tb_margin(),
            },
            Box::new(move |s| {
                if let Some(ui) = target.upgrade() {
                    let g = ui.global::<crate::Settings>();
                    g.set_maximized(s.maximized);
                    g.set_max_hover(s.max_hover);
                    g.set_max_pressed(s.max_pressed);
                }
            }),
        );
        match result {
            Ok(true) => return,
            Ok(false) if tries < 180 => return schedule_install(weak, tries + 1),
            Ok(false) => crate::warn("Flowy üst barı için pencere hazır olmadı"),
            Err(e) => crate::warn(format!("Flowy üst barı kurulamadı: {e}")),
        }
        g.set_titlebar(false);
    });
}

/// Üst bar stilini çalışırken değiştirir: `flowy` true ise Flowy düğmeleri, değilse Windows
/// başlık çubuğu. Yeniden başlatma gerekmez.
pub fn apply_live(ui: &crate::AppWindow, flowy: bool) {
    use slint::ComponentHandle;
    let g = ui.global::<crate::Settings>();
    if flowy {
        g.set_titlebar(true);
        schedule_install(ui.as_weak(), 0);
    } else {
        g.set_titlebar(false);
        g.set_maximized(false);
        g.set_max_hover(false);
        g.set_max_pressed(false);
        if let Err(e) = uninstall(ui.window()) {
            crate::warn(format!("Windows başlık çubuğu geri yüklenemedi: {e}"));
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
pub use imp::{install, toggle_maximize, uninstall};

#[cfg(not(target_os = "windows"))]
pub fn install(
    _window: &slint::Window,
    _layout: Layout,
    _on_state: Box<dyn Fn(BarState)>,
) -> std::io::Result<bool> {
    Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
}

#[cfg(not(target_os = "windows"))]
pub fn uninstall(_window: &slint::Window) -> std::io::Result<()> {
    Ok(())
}

#[cfg(not(target_os = "windows"))]
pub fn toggle_maximize(window: &slint::Window) {
    window.set_maximized(!window.is_maximized());
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: f32 = 1440.0;
    const LAYOUT: Layout = Layout {
        bar_h: 40.0,
        btn_w: 40.0,
        btn_h: 28.0,
        gap: 4.0,
        margin: 8.0,
    };

    #[test]
    fn setting_defaults_to_flowy() {
        assert!(uses_flowy_bar(None));
        assert!(uses_flowy_bar(Some("flowy")));
        assert!(!uses_flowy_bar(Some("windows")));
    }

    #[test]
    fn buttons_are_right_aligned() {
        assert_eq!(LAYOUT.button_rect(W, 0), (W - 48.0, 6.0, W - 8.0, 34.0));
        assert_eq!(LAYOUT.button_rect(W, 1), (W - 92.0, 6.0, W - 52.0, 34.0));
        assert_eq!(LAYOUT.button_rect(W, 2), (W - 136.0, 6.0, W - 96.0, 34.0));
    }

    #[test]
    fn nav_buttons_are_left_aligned() {
        assert_eq!(LAYOUT.nav_rect(0), (8.0, 6.0, 48.0, 34.0));
        assert_eq!(LAYOUT.nav_rect(1), (52.0, 6.0, 92.0, 34.0));
    }

    #[test]
    fn nav_buttons_are_not_draggable() {
        let hit = |x, y, maximized| LAYOUT.hit_zone(x, y, W, 8.0, maximized);
        // Her iki düğmenin içi (geri, ileri) istemcidir: sürükleme ve çift tık yok.
        for x in [8.0, 28.0, 47.9, 52.0, 72.0, 91.9] {
            assert_eq!(hit(x, 20.0, false), Zone::Client, "x={x}");
            assert_eq!(hit(x, 20.0, true), Zone::Client, "x={x} büyütülmüş");
        }
        // Üst kenar boyutlandırma şeridi (köşe dahil) düğme piksellerinden önce gelir.
        assert_eq!(hit(28.0, 6.0, false), Zone::Top);
        assert_eq!(hit(10.0, 7.0, false), Zone::TopLeft);
        assert_eq!(hit(28.0, 8.0, false), Zone::Client);
        // Büyütülmüşken boyutlandırma yok: düğme istemci kalır.
        assert_eq!(hit(28.0, 6.0, true), Zone::Client);
        // Düğme aralığı ve çevresi sürükleme alanı olarak kalır.
        assert_eq!(hit(50.0, 20.0, false), Zone::Caption);
        assert_eq!(hit(4.0, 20.0, false), Zone::Caption);
        assert_eq!(hit(92.0, 20.0, false), Zone::Caption);
        // Düğmenin üstündeki ve altındaki şerit de sürüklemedir.
        assert_eq!(hit(28.0, 36.0, false), Zone::Caption);
    }

    #[test]
    fn buttons_only_path_lets_the_resize_band_win() {
        // WM_NCHITTEST sistem HTTOP* döndürdüğünde yalnız düğme bölgesi sorulur.
        let zone = |x, y, band| LAYOUT.button_zone(x, y, W, band);
        // Şerit içinde geri/ileri düğmesi yutmaz (sistem boyutlandırması korunur).
        assert_eq!(zone(10.0, 7.0, true), None);
        assert_eq!(zone(28.0, 7.0, true), None);
        // Şerit dışında ya da büyütülmüşken düğme istemcidir.
        assert_eq!(zone(28.0, 10.0, false), Some(Zone::Client));
        assert_eq!(zone(28.0, 7.0, false), Some(Zone::Client));
        // Büyüt düğmesi şeritte bile Snap Layouts için kalır.
        assert_eq!(zone(W - 70.0, 7.0, true), Some(Zone::Max));
        // Kapat (i=0) ve küçült (i=2) şeritte boyutlandırmaya yol verir; şerit dışında istemci.
        for x in [W - 30.0, W - 116.0] {
            assert_eq!(zone(x, 7.0, true), None, "x={x}");
            assert_eq!(zone(x, 10.0, false), Some(Zone::Client), "x={x}");
        }
    }

    #[test]
    fn top_edge_over_close_and_minimize_resizes() {
        let hit = |x, y, maximized| LAYOUT.hit_zone(x, y, W, 8.0, maximized);
        // Düğmelerin üst 2 pikseli (y 6-8) boyutlandırma şeridine aittir.
        assert_eq!(hit(W - 30.0, 7.0, false), Zone::Top);
        assert_eq!(hit(W - 116.0, 7.0, false), Zone::Top);
        // Şerit altında düğme tıklanabilir kalır; büyütülmüşken şerit yoktur.
        assert_eq!(hit(W - 30.0, 10.0, false), Zone::Client);
        assert_eq!(hit(W - 116.0, 10.0, false), Zone::Client);
        assert_eq!(hit(W - 30.0, 7.0, true), Zone::Client);
        assert_eq!(hit(W - 116.0, 7.0, true), Zone::Client);
    }

    #[test]
    fn zones() {
        let hit_zone = |x, y, w, border, maximized| LAYOUT.hit_zone(x, y, w, border, maximized);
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
        assert_eq!(hit_zone(W - 70.0, 3.0, W, 8.0, true), Zone::Caption);
    }

    #[test]
    fn maximize_requires_both_axes_and_wins_over_resize_on_button_pixels() {
        let (left, top, right, bottom) = LAYOUT.button_rect(W, 1);
        let hit = |x, y| LAYOUT.hit_zone(x, y, W, 8.0, false);
        assert_eq!(hit(left, top), Zone::Max);
        assert_eq!(hit(right - 0.1, bottom - 0.1), Zone::Max);
        assert_eq!(hit(left - 0.1, top), Zone::Top);
        assert_eq!(hit(right, top), Zone::Top);
        assert_eq!(hit(left, top - 0.1), Zone::Top);
        assert_eq!(hit(left, bottom), Zone::Caption);
        assert_eq!(hit(left, 38.0), Zone::Caption);
        // Kapat ve küçült şeritte boyutlandırmaya yol verir; altı düğme olarak kalır.
        assert_eq!(hit(W - 20.0, top), Zone::Top);
        assert_eq!(hit(W - 116.0, top), Zone::Top);
        assert_eq!(hit(W - 20.0, 8.0), Zone::Client);
        assert_eq!(hit(W - 116.0, 8.0), Zone::Client);
    }
}
