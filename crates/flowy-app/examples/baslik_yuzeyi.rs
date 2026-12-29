//! Çizim ile istemci alanı aynı hizada mı: üst bar açılıp kapanırken ve pencere büyütülürken
//! istemci alanı, winit ve Slint boyu ile ekrandaki gerçek görüntü karşılaştırılır.
//! Kullanıcı verisine ve oturuma dokunmaz; küçük bir pencere birkaç saniye görünür.
//!
//! `cargo run -p flowy-app --example baslik_yuzeyi` (ölçek: `SLINT_SCALE_FACTOR=1.25`).
//! WGL sürücüleri farklı davranır: Mesa ile denemek için `opengl32.dll` exe'nin yanına konur.

#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
slint::slint! {
    #[edition = "1.19"]
    export component Deneme inherits Window {
        preferred-width: 640px;
        preferred-height: 400px;
        background: #202020;
        Rectangle { y: 0; height: 8px; background: #ff00ff; }
        Rectangle { y: parent.height - self.height; height: 8px; background: #00ff00; }
    }
}

#[cfg(windows)]
fn main() -> Result<(), slint::PlatformError> {
    windows::run()
}

#[cfg(windows)]
mod windows {
    use super::Deneme;
    use flowy_app::titlebar::{self, BarStyle, Layout};
    use slint::ComponentHandle;
    use slint::winit_030::WinitWindowAccessor;
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
    use windows_sys::Win32::Graphics::Gdi::{
        BitBlt, CLR_INVALID, ClientToScreen, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC,
        DeleteObject, GetDC, GetPixel, ReleaseDC, SRCCOPY, SelectObject,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetClientRect, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos,
    };

    type Step = (&'static str, fn(&Deneme));

    const STEPS: [Step; 11] = [
        ("açılış", |_| {}),
        ("Windows çubuğu", |ui| {
            titlebar::uninstall(ui.window()).unwrap()
        }),
        ("Flowy çubuğu", bar),
        ("büyüt", |ui| titlebar::toggle_maximize(ui.window())),
        ("geri al", |ui| titlebar::toggle_maximize(ui.window())),
        ("büyüt (2)", |ui| titlebar::toggle_maximize(ui.window())),
        ("büyükken Windows çubuğu", |ui| {
            titlebar::uninstall(ui.window()).unwrap()
        }),
        ("büyükken Flowy çubuğu", bar),
        ("geri al (2)", |ui| titlebar::toggle_maximize(ui.window())),
        ("art arda dört değişim", |ui| {
            for _ in 0..2 {
                titlebar::uninstall(ui.window()).unwrap();
                bar(ui);
            }
        }),
        ("değişirken büyüt", |ui| {
            titlebar::uninstall(ui.window()).unwrap();
            titlebar::toggle_maximize(ui.window());
            bar(ui);
        }),
    ];

    fn bar(ui: &Deneme) {
        let layout = Layout {
            bar_h: 40.0,
            btn_w: 40.0,
            btn_h: 28.0,
            gap: 4.0,
            margin: 8.0,
            style: BarStyle::Flowy,
            client: [(0.0, 0.0); 2],
        };
        assert!(titlebar::install(ui.window(), layout, Box::new(|_| {})).unwrap());
    }

    fn hwnd(ui: &Deneme) -> HWND {
        ui.window()
            .with_winit_window(|w| match w.window_handle().unwrap().as_raw() {
                RawWindowHandle::Win32(h) => h.hwnd.get() as HWND,
                _ => unreachable!(),
            })
            .unwrap()
    }

    /// İstemci alanının orta sütunu, ekrandan.
    fn column(hwnd: HWND, width: i32, height: i32) -> Vec<u32> {
        let mut p = POINT { x: width / 2, y: 0 };
        // SAFETY: geçerli tutamaç; alınan bütün GDI nesneleri burada bırakılır.
        unsafe {
            ClientToScreen(hwnd, &mut p);
            let screen = GetDC(std::ptr::null_mut());
            let dc = CreateCompatibleDC(screen);
            let bmp = CreateCompatibleBitmap(screen, 1, height);
            let old = SelectObject(dc, bmp);
            BitBlt(dc, 0, 0, 1, height, screen, p.x, p.y, SRCCOPY);
            let out = (0..height).map(|y| GetPixel(dc, 0, y)).collect();
            SelectObject(dc, old);
            DeleteObject(bmp);
            DeleteDC(dc);
            ReleaseDC(std::ptr::null_mut(), screen);
            out
        }
    }

    fn measure(ui: &Deneme, name: &str) -> bool {
        let hwnd = hwnd(ui);
        let mut rc = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        // SAFETY: geçerli tutamaç ve yerel yapı.
        unsafe { GetClientRect(hwnd, &mut rc) };
        let winit = ui.window().with_winit_window(|w| w.inner_size()).unwrap();
        let slint = ui.window().size();
        let band = (8.0 * ui.window().scale_factor()).round() as i32;
        let col = column(hwnd, rc.right, rc.bottom);
        assert!(!col.contains(&CLR_INVALID));
        // Beklenen: mor şerit en üstte, yeşil şerit en altta. Windows 11 üst kenara çerçeve
        // çizgisini istemci alanının içine çizer: `EDGE` piksele kadar eksik şerit doğaldır.
        const EDGE: i32 = 2;
        // COLORREF 0x00BBGGRR.
        let span = |color: u32| {
            let first = col
                .iter()
                .position(|c| *c == color)
                .map_or(-1, |y| y as i32);
            let last = col
                .iter()
                .rposition(|c| *c == color)
                .map_or(-1, |y| y as i32);
            (first, last)
        };
        let (top, bottom) = (span(0x00FF_00FF), span(0x0000_FF00));
        let near = |a: i32, b: i32| (a - b).abs() <= EDGE;
        let ok = rc.bottom == winit.height as i32
            && rc.bottom == slint.height as i32
            && near(top.0, 0)
            && top.1 == band - 1
            && bottom.0 == rc.bottom - band
            && near(bottom.1, rc.bottom - 1);
        println!(
            "{} {name}: istemci {} winit {} slint {} | mor {}..{} (0..{}) yeşil {}..{} ({}..{})",
            if ok { "TAMAM" } else { "KAYIK" },
            rc.bottom,
            winit.height,
            slint.height,
            top.0,
            top.1,
            band - 1,
            bottom.0,
            bottom.1,
            rc.bottom - band,
            rc.bottom - 1,
        );
        ok
    }

    fn step(weak: slint::Weak<Deneme>, i: usize, bad: usize) {
        let ui = weak.unwrap();
        if i == STEPS.len() {
            println!("SONUÇ: {bad} kayık / {}", STEPS.len());
            slint::quit_event_loop().unwrap();
            if bad > 0 {
                std::process::exit(1);
            }
            return;
        }
        STEPS[i].1(&ui);
        slint::Timer::single_shot(Duration::from_millis(900), move || {
            let ok = measure(&weak.unwrap(), STEPS[i].0);
            step(weak, i + 1, bad + usize::from(!ok));
        });
    }

    pub fn run() -> Result<(), slint::PlatformError> {
        flowy_app::backend::apply(false, flowy_app::window::Backdrop::Mica)?;
        let ui = Deneme::new()?;
        let weak = ui.as_weak();
        // Uygulamadaki gibi: pencere hazır olur olmaz.
        fn when_ready(weak: slint::Weak<Deneme>) {
            slint::Timer::single_shot(Duration::from_millis(16), move || {
                let ui = weak.unwrap();
                if !ui.window().has_winit_window() {
                    return when_ready(weak);
                }
                bar(&ui);
                // SAFETY: geçerli tutamaç; yalnız öne alır, odağı değiştirmez.
                unsafe {
                    SetWindowPos(
                        hwnd(&ui),
                        HWND_TOPMOST,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    )
                };
                step(weak, 0, 0);
            });
        }
        when_ready(weak);
        ui.run()
    }
}
