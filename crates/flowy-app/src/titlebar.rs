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

/// Temanın kendi üst sırası yokken barın yüksekliği (Slint `Settings.tb-h` varsayılanı).
pub const BAR_H: f32 = 40.0;

/// macOS tarzı bar: renkli nokta düğmesinin vuruş genişliği ve aralığı (Slint `Settings.tb-dot-*`).
pub const MAC_DOT_W: f32 = 22.0;
pub const MAC_DOT_GAP: f32 = 2.0;
/// Noktalar ile geri/ileri düğmeleri arasındaki boşluk.
pub const MAC_NAV_GAP: f32 = 12.0;

/// Flowy üst barının görünümü (Windows'un kendi çubuğu bunlardan biri değildir).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BarStyle {
    /// Sağda üç hap düğme.
    #[default]
    Flowy,
    /// Aynı yerleşim; düğmeler yalnız üzerine gelince belirir.
    Minimal,
    /// Solda renkli noktalar (kapat, küçült, büyüt).
    Mac,
}

impl BarStyle {
    /// Kayıtlı ayardan stil; `"windows"` Flowy barı değildir (`None`). Bilinmeyen değer Flowy.
    pub fn from_setting(setting: Option<&str>) -> Option<BarStyle> {
        match setting {
            Some("windows") => None,
            Some("minimal") => Some(BarStyle::Minimal),
            Some("mac") => Some(BarStyle::Mac),
            _ => Some(BarStyle::Flowy),
        }
    }

    /// Ayarlar'daki seçenek sırası: 0 Flowy, 1 Windows, 2 Minimal, 3 macOS tarzı.
    pub fn from_index(i: i32) -> Option<BarStyle> {
        match i {
            1 => None,
            2 => Some(BarStyle::Minimal),
            3 => Some(BarStyle::Mac),
            _ => Some(BarStyle::Flowy),
        }
    }

    pub fn index_of(style: Option<BarStyle>) -> i32 {
        match style {
            Some(BarStyle::Flowy) => 0,
            None => 1,
            Some(BarStyle::Minimal) => 2,
            Some(BarStyle::Mac) => 3,
        }
    }

    pub fn setting(style: Option<BarStyle>) -> &'static str {
        match style {
            Some(BarStyle::Flowy) => "flowy",
            None => "windows",
            Some(BarStyle::Minimal) => "minimal",
            Some(BarStyle::Mac) => "mac",
        }
    }

    /// Slint `Settings.tb-style` değeri.
    pub fn slint_index(self) -> i32 {
        match self {
            BarStyle::Flowy => 0,
            BarStyle::Minimal => 1,
            BarStyle::Mac => 2,
        }
    }
}

/// Slint'teki `Settings.tb-*` ölçüleri, mantıksal piksel.
#[derive(Clone, Copy)]
pub struct Layout {
    pub bar_h: f32,
    pub btn_w: f32,
    pub btn_h: f32,
    pub gap: f32,
    pub margin: f32,
    pub style: BarStyle,
    /// Tema üst sırasının fareyle kullanılan yatay aralıkları; barın kalanı sürükler.
    pub client: [(f32, f32); 2],
}

/// Ayar değeri: `"windows"` dışındaki her şey Flowy barı.
pub fn uses_flowy_bar(setting: Option<&str>) -> bool {
    BarStyle::from_setting(setting).is_some()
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

/// Tema üst sırası: barın yüksekliği ve tıklanan aralıkları (`Plakci.ust-alan`).
#[derive(Clone, Copy)]
pub struct Area {
    pub bar_h: f32,
    pub client: [(f32, f32); 2],
}

impl Layout {
    fn with_area(self, area: Option<Area>) -> Layout {
        match area {
            Some(a) => Layout {
                bar_h: a.bar_h,
                client: a.client,
                ..self
            },
            None => self,
        }
    }

    /// Pencere düğmesinin (0 = kapat, 1 = büyüt, 2 = küçült) tam dikdörtgeni. Flowy ve Minimal
    /// stilde sağdan sayılır; macOS stilinde noktalar solda kapat, küçült, büyüt sırasındadır.
    fn button_rect(self, width: f32, i: u32) -> (f32, f32, f32, f32) {
        let top = (self.bar_h - self.btn_h) / 2.0;
        if self.style == BarStyle::Mac {
            let slot = match i {
                0 => 0.0,
                2 => 1.0,
                _ => 2.0,
            };
            let left = self.margin + slot * (MAC_DOT_W + MAC_DOT_GAP);
            return (left, top, left + MAC_DOT_W, top + self.btn_h);
        }
        let right = width - self.margin - i as f32 * (self.btn_w + self.gap);
        (right - self.btn_w, top, right, top + self.btn_h)
    }

    /// Soldan `i`. gezinme düğmesinin (0 = geri, 1 = ileri) tam dikdörtgeni. macOS stilinde
    /// noktaların sağındadır.
    fn nav_rect(self, i: u32) -> (f32, f32, f32, f32) {
        let start = if self.style == BarStyle::Mac {
            self.margin + 3.0 * MAC_DOT_W + 2.0 * MAC_DOT_GAP + MAC_NAV_GAP
        } else {
            self.margin
        };
        let left = start + i as f32 * (self.btn_w + self.gap);
        let top = (self.bar_h - self.btn_h) / 2.0;
        (left, top, left + self.btn_w, top + self.btn_h)
    }

    /// `resize_band`: üst kenar boyutlandırma şeridi (büyütülmüşken ya da şerit dışında false).
    /// Gezinme düğmeleri şeride girmez: sol üst köşe tutamacı birkaç pikselde bile kaybolmasın.
    /// Bar düğmeden alçaksa (Flowfy tam ekran sözler) düğme çizilmiyordur.
    fn button_zone(self, x: f32, y: f32, width: f32, resize_band: bool) -> Option<Zone> {
        if self.bar_h < self.btn_h {
            return None;
        }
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
        if self.client.iter().any(|&(a, b)| x >= a && x < b) {
            return Zone::Client;
        }
        Zone::Caption
    }
}

#[cfg(target_os = "windows")]
mod imp {
    use super::{Area, Layout, Zone};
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
        CallWindowProcW, DefWindowProcW, GWLP_WNDPROC, GetClientRect, GetWindowPlacement,
        GetWindowRect, HTCAPTION, HTCLIENT, HTMAXBUTTON, HTTOP, HTTOPLEFT, HTTOPRIGHT, IsZoomed,
        NCCALCSIZE_PARAMS, SET_WINDOW_POS_FLAGS, SIZE_MAXIMIZED, SIZE_MINIMIZED, SM_CXPADDEDBORDER,
        SM_CYSIZEFRAME, SW_MAXIMIZE, SW_RESTORE, SW_SHOWMINNOACTIVE, SWP_FRAMECHANGED,
        SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER, SetWindowLongPtrW,
        SetWindowPlacement, SetWindowPos, ShowWindow, WINDOWPLACEMENT, WM_DPICHANGED, WM_MOUSEMOVE,
        WM_NCCALCSIZE, WM_NCDESTROY, WM_NCHITTEST, WM_NCLBUTTONDBLCLK, WM_NCLBUTTONDOWN,
        WM_NCLBUTTONUP, WM_NCMOUSELEAVE, WM_NCMOUSEMOVE, WM_SIZE, WNDPROC,
    };

    static OLD_PROC: AtomicIsize = AtomicIsize::new(0);
    static MAX_PRESSED: AtomicBool = AtomicBool::new(false);
    static MAX_HOVER: AtomicBool = AtomicBool::new(false);

    /// Barın durumu Slint'e (hover, basılı, büyütülmüş) olay döngüsünde bildirilir.
    pub type Notify = Box<dyn Fn(super::BarState)>;
    thread_local! {
        static LAYOUT: Cell<Option<Layout>> = const { Cell::new(None) };
        static AREA: Cell<Option<Area>> = const { Cell::new(None) };
        static OFFSET: Cell<f32> = const { Cell::new(0.0) };
        static NOTIFY: RefCell<Option<std::rc::Rc<Notify>>> = const { RefCell::new(None) };
        static NUDGE: Cell<Option<Nudge>> = const { Cell::new(None) };
        static NUDGE_TIMER: slint::Timer = slint::Timer::default();
        static NUDGING: Cell<bool> = const { Cell::new(false) };
    }

    /// Süren yüzey tazelemesi (bkz. `nudge_surface`).
    #[derive(Clone, Copy)]
    struct Nudge {
        hwnd: HWND,
        original: (i32, i32),
        nudged: (i32, i32),
        /// Tazelemeden önceki iç alan boyu ve ölçek.
        client_height: i32,
        dpi: u32,
    }

    impl Nudge {
        fn active(self, size: Option<(i32, i32)>) -> bool {
            size == Some(self.nudged)
        }

        /// Tazeleme sürerken gelen `WM_SIZE` normal boyun düzeltilmesini gerektiriyor mu?
        /// `Some(komut)`: evet; küçültülmüş pencere etkinleştirilmeden kalır. Boy hâlâ
        /// geçiciyse (zaten büyütülmüş pencerenin tazelemesi) zamanlayıcı geri alacaktır.
        fn on_size(self, kind: u32, size: Option<(i32, i32)>) -> Option<Option<u32>> {
            if self.active(size) {
                return None;
            }
            match kind {
                SIZE_MAXIMIZED => Some(None),
                SIZE_MINIMIZED => Some(Some(SW_SHOWMINNOACTIVE as u32)),
                _ => None,
            }
        }

        /// Windows büyütürken geçici boyu normal boy olarak saklamışsa
        /// konumu koruyup yalnız bu boyu düzelt.
        fn correct_normal_size(self, rect: &mut RECT) -> bool {
            if !self.active(Some((rect.right - rect.left, rect.bottom - rect.top))) {
                return false;
            }
            rect.right = rect.left + self.original.0;
            rect.bottom = rect.top + self.original.1;
            true
        }
    }

    /// Geçici boy, ilk boyut iletisinden zamanlayıcıya kadar kaydedilmemeli.
    pub fn is_nudging() -> bool {
        NUDGING.with(Cell::get) || pending(NUDGE.with(Cell::get), |n| outer_size(n.hwnd))
    }

    /// Bekleyen tazelemede pencere hâlâ geçici boyda mı?
    fn pending(nudge: Option<Nudge>, size: impl FnOnce(Nudge) -> Option<(i32, i32)>) -> bool {
        nudge.is_some_and(|n| n.active(size(n)))
    }

    fn restore_normal_size(hwnd: HWND, kind: u32) {
        let Some(show) = NUDGE
            .with(Cell::get)
            .filter(|n| n.hwnd == hwnd)
            .and_then(|n| n.on_size(kind, outer_size(hwnd)))
        else {
            return;
        };
        // Önce zamanlayıcıyı durdur: SetWindowPlacement yeniden WM_SIZE gönderebilir.
        let Some(n) = cancel_nudge() else { return };
        let mut placement = WINDOWPLACEMENT {
            length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
            ..Default::default()
        };
        // SAFETY: pencere yordamında geçerli HWND ve boyu belirtilmiş yerel yapı.
        unsafe {
            if GetWindowPlacement(hwnd, &mut placement) != 0
                && n.correct_normal_size(&mut placement.rcNormalPosition)
            {
                if let Some(show) = show {
                    placement.showCmd = show;
                }
                if SetWindowPlacement(hwnd, &placement) == 0 {
                    crate::warn("pencerenin normal boyu geri alınamadı");
                }
            }
        }
    }

    #[cfg(test)]
    #[test]
    fn pending_nudge_skips_only_its_size_and_corrects_maximized_restore() {
        let n = Nudge {
            hwnd: std::ptr::null_mut(),
            original: (800, 600),
            nudged: (800, 601),
            client_height: 600,
            dpi: 96,
        };
        assert!(pending(Some(n), |_| Some((800, 601))));
        assert!(!pending(Some(n), |_| None));
        assert!(!pending(Some(n), |_| Some((800, 602))));
        assert!(!pending(None, |_| Some((800, 601))));
        let other = Some((1920, 1040));
        assert_eq!(n.on_size(SIZE_MAXIMIZED, other), Some(None));
        assert_eq!(
            n.on_size(SIZE_MINIMIZED, other),
            Some(Some(SW_SHOWMINNOACTIVE as u32))
        );
        assert_eq!(n.on_size(SIZE_MAXIMIZED, Some((800, 601))), None);
        assert_eq!(n.on_size(0, other), None);
        let mut rect = RECT {
            left: -100,
            top: 30,
            right: 700,
            bottom: 631,
        };
        assert!(n.correct_normal_size(&mut rect));
        assert_eq!(
            (rect.left, rect.top, rect.right, rect.bottom),
            (-100, 30, 700, 630)
        );
        assert!(!n.correct_normal_size(&mut rect));
    }

    /// Ölçek, tazeleme sürerken değişir. Sahte önceki pencere işlevi winit gibi yeni boyu o
    /// anki iç alandan hesaplar; çerçevesi, Windows'ta olduğu gibi, ileti başlarken kalınlaşmıştır.
    #[cfg(test)]
    #[test]
    fn a_scale_change_during_a_nudge_keeps_the_logical_size() {
        use std::sync::atomic::AtomicI32;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, SendMessageW, WM_NCCALCSIZE, WS_POPUP,
        };
        static BORDER: AtomicI32 = AtomicI32::new(8);

        unsafe extern "system" fn winit(
            hwnd: HWND,
            msg: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            let border = BORDER.load(Ordering::SeqCst);
            match msg {
                WM_NCCALCSIZE if wparam != 0 => {
                    // SAFETY: wparam TRUE iken lparam geçerli NCCALCSIZE_PARAMS gösterir.
                    let rect = unsafe { &mut (*(lparam as *mut NCCALCSIZE_PARAMS)).rgrc[0] };
                    rect.left += border;
                    rect.top += border;
                    rect.right -= border;
                    rect.bottom -= border;
                    0
                }
                WM_DPICHANGED => {
                    let ratio = f64::from((wparam & 0xFFFF) as u32) / f64::from(scale(hwnd).0);
                    let (w, h) = client_size(hwnd).unwrap();
                    let outer = |v: i32| (f64::from(v) * ratio).round() as i32 + 2 * border;
                    set_window_pos(hwnd, Some((outer(w), outer(h))), 0).unwrap();
                    0
                }
                // SAFETY: iletiyi olduğu gibi aktarır.
                _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
            }
        }

        i_slint_backend_testing::init_no_event_loop();
        let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
        // SAFETY: geçerli sınıf adı; gizli pencere bu iş parçacığında kurulup yok edilir.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                std::ptr::null(),
                WS_POPUP,
                0,
                0,
                400,
                300,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        assert!(!hwnd.is_null());
        replace_proc(hwnd, winit as *const () as isize).unwrap();
        let old = replace_proc(hwnd, wndproc as *const () as isize).unwrap();
        OLD_PROC.store(old, Ordering::Relaxed);
        set_window_pos(hwnd, Some((416, 312)), SWP_FRAMECHANGED).unwrap();
        assert_eq!(client_size(hwnd), Some((400, 296)));

        nudge_surface(hwnd);
        assert_eq!(client_size(hwnd), Some((400, 297)));
        BORDER.store(12, Ordering::SeqCst);
        let dpi = (scale(hwnd).0 * 3 / 2) as usize;
        // SAFETY: geçerli pencere; iletinin dikdörtgeni bu sınamada okunmaz.
        unsafe { SendMessageW(hwnd, WM_DPICHANGED, dpi | (dpi << 16), 0) };
        assert_eq!(client_size(hwnd), Some((600, 444)));
        assert!(NUDGE.with(Cell::get).is_none());
        // SAFETY: bu sınamanın kurduğu pencere.
        unsafe { DestroyWindow(hwnd) };
        OLD_PROC.store(0, Ordering::Relaxed);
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

    pub fn set_offset(offset: f32) {
        OFFSET.with(|o| o.set(offset));
    }

    pub fn set_area(area: Option<Area>) {
        AREA.with(|a| a.set(area));
    }

    fn zone_at(layout: Layout, hwnd: HWND, lparam: LPARAM, buttons_only: bool) -> Option<Zone> {
        let layout = layout.with_area(AREA.with(Cell::get));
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
        let offset = OFFSET.with(Cell::get);
        let button_x = x - offset;
        let button_width = width - offset;
        // SAFETY: geçerli pencere tutamacı.
        let maximized = unsafe { IsZoomed(hwnd) } != 0;
        let border = frame_y(dpi) as f32 / s;
        if buttons_only {
            // Sistem zaten boyutlandırma bölgesi döndürdü: şerit düğmelerden önce gelir.
            return layout.button_zone(button_x, y, button_width, !maximized && y < border);
        }
        // Köşe ve yeniden boyutlandırma şeritleri her zaman pencerenin kendi sınırındadır.
        if offset > 0.0 && y >= 0.0 && y < layout.bar_h {
            if let Some(zone) =
                layout.button_zone(button_x, y, button_width, !maximized && y < border)
            {
                return Some(zone);
            }
            if maximized || y >= border {
                return Some(if x < offset {
                    Zone::Client
                } else {
                    Zone::Caption
                });
            }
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
        // Kapanan pencerenin tutamacı zamanlayıcıda kalmasın.
        if msg == WM_NCDESTROY && NUDGE.with(Cell::get).is_some_and(|n| n.hwnd == hwnd) {
            cancel_nudge();
        }
        if msg == WM_SIZE {
            restore_normal_size(hwnd, wparam as u32);
        }
        if msg == WM_DPICHANGED && NUDGE.with(Cell::get).is_some_and(|n| n.hwnd == hwnd) {
            return rescale_nudged(hwnd, wparam, lparam);
        }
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

    /// Tazeleme sürerken ölçek değişti. winit yeni boyu o anki iç alandan hesaplar; ondan önce
    /// boya dokunmak çerçeveyi yeni ölçekle hesaplatıp o alanı bozardı. Bu yüzden winit geçici
    /// boydan hesaplar, fazlalık sonra ölçülüp geri alınır.
    fn rescale_nudged(hwnd: HWND, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        let nudge = cancel_nudge().filter(|n| n.active(outer_size(hwnd)));
        let result = call_old(hwnd, WM_DPICHANGED, wparam, lparam);
        // SAFETY: geçerli pencere tutamacı.
        if let Some(n) = nudge
            && unsafe { IsZoomed(hwnd) } == 0
            && let (Some((w, h)), Some((_, client))) = (outer_size(hwnd), client_size(hwnd))
        {
            let dpi = (wparam & 0xFFFF) as u32;
            // winit'in yuvarlamasıyla aynı: mantıksal boy korunur.
            let wanted = (f64::from(n.client_height) * f64::from(dpi) / f64::from(n.dpi)).round();
            if let Err(e) = set_window_pos(hwnd, Some((w, h + wanted as i32 - client)), 0) {
                crate::warn(format!("pencere boyu geri alınamadı: {e}"));
            }
        }
        result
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

    /// Çerçeveyi yeniden hesaplatır (WM_NCCALCSIZE). Dış boy aynı kalırken istemci alanı
    /// değiştiyse çizim yüzeyi de yeni boya geçirilir.
    fn refresh_frame(hwnd: HWND) -> std::io::Result<()> {
        let before = client_size(hwnd);
        set_window_pos(hwnd, None, SWP_FRAMECHANGED)?;
        if client_size(hwnd) != before {
            nudge_surface(hwnd);
        }
        Ok(())
    }

    /// `size` yoksa boy korunur. Konum, sıra ve odak hiç değişmez.
    fn set_window_pos(
        hwnd: HWND,
        size: Option<(i32, i32)>,
        flags: SET_WINDOW_POS_FLAGS,
    ) -> std::io::Result<()> {
        let (w, h) = size.unwrap_or_default();
        let keep_size = if size.is_none() { SWP_NOSIZE } else { 0 };
        let flags =
            flags | keep_size | SWP_NOMOVE | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_NOACTIVATE;
        // SAFETY: tutamaç geçersizse çağrı yalnız hata döndürür.
        if unsafe { SetWindowPos(hwnd, std::ptr::null_mut(), 0, 0, w, h, flags) } == 0 {
            return Err(std::io::Error::other(format!(
                "SetWindowPos: {}",
                std::io::Error::last_os_error()
            )));
        }
        Ok(())
    }

    fn client_size(hwnd: HWND) -> Option<(i32, i32)> {
        let mut rc = RECT::default();
        // SAFETY: geçerli yerel yapı.
        (unsafe { GetClientRect(hwnd, &mut rc) } != 0).then_some((rc.right, rc.bottom))
    }

    fn outer_size(hwnd: HWND) -> Option<(i32, i32)> {
        let mut rc = RECT::default();
        // SAFETY: geçerli yerel yapı.
        (unsafe { GetWindowRect(hwnd, &mut rc) } != 0)
            .then_some((rc.right - rc.left, rc.bottom - rc.top))
    }

    /// WGL'de yüzeyi yeniden boyutlandıran bir çağrı yoktur; boyu sürücü izler. Bazı sürücüler
    /// (Mesa) dış boy aynı kaldıysa (`SWP_NOSIZE`) istemci alanının büyüdüğünü görmez: içerik
    /// başlık çubuğu kadar yukarıda çizilir, tıklama alanı yerinde kalır. Dış boy bir piksel
    /// değiştirilip birkaç kare sonra geri alınır; ikisi de gerçek boyut değişimidir.
    fn nudge_surface(hwnd: HWND) {
        // Önceki tazeleme sürüyorsa onu geri almak da gerçek bir boyut değişimidir.
        if finish_nudge() {
            return;
        }
        let (Some((w, h)), Some((_, client_height))) = (outer_size(hwnd), client_size(hwnd)) else {
            return;
        };
        // Büyütülmüş ya da sınır boydaki pencere bir yönde değişmeyebilir.
        for dh in [1, -1] {
            NUDGING.with(|n| n.set(true));
            let resized = set_window_pos(hwnd, Some((w, h + dh)), 0);
            NUDGING.with(|n| n.set(false));
            if resized.is_err() {
                return;
            }
            let Some(nudged) = outer_size(hwnd).filter(|now| *now != (w, h)) else {
                continue;
            };
            NUDGE.with(|n| {
                n.set(Some(Nudge {
                    hwnd,
                    original: (w, h),
                    nudged,
                    client_height,
                    dpi: scale(hwnd).0,
                }))
            });
            NUDGE_TIMER.with(|t| {
                t.start(
                    slint::TimerMode::SingleShot,
                    std::time::Duration::from_millis(100),
                    || {
                        finish_nudge();
                    },
                )
            });
            return;
        }
    }

    /// Asıl boya döner. Arada pencere yeniden boyutlandırıldıysa o boy kalır (`false`).
    fn finish_nudge() -> bool {
        let Some(n) = cancel_nudge() else {
            return false;
        };
        if !n.active(outer_size(n.hwnd)) {
            return false;
        }
        match set_window_pos(n.hwnd, Some(n.original), 0) {
            Ok(()) => true,
            Err(e) => {
                crate::warn(format!("pencere boyu geri alınamadı: {e}"));
                false
            }
        }
    }

    fn cancel_nudge() -> Option<Nudge> {
        NUDGE_TIMER.with(slint::Timer::stop);
        NUDGE.with(Cell::take)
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
            // Stil çalışırken değişebilir: vuruş bölgesi yeni düzene göre hesaplanır.
            LAYOUT.with(|l| l.set(Some(layout)));
            return Ok(true);
        }
        let Some(hwnd) = hwnd_of(window) else {
            return Ok(false);
        };
        // Çalışırken kapatılıp yeniden açılabilir: yordam bir kez takılır, `uninstall` yalnız
        // düzeni kaldırır (yordam sistem işlevine iletir).
        if OLD_PROC.load(Ordering::Relaxed) == 0 {
            let old = replace_proc(hwnd, wndproc as *const () as isize)?;
            OLD_PROC.store(old, Ordering::Relaxed);
        }
        LAYOUT.with(|l| l.set(Some(layout)));
        if let Err(e) = refresh_frame(hwnd) {
            // Yordam yerinde kalır (üstüne başka alt sınıflar takılmış olabilir); düzen yokken
            // her iletiyi önceki işleve iletir.
            LAYOUT.with(|l| l.set(None));
            if let Err(rollback) = refresh_frame(hwnd) {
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
    schedule_install_styled(weak, tries);
}

fn schedule_install_styled(weak: slint::Weak<crate::AppWindow>, tries: u32) {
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
        #[cfg(target_os = "windows")]
        {
            imp::set_offset(g.get_tb_offset());
            g.on_titlebar_offset(imp::set_offset);
        }
        let result = install(
            ui.window(),
            Layout {
                // `tb-h` temayla değişir; temanın yüksekliği `Plakci.ust-alan` ile gelir.
                bar_h: BAR_H,
                btn_w: g.get_tb_btn_w(),
                btn_h: g.get_tb_btn_h(),
                gap: g.get_tb_gap(),
                margin: g.get_tb_margin(),
                style: bar_style_of(g.get_tb_style()),
                client: Default::default(),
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
            Ok(false) if tries < 180 => return schedule_install_styled(weak, tries + 1),
            Ok(false) => crate::warn("Flowy üst barı için pencere hazır olmadı"),
            Err(e) => crate::warn(format!("Flowy üst barı kurulamadı: {e}")),
        }
        g.set_titlebar(false);
    });
}

/// Tema üst sırasının alanı; `None` olağan bara döner.
pub fn set_area(area: Option<Area>) {
    #[cfg(target_os = "windows")]
    imp::set_area(area);
    #[cfg(not(target_os = "windows"))]
    let _ = area;
}

/// Slint `Settings.tb-style` değerinden stil.
pub fn bar_style_of(index: i32) -> BarStyle {
    match index {
        1 => BarStyle::Minimal,
        2 => BarStyle::Mac,
        _ => BarStyle::Flowy,
    }
}

/// Üst bar stilini çalışırken değiştirir: `Some(stil)` Flowy düğmeleri (üç görünümden biri),
/// `None` Windows başlık çubuğu. Yeniden başlatma gerekmez.
pub fn apply_live(ui: &crate::AppWindow, style: Option<BarStyle>) {
    use slint::ComponentHandle;
    let g = ui.global::<crate::Settings>();
    if let Some(style) = style {
        g.set_tb_style(style.slint_index());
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
pub use imp::{install, is_nudging, toggle_maximize, uninstall};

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
        style: BarStyle::Flowy,
        client: [(0.0, 0.0); 2],
    };
    const MAC: Layout = Layout {
        style: BarStyle::Mac,
        ..LAYOUT
    };

    #[test]
    fn setting_defaults_to_flowy() {
        assert!(uses_flowy_bar(None));
        assert!(uses_flowy_bar(Some("flowy")));
        assert!(!uses_flowy_bar(Some("windows")));
        assert!(uses_flowy_bar(Some("minimal")));
        assert!(uses_flowy_bar(Some("mac")));
    }

    #[test]
    fn styles_round_trip_through_setting_and_index() {
        for style in [
            Some(BarStyle::Flowy),
            None,
            Some(BarStyle::Minimal),
            Some(BarStyle::Mac),
        ] {
            let setting = BarStyle::setting(style);
            assert_eq!(BarStyle::from_setting(Some(setting)), style, "{setting}");
            assert_eq!(BarStyle::from_index(BarStyle::index_of(style)), style);
        }
        assert_eq!(
            BarStyle::from_setting(Some("bilinmeyen")),
            Some(BarStyle::Flowy)
        );
        assert_eq!(BarStyle::from_setting(None), Some(BarStyle::Flowy));
        assert_eq!(bar_style_of(BarStyle::Mac.slint_index()), BarStyle::Mac);
        assert_eq!(
            bar_style_of(BarStyle::Minimal.slint_index()),
            BarStyle::Minimal
        );
    }

    #[test]
    fn theme_top_row_is_clickable_and_its_gaps_drag() {
        let area = Area {
            bar_h: 56.0,
            client: [(110.0, 600.0), (1050.0, 1280.0)],
        };
        let hit = |x, y| LAYOUT.with_area(Some(area)).hit_zone(x, y, W, 8.0, false);
        for (x, y) in [(110.0, 20.0), (300.0, 50.0), (1200.0, 30.0)] {
            assert_eq!(hit(x, y), Zone::Client, "{x},{y}");
        }
        for (x, y) in [(100.0, 50.0), (800.0, 30.0), (1290.0, 50.0)] {
            assert_eq!(hit(x, y), Zone::Caption, "{x},{y}");
        }
        assert_eq!(hit(300.0, 3.0), Zone::Top);
        // Pencere düğmeleri yeni yüksekliğin ortasındadır.
        assert_eq!(hit(W - 70.0, 28.0), Zone::Max);
        assert_eq!(hit(300.0, 56.0), Zone::Client);
        // Alan kaldırılınca eski bar geri gelir.
        let old = LAYOUT.with_area(None);
        assert_eq!(old.hit_zone(300.0, 20.0, W, 8.0, false), Zone::Caption);
        assert_eq!(old.hit_zone(300.0, 45.0, W, 8.0, false), Zone::Client);
    }

    #[test]
    fn a_64_px_bar_keeps_buttons_centred_and_drags_between_groups() {
        // Flowfy üst çubuğu, 1280 px: marka ve oklar, ortadaki arama, sağdaki öbek.
        let area = Area {
            bar_h: 64.0,
            client: [(14.0, 138.0), (375.0, 1132.0)],
        };
        let bar = LAYOUT.with_area(Some(area));
        let hit = |x, y| bar.hit_zone(x, y, 1280.0, 8.0, false);
        for (x, y) in [(30.0, 32.0), (400.0, 32.0), (900.0, 50.0), (1100.0, 12.0)] {
            assert_eq!(hit(x, y), Zone::Client, "{x},{y}");
        }
        for (x, y) in [(250.0, 32.0), (1138.0, 58.0)] {
            assert_eq!(hit(x, y), Zone::Caption, "{x},{y}");
        }
        let (_, top, _, bottom) = bar.button_rect(1280.0, 1);
        assert_eq!((top, bottom), (18.0, 46.0));
        assert_eq!(hit(1280.0 - 70.0, 32.0), Zone::Max);
        assert_eq!(hit(250.0, 64.0), Zone::Client);
    }

    #[test]
    fn a_bar_lower_than_its_buttons_has_no_hidden_buttons() {
        // Flowfy tam ekran sözler: 16 px'lik sürükleme şeridi, altı sayfanın düğmeleri.
        let bar = LAYOUT.with_area(Some(Area {
            bar_h: 16.0,
            client: [(0.0, 0.0); 2],
        }));
        for dx in 0..200 {
            let x = W - dx as f32;
            assert_eq!(bar.hit_zone(x, 12.0, W, 8.0, false), Zone::Caption, "{x}");
            assert_eq!(bar.hit_zone(x, 20.0, W, 8.0, false), Zone::Client, "{x}");
        }
    }

    #[test]
    fn minimal_keeps_the_flowy_geometry() {
        let minimal = Layout {
            style: BarStyle::Minimal,
            ..LAYOUT
        };
        for i in 0..3 {
            assert_eq!(minimal.button_rect(W, i), LAYOUT.button_rect(W, i));
        }
        assert_eq!(minimal.nav_rect(0), LAYOUT.nav_rect(0));
    }

    #[test]
    fn mac_dots_sit_on_the_left_in_close_minimize_maximize_order() {
        assert_eq!(MAC.button_rect(W, 0), (8.0, 6.0, 30.0, 34.0));
        assert_eq!(MAC.button_rect(W, 2), (32.0, 6.0, 54.0, 34.0));
        assert_eq!(MAC.button_rect(W, 1), (56.0, 6.0, 78.0, 34.0));
        // Geri ve ileri noktaların sağına kayar.
        assert_eq!(MAC.nav_rect(0), (90.0, 6.0, 130.0, 34.0));
        assert_eq!(MAC.nav_rect(1), (134.0, 6.0, 174.0, 34.0));
    }

    #[test]
    fn mac_hit_zones_keep_drag_and_snap_layouts() {
        let hit = |x, y| MAC.hit_zone(x, y, W, 8.0, false);
        // Büyüt noktası Snap Layouts için, kapat ve küçült Slint'te.
        assert_eq!(hit(66.0, 20.0), Zone::Max);
        assert_eq!(hit(19.0, 20.0), Zone::Client);
        assert_eq!(hit(43.0, 20.0), Zone::Client);
        // Sağ taraf artık boş: sürükleme alanı.
        assert_eq!(hit(W - 20.0, 20.0), Zone::Caption);
        assert_eq!(hit(W - 70.0, 20.0), Zone::Caption);
        // Nokta aralığı ve bar ortası sürükleme; geri düğmesi istemci.
        assert_eq!(hit(31.0, 20.0), Zone::Caption);
        assert_eq!(hit(600.0, 20.0), Zone::Caption);
        assert_eq!(hit(110.0, 20.0), Zone::Client);
        // Üst kenar boyutlandırma şeridi noktadan önce gelir; büyüt noktası şeritte de kalır.
        assert_eq!(hit(19.0, 7.0), Zone::Top);
        assert_eq!(hit(66.0, 7.0), Zone::Max);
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
