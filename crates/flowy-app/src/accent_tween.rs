//! Vurgu rengi akışı: şarkı değişince uygulamanın vurgu rengi (düğmeler, ilerleme dolgusu,
//! panel tonları) yeni kapak rengine akıcı geçer; yalnızca arka plan değil. Slint'te küresel
//! bileşenler animasyon taşıyamadığı için geçiş burada, kısa bir zamanlayıcıyla yürür.
//! Hareket kapalıysa ("Pil dostu", Animations.background-ms = 0) ya da pencere küçükse renk
//! anında değişir ve zamanlayıcı çalışmaz.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::ComponentHandle;

type Rgb = (u8, u8, u8);

/// Zamanlayıcı adımı (~30 Hz): vurgu geçişi çizim bütçesini zorlamaz.
const STEP: Duration = Duration::from_millis(33);

fn rgb((r, g, b): Rgb) -> slint::Color {
    slint::Color::from_rgb_u8(r, g, b)
}

/// Yumuşak geçiş eğrisi (ease-in-out, kübik); `t` 0..1.
pub fn ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
    }
}

/// İki rengin kanal kanal karışımı.
pub fn mix(from: Rgb, to: Rgb, t: f32) -> Rgb {
    let t = t.clamp(0.0, 1.0);
    let ch = |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * t).round() as u8;
    (ch(from.0, to.0), ch(from.1, to.1), ch(from.2, to.2))
}

struct Run {
    from: Rgb,
    to: Rgb,
    shown: Rgb,
    started: Instant,
    span: Duration,
}

pub struct AccentTween {
    timer: slint::Timer,
    run: Rc<RefCell<Option<Run>>>,
    /// Ekranda görünen son renk (yeni geçiş buradan başlar).
    shown: Rc<RefCell<Rgb>>,
}

impl AccentTween {
    pub fn new(initial: Rgb) -> Self {
        AccentTween {
            timer: slint::Timer::default(),
            run: Rc::new(RefCell::new(None)),
            shown: Rc::new(RefCell::new(initial)),
        }
    }

    /// Rengi `to` değerine akıtır. `span` sıfırsa ya da `instant` ise anında.
    pub fn go(&self, ui: &crate::AppWindow, to: Rgb, span: Duration, instant: bool) {
        let from = *self.shown.borrow();
        if from == to && self.run.borrow().is_none() {
            return;
        }
        if instant || span.is_zero() {
            self.timer.stop();
            *self.run.borrow_mut() = None;
            *self.shown.borrow_mut() = to;
            ui.global::<crate::Theme>().set_source_accent(rgb(to));
            return;
        }
        *self.run.borrow_mut() = Some(Run {
            from,
            to,
            shown: from,
            started: Instant::now(),
            span,
        });
        let weak = ui.as_weak();
        let run = self.run.clone();
        let shown = self.shown.clone();
        self.timer.start(slint::TimerMode::Repeated, STEP, move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut guard = run.borrow_mut();
            let Some(r) = guard.as_mut() else { return };
            let t = r.started.elapsed().as_secs_f32() / r.span.as_secs_f32().max(0.001);
            let next = mix(r.from, r.to, ease(t));
            if next != r.shown {
                r.shown = next;
                *shown.borrow_mut() = next;
                ui.global::<crate::Theme>().set_source_accent(rgb(next));
            }
            if t >= 1.0 {
                *shown.borrow_mut() = r.to;
                ui.global::<crate::Theme>().set_source_accent(rgb(r.to));
                *guard = None;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ease_is_monotonic_with_fixed_ends() {
        assert_eq!(ease(0.0), 0.0);
        assert_eq!(ease(1.0), 1.0);
        assert_eq!(ease(-3.0), 0.0);
        assert_eq!(ease(7.0), 1.0);
        let mut last = 0.0;
        for i in 0..=100 {
            let v = ease(i as f32 / 100.0);
            assert!(v >= last, "{i}");
            last = v;
        }
    }

    #[test]
    fn mix_hits_both_ends_and_the_middle() {
        let a = (0, 100, 255);
        let b = (200, 100, 0);
        assert_eq!(mix(a, b, 0.0), a);
        assert_eq!(mix(a, b, 1.0), b);
        assert_eq!(mix(a, b, 0.5), (100, 100, 128));
        assert_eq!(mix(a, b, 9.0), b);
    }
}
