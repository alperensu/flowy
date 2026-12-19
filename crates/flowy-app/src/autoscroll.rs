//! Orta tuş otomatik kaydırma (Windows/Chrome davranışı).
//!
//! Mantık iki katmandır:
//! - [`Machine`]: arayüzden bağımsız saf kip makinesi, ölü bölge ve hız eğrisi (birim testli).
//! - [`Driver`]: winit pencere olaylarını makineye çevirir, Slint tarafındaki `AutoScroll`
//!   global'ını ve her kaydırılabilir alanın `AutoScrollZone` köprüsünü sürer.
//!
//! Orta tuş basışı pencere düzeyinde yakalanır (satırların kendi tıklama alanları orta tuşu
//! yutardı) ve Slint'e iletilmez: bağlantı benzeri bir öğeye orta tıklamak onun eylemini
//! tetiklemez. Zamanlayıcı yalnız kaydırma etkinken çalışır; boştayken hiçbir şey tıklamaz.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

#[cfg(not(target_os = "android"))]
use slint::winit_030::EventResult;
#[cfg(not(target_os = "android"))]
use slint::winit_030::winit::dpi::PhysicalPosition;
#[cfg(not(target_os = "android"))]
use slint::winit_030::winit::event::{ElementState, MouseButton, WindowEvent};
#[cfg(not(target_os = "android"))]
use slint::winit_030::winit::keyboard::{Key, NamedKey};
use slint::{ComponentHandle, Timer, TimerMode};

use crate::{AppWindow, AutoScroll};

/// Çapanın çevresinde kaydırmanın başlamadığı yarıçap (mantıksal piksel).
pub const DEAD_ZONE: f64 = 12.0;
/// En yüksek kaydırma hızı (piksel/sn).
pub const MAX_SPEED: f64 = 4000.0;
const LINEAR: f64 = 8.0;
const QUADRATIC: f64 = 0.04;
/// Kare aralığı; uzun takılmalardan sonra sıçramayı önlemek için en çok bu kadar katı sayılır.
const FRAME: Duration = Duration::from_millis(16);
const MAX_DT: f64 = 0.1;
/// Basıştan sonra bir alanın sahiplenmesini bekleme süresi.
const CLAIM_WAIT: Duration = Duration::from_millis(30);

/// Çapadan dikey uzaklığa (işaretli, çapanın altı +) karşılık hız (piksel/sn, aşağı +).
/// Ölü bölgede 0; dışında uzaklık arttıkça yumuşakça (doğrusal + ikinci derece) artar,
/// `MAX_SPEED` ile sınırlıdır. Ölü bölge kenarında süreklidir.
pub fn speed(offset: f64) -> f64 {
    let past = offset.abs() - DEAD_ZONE;
    if past <= 0.0 || !offset.is_finite() {
        return 0.0;
    }
    let v = (LINEAR * past + QUADRATIC * past * past).min(MAX_SPEED);
    v.copysign(offset)
}

/// Fare düğmesi (yalnız ayrım için).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Btn {
    Left,
    Right,
    Middle,
    Other,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
    Idle,
    /// Orta tuş basılı. `exceeded`: ölü bölgenin dışına çıkıldı (bırakınca durur).
    Hold {
        exceeded: bool,
    },
    /// Tuş ölü bölge aşılmadan bırakıldı: sonraki tıklamaya kadar etkin.
    Toggle,
}

/// Bir olayın makineye etkisi.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Reaction {
    /// Olay arayüze iletilmesin.
    pub consume: bool,
    /// Kaydırma bu olayla başladı (çapa konumu için bkz. [`Machine::anchor`]).
    pub started: bool,
    /// Kaydırma bu olayla durdu.
    pub stopped: bool,
}

/// Kip makinesi: Boşta, Basılı tutma, Kalıcı (tıkla-aç).
#[derive(Debug)]
pub struct Machine {
    phase: Phase,
    anchor: (f64, f64),
    pos: (f64, f64),
    /// Tüketilmiş basışların bırakma olayı da tüketilir (Sol, Sağ, Orta, Diğer).
    swallow: [bool; 4],
}

impl Default for Machine {
    fn default() -> Self {
        Self::new()
    }
}

fn idx(b: Btn) -> usize {
    match b {
        Btn::Left => 0,
        Btn::Right => 1,
        Btn::Middle => 2,
        Btn::Other => 3,
    }
}

impl Machine {
    pub fn new() -> Self {
        Self {
            phase: Phase::Idle,
            anchor: (0.0, 0.0),
            pos: (0.0, 0.0),
            swallow: [false; 4],
        }
    }

    pub fn is_active(&self) -> bool {
        self.phase != Phase::Idle
    }

    pub fn anchor(&self) -> (f64, f64) {
        self.anchor
    }

    fn stop(&mut self) -> Reaction {
        let was = self.is_active();
        self.phase = Phase::Idle;
        Reaction {
            consume: false,
            started: false,
            stopped: was,
        }
    }

    /// Düğmeye basıldı (`at`: fare konumu).
    pub fn press(&mut self, btn: Btn, at: (f64, f64)) -> Reaction {
        self.pos = at;
        if self.is_active() {
            // Sonraki herhangi bir tıklama durdurur ve altındaki öğeye gitmez.
            self.swallow[idx(btn)] = true;
            let mut r = self.stop();
            r.consume = true;
            return r;
        }
        if btn == Btn::Middle {
            self.swallow[idx(btn)] = true;
            self.anchor = at;
            self.phase = Phase::Hold { exceeded: false };
            return Reaction {
                consume: true,
                started: true,
                stopped: false,
            };
        }
        Reaction::default()
    }

    /// Düğme bırakıldı.
    pub fn release(&mut self, btn: Btn) -> Reaction {
        let consume = std::mem::take(&mut self.swallow[idx(btn)]);
        let mut r = Reaction {
            consume,
            ..Reaction::default()
        };
        if btn == Btn::Middle
            && let Phase::Hold { exceeded } = self.phase
        {
            if exceeded {
                r.stopped = true;
                self.phase = Phase::Idle;
            } else {
                self.phase = Phase::Toggle;
            }
        }
        r
    }

    /// Fare hareket etti.
    pub fn moved(&mut self, at: (f64, f64)) {
        self.pos = at;
        if let Phase::Hold { exceeded: false } = self.phase {
            let (dx, dy) = (at.0 - self.anchor.0, at.1 - self.anchor.1);
            if dx.hypot(dy) > DEAD_ZONE {
                self.phase = Phase::Hold { exceeded: true };
            }
        }
    }

    /// Esc: durdurur ve olayı tüketir (menü vb. kapanmasın).
    pub fn escape(&mut self) -> Reaction {
        let mut r = self.stop();
        r.consume = r.stopped;
        r
    }

    /// Tekerlek: durdurur ve olayı tüketir (sıçrama olmasın).
    pub fn wheel(&mut self) -> Reaction {
        self.escape()
    }

    /// Odak veya pencere kaybı.
    pub fn cancel(&mut self) -> Reaction {
        self.swallow = [false; 4];
        self.stop()
    }

    /// Bu kare için kaydırılacak piksel (aşağı +). Etkin değilse 0.
    pub fn step(&self, dt: f64) -> f64 {
        if !self.is_active() {
            return 0.0;
        }
        speed(self.pos.1 - self.anchor.1) * dt.clamp(0.0, MAX_DT)
    }

    /// Yön: -1 yukarı, 1 aşağı, 0 ölü bölge.
    pub fn dir(&self) -> i32 {
        if !self.is_active() {
            return 0;
        }
        let d = self.pos.1 - self.anchor.1;
        if d.abs() <= DEAD_ZONE {
            0
        } else if d < 0.0 {
            -1
        } else {
            1
        }
    }
}

#[cfg(not(target_os = "android"))]
struct Inner {
    machine: Machine,
    weak: slint::Weak<AppWindow>,
    timer: Timer,
    cursor: (f64, f64),
    last: Instant,
    generation: u64,
    shown_dir: i32,
}

#[cfg(not(target_os = "android"))]
/// winit olaylarını [`Machine`]'e bağlar. Slint'te tek `on_winit_window_event` kaydı olur;
/// bu yüzden sahip kod olayları buradan geçirir.
#[derive(Clone)]
pub struct Driver(Rc<RefCell<Inner>>);

#[cfg(not(target_os = "android"))]
fn btn(b: MouseButton) -> Btn {
    match b {
        MouseButton::Left => Btn::Left,
        MouseButton::Right => Btn::Right,
        MouseButton::Middle => Btn::Middle,
        _ => Btn::Other,
    }
}

#[cfg(not(target_os = "android"))]
impl Driver {
    pub fn new(ui: &AppWindow) -> Self {
        let driver = Driver(Rc::new(RefCell::new(Inner {
            machine: Machine::new(),
            weak: ui.as_weak(),
            timer: Timer::default(),
            cursor: (0.0, 0.0),
            last: Instant::now(),
            generation: 0,
            shown_dir: 0,
        })));
        let weak_driver = Rc::downgrade(&driver.0);
        ui.global::<AutoScroll>().on_cancel_session(move || {
            if let Some(inner) = weak_driver.upgrade() {
                Driver(inner).cancel_session();
            }
        });
        driver
    }

    fn cancel_session(&self) {
        // Pencere odağı bizde: tüketilen basışın bırakışını da tüketmeye devam et.
        let stopped = self.0.borrow_mut().machine.stop().stopped;
        if stopped {
            self.sync_stopped();
        }
    }

    /// Pencere olayı. `PreventDefault` dönerse Slint olayı görmez.
    pub fn handle(&self, window: &slint::Window, event: &WindowEvent) -> EventResult {
        let scale = f64::from(window.scale_factor()).max(0.01);
        let mut inner = self.0.borrow_mut();
        let reaction = match event {
            WindowEvent::CursorMoved { position, .. } => {
                let PhysicalPosition { x, y } = *position;
                inner.cursor = (x / scale, y / scale);
                let at = inner.cursor;
                inner.machine.moved(at);
                Reaction::default()
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let at = inner.cursor;
                match state {
                    ElementState::Pressed => inner.machine.press(btn(*button), at),
                    ElementState::Released => inner.machine.release(btn(*button)),
                }
            }
            WindowEvent::MouseWheel { .. } => inner.machine.wheel(),
            WindowEvent::KeyboardInput { event: key, .. }
                if key.state == ElementState::Pressed
                    && key.logical_key == Key::Named(NamedKey::Escape) =>
            {
                inner.machine.escape()
            }
            WindowEvent::Focused(false) => inner.machine.cancel(),
            _ => Reaction::default(),
        };
        let started = reaction.started;
        let stopped = reaction.stopped;
        if started {
            inner.generation += 1;
        }
        let generation = inner.generation;
        drop(inner);
        // Olay işlenirken Slint özelliklerine dokunulmaz: sonraki turda.
        if started {
            let me = self.clone();
            Timer::single_shot(Duration::ZERO, move || me.begin(generation));
        }
        if stopped {
            let me = self.clone();
            Timer::single_shot(Duration::ZERO, move || me.sync_stopped());
        }
        if reaction.consume {
            EventResult::PreventDefault
        } else {
            EventResult::Propagate
        }
    }

    /// Basış noktasını arayüze bildirir; sahiplenen alan yoksa kaydırma iptal edilir.
    fn begin(&self, generation: u64) {
        let (ui, at) = {
            let inner = self.0.borrow();
            if inner.generation != generation || !inner.machine.is_active() {
                return;
            }
            let Some(ui) = inner.weak.upgrade() else {
                return;
            };
            (ui, inner.machine.anchor())
        };
        let g = ui.global::<AutoScroll>();
        g.set_best_priority(-1);
        g.set_press_x(at.0 as f32);
        g.set_press_y(at.1 as f32);
        g.set_press_over_queue(ui.invoke_autoscroll_over_queue(at.0 as f32, at.1 as f32));
        g.set_press_seq(g.get_press_seq().wrapping_add(1));
        let me = self.clone();
        Timer::single_shot(CLAIM_WAIT, move || me.claimed(generation));
    }

    fn claimed(&self, generation: u64) {
        let mut inner = self.0.borrow_mut();
        if inner.generation != generation {
            return;
        }
        let Some(ui) = inner.weak.upgrade() else {
            return;
        };
        let g = ui.global::<AutoScroll>();
        if !inner.machine.is_active() {
            drop(inner);
            self.sync_stopped();
            return;
        }
        if g.get_best_priority() < 0 {
            // Altında kaydırılabilir alan yok (kenar çubuğu boşluğu, kısa liste...).
            drop(inner);
            self.cancel_session();
            return;
        }
        let (ax, ay) = inner.machine.anchor();
        g.set_anchor_x(ax as f32);
        g.set_anchor_y(ay as f32);
        g.set_dir(0);
        g.set_owner_tick(g.get_tick());
        g.set_active(true);
        inner.shown_dir = 0;
        inner.last = Instant::now();
        let me = self.clone();
        inner
            .timer
            .start(TimerMode::Repeated, FRAME, move || me.tick());
    }

    fn tick(&self) {
        let mut inner = self.0.borrow_mut();
        let now = Instant::now();
        let dt = now.duration_since(inner.last).as_secs_f64();
        inner.last = now;
        if !inner.machine.is_active() {
            drop(inner);
            self.sync_stopped();
            return;
        }
        let Some(ui) = inner.weak.upgrade() else {
            inner.machine.stop();
            inner.timer.stop();
            return;
        };
        let g = ui.global::<AutoScroll>();
        // Slint önceki kareyi yaşayan ve hâlâ kaydırılabilen sahip alanda işler.
        if g.get_owner_tick() != g.get_tick() {
            drop(inner);
            self.cancel_session();
            return;
        }
        let step = inner.machine.step(dt);
        let dir = inner.machine.dir();
        if dir != inner.shown_dir {
            inner.shown_dir = dir;
            g.set_dir(dir);
        }
        g.set_step(step as f32);
        g.set_tick(g.get_tick().wrapping_add(1));
    }

    /// Kaydırma bitti: zamanlayıcıyı durdur, çapayı gizle.
    fn sync_stopped(&self) {
        let inner = self.0.borrow();
        inner.timer.stop();
        if let Some(ui) = inner.weak.upgrade() {
            let g = ui.global::<AutoScroll>();
            g.set_active(false);
            g.set_dir(0);
            g.set_step(0.0);
        }
    }
}

#[cfg(not(target_os = "android"))]
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AppState, HomeState, Page, PaletteState, QueueItem, Settings, Shelf};
    use i_slint_backend_testing::{init_no_event_loop, mock_elapsed_time};
    use slint::winit_030::winit::event::DeviceId;

    const A: (f64, f64) = (100.0, 200.0);
    const HOME_ANCHOR: (f64, f64) = (1100.0, 300.0);

    fn home_window() -> (AppWindow, Driver) {
        init_no_event_loop();
        let ui = AppWindow::new().unwrap();
        ui.global::<Settings>().set_motion_level(0);
        let home = ui.global::<HomeState>();
        // Regresyon: sarmalayıcı `ListView` adını taşımazsa Slint satırları sanallaştırmaz, alt alta
        // dizmez ve `content-height` görünür yüksekliğe eşit kalır; o zaman ana sayfa hiç
        // sahiplenemez ve aşağıdaki testlerin hepsi `get_active()` adımında düşer.
        home.set_shelves(Rc::new(slint::VecModel::from(vec![Shelf::default(); 30])).into());
        home.set_status(1);
        ui.show().unwrap();
        ui.window().set_size(slint::PhysicalSize::new(1280, 800));
        for _ in 0..40 {
            mock_elapsed_time(Duration::from_millis(16));
        }
        let driver = Driver::new(&ui);
        (ui, driver)
    }

    fn mouse_button(
        ui: &AppWindow,
        driver: &Driver,
        button: MouseButton,
        state: ElementState,
    ) -> EventResult {
        driver.handle(
            ui.window(),
            &WindowEvent::MouseInput {
                device_id: DeviceId::dummy(),
                state,
                button,
            },
        )
    }

    fn middle_press(ui: &AppWindow, driver: &Driver, (x, y): (f64, f64)) {
        ui.window()
            .dispatch_event(slint::platform::WindowEvent::PointerMoved {
                position: slint::LogicalPosition::new(x as f32, y as f32),
            });
        let auto = ui.global::<AutoScroll>();
        let press_before = auto.get_press_seq();
        driver.handle(
            ui.window(),
            &WindowEvent::CursorMoved {
                device_id: DeviceId::dummy(),
                position: PhysicalPosition::new(x, y),
            },
        );
        assert!(matches!(
            mouse_button(ui, driver, MouseButton::Middle, ElementState::Pressed),
            EventResult::PreventDefault
        ));
        mock_elapsed_time(Duration::ZERO);
        assert_ne!(auto.get_press_seq(), press_before);
    }

    #[test]
    fn toggle_autoscroll_moves_home_rows_down_the_list() {
        let (ui, driver) = home_window();
        let auto = ui.global::<AutoScroll>();
        middle_press(&ui, &driver, HOME_ANCHOR);
        mock_elapsed_time(CLAIM_WAIT);
        assert!(auto.get_active());
        // Bırakış ölü bölgede: tıkla-aç kipi sürer.
        mouse_button(&ui, &driver, MouseButton::Middle, ElementState::Released);
        assert!(auto.get_active());
        assert_eq!(auto.get_owner_content_y(), 0.0);
        driver.handle(
            ui.window(),
            &WindowEvent::CursorMoved {
                device_id: DeviceId::dummy(),
                position: PhysicalPosition::new(HOME_ANCHOR.0, HOME_ANCHOR.1 + 200.0),
            },
        );
        for _ in 0..5 {
            std::thread::sleep(Duration::from_millis(5));
            mock_elapsed_time(FRAME);
        }
        assert!(auto.get_active());
        assert_eq!(auto.get_dir(), 1);
        let y = auto.get_owner_content_y();
        assert!(y < 0.0, "ana sayfa listesi kaymadı: content-y = {y}");
    }

    #[test]
    fn opening_modal_cancels_autoscroll_and_keeps_release_routing() {
        let (ui, driver) = home_window();
        middle_press(&ui, &driver, HOME_ANCHOR);
        mock_elapsed_time(CLAIM_WAIT);
        let auto = ui.global::<AutoScroll>();
        assert!(auto.get_active());

        ui.global::<PaletteState>().set_open(true);
        mock_elapsed_time(Duration::ZERO);
        assert!(!auto.get_active());
        assert!(!driver.0.borrow().timer.running());
        assert!(!driver.0.borrow_mut().machine.escape().consume);
        assert!(matches!(
            mouse_button(&ui, &driver, MouseButton::Middle, ElementState::Released),
            EventResult::PreventDefault
        ));
        assert!(matches!(
            mouse_button(&ui, &driver, MouseButton::Left, ElementState::Pressed),
            EventResult::Propagate
        ));
    }

    #[test]
    fn disappearing_owner_stops_autoscroll_in_the_dead_zone() {
        let (ui, driver) = home_window();
        middle_press(&ui, &driver, HOME_ANCHOR);
        mock_elapsed_time(CLAIM_WAIT);
        let auto = ui.global::<AutoScroll>();
        mock_elapsed_time(FRAME);
        assert!(auto.get_active());
        assert_ne!(auto.get_tick(), 0);
        assert_eq!(auto.get_owner_tick(), auto.get_tick());

        ui.global::<HomeState>().set_status(3);
        mock_elapsed_time(Duration::ZERO);
        mock_elapsed_time(FRAME);
        mock_elapsed_time(FRAME);
        assert!(!auto.get_active());
        assert!(!driver.0.borrow().timer.running());
    }

    #[test]
    fn page_and_route_changes_cancel_active_and_pending_autoscroll() {
        let (ui, driver) = home_window();
        let auto = ui.global::<AutoScroll>();
        let app = ui.global::<AppState>();
        middle_press(&ui, &driver, HOME_ANCHOR);
        mock_elapsed_time(CLAIM_WAIT);
        assert!(auto.get_active());

        app.set_route_id("other".into());
        mock_elapsed_time(Duration::ZERO);
        assert!(!auto.get_active());
        mouse_button(&ui, &driver, MouseButton::Middle, ElementState::Released);

        middle_press(&ui, &driver, HOME_ANCHOR);
        mock_elapsed_time(CLAIM_WAIT);
        assert!(auto.get_active());
        app.set_page(Page::Settings);
        mock_elapsed_time(Duration::ZERO);
        assert!(!auto.get_active());
        mouse_button(&ui, &driver, MouseButton::Middle, ElementState::Released);

        app.set_page(Page::Home);
        mock_elapsed_time(Duration::ZERO);
        middle_press(&ui, &driver, HOME_ANCHOR);
        assert_eq!(auto.get_best_priority(), 0);
        app.set_route_id("latest".into());
        mock_elapsed_time(Duration::ZERO);
        mock_elapsed_time(CLAIM_WAIT);
        assert!(!auto.get_active());
        assert!(!driver.0.borrow().timer.running());
    }

    #[test]
    fn queue_footprint_blocks_page_and_only_scrollable_queue_can_claim() {
        let (ui, driver) = home_window();
        let auto = ui.global::<AutoScroll>();
        let app = ui.global::<AppState>();
        middle_press(&ui, &driver, HOME_ANCHOR);
        mock_elapsed_time(CLAIM_WAIT);
        assert!(auto.get_active());
        assert_eq!(auto.get_best_priority(), 0);
        mouse_button(&ui, &driver, MouseButton::Middle, ElementState::Released);

        app.set_queue(Rc::new(slint::VecModel::from(vec![QueueItem::default()])).into());
        app.set_queue_open(true);
        mock_elapsed_time(Duration::ZERO);
        assert!(!auto.get_active());
        middle_press(&ui, &driver, HOME_ANCHOR);
        mock_elapsed_time(CLAIM_WAIT);
        assert!(!auto.get_active());
        assert_eq!(auto.get_best_priority(), -1);
        mouse_button(&ui, &driver, MouseButton::Middle, ElementState::Released);

        middle_press(&ui, &driver, (500.0, HOME_ANCHOR.1));
        mock_elapsed_time(CLAIM_WAIT);
        assert!(auto.get_active());
        assert_eq!(auto.get_best_priority(), 0);
        driver.cancel_session();
        mouse_button(&ui, &driver, MouseButton::Middle, ElementState::Released);

        app.set_queue(Rc::new(slint::VecModel::from(vec![QueueItem::default(); 30])).into());
        mock_elapsed_time(Duration::ZERO);
        middle_press(&ui, &driver, HOME_ANCHOR);
        mock_elapsed_time(CLAIM_WAIT);
        assert!(auto.get_active());
        assert_eq!(auto.get_best_priority(), auto.get_queue_priority());
    }

    #[test]
    fn speed_is_zero_inside_dead_zone() {
        assert_eq!(speed(0.0), 0.0);
        assert_eq!(speed(DEAD_ZONE), 0.0);
        assert_eq!(speed(-DEAD_ZONE), 0.0);
        assert!(speed(DEAD_ZONE + 1.0) > 0.0);
        assert!(speed(-DEAD_ZONE - 1.0) < 0.0);
    }

    #[test]
    fn speed_is_smooth_monotonic_symmetric_and_capped() {
        // Ölü bölge kenarında süreklidir (sıçrama yok).
        assert!(speed(DEAD_ZONE + 0.01) < 1.0);
        let mut prev = 0.0;
        for d in (13..2000).map(f64::from) {
            let v = speed(d);
            assert!(v >= prev, "azalmamalı: {d}");
            assert_eq!(speed(-d), -v);
            assert!(v <= MAX_SPEED);
            prev = v;
        }
        assert_eq!(speed(100_000.0), MAX_SPEED);
        assert_eq!(speed(f64::NAN), 0.0);
    }

    #[test]
    fn hold_mode_stops_on_release_after_moving_past_dead_zone() {
        let mut m = Machine::new();
        let r = m.press(Btn::Middle, A);
        assert!(r.started && r.consume);
        m.moved((A.0, A.1 + 60.0));
        assert!(m.step(0.016) > 0.0);
        assert_eq!(m.dir(), 1);
        let r = m.release(Btn::Middle);
        assert!(r.stopped && r.consume);
        assert!(!m.is_active());
        assert_eq!(m.step(0.016), 0.0);
    }

    #[test]
    fn hold_exceeded_is_sticky_even_if_pointer_returns() {
        let mut m = Machine::new();
        m.press(Btn::Middle, A);
        m.moved((A.0, A.1 - 50.0));
        assert_eq!(m.dir(), -1);
        m.moved(A);
        assert_eq!(m.dir(), 0);
        assert!(m.release(Btn::Middle).stopped);
    }

    #[test]
    fn toggle_mode_keeps_going_until_next_click() {
        let mut m = Machine::new();
        m.press(Btn::Middle, A);
        m.moved((A.0 + 3.0, A.1 + 5.0));
        let r = m.release(Btn::Middle);
        assert!(!r.stopped && r.consume);
        assert!(m.is_active());
        m.moved((A.0, A.1 + 80.0));
        assert!(m.step(0.016) > 0.0);
        // Sonraki tıklama (sol) durdurur ve altındaki öğeye gitmez; bırakması da yutulur.
        let r = m.press(Btn::Left, A);
        assert!(r.stopped && r.consume);
        assert!(!m.is_active());
        assert!(m.release(Btn::Left).consume);
        // Normal sol tık artık geçer.
        assert!(!m.press(Btn::Left, A).consume);
        assert!(!m.release(Btn::Left).consume);
    }

    #[test]
    fn toggle_mode_stops_on_any_button_esc_wheel_and_focus_loss() {
        for stop in 0..6 {
            let mut m = Machine::new();
            m.press(Btn::Middle, A);
            m.release(Btn::Middle);
            assert!(m.is_active());
            let r = match stop {
                0 => m.press(Btn::Left, A),
                1 => m.press(Btn::Right, A),
                2 => m.press(Btn::Middle, A),
                3 => m.escape(),
                4 => m.wheel(),
                _ => m.cancel(),
            };
            assert!(r.stopped, "{stop}");
            assert!(!m.is_active(), "{stop}");
        }
    }

    #[test]
    fn hold_mode_also_stops_on_esc_wheel_other_click() {
        let mut m = Machine::new();
        m.press(Btn::Middle, A);
        m.moved((A.0, A.1 + 40.0));
        assert!(m.escape().stopped);
        // Orta tuşun bırakılması sonradan tüketilir ve bir şey başlatmaz.
        let r = m.release(Btn::Middle);
        assert!(r.consume && !r.stopped && !m.is_active());
    }

    #[test]
    fn idle_ignores_other_events_and_esc_is_not_consumed() {
        let mut m = Machine::new();
        assert_eq!(m.press(Btn::Left, A), Reaction::default());
        assert_eq!(m.release(Btn::Left), Reaction::default());
        assert_eq!(m.escape(), Reaction::default());
        assert_eq!(m.wheel(), Reaction::default());
        assert_eq!(m.cancel(), Reaction::default());
    }

    #[test]
    fn step_scales_with_time_and_clamps_long_stalls() {
        let mut m = Machine::new();
        m.press(Btn::Middle, A);
        m.moved((A.0, A.1 + 112.0));
        let one = m.step(0.016);
        assert!((m.step(0.032) - 2.0 * one).abs() < 1e-9);
        assert_eq!(m.step(5.0), m.step(MAX_DT));
        assert_eq!(m.step(-1.0), 0.0);
    }

    #[test]
    fn upward_movement_scrolls_up() {
        let mut m = Machine::new();
        m.press(Btn::Middle, A);
        m.moved((A.0, A.1 - 90.0));
        assert!(m.step(0.016) < 0.0);
        assert_eq!(m.dir(), -1);
    }
}
