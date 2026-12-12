//! Yalnızca `perf-probe` özelliğiyle derlenen ölçüm kancası (dağıtım derlemesinde yoktur).
//!
//! `FLOWY_PERF_PROBE=1` iken pencereye yalnız uygulama içinden sentetik tekerlek olayı
//! gönderir ve sayfa değiştirir (kullanıcının masaüstüne girdi gitmez); işlemci süresini ve
//! olay döngüsü gecikmesini `FLOWY_PERF_LOG` dosyasına yazar.

use std::cell::RefCell;
use std::io::Write;
use std::rc::Rc;
use std::time::{Duration, Instant};

use flowy_app::bridge::with_shell;
use flowy_app::pages::controller::with_pages;
use flowy_app::{AppWindow, Page};
use slint::ComponentHandle;
use slint::platform::WindowEvent;

fn log(line: &str) {
    if let Some(p) = std::env::var_os("FLOWY_PERF_LOG")
        && let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(p)
    {
        let _ = writeln!(f, "{line}");
    }
}

#[cfg(windows)]
fn cpu_ms() -> u64 {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let (mut c, mut e, mut k, mut u) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    // SAFETY: geçerli süreç tanıtıcısı ve yerel FILETIME alanları.
    unsafe {
        let _ = GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u);
    }
    let t = |f: FILETIME| ((f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64) / 10_000;
    t(k) + t(u)
}

#[cfg(not(windows))]
fn cpu_ms() -> u64 {
    0
}

struct Phase {
    name: &'static str,
    cpu0: u64,
    t0: Instant,
    gaps: Vec<f64>,
    last: Instant,
}

impl Phase {
    fn start(name: &'static str) -> Phase {
        log(&format!("PHASE {name} begin"));
        Phase {
            name,
            cpu0: cpu_ms(),
            t0: Instant::now(),
            gaps: Vec::new(),
            last: Instant::now(),
        }
    }
    fn tick(&mut self) {
        let now = Instant::now();
        self.gaps
            .push(now.duration_since(self.last).as_secs_f64() * 1000.0);
        self.last = now;
    }
    fn end(mut self) {
        let wall = self.t0.elapsed().as_secs_f64() * 1000.0;
        let cpu = (cpu_ms() - self.cpu0) as f64;
        self.gaps.sort_by(|a, b| a.total_cmp(b));
        let n = self.gaps.len().max(1);
        let mean = self.gaps.iter().sum::<f64>() / n as f64;
        let p95 = self.gaps.get(n * 95 / 100).copied().unwrap_or(0.0);
        let max = self.gaps.last().copied().unwrap_or(0.0);
        log(&format!(
            "PHASE {} end wall_ms={wall:.0} cpu_ms={cpu:.0} cpu_pct={:.1} tick_mean_ms={mean:.1} tick_p95_ms={p95:.1} tick_max_ms={max:.1} ticks={}",
            self.name,
            cpu / wall * 100.0,
            self.gaps.len()
        ));
    }
}

fn goto(page: Page, id: &str) {
    with_shell(|sh| sh.navigate(page, id));
    with_pages(|p| p.route_changed());
}

/// Zamanlayıcıyla sahneyi yürütür: bekleme, sayfa açma, kaydırma, sayfa değiştirme, boşta.
pub fn start(ui: &AppWindow) {
    if std::env::var_os("FLOWY_PERF_PROBE").is_none() {
        return;
    }
    let weak = ui.as_weak();
    let state = Rc::new(RefCell::new((Instant::now(), 0u32, None::<Phase>)));
    let timer = Rc::new(slint::Timer::default());
    let t2 = timer.clone();
    let list_id = std::env::var("FLOWY_PERF_PLAYLIST").unwrap_or_else(|_| "local:4".into());
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(16),
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let el = st.0.elapsed().as_secs_f64();
            let step = st.1;
            let at = slint::LogicalPosition::new(700.0, 400.0);
            // 0-10 sn: açılış; 10: liste açılır; 10-25 ısınma; 25-35 kaydırma;
            // 35-45 sayfa değiştirme; 45-53 boşta; 53 çıkış.
            match step {
                0 if el > 10.0 => {
                    goto(Page::Playlist, &list_id);
                    st.1 = 1;
                }
                1 if el > 10.5 => {
                    // Isınma: tüm liste hızla geçilir (kapaklar inip önbelleğe girer), ölçülmez.
                    let down = (((el - 10.5) / 5.5) as u32).is_multiple_of(2);
                    ui.window()
                        .dispatch_event(WindowEvent::PointerMoved { position: at });
                    ui.window().dispatch_event(WindowEvent::PointerScrolled {
                        position: at,
                        delta_x: 0.0,
                        delta_y: if down { -150.0 } else { 150.0 },
                    });
                    if el > 22.0 {
                        st.1 = 5;
                    }
                }
                5 if el > 25.0 => {
                    if std::env::var_os("FLOWY_PERF_MINIMIZE").is_some() {
                        ui.window().set_minimized(true);
                    }
                    ui.window()
                        .dispatch_event(WindowEvent::PointerMoved { position: at });
                    st.2 = Some(Phase::start("scroll"));
                    st.1 = 2;
                }
                2 => {
                    let down = (((el - 25.0) / 2.5) as u32).is_multiple_of(2);
                    ui.window().dispatch_event(WindowEvent::PointerScrolled {
                        position: at,
                        delta_x: 0.0,
                        delta_y: if down { -60.0 } else { 60.0 },
                    });
                    if let Some(p) = st.2.as_mut() {
                        p.tick();
                    }
                    if el > 35.0 {
                        if let Some(p) = st.2.take() {
                            p.end();
                        }
                        st.2 = Some(Phase::start("pages"));
                        st.1 = 3;
                    }
                }
                3 => {
                    // Her ~500 ms'de bir sayfa değişir.
                    if let Some(p) = st.2.as_mut() {
                        p.tick();
                    }
                    let slot = ((el - 35.0) * 2.0) as u32;
                    let last = LAST_SLOT.with(|c| c.replace(slot));
                    if slot != last {
                        match slot % 4 {
                            0 => goto(Page::Home, ""),
                            1 => goto(Page::Search, ""),
                            2 => goto(Page::Library, ""),
                            _ => goto(Page::Playlist, &list_id),
                        }
                    }
                    if el > 45.0 {
                        if let Some(p) = st.2.take() {
                            p.end();
                        }
                        st.2 = Some(Phase::start("idle"));
                        st.1 = 4;
                    }
                }
                4 => {
                    if let Some(p) = st.2.as_mut() {
                        p.tick();
                    }
                    if el > 53.0 {
                        if let Some(p) = st.2.take() {
                            p.end();
                        }
                        log("PROBE done");
                        let _ = slint::quit_event_loop();
                        t2.stop();
                    }
                }
                _ => {}
            }
        },
    );
    std::mem::forget(timer);
}

thread_local! {
    static LAST_SLOT: std::cell::Cell<u32> = const { std::cell::Cell::new(u32::MAX) };
}
