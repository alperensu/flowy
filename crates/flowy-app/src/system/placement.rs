//! Pencere konumu/boyutu/büyütülmüş durumunun kalıcılığı. Konum, ekran koordinatlarında dış
//! sol/üst köşe; boyut, istemci alanı (Slint `set_size` ile aynı) olarak tutulur.

use std::sync::Mutex;

use flowy_app::keys;
use flowy_app::warn;
use flowy_app::window::{Rect, WindowState, clamp_window_state};
use flowy_store::Store;
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO,
};
use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, GetWindowRect, IsIconic, IsZoomed};
use windows::core::BOOL;

/// Son bilinen durum (büyütülmüş/simge durumundayken normal konum korunur).
static LAST: Mutex<Option<WindowState>> = Mutex::new(None);
/// Oturum kapanırken (WM_ENDSESSION) yazmak için depo.
static STORE: Mutex<Option<Store>> = Mutex::new(None);

fn last() -> std::sync::MutexGuard<'static, Option<WindowState>> {
    LAST.lock().unwrap_or_else(|p| p.into_inner())
}

unsafe extern "system" fn collect(
    monitor: HMONITOR,
    _dc: HDC,
    _rc: *mut RECT,
    data: LPARAM,
) -> BOOL {
    // SAFETY: `data`, `work_areas` içindeki yerel Vec'e işaret eder ve çağrı boyunca canlıdır.
    let out = unsafe { &mut *(data.0 as *mut Vec<(bool, Rect)>) };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: geçerli HMONITOR ve doğru cbSize.
    if unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        let w = info.rcWork;
        out.push((
            info.dwFlags & 1 != 0, // MONITORINFOF_PRIMARY
            Rect::new(w.left, w.top, w.right, w.bottom),
        ));
    }
    true.into()
}

/// Tüm ekranların çalışma alanları; birincil ilk sırada.
pub(super) fn work_areas() -> Vec<Rect> {
    let mut found: Vec<(bool, Rect)> = Vec::new();
    // SAFETY: geri çağrı yalnız `found`'a yazar; EnumDisplayMonitors geri dönmeden önce biter.
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(collect),
            LPARAM(&mut found as *mut _ as isize),
        );
    }
    found.sort_by_key(|(primary, _)| !*primary);
    found.into_iter().map(|(_, r)| r).collect()
}

/// Gösterimden önce: kayıtlı durumu ekranlara oturtup Slint penceresine uygular.
pub(super) fn restore(window: &slint::Window, store: &Store) {
    *STORE.lock().unwrap_or_else(|p| p.into_inner()) = Some(store.clone());
    let Some(saved) = store.get::<WindowState>(keys::WINDOW_STATE) else {
        return;
    };
    let Some(state) = clamp_window_state(saved, &work_areas()) else {
        return;
    };
    window.set_position(slint::PhysicalPosition::new(state.x, state.y));
    window.set_size(slint::PhysicalSize::new(state.width, state.height));
    if state.maximized {
        window.set_maximized(true);
    }
    *last() = Some(state);
}

/// Pencere konum/boyut/durum değişince çağrılır.
pub(super) fn track(hwnd: HWND) {
    if flowy_app::titlebar::is_nudging() {
        return;
    }
    // SAFETY: pencere iş parçacığında geçerli HWND; yalnız sorgular.
    unsafe {
        if IsIconic(hwnd).as_bool() {
            return;
        }
        let maximized = IsZoomed(hwnd).as_bool();
        let mut guard = last();
        if maximized {
            if let Some(s) = guard.as_mut() {
                s.maximized = true;
            } else if let Some(s) = read_rect(hwnd, true) {
                *guard = Some(s);
            }
            return;
        }
        if let Some(s) = read_rect(hwnd, false) {
            *guard = Some(s);
        }
    }
}

unsafe fn read_rect(hwnd: HWND, maximized: bool) -> Option<WindowState> {
    let (mut outer, mut client) = (RECT::default(), RECT::default());
    // SAFETY: çağıran geçerli HWND sağlar.
    unsafe {
        GetWindowRect(hwnd, &mut outer).ok()?;
        GetClientRect(hwnd, &mut client).ok()?;
    }
    let (w, h) = (client.right - client.left, client.bottom - client.top);
    if w <= 0 || h <= 0 {
        return None;
    }
    Some(WindowState {
        x: outer.left,
        y: outer.top,
        width: w as u32,
        height: h as u32,
        maximized,
    })
}

/// Çıkışta son bilinen durumu yazar.
pub(super) fn save(store: &Store) {
    let Some(state) = *last() else { return };
    if let Err(e) = store.set(keys::WINDOW_STATE, &state) {
        warn(format!("pencere konumu kaydedilemedi: {e:#}"));
    }
}

/// Oturum kapanırken: kayıtlı depoya yazar (UI iş parçacığı, kısa SQLite yazımı).
pub(super) fn save_registered() {
    let store = STORE.lock().unwrap_or_else(|p| p.into_inner()).clone();
    if let Some(store) = store {
        save(&store);
    }
}
