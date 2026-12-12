//! Sürükle-bırak (Slint'te yerel sürükle-bırak yok).
//!
//! Katmanlar `autoscroll.rs` ile aynıdır:
//! - [`Machine`]: arayüzden bağımsız kip makinesi (basış, 4 px eşik, bırakma, Esc, odak kaybı).
//! - [`Driver`]: winit pencere olaylarını makineye çevirir ve Slint `Drag` global'ını sürer.
//!   Satırlar ve kartlar sol tuş basışında yalnız neyin sürükleneceğini yazar (`Drag.arm`);
//!   imleç izleme ve bırakma pencere düzeyindedir, bu yüzden sanal liste kaynak satırı yok
//!   etse de sürükleme sürer. Bırakma hedefleri imleci kendi dikdörtgenleriyle karşılaştırır
//!   (`DropZone`), basılı `TouchArea` fareyi tuttuğu için üzerine gelme olayı kullanılmaz.
//! - Saf sıralama hesabı ([`moved_order`], [`queue_target`], [`undo_order`]) ve Türkçe yönelme
//!   eki ([`dative`]).
//!
//! Sürüklerken imleç kaydırılabilir bir alanın üst ya da alt kenarına yaklaşınca alan kayar:
//! `AutoScroll.drag-*` her karede yazılır, `autoscroll.slint` sarmalayıcıları kendini kaydırır.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use slint::winit_030::EventResult;
use slint::winit_030::winit::dpi::PhysicalPosition;
use slint::winit_030::winit::event::{ElementState, MouseButton, WindowEvent};
use slint::winit_030::winit::keyboard::{Key, NamedKey};
use slint::{ComponentHandle, Timer, TimerMode};

use crate::{AppWindow, AutoScroll, Drag};

/// Basıştan sonra sürüklemenin başladığı uzaklık (mantıksal piksel).
pub const THRESHOLD: f64 = 4.0;
/// Hayalet ve kenar kaydırma yenileme aralığı.
const FRAME: Duration = Duration::from_millis(16);

#[derive(Clone, Copy, PartialEq, Debug)]
enum Phase {
    Idle,
    /// Sol tuş basılı, eşik aşılmadı.
    Pending {
        at: (f64, f64),
    },
    Dragging,
}

/// Bırakmanın sonucu.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Release {
    /// Sürükleme yoktu (sıradan tıklama ya da boşta).
    Click,
    /// Sürükleme bitti: hedefe bırak.
    Drop,
}

/// Kip makinesi: Boşta → Basılı (eşik bekleniyor) → Sürükleniyor.
#[derive(Debug)]
pub struct Machine {
    phase: Phase,
}

impl Default for Machine {
    fn default() -> Self {
        Self::new()
    }
}

impl Machine {
    pub fn new() -> Self {
        Self { phase: Phase::Idle }
    }

    pub fn is_dragging(&self) -> bool {
        self.phase == Phase::Dragging
    }

    pub fn is_pending(&self) -> bool {
        matches!(self.phase, Phase::Pending { .. })
    }

    /// Sol tuşa basıldı. Başka bir tuş basılı sürüklemeyi iptal eder (döndürür: iptal edildi mi).
    pub fn press(&mut self, left: bool, at: (f64, f64)) -> bool {
        if left && self.phase == Phase::Idle {
            self.phase = Phase::Pending { at };
            return false;
        }
        if !left {
            return self.cancel();
        }
        false
    }

    /// Fare hareket etti. Eşik bu olayla aşıldıysa `true` (sürükleme başlar).
    pub fn moved(&mut self, at: (f64, f64)) -> bool {
        if let Phase::Pending { at: from } = self.phase
            && (at.0 - from.0).hypot(at.1 - from.1) > THRESHOLD
        {
            self.phase = Phase::Dragging;
            return true;
        }
        false
    }

    /// Sol tuş bırakıldı.
    pub fn release(&mut self) -> Release {
        let was = self.phase;
        self.phase = Phase::Idle;
        if was == Phase::Dragging {
            Release::Drop
        } else {
            Release::Click
        }
    }

    /// Esc: sürükleme varsa iptal eder (olay tüketilir). Bekleyen basış da düşer.
    pub fn escape(&mut self) -> bool {
        self.cancel()
    }

    /// Odak kaybı, sayfa değişimi, pencere açılışı: her şeyi bırakır. Sürükleme vardıysa `true`.
    pub fn cancel(&mut self) -> bool {
        let was = self.is_dragging();
        self.phase = Phase::Idle;
        was
    }
}

// --- Sıralama hesabı ---

/// `sel` (sıralı, tekrarsız, `len` uzunluktaki listenin dizinleri) `gap` aralığına (0..=len,
/// satır `gap`in hemen önü) bırakılınca bloğun yeni başlangıç dizini.
pub fn block_start(sel: &[usize], gap: usize) -> usize {
    gap - sel.partition_point(|&i| i < gap)
}

/// Bırakmadan sonraki sıra (eski dizinlerle). Seçilenler blok olarak, kendi sıralarıyla taşınır.
pub fn moved_order(len: usize, sel: &[usize], gap: usize) -> Vec<usize> {
    let gap = gap.min(len);
    let sel: Vec<usize> = sel.iter().copied().filter(|&i| i < len).collect();
    let rest: Vec<usize> = (0..len).filter(|i| sel.binary_search(i).is_err()).collect();
    let start = block_start(&sel, gap).min(rest.len());
    let mut out = Vec::with_capacity(len);
    out.extend_from_slice(&rest[..start]);
    out.extend_from_slice(&sel);
    out.extend_from_slice(&rest[start..]);
    out
}

/// Bırakma sırayı değiştirmiyor mu.
pub fn is_noop(len: usize, sel: &[usize], gap: usize) -> bool {
    moved_order(len, sel, gap).into_iter().eq(0..len)
}

/// Kuyruk çekirdeğinin `MoveUpcomingGroup { from, to }` biçimi: tutulan satır `from` (seçimde)
/// bırakmadan sonra `to` dizininde olur. Seçimde değilse ya da sıra değişmiyorsa `None`.
pub fn queue_target(len: usize, sel: &[usize], from: usize, gap: usize) -> Option<usize> {
    let grabbed = sel.binary_search(&from).ok()?;
    if is_noop(len, sel, gap) {
        return None;
    }
    Some(block_start(sel, gap.min(len)) + grabbed)
}

/// `Store::reorder_playlist` sırasını geri alan sıra. `order`: yeniden sıralamada verilen konum
/// anahtarları (istenen sırada). Sonuç, aynı çağrıya verilince eski sırayı geri getirir.
pub fn undo_order(order: &[i64]) -> Vec<i64> {
    let mut sorted = order.to_vec();
    sorted.sort_unstable();
    // `order[k]` konumundaki kayıt şimdi `sorted[k]` konumunda. Eski sıra: eski konuma göre artan.
    let mut by_old: Vec<usize> = (0..order.len()).collect();
    by_old.sort_by_key(|&k| order[k]);
    by_old.into_iter().map(|k| sorted[k]).collect()
}

// --- Türkçe yönelme eki ---

/// Özel adın yönelme eki (kesme işaretiyle): "Yol" → "'a", "Gece" → "'ye", "Liste 2" → "'ye".
/// Ünlü uyumu son ünlüye, kaynaştırma son harfe bakar. Ad harf ya da rakamla bitmiyorsa
/// (ya da hiç ünlü yoksa) `None`: çağıran ekli olmayan bir biçim kullanır.
pub fn dative(name: &str) -> Option<&'static str> {
    let name = name.trim();
    let last = name.chars().last()?;
    if last.is_ascii_digit() {
        return Some(number_dative(name));
    }
    if !last.is_alphabetic() {
        return None;
    }
    // Türkçe küçük harf: I → ı, İ → i (Rust'ın genel kuralı I → i yapar).
    let lower: Vec<char> = name
        .chars()
        .flat_map(|c| match c {
            'I' => vec!['ı'],
            'İ' => vec!['i'],
            _ => c.to_lowercase().collect(),
        })
        .collect();
    let back = |c: char| matches!(c, 'a' | 'ı' | 'o' | 'u' | 'â' | 'û');
    let front = |c: char| matches!(c, 'e' | 'i' | 'ö' | 'ü' | 'î');
    let vowel = lower.iter().rev().find(|&&c| back(c) || front(c))?;
    let ends_vowel = lower.last().is_some_and(|&c| back(c) || front(c));
    Some(match (back(*vowel), ends_vowel) {
        (true, true) => "'ya",
        (true, false) => "'a",
        (false, true) => "'ye",
        (false, false) => "'e",
    })
}

/// Sayının okunuşuna göre ek (son anlamlı basamak; 10, 100, 1000 gibi yuvarlak sayılar dahil).
fn number_dative(name: &str) -> &'static str {
    let digits: Vec<u8> = name
        .chars()
        .rev()
        .take_while(char::is_ascii_digit)
        .map(|c| c as u8 - b'0')
        .collect();
    let zeros = digits.iter().take_while(|&&d| d == 0).count();
    if zeros == digits.len() {
        return "'a"; // sıfır
    }
    match zeros {
        0 => [
            "'a", "'e", "'ye", "'e", "'e", "'e", "'ya", "'ye", "'e", "'a",
        ][digits[0] as usize],
        // on, yirmi, otuz, kırk, elli, altmış, yetmiş, seksen, doksan
        1 => ["", "'a", "'ye", "'a", "'a", "'ye", "'a", "'e", "'e", "'a"][digits[1] as usize],
        2 => "'e",     // yüz
        3..=5 => "'e", // bin
        _ => "'a",     // milyon
    }
}

/// "N şarkı <liste>'ye eklendi" (ad eklenemiyorsa "N şarkı “ad” listesine eklendi").
pub fn added_text(count: usize, name: &str) -> String {
    match dative(name) {
        Some(suffix) => format!("{count} şarkı {name}{suffix} eklendi"),
        None => format!("{count} şarkı “{name}” listesine eklendi"),
    }
}

// --- Sürücü ---

struct Inner {
    machine: Machine,
    weak: slint::Weak<AppWindow>,
    timer: Timer,
    cursor: (f64, f64),
}

/// winit olaylarını [`Machine`]'e bağlar ve `Drag` global'ını sürer. Pencere başına tek
/// `on_winit_window_event` olduğundan main.rs olayları önce buradan geçirir.
#[derive(Clone)]
pub struct Driver(Rc<RefCell<Inner>>);

impl Driver {
    pub fn new(ui: &AppWindow) -> Self {
        let driver = Driver(Rc::new(RefCell::new(Inner {
            machine: Machine::new(),
            weak: ui.as_weak(),
            timer: Timer::default(),
            cursor: (0.0, 0.0),
        })));
        let weak = Rc::downgrade(&driver.0);
        ui.global::<Drag>().on_cancel(move || {
            if let Some(inner) = weak.upgrade() {
                Driver(inner).cancel();
            }
        });
        driver
    }

    /// Sürükleme sürüyor mu.
    pub fn is_dragging(&self) -> bool {
        self.0.borrow().machine.is_dragging()
    }

    /// Dışarıdan iptal (sayfa, pencere, kuyruk değişimi).
    pub fn cancel(&self) {
        let was = self.0.borrow_mut().machine.cancel();
        if was {
            self.reset();
        }
    }

    /// Pencere olayı. `PreventDefault` dönerse Slint olayı görmez (yalnız sürüklerken Esc).
    pub fn handle(&self, window: &slint::Window, event: &WindowEvent) -> EventResult {
        let scale = f64::from(window.scale_factor()).max(0.01);
        let mut inner = self.0.borrow_mut();
        // Olay işlenirken Slint özelliklerine dokunulmaz: etkiler sonraki turda uygulanır.
        let mut later: Option<fn(&Driver)> = None;
        match event {
            WindowEvent::CursorMoved { position, .. } => {
                let PhysicalPosition { x, y } = *position;
                inner.cursor = (x / scale, y / scale);
                let at = inner.cursor;
                if inner.machine.moved(at) {
                    later = Some(Driver::start);
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let left = *button == MouseButton::Left;
                let at = inner.cursor;
                match state {
                    ElementState::Pressed => {
                        if inner.machine.press(left, at) {
                            later = Some(Driver::reset);
                        }
                    }
                    ElementState::Released if left => {
                        later = Some(match inner.machine.release() {
                            Release::Drop => Driver::drop_now,
                            // Basış bitti: kaynak bilgisi sonraki basışa kalmasın.
                            Release::Click => Driver::disarm,
                        });
                    }
                    ElementState::Released => {}
                }
            }
            WindowEvent::KeyboardInput { event: key, .. }
                if key.state == ElementState::Pressed
                    && key.logical_key == Key::Named(NamedKey::Escape) =>
            {
                drop(inner);
                return self.escape();
            }
            WindowEvent::Focused(false) => {
                inner.machine.cancel();
                later = Some(Driver::reset);
            }
            _ => {}
        }
        drop(inner);
        if let Some(f) = later {
            let me = self.clone();
            Timer::single_shot(Duration::ZERO, move || f(&me));
        }
        EventResult::Propagate
    }

    /// Esc basıldı: sürükleme varsa iptal eder ve tuşu tüketir (menü, çekmece kapanmaz).
    pub fn escape(&self) -> EventResult {
        if self.0.borrow_mut().machine.escape() {
            let me = self.clone();
            Timer::single_shot(Duration::ZERO, move || me.reset());
            EventResult::PreventDefault
        } else {
            EventResult::Propagate
        }
    }

    fn ui(&self) -> Option<AppWindow> {
        self.0.borrow().weak.upgrade()
    }

    /// Eşik aşıldı: kaynak basışta kendini bildirdiyse sürükleme başlar.
    fn start(&self) {
        let Some(ui) = self.ui() else { return };
        if !self.0.borrow().machine.is_dragging() {
            return;
        }
        let d = ui.global::<Drag>();
        let auto = ui.global::<AutoScroll>();
        // Pencere açıkken ya da orta tuş kaydırması sürerken sürükleme yok.
        if !d.get_armed() || auto.get_modal_open() || auto.get_active() {
            self.0.borrow_mut().machine.cancel();
            self.reset();
            return;
        }
        let at = self.0.borrow().cursor;
        d.set_x(at.0 as f32);
        d.set_y(at.1 as f32);
        d.set_owner("".into());
        d.set_target("".into());
        d.set_gap(-1);
        // Rust yükü hazırlar (seçim, şarkılar); sürüklenecek bir şey yoksa reddeder.
        if !d.invoke_started() {
            self.0.borrow_mut().machine.cancel();
            self.reset();
            return;
        }
        d.set_active(true);
        self.frame();
        let me = self.clone();
        self.0
            .borrow()
            .timer
            .start(TimerMode::Repeated, FRAME, move || me.frame());
    }

    /// Her kare: hayalet imleci izler, kenar kaydırma için konum yazılır.
    fn frame(&self) {
        let Some(ui) = self.ui() else { return };
        let (x, y) = self.0.borrow().cursor;
        let (x, y) = (x as f32, y as f32);
        let d = ui.global::<Drag>();
        if d.get_x() != x {
            d.set_x(x);
        }
        if d.get_y() != y {
            d.set_y(y);
        }
        let over_queue = ui.invoke_autoscroll_over_queue(x, y);
        if d.get_over_queue() != over_queue {
            d.set_over_queue(over_queue);
        }
        let auto = ui.global::<AutoScroll>();
        auto.set_drag_x(x);
        auto.set_drag_y(y);
        auto.set_drag_over_queue(over_queue);
        auto.set_drag_active(true);
        auto.set_drag_tick(auto.get_drag_tick().wrapping_add(1));
    }

    /// Bırakıldı: gösterilen hedefe (son karede vurgulanan) uygulanır.
    fn drop_now(&self) {
        if let Some(ui) = self.ui() {
            let d = ui.global::<Drag>();
            if d.get_active() {
                d.invoke_dropped();
            }
        }
        self.reset();
    }

    fn disarm(&self) {
        if let Some(ui) = self.ui() {
            ui.global::<Drag>().set_armed(false);
        }
    }

    /// Sürükleme durumunu temizler (bırakma, iptal).
    fn reset(&self) {
        self.0.borrow().timer.stop();
        let Some(ui) = self.ui() else { return };
        let d = ui.global::<Drag>();
        d.set_active(false);
        d.set_armed(false);
        d.set_owner("".into());
        d.set_target("".into());
        d.set_gap(-1);
        d.set_over_queue(false);
        let auto = ui.global::<AutoScroll>();
        auto.set_drag_active(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AppState, Page, PaletteState, Settings};
    use i_slint_backend_testing::{init_no_event_loop, mock_elapsed_time};
    use slint::winit_030::winit::event::DeviceId;

    /// Başsız pencere + sürücü; `started` çağrıları sayılır, `dropped` hedefi kaydedilir.
    /// Başlama sayısı ve bırakılan hedefler.
    type Log = Rc<RefCell<(u32, Vec<String>)>>;

    fn window() -> (AppWindow, Driver, Log) {
        init_no_event_loop();
        let ui = AppWindow::new().unwrap();
        ui.global::<Settings>().set_motion_level(0);
        ui.show().unwrap();
        ui.window().set_size(slint::PhysicalSize::new(1280, 800));
        mock_elapsed_time(Duration::from_millis(16));
        let driver = Driver::new(&ui);
        let log = Rc::new(RefCell::new((0u32, Vec::new())));
        let d = ui.global::<Drag>();
        let l = log.clone();
        d.on_started(move || {
            l.borrow_mut().0 += 1;
            true
        });
        let (l, weak) = (log.clone(), ui.as_weak());
        d.on_dropped(move || {
            let ui = weak.upgrade().unwrap();
            l.borrow_mut()
                .1
                .push(ui.global::<Drag>().get_target().to_string());
        });
        (ui, driver, log)
    }

    fn cursor(ui: &AppWindow, driver: &Driver, (x, y): (f64, f64)) {
        driver.handle(
            ui.window(),
            &WindowEvent::CursorMoved {
                device_id: DeviceId::dummy(),
                position: PhysicalPosition::new(x, y),
            },
        );
        mock_elapsed_time(Duration::ZERO);
    }

    fn left(ui: &AppWindow, driver: &Driver, state: ElementState) -> EventResult {
        let r = driver.handle(
            ui.window(),
            &WindowEvent::MouseInput {
                device_id: DeviceId::dummy(),
                state,
                button: MouseButton::Left,
            },
        );
        mock_elapsed_time(Duration::ZERO);
        r
    }

    /// Bir satırın basışta kendini bildirmesi (Slint satırı `Drag.arm` çağırır).
    fn press_row(ui: &AppWindow, driver: &Driver, at: (f64, f64)) {
        cursor(ui, driver, at);
        left(ui, driver, ElementState::Pressed);
        ui.global::<Drag>().invoke_arm(
            "track".into(),
            "search".into(),
            0,
            "Şarkı".into(),
            "Sanatçı".into(),
            slint::Image::default(),
        );
    }

    #[test]
    fn headless_drag_waits_for_the_threshold_then_drops_on_the_player_bar() {
        let (ui, driver, log) = window();
        let d = ui.global::<Drag>();
        press_row(&ui, &driver, (400.0, 300.0));
        cursor(&ui, &driver, (403.0, 300.0));
        assert!(!d.get_active(), "eşik aşılmadan sürükleme başladı");
        cursor(&ui, &driver, (406.0, 300.0));
        assert!(d.get_active());
        assert_eq!(log.borrow().0, 1);
        // Çalar çubuğunun üstü: alan hedefi sahiplenir (birkaç kare).
        cursor(&ui, &driver, (640.0, 760.0));
        for _ in 0..3 {
            mock_elapsed_time(FRAME);
        }
        assert_eq!(d.get_target().as_str(), "player");
        assert!(matches!(
            left(&ui, &driver, ElementState::Released),
            EventResult::Propagate
        ));
        assert!(!d.get_active());
        assert!(!d.get_armed());
        assert_eq!(log.borrow().1, ["player"]);
        assert!(!driver.0.borrow().timer.running());
    }

    #[test]
    fn headless_escape_cancels_without_dropping() {
        let (ui, driver, log) = window();
        let d = ui.global::<Drag>();
        press_row(&ui, &driver, (400.0, 300.0));
        cursor(&ui, &driver, (420.0, 320.0));
        assert!(d.get_active());
        assert!(matches!(driver.escape(), EventResult::PreventDefault));
        mock_elapsed_time(Duration::ZERO);
        assert!(!d.get_active());
        left(&ui, &driver, ElementState::Released);
        assert!(log.borrow().1.is_empty());
        // Sürükleme yokken Esc uygulamaya gider (menü kapatma vb.).
        assert!(matches!(driver.escape(), EventResult::Propagate));
    }

    #[test]
    fn headless_unarmed_press_modal_and_route_change_do_not_drag() {
        let (ui, driver, log) = window();
        let d = ui.global::<Drag>();
        // Boş bir yere basış: kaynak bildirmedi, hareket sürükleme başlatmaz.
        cursor(&ui, &driver, (400.0, 300.0));
        left(&ui, &driver, ElementState::Pressed);
        cursor(&ui, &driver, (450.0, 300.0));
        assert!(!d.get_active());
        left(&ui, &driver, ElementState::Released);
        assert_eq!(log.borrow().0, 0);

        // Pencere (palet) açıkken başlamaz.
        ui.global::<PaletteState>().set_open(true);
        mock_elapsed_time(Duration::ZERO);
        press_row(&ui, &driver, (400.0, 300.0));
        cursor(&ui, &driver, (450.0, 300.0));
        assert!(!d.get_active());
        left(&ui, &driver, ElementState::Released);
        ui.global::<PaletteState>().set_open(false);
        mock_elapsed_time(Duration::ZERO);

        // Sürerken sayfa değişirse iptal; bırakma hedefe gitmez.
        press_row(&ui, &driver, (400.0, 300.0));
        cursor(&ui, &driver, (450.0, 300.0));
        assert!(d.get_active());
        ui.global::<AppState>().set_page(Page::Settings);
        mock_elapsed_time(Duration::ZERO);
        assert!(!d.get_active());
        left(&ui, &driver, ElementState::Released);
        assert!(log.borrow().1.is_empty());

        // Odak kaybı da iptal eder.
        press_row(&ui, &driver, (400.0, 300.0));
        cursor(&ui, &driver, (450.0, 300.0));
        assert!(d.get_active());
        driver.handle(ui.window(), &WindowEvent::Focused(false));
        mock_elapsed_time(Duration::ZERO);
        assert!(!d.get_active());
    }

    #[test]
    fn drag_starts_only_past_the_threshold() {
        let mut m = Machine::new();
        assert!(!m.press(true, (10.0, 10.0)));
        assert!(m.is_pending());
        assert!(!m.moved((13.0, 10.0)));
        assert!(!m.moved((12.0, 13.0))); // hypot(2,3) < 4
        assert!(!m.is_dragging());
        assert!(m.moved((14.5, 10.0)));
        assert!(m.is_dragging());
        // Sürerken başka bir başlangıç olmaz.
        assert!(!m.moved((40.0, 40.0)));
        assert_eq!(m.release(), Release::Drop);
        assert!(!m.is_dragging() && !m.is_pending());
    }

    #[test]
    fn short_press_is_a_click() {
        let mut m = Machine::new();
        m.press(true, (0.0, 0.0));
        m.moved((2.0, 2.0));
        assert_eq!(m.release(), Release::Click);
        // Basış yokken hareket sürükleme başlatmaz.
        assert!(!m.moved((50.0, 50.0)));
    }

    #[test]
    fn escape_focus_loss_and_other_buttons_cancel() {
        let mut m = Machine::new();
        m.press(true, (0.0, 0.0));
        m.moved((10.0, 0.0));
        assert!(m.escape());
        assert!(!m.is_dragging());
        assert_eq!(m.release(), Release::Click);
        // Esc boşta tüketilmez.
        assert!(!m.escape());

        m.press(true, (0.0, 0.0));
        m.moved((10.0, 0.0));
        assert!(m.press(false, (10.0, 0.0)));
        assert_eq!(m.release(), Release::Click);

        m.press(true, (0.0, 0.0));
        m.moved((10.0, 0.0));
        assert!(m.cancel());
        assert!(!m.moved((30.0, 0.0)));
    }

    #[test]
    fn single_row_moves_to_the_gap() {
        // a b c d e: c (2) → önüne 0.
        assert_eq!(moved_order(5, &[2], 0), [2, 0, 1, 3, 4]);
        // c → d ile e arası (aralık 4).
        assert_eq!(moved_order(5, &[2], 4), [0, 1, 3, 2, 4]);
        // Sona.
        assert_eq!(moved_order(5, &[2], 5), [0, 1, 3, 4, 2]);
        assert!(is_noop(5, &[2], 2));
        assert!(is_noop(5, &[2], 3));
        assert!(!is_noop(5, &[2], 4));
    }

    #[test]
    fn multi_selection_moves_as_a_block_in_order() {
        assert_eq!(moved_order(6, &[1, 4], 0), [1, 4, 0, 2, 3, 5]);
        assert_eq!(moved_order(6, &[1, 4], 6), [0, 2, 3, 5, 1, 4]);
        assert_eq!(moved_order(6, &[1, 4], 3), [0, 2, 1, 4, 3, 5]);
        // Aralık seçimin içinde: blok bitişik olur.
        assert_eq!(moved_order(6, &[1, 2, 4], 2), [0, 1, 2, 4, 3, 5]);
        assert!(is_noop(6, &[1, 2], 1));
        assert!(is_noop(6, &[1, 2], 2));
        assert!(is_noop(6, &[1, 2], 3));
        // Sınır dışı aralık sona sıkıştırılır.
        assert_eq!(moved_order(3, &[0], 9), [1, 2, 0]);
    }

    #[test]
    fn queue_target_matches_the_core_block_anchor() {
        // Tek satır: aşağı taşırken kendi yeri boşalır.
        assert_eq!(queue_target(5, &[1], 1, 4), Some(3));
        assert_eq!(queue_target(5, &[3], 3, 0), Some(0));
        assert_eq!(queue_target(5, &[3], 3, 3), None);
        assert_eq!(queue_target(5, &[3], 3, 4), None);
        // Blok: tutulan satırın blok içindeki sırası eklenir (çekirdek `to - grabbed` alır).
        assert_eq!(queue_target(6, &[1, 4], 4, 0), Some(1));
        assert_eq!(queue_target(6, &[1, 4], 1, 6), Some(4));
        // Tutulan satır seçimde değil.
        assert_eq!(queue_target(6, &[1, 4], 2, 0), None);
        // Çekirdeğin yerleşimiyle aynı sonucu verdiğini simüle et.
        let (len, sel, from, gap) = (7, [0usize, 3, 5], 3usize, 7usize);
        let to = queue_target(len, &sel, from, gap).unwrap();
        let grabbed = sel.binary_search(&from).unwrap();
        let start = to.saturating_sub(grabbed).min(len - sel.len());
        assert_eq!(start, block_start(&sel, gap));
    }

    #[test]
    fn undo_order_restores_the_original_order() {
        // Konumlar 10 20 30 40 (a b c d); yeni sıra d a b c.
        let order = [40, 10, 20, 30];
        let undo = undo_order(&order);
        // Yeniden sıralamadan sonra d=10, a=20, b=30, c=40. Eski sıra a b c d = 20 30 40 10.
        assert_eq!(undo, [20, 30, 40, 10]);
        // Uygulama simülasyonu: konum → ad.
        let apply = |state: &[(i64, char)], order: &[i64]| -> Vec<(i64, char)> {
            let mut keys: Vec<i64> = state.iter().map(|e| e.0).collect();
            keys.sort_unstable();
            order
                .iter()
                .zip(keys)
                .map(|(old, new)| (new, state.iter().find(|e| e.0 == *old).unwrap().1))
                .collect()
        };
        let start = [(10, 'a'), (20, 'b'), (30, 'c'), (40, 'd')];
        let moved = apply(&start, &order);
        assert_eq!(moved.iter().map(|e| e.1).collect::<String>(), "dabc");
        let back = apply(&moved, &undo);
        assert_eq!(back, start);
    }

    #[test]
    fn dative_follows_vowel_harmony() {
        assert_eq!(dative("Yol"), Some("'a"));
        assert_eq!(dative("Gece"), Some("'ye"));
        assert_eq!(dative("Sabah Kahvesi"), Some("'ye"));
        assert_eq!(dative("Rock"), Some("'a"));
        assert_eq!(dative("Türkü"), Some("'ye"));
        assert_eq!(dative("Şarkılar"), Some("'a"));
        assert_eq!(dative("KIŞ"), Some("'a"));
        assert_eq!(dative("İzmir"), Some("'e"));
        assert_eq!(dative("Liste 2"), Some("'ye"));
        assert_eq!(dative("Liste 6"), Some("'ya"));
        assert_eq!(dative("Top 10"), Some("'a"));
        assert_eq!(dative("Top 20"), Some("'ye"));
        assert_eq!(dative("Top 100"), Some("'e"));
        assert_eq!(dative("Liste 0"), Some("'a"));
        assert_eq!(dative("♥"), None);
        assert_eq!(dative("Mix!"), None);
        assert_eq!(dative("Brr"), None);
        assert_eq!(added_text(3, "Gece"), "3 şarkı Gece'ye eklendi");
        assert_eq!(added_text(1, "Mix!"), "1 şarkı “Mix!” listesine eklendi");
    }
}
