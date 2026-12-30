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

fn luminance((r, g, b): Rgb) -> f32 {
    let linear = |v: u8| {
        let v = f32::from(v) / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
}

/// Rengin tonunu koruyarak yeterli karşıtlık sağlayan en küçük değişimi bul.
fn limit(c: Rgb, light: bool, bound: f32) -> Rgb {
    let fits = |color| {
        if light {
            luminance(color) <= bound
        } else {
            luminance(color) >= bound
        }
    };
    if fits(c) {
        return c;
    }
    let end = if light { (0, 0, 0) } else { (255, 255, 255) };
    let (mut lo, mut hi) = (0.0, 1.0);
    for _ in 0..10 {
        let mid = (lo + hi) / 2.0;
        if fits(mix(c, end, mid)) {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    mix(c, end, hi)
}

fn classic_accent(c: Rgb, light: bool) -> Rgb {
    if light && c == (255, 138, 114) {
        return (154, 52, 32);
    }
    // Çerçeve + seçili satır dolgusu. Kanal yuvarlaması için bir basamak pay bırak.
    let y = luminance(if light { (214, 215, 213) } else { (54, 46, 58) });
    let bound = if light {
        (y + 0.05) / 4.5 - 0.05
    } else {
        4.5 * (y + 0.05) - 0.05
    };
    limit(c, light, bound)
}

pub(crate) fn set_board(ui: &crate::AppWindow, c: Rgb) {
    let theme = ui.global::<crate::Theme>();
    let (dark, light) = if c == crate::images::DEFAULT_ACCENT {
        ((23, 17, 26), (248, 248, 246))
    } else {
        (limit(c, true, 0.06), limit(c, false, 0.68))
    };
    theme.set_classic_dark_board(rgb(dark));
    theme.set_classic_light_board(rgb(light));
}

pub(crate) fn set_accent(ui: &crate::AppWindow, c: Rgb) {
    let theme = ui.global::<crate::Theme>();
    theme.set_source_accent(rgb(c));
    theme.set_classic_dark_accent(rgb(classic_accent(c, false)));
    theme.set_classic_light_accent(rgb(classic_accent(c, true)));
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
            set_accent(ui, to);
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
                set_accent(&ui, next);
            }
            if t >= 1.0 {
                *shown.borrow_mut() = r.to;
                set_accent(&ui, r.to);
                *guard = None;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classic_colors_meet_contrast_limits() {
        for r in (0..=255).step_by(17) {
            for g in (0..=255).step_by(17) {
                for b in (0..=255).step_by(17) {
                    let c = (r, g, b);
                    let dark = luminance(classic_accent(c, false));
                    let light = luminance(classic_accent(c, true));
                    assert!((dark + 0.05) / (luminance((53, 45, 58)) + 0.05) >= 4.5);
                    assert!((luminance((214, 215, 213)) + 0.05) / (light + 0.05) >= 4.5);
                    assert!(luminance(limit(c, true, 0.06)) <= 0.06);
                    assert!(luminance(limit(c, false, 0.68)) >= 0.68);
                }
            }
        }
    }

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
