//! Sürükle-bırak (Slint'te yerel sürükle-bırak yok).
//!
//! Katmanlar `autoscroll.rs` ile aynıdır:
//! - [`Machine`]: arayüzden bağımsız kip makinesi (basış, 4 px eşik, bırakma, Esc, odak kaybı).
//! - [`Driver`]: winit pencere olaylarını makineye çevirir ve Slint `Drag` global'ını sürer.
//!   Satırlar ve kartlar sol tuş basışında yalnız neyin sürükleneceğini yazar (`Drag.arm`);
//!   imleç izleme ve bırakma pencere düzeyindedir, bu yüzden sanal liste kaynak satırı yok
//!   etse de sürükleme sürer. Bırakma hedefleri imleci kendi dikdörtgenleriyle karşılaştırır
//!   (`DropZone`), basılı `TouchArea` fareyi tuttuğu için üzerine gelme olayı kullanılmaz.
//! - Saf sıralama hesabı ([`moved_order`], [`queue_target`]) ve Türkçe yönelme eki
//!   ([`dative`]).
//!
//! Sürüklerken imleç kaydırılabilir bir alanın üst ya da alt kenarına yaklaşınca alan kayar:
//! `AutoScroll.drag-*` her karede yazılır, `autoscroll.slint` sarmalayıcıları kendini kaydırır.

use crate::motion::Spring;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

#[cfg(not(target_os = "android"))]
use slint::winit_030::EventResult;
#[cfg(not(target_os = "android"))]
use slint::winit_030::winit::dpi::PhysicalPosition;
#[cfg(not(target_os = "android"))]
use slint::winit_030::winit::event::{ElementState, MouseButton, WindowEvent};
#[cfg(not(target_os = "android"))]
use slint::winit_030::winit::keyboard::{Key, NamedKey};
use slint::{ComponentHandle, Timer, TimerMode};

use crate::{Animations, AppWindow, AutoScroll, Drag};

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

#[cfg(not(target_os = "android"))]
/// Art arda kaç karede sol tuş fiziksel olarak kalkık görülürse sürükleme düşer. Bırakma
/// olayı kuyrukta beklerken tek bir kare yanlış alarm verebilir; ikincisi güvenilirdir.
const LOST_FRAMES: u8 = 2;

#[cfg(not(target_os = "android"))]
struct Inner {
    machine: Machine,
    weak: slint::Weak<AppWindow>,
    timer: Timer,
    visual_timer: Timer,
    origin: (f64, f64),
    last_point: (f32, f32),
    lean: Spring,
    stretch: Spring,
    cursor: (f64, f64),
    /// Sol (asıl) fare tuşu şu an fiziksel olarak basılı mı. Fare yakalama başka bir pencereye
    /// geçerse bırakma olayı Flowy'ye hiç ulaşmayabilir; kare zamanlayıcısı bununla doğrular.
    button_down: fn() -> bool,
    up_frames: u8,
}

#[cfg(not(target_os = "android"))]
/// Asıl fare tuşunun fiziksel durumu (tuşlar değiştirilmişse sağ fiziksel tuş).
#[cfg(windows)]
fn primary_button_down() -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_SWAPBUTTON};
    // SAFETY: parametresiz/basit Win32 sorguları, bellek paylaşmaz.
    unsafe {
        let key = if GetSystemMetrics(SM_SWAPBUTTON) != 0 {
            VK_RBUTTON
        } else {
            VK_LBUTTON
        };
        (GetAsyncKeyState(i32::from(key)) as u16) & 0x8000 != 0
    }
}

#[cfg(not(target_os = "android"))]
#[cfg(not(windows))]
fn primary_button_down() -> bool {
    true
}

#[cfg(not(target_os = "android"))]
/// winit olaylarını [`Machine`]'e bağlar ve `Drag` global'ını sürer. Pencere başına tek
/// `on_winit_window_event` olduğundan main.rs olayları önce buradan geçirir.
#[derive(Clone)]
pub struct Driver(Rc<RefCell<Inner>>);

#[cfg(not(target_os = "android"))]
impl Driver {
    pub fn new(ui: &AppWindow) -> Self {
        let driver = Driver(Rc::new(RefCell::new(Inner {
            machine: Machine::new(),
            weak: ui.as_weak(),
            timer: Timer::default(),
            visual_timer: Timer::default(),
            origin: (0.0, 0.0),
            last_point: (0.0, 0.0),
            lean: Spring::default(),
            stretch: Spring::default(),
            cursor: (0.0, 0.0),
            button_down: primary_button_down,
            up_frames: 0,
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

    /// Dışarıdan iptal (sayfa, pencere, kuyruk değişimi). Eşik aşılmamış basış da düşer:
    /// kaynak dizinleri eskimiş olabilir.
    pub fn cancel(&self) {
        let (was, pending) = {
            let mut inner = self.0.borrow_mut();
            let pending = inner.machine.is_pending();
            (inner.machine.cancel(), pending)
        };
        if was || pending {
            self.reset();
        }
    }

    /// Pencere olayı. `PreventDefault` dönerse Slint olayı görmez (yalnız sürüklerken Esc).
    pub fn handle(&self, window: &slint::Window, event: &WindowEvent) -> EventResult {
        let scale = f64::from(window.scale_factor()).max(0.01);
        let mut inner = self.0.borrow_mut();
        // Olay işlenirken Slint özelliklerine dokunulmaz: etkiler sonraki turda uygulanır.
        let mut later: Option<fn(&Driver)> = None;
        let origin = match event {
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                ..
            } => Some(Some(inner.cursor)),
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                Some(None)
            }
            _ => None,
        };
        let weak = origin.map(|_| inner.weak.clone());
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
                        } else if left {
                            inner.origin = at;
                            // Yeni basış: önceki sürüklemenin tıklama bastırması bitti.
                            later = Some(Driver::clear_swallow);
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
                if let Some(ui) = weak.and_then(|w| w.upgrade()) {
                    ui.global::<Animations>().set_pointer_origin(false);
                }
                return self.escape();
            }
            WindowEvent::Focused(false) => {
                inner.machine.cancel();
                later = Some(Driver::reset);
            }
            _ => {}
        }
        drop(inner);
        if let (Some(weak), Some(origin)) = (weak, origin)
            && let Some(ui) = weak.upgrade()
        {
            let a = ui.global::<Animations>();
            if let Some((x, y)) = origin {
                a.set_pointer_x(x as f32);
                a.set_pointer_y(y as f32);
            }
            a.set_pointer_origin(origin.is_some());
        }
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
        {
            let mut inner = self.0.borrow_mut();
            inner.visual_timer.stop();
            inner.last_point = (at.0 as f32, at.1 as f32);
            inner.lean = Spring::default();
            inner.stretch = Spring::default();
        }
        d.set_departure(0);
        d.set_lean(0.0);
        d.set_stretch(0.0);
        d.set_active(true);
        // Bu basışın bırakması (Esc ile iptal edilse de) kaynakta tıklama sayılmaz.
        d.set_swallow_click(true);
        self.0.borrow_mut().up_frames = 0;
        self.frame();
        let me = self.clone();
        self.0
            .borrow()
            .timer
            .start(TimerMode::Repeated, FRAME, move || me.frame());
    }

    /// Her kare: hayalet imleci izler, hedef yeniden çözülür, kenar kaydırma için konum yazılır.
    fn frame(&self) {
        let Some(ui) = self.ui() else { return };
        if self.button_lost() {
            self.0.borrow_mut().machine.cancel();
            self.reset();
            return;
        }
        let (x, y) = self.track_cursor(&ui);
        self.steer(&ui, x, y);
        let auto = ui.global::<AutoScroll>();
        auto.set_drag_x(x);
        auto.set_drag_y(y);
        auto.set_drag_over_queue(ui.global::<Drag>().get_over_queue());
        auto.set_drag_active(true);
        auto.set_drag_tick(auto.get_drag_tick().wrapping_add(1));
        self.retarget(&ui);
    }

    fn steer(&self, ui: &AppWindow, x: f32, y: f32) {
        let a = ui.global::<Animations>();
        let d = ui.global::<Drag>();
        let jelly = a.get_jelly();
        let drag_ms = a.get_drag_ms();
        let speed = a.get_speed().clamp(75, 150);
        let (lean, stretch) = {
            let mut inner = self.0.borrow_mut();
            let dx = x - inner.last_point.0;
            let dy = y - inner.last_point.1;
            inner.last_point = (x, y);
            if !jelly || drag_ms <= 0 {
                inner.lean = Spring::default();
                inner.stretch = Spring::default();
                (0.0, 0.0)
            } else {
                let dt = FRAME.mul_f32(speed as f32 / 100.0);
                (
                    inner.lean.advance((dx / 24.0).clamp(-1.0, 1.0), dt),
                    inner.stretch.advance((dy / 24.0).clamp(-1.0, 1.0), dt),
                )
            }
        };
        if d.get_lean() != lean {
            d.set_lean(lean);
        }
        if d.get_stretch() != stretch {
            d.set_stretch(stretch);
        }
    }

    fn departure(&self, ui: &AppWindow, dropped: bool) {
        let d = ui.global::<Drag>();
        let ms = ui.global::<Animations>().get_drag_ms();
        if ms <= 0 || !d.get_active() || d.get_departure() != 0 {
            return;
        }
        let (x, y) = if dropped {
            // Geniş hedeflerde bırakma noktasına yakın bir noktaya çek.
            (
                d.get_target_x().clamp(d.get_x() - 55.0, d.get_x() + 55.0),
                d.get_target_y().clamp(d.get_y() - 44.0, d.get_y() + 44.0),
            )
        } else {
            let origin = self.0.borrow().origin;
            (origin.0 as f32, origin.1 as f32)
        };
        d.set_destination_x(x);
        d.set_destination_y(y);
        d.set_departure(if dropped { 1 } else { 2 });
        let weak = ui.as_weak();
        self.0.borrow().visual_timer.start(
            TimerMode::SingleShot,
            Duration::from_millis(ms.max(0) as u64),
            move || {
                if let Some(ui) = weak.upgrade() {
                    ui.global::<Drag>().set_departure(0);
                }
            },
        );
    }

    /// Sürükleme sürerken sol tuş art arda [`LOST_FRAMES`] karedir fiziksel olarak kalkıksa
    /// (fare yakalama başka pencereye geçti, bırakma olayı gelmedi) `true`.
    fn button_lost(&self) -> bool {
        let mut inner = self.0.borrow_mut();
        if !inner.machine.is_dragging() || (inner.button_down)() {
            inner.up_frames = 0;
            return false;
        }
        inner.up_frames += 1;
        inner.up_frames >= LOST_FRAMES
    }

    /// Hayaleti ve imleç konumunu güncel imleçle eşitler (kuyruk katmanı dahil).
    fn track_cursor(&self, ui: &AppWindow) -> (f32, f32) {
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
        (x, y)
    }

    /// Hedefi temizleyip bırakma alanlarının güncel imleçle yeniden sahiplenmesini ister.
    /// Konumu imleç olayı yazdığından hedef zamanlayıcıdan geri kalmasın ve yok olan alanın
    /// sahipliği kalmasın diye her karede ve bırakmadan önce çalışır.
    fn retarget(&self, ui: &AppWindow) {
        let d = ui.global::<Drag>();
        d.set_owner("".into());
        d.set_target("".into());
        d.set_target_id("".into());
        d.set_target_name("".into());
        d.set_gap(-1);
        d.set_beat(d.get_beat().wrapping_add(1));
    }

    /// Bırakıldı: hedef son imleç konumuyla yeniden çözülür ve ona uygulanır. Kare
    /// zamanlayıcısı beklenmez (imleç son kareden sonra hareket etmiş olabilir).
    fn drop_now(&self) {
        if let Some(ui) = self.ui() {
            let d = ui.global::<Drag>();
            if d.get_active() {
                self.track_cursor(&ui);
                self.retarget(&ui);
                // Değişiklik işleyicileri (alanların yeniden sahiplenmesi) şimdi çalışsın.
                slint::platform::update_timers_and_animations();
                self.departure(&ui, !d.get_target().is_empty());
                d.invoke_dropped();
            }
        }
        self.clear_swallow();
        self.reset();
    }

    fn clear_swallow(&self) {
        if let Some(ui) = self.ui() {
            ui.global::<Drag>().set_swallow_click(false);
        }
    }

    fn disarm(&self) {
        if let Some(ui) = self.ui() {
            let d = ui.global::<Drag>();
            d.set_armed(false);
            // Eşleşen bırakma işlendi: kaynak yine tıklanabilir.
            d.set_swallow_click(false);
        }
    }

    /// Sürükleme durumunu temizler (bırakma, iptal).
    fn reset(&self) {
        self.0.borrow().timer.stop();
        let Some(ui) = self.ui() else { return };
        let d = ui.global::<Drag>();
        self.departure(&ui, false);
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

#[cfg(not(target_os = "android"))]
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
        // Gerçek fare tuşu durumu testte anlamsız: tuş basılı sayılır.
        driver.0.borrow_mut().button_down = || true;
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
    fn release_resolves_the_target_at_the_release_position_without_waiting_for_a_frame() {
        let (ui, driver, log) = window();
        let d = ui.global::<Drag>();
        press_row(&ui, &driver, (400.0, 300.0));
        cursor(&ui, &driver, (420.0, 300.0));
        assert!(d.get_active());
        // Çalar çubuğuna git ve kare zamanlayıcısı çalışmadan bırak.
        cursor(&ui, &driver, (640.0, 760.0));
        left(&ui, &driver, ElementState::Released);
        assert_eq!(log.borrow().1, ["player"]);

        // Bir hedefin üstünde kareler geçsin, sonra hedefsiz bir yere gidip hemen bırak:
        // eski hedef (çalar çubuğu) uygulanmamalı.
        press_row(&ui, &driver, (400.0, 300.0));
        cursor(&ui, &driver, (420.0, 300.0));
        cursor(&ui, &driver, (640.0, 760.0));
        for _ in 0..3 {
            mock_elapsed_time(FRAME);
        }
        assert_eq!(d.get_target().as_str(), "player");
        cursor(&ui, &driver, (-40.0, -40.0)); // pencere dışı
        left(&ui, &driver, ElementState::Released);
        assert_eq!(log.borrow().1, ["player", ""]);
    }

    #[test]
    fn click_is_swallowed_after_escape_until_the_matching_release() {
        let (ui, driver, log) = window();
        let d = ui.global::<Drag>();
        assert!(!d.get_blocks_click());
        press_row(&ui, &driver, (400.0, 300.0));
        cursor(&ui, &driver, (420.0, 320.0));
        assert!(matches!(driver.escape(), EventResult::PreventDefault));
        mock_elapsed_time(Duration::ZERO);
        assert!(!d.get_active());
        // Basış sürüklemeye dönüştü: bırakma kaynakta tıklama sayılmamalı.
        assert!(d.get_blocks_click());
        left(&ui, &driver, ElementState::Released);
        assert!(!d.get_blocks_click());
        assert!(log.borrow().1.is_empty());
        // Sonraki sıradan tıklama etkilenmez; sürüklenmeyen basış bastırmaz.
        press_row(&ui, &driver, (400.0, 300.0));
        left(&ui, &driver, ElementState::Released);
        assert!(!d.get_blocks_click());
    }

    #[test]
    fn a_new_press_clears_a_swallow_left_by_a_lost_release() {
        let (ui, driver, _) = window();
        let d = ui.global::<Drag>();
        press_row(&ui, &driver, (400.0, 300.0));
        cursor(&ui, &driver, (420.0, 320.0));
        driver.handle(ui.window(), &WindowEvent::Focused(false));
        mock_elapsed_time(Duration::ZERO);
        assert!(d.get_blocks_click());
        left(&ui, &driver, ElementState::Pressed);
        assert!(!d.get_blocks_click());
    }

    /// Dışarıdan gelen şarkı açık yerel listede imlecin gösterdiği satır aralığını alır.
    #[test]
    fn headless_drag_from_elsewhere_finds_the_gap_in_the_open_list() {
        let (ui, driver, log) = window();
        let d = ui.global::<Drag>();
        let det = ui.global::<crate::DetailState>();
        det.set_kind("playlist".into());
        det.set_local(true);
        det.set_reorderable(true);
        det.set_status(1);
        det.set_tracks(slint::ModelRc::new(slint::VecModel::from(
            (0..3)
                .map(|i| crate::TrackRow {
                    title: format!("Satır {i}").into(),
                    ..Default::default()
                })
                .collect::<Vec<_>>(),
        )));
        ui.global::<AppState>().set_page(Page::Playlist);
        mock_elapsed_time(Duration::from_millis(200));
        // İkinci satır: adı taşıyan öğelerin en yükseği (satırın kendisi, içindeki yazı değil).
        let row = i_slint_backend_testing::ElementQuery::from_root(&ui)
            .match_descendants()
            .match_predicate(|h: &i_slint_backend_testing::ElementHandle| {
                h.accessible_label()
                    .is_some_and(|l| l.starts_with("Satır 1"))
            })
            .find_all()
            .into_iter()
            .max_by(|a, b| a.size().height.total_cmp(&b.size().height))
            .expect("liste satırı yok");
        let at = row.absolute_position();
        let h = row.size().height;
        press_row(&ui, &driver, (400.0, 30.0));
        // İkinci satırın üst yarısı: onun önü.
        cursor(
            &ui,
            &driver,
            (f64::from(at.x) + 60.0, f64::from(at.y + h * 0.25)),
        );
        for _ in 0..3 {
            mock_elapsed_time(FRAME);
        }
        assert_eq!(d.get_target().as_str(), "insert");
        assert_eq!(d.get_target_id().as_str(), "detail");
        assert_eq!(d.get_gap(), 1);
        left(&ui, &driver, ElementState::Released);
        assert_eq!(log.borrow().1, ["insert"]);

        // Düzenlenemeyen liste (çevrimiçi, bağlı bilgisayar): ret hedefi.
        det.set_local(false);
        det.set_reorderable(false);
        mock_elapsed_time(Duration::from_millis(200));
        press_row(&ui, &driver, (400.0, 30.0));
        cursor(
            &ui,
            &driver,
            (f64::from(at.x) + 60.0, f64::from(at.y + h * 0.25)),
        );
        for _ in 0..3 {
            mock_elapsed_time(FRAME);
        }
        assert_eq!(d.get_target().as_str(), "readonly");
        left(&ui, &driver, ElementState::Released);
        assert_eq!(log.borrow().1, ["insert", "readonly"]);
    }

    /// Kapalı klasör kartı bırakmayı alır (bekleyip açılmadan önce bırakılabilir).
    #[test]
    fn headless_drag_onto_a_closed_folder_targets_it() {
        let (ui, driver, log) = window();
        let d = ui.global::<Drag>();
        let library = ui.global::<crate::LibraryState>();
        library.set_status(1);
        library.set_density(1);
        library.set_items(slint::ModelRc::new(slint::VecModel::from(vec![
            crate::CardItem {
                kind: "folder".into(),
                id: "7".into(),
                title: "Arşiv".into(),
                ..Default::default()
            },
        ])));
        ui.global::<AppState>().set_page(Page::Library);
        mock_elapsed_time(Duration::from_millis(200));
        let row = i_slint_backend_testing::ElementQuery::from_root(&ui)
            .match_descendants()
            .match_predicate(|h: &i_slint_backend_testing::ElementHandle| {
                h.accessible_label().is_some_and(|l| l.starts_with("Arşiv"))
            })
            .find_first()
            .expect("klasör satırı yok");
        let at = row.absolute_position();
        press_row(&ui, &driver, (400.0, 30.0));
        cursor(
            &ui,
            &driver,
            (f64::from(at.x) + 60.0, f64::from(at.y) + 20.0),
        );
        for _ in 0..3 {
            mock_elapsed_time(FRAME);
        }
        assert_eq!(d.get_target().as_str(), "folder");
        assert_eq!(d.get_target_id().as_str(), "7");
        left(&ui, &driver, ElementState::Released);
        assert_eq!(log.borrow().1, ["folder"]);
    }

    /// Bekleyince açılan klasörde sürüklenen liste kartın üstünde de boşlukta da klasöre gider.
    #[test]
    fn headless_drag_of_a_list_inside_an_open_folder_targets_the_folder() {
        let (ui, driver, _log) = window();
        let d = ui.global::<Drag>();
        let library = ui.global::<crate::LibraryState>();
        library.set_status(1);
        // Izgara: kartlar kendileri de bırakma alır.
        library.set_density(3);
        library.set_in_folder(true);
        library.set_folder_id("7".into());
        library.set_folder_name("Arşiv".into());
        library.set_items(slint::ModelRc::new(slint::VecModel::from(vec![
            crate::CardItem {
                kind: "local".into(),
                id: "9".into(),
                title: "İçerideki".into(),
                ..Default::default()
            },
        ])));
        ui.global::<AppState>().set_page(Page::Library);
        mock_elapsed_time(Duration::from_millis(200));
        let row = i_slint_backend_testing::ElementQuery::from_root(&ui)
            .match_descendants()
            .match_predicate(|h: &i_slint_backend_testing::ElementHandle| {
                h.accessible_label()
                    .is_some_and(|l| l.starts_with("İçerideki"))
            })
            .find_first()
            .expect("liste satırı yok");
        let at = row.absolute_position();
        let over = (f64::from(at.x) + 60.0, f64::from(at.y) + 40.0);
        let drag = |kind: &str| {
            press_row(&ui, &driver, (400.0, 30.0));
            d.set_kind(kind.into());
            d.set_card(crate::CardItem {
                kind: "local".into(),
                id: "3".into(),
                title: "Taşınan".into(),
                ..Default::default()
            });
        };
        let target = |to: (f64, f64)| {
            cursor(&ui, &driver, to);
            for _ in 0..3 {
                mock_elapsed_time(FRAME);
            }
            (d.get_target().to_string(), d.get_target_id().to_string())
        };
        let folder = ("folder".to_string(), "7".to_string());
        drag("card");
        assert_eq!(target(over), folder, "kartın üstünde");
        assert_eq!(target((over.0, over.1 + 420.0)), folder, "boşlukta");
        left(&ui, &driver, ElementState::Released);
        // Şarkı listenin üstünde o listeye eklenir.
        drag("track");
        assert_eq!(
            target(over),
            ("playlist".to_string(), "local:9".to_string())
        );
        assert_eq!(target((over.0, over.1 + 420.0)), folder);
        left(&ui, &driver, ElementState::Released);
    }

    static LOST_PROBE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

    #[test]
    fn lost_mouse_capture_cancels_the_drag_after_two_frames() {
        use std::sync::atomic::Ordering;
        let (ui, driver, log) = window();
        driver.0.borrow_mut().button_down = || LOST_PROBE.load(Ordering::SeqCst);
        let d = ui.global::<Drag>();
        press_row(&ui, &driver, (400.0, 300.0));
        cursor(&ui, &driver, (420.0, 300.0));
        assert!(d.get_active());
        // Tek kareli yalancı alarm (bırakma olayı kuyrukta): sürükleme sürer.
        LOST_PROBE.store(false, Ordering::SeqCst);
        mock_elapsed_time(FRAME);
        assert!(d.get_active());
        LOST_PROBE.store(true, Ordering::SeqCst);
        mock_elapsed_time(FRAME);
        mock_elapsed_time(FRAME);
        assert!(d.get_active());
        // Tuş kalktı ve bırakma olayı hiç gelmedi.
        LOST_PROBE.store(false, Ordering::SeqCst);
        mock_elapsed_time(FRAME);
        mock_elapsed_time(FRAME);
        mock_elapsed_time(FRAME);
        LOST_PROBE.store(true, Ordering::SeqCst);
        assert!(!d.get_active());
        assert!(!driver.is_dragging());
        assert!(!driver.0.borrow().timer.running());
        assert!(log.borrow().1.is_empty());
    }

    #[test]
    fn external_cancel_also_drops_a_pending_press() {
        let (ui, driver, log) = window();
        let d = ui.global::<Drag>();
        press_row(&ui, &driver, (400.0, 300.0));
        assert!(d.get_armed());
        driver.cancel();
        assert!(!d.get_armed());
        // Eşik aşılsa da kaynak artık sürüklenmez.
        cursor(&ui, &driver, (450.0, 300.0));
        assert!(!d.get_active());
        assert_eq!(log.borrow().0, 0);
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
    }

    /// Gerçek kuyruk çekirdeğine uygular: dizinler sürükleme hesabıyla aynı sırayı vermeli.
    fn queue_after_drop(len: usize, sel: &[usize], from: usize, gap: usize) -> Vec<String> {
        use flowy_core::{Queue, QueueSource};
        use flowy_plugin_api::Track;
        let track = |i: usize| -> Track {
            Track {
                provider: "p".into(),
                id: format!("t{i}"),
                title: format!("T{i}"),
                artists: vec![],
                album: None,
                duration_ms: None,
                thumbnails: vec![],
                explicit: false,
                view_count: None,
            }
        };
        let mut q = Queue::new();
        // Çalan satır t0; yukarıdakiler len kadar sonraki şarkı.
        q.set_context((0..=len).map(track).collect(), 0, QueueSource::Search);
        if let Some(to) = queue_target(len, sel, from, gap) {
            q.move_upcoming_group(sel, from, to);
        }
        q.upcoming().into_iter().map(|t| t.id).collect()
    }

    #[test]
    fn queue_drop_matches_the_core_for_every_selection_and_gap() {
        let len = 6;
        // Seçim kümeleri: tek, bitişik blok, parçalı.
        let sets: [&[usize]; 6] = [
            &[2],
            &[1, 2],
            &[1, 3],
            &[0, 3, 5],
            &[1, 4],
            &[0, 1, 2, 3, 4, 5],
        ];
        for sel in sets {
            for &from in sel {
                for gap in 0..=len {
                    let want: Vec<String> = moved_order(len, sel, gap)
                        .into_iter()
                        .map(|i| format!("t{}", i + 1))
                        .collect();
                    assert_eq!(
                        queue_after_drop(len, sel, from, gap),
                        want,
                        "sel={sel:?} from={from} gap={gap}"
                    );
                }
            }
        }
    }

    #[test]
    fn grabbed_row_keeping_its_index_still_gathers_the_block() {
        // a b c d e: b ve d seçili, d kendi hemen sonrasına bırakılır -> a c b d e.
        assert_eq!(queue_target(5, &[1, 3], 3, 4), Some(3));
        assert_eq!(
            queue_after_drop(5, &[1, 3], 3, 4),
            ["t1", "t3", "t2", "t4", "t5"]
        );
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

/// Bırakma hedefinin yük türüyle uyumu.
pub fn valid_target(kind: &str, list: &str, target: &str, same_list: bool) -> bool {
    match target {
        "gap" => {
            same_list
                && matches!(
                    (kind, list),
                    ("track", "detail") | ("queue", "queue") | ("sidebar", "sidebar")
                )
        }
        // Sıradaki listede ya da açık yerel listede araya bırakma; `same_list` olan sürükleme
        // yeniden sıralamadır ("gap"). "readonly": düzenlenemeyen listenin ret hedefi.
        "insert" | "readonly" => {
            !same_list && matches!(kind, "track" | "queue" | "card" | "download")
        }
        // Kapalı klasör: liste taşınır, şarkılar klasörde yeni liste olur.
        "folder" => matches!(kind, "track" | "queue" | "card" | "download"),
        "playlist" | "liked" => matches!(kind, "track" | "queue" | "card" | "download"),
        "queue" | "player" => matches!(kind, "track" | "card" | "download"),
        _ => false,
    }
}

#[cfg(test)]
mod target_tests {
    use super::*;
    #[test]
    fn drag_target_validity() {
        assert!(valid_target("track", "detail", "gap", true));
        assert!(!valid_target("track", "search", "gap", false));
        assert!(valid_target("card", "", "playlist", false));
        assert!(!valid_target("sidebar", "sidebar", "queue", false));
        assert!(!valid_target("queue", "queue", "player", false));
        assert!(valid_target("track", "search", "insert", false));
        assert!(valid_target("queue", "queue", "insert", false));
        assert!(!valid_target("track", "detail", "insert", true));
        assert!(!valid_target("sidebar", "sidebar", "insert", false));
        assert!(valid_target("card", "", "folder", false));
        assert!(!valid_target("sidebar", "sidebar", "folder", false));
    }
}
