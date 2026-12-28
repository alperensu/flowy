//! Yılın izi: Flowy işaretinin (Kayan Plak) çizgisi üstünde günler. Ocak üst yarının sol ucunda
//! başlar, üst yayı saat yönünde dolaşır, ortadaki dalgadan geri döner, alt yayı dolaşır ve
//! aralıkta sağ uçta biter. Ay kartı aynı yolu 28–31 kalın çizgiyle kullanır.

use std::f32::consts::TAU;
use std::fmt::Write as _;

/// İşaretin 512'lik ızgarası (`assets/brand/source/mark.py`): plağın yarıçapı, yarıların yana
/// kayması ve ortadaki dalganın yüksekliği. Yol, ızgaranın ortasına göre noktasal simetriktir.
const GRID: f32 = 512.0;
const MIDDLE: f32 = GRID / 2.0;
const DISC: f32 = 176.0;
const SHIFT: f32 = 48.0;
const WAVE: f32 = 46.0;
/// Yaydan dalgaya dönüşün yarıçapı.
const TURN: f32 = 52.0;
/// Yolun hesaplandığı noktaların arası.
const GRAIN: f32 = 0.5;
/// En uzun günün yarı boyu ve dinlenen en kısa günün yarı boyu.
const TALLEST: f32 = 32.0;
const SHORTEST: f32 = 2.6;
/// Yolun iki ucundaki pay ve aylar arasındaki ek boşluk.
const END: f32 = 4.0;
const MONTH_GAP: f32 = 4.8;
/// Çizginin iki gün arasına oranla en kalın hâli: dönüşün içinde komşu çizgiler bu kalınlıkta da
/// ayrı kalır. Kısaltma dönüşten uzaklaştıkça bu eğimle kalkar.
pub const THICKEST: f32 = 0.66;
const EASE: f32 = 0.25;

/// Yol üstünde bir nokta ve kıvrımın dışına bakan normali.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spot {
    pub x: f32,
    pub y: f32,
    pub nx: f32,
    pub ny: f32,
}

impl Spot {
    /// Çizginin dış ve iç ucu; iki yarı boy ayrı verilir.
    fn ends(&self, outer: f32, inner: f32) -> ((f32, f32), (f32, f32)) {
        (
            (self.x + self.nx * outer, self.y + self.ny * outer),
            (self.x - self.nx * inner, self.y - self.ny * inner),
        )
    }
}

/// Dalganın `x`'teki noktası; normali yukarı bakar.
fn wave(x: f32) -> Spot {
    let (sin, cos) = (TAU * x / GRID).sin_cos();
    let slope = -WAVE * TAU / GRID * cos;
    let n = slope.hypot(1.0);
    Spot {
        x,
        y: MIDDLE - WAVE * sin,
        nx: slope / n,
        ny: -1.0 / n,
    }
}

/// İzin yolu.
#[derive(Debug, Clone)]
pub struct Trace {
    /// Eşit aralıklı noktalar.
    spots: Vec<Spot>,
    length: f32,
    /// İlk dönüşün başı ve sonu; ikincisi sondan aynı uzaklıktadır.
    turn: (f32, f32),
}

impl Default for Trace {
    fn default() -> Trace {
        Trace::new()
    }
}

impl Trace {
    pub fn new() -> Trace {
        // Üst plağın merkezi. Dönüşün çemberi plağa içten, dalgaya üstten değer.
        let (cx, cy) = (MIDDLE - SHIFT, MIDDLE);
        let center = |x: f32| {
            let w = wave(x);
            (w.x + w.nx * TURN, w.y + w.ny * TURN)
        };
        let over = |(x, y): (f32, f32)| (x - cx).hypot(y - cy) - (DISC - TURN);
        let (mut low, mut high) = (MIDDLE, GRID - SHIFT);
        for _ in 0..40 {
            let mid = (low + high) / 2.0;
            if over(center(mid)) < 0.0 {
                low = mid;
            } else {
                high = mid;
            }
        }
        let foot = low;
        let (tx, ty) = center(foot);
        // Sol uç: üst plağın dalgayı kestiği yer (yarım turun biraz altı).
        let on_disc = |a: f32| (cx + DISC * a.cos(), cy + DISC * a.sin());
        let (mut low, mut high) = (TAU / 2.0, TAU * 0.6);
        for _ in 0..40 {
            let mid = (low + high) / 2.0;
            let (x, y) = on_disc(mid);
            if y > wave(x).y {
                low = mid;
            } else {
                high = mid;
            }
        }
        let start = low;
        let touch = TAU + (ty - cy).atan2(tx - cx);
        let w = wave(foot);
        let leave = TAU + (w.y - ty).atan2(w.x - tx);

        // Yolun ilk yarısı ince noktalarla; dalga eşit adımlı olmadığı için boy ayrıca toplanır.
        let mut half: Vec<Spot> = Vec::new();
        let mut arc = |(x, y): (f32, f32), r: f32, from: f32, to: f32| {
            let n = ((to - from) * r / 0.25).ceil();
            half.extend((0..n as usize).map(|i| {
                let (ny, nx) = (from + (to - from) * i as f32 / n).sin_cos();
                Spot {
                    x: x + r * nx,
                    y: y + r * ny,
                    nx,
                    ny,
                }
            }));
        };
        arc((cx, cy), DISC, start, touch);
        arc((tx, ty), TURN, touch, leave);
        let n = ((foot - MIDDLE) / 0.25).ceil();
        half.extend((0..=n as usize).map(|i| {
            let w = wave(foot + (MIDDLE - foot) * i as f32 / n);
            Spot {
                nx: -w.nx,
                ny: -w.ny,
                ..w
            }
        }));
        let mut spots = Vec::with_capacity(3000);
        let (mut s, mut last) = (0.0, half[0]);
        for p in half {
            let step = (p.x - last.x).hypot(p.y - last.y);
            while spots.len() as f32 * GRAIN <= s + step {
                let t = ((spots.len() as f32 * GRAIN - s) / step.max(1e-6)).clamp(0.0, 1.0);
                spots.push(blend(&last, &p, t));
            }
            s += step;
            last = p;
        }
        let first = (touch - start) * DISC;
        Trace {
            spots,
            length: 2.0 * s,
            turn: (first, first + (leave - touch) * TURN),
        }
    }

    pub fn length(&self) -> f32 {
        self.length
    }

    /// Baştan `s` birim uzaktaki nokta. İkinci yarı birincinin tersten okunan simetriğidir.
    pub fn at(&self, s: f32) -> Spot {
        let s = s.clamp(0.0, self.length);
        if s > self.length / 2.0 {
            let p = self.at(self.length - s);
            return Spot {
                x: GRID - p.x,
                y: GRID - p.y,
                nx: -p.nx,
                ny: -p.ny,
            };
        }
        let i = ((s / GRAIN) as usize).min(self.spots.len() - 2);
        blend(&self.spots[i], &self.spots[i + 1], s / GRAIN - i as f32)
    }

    /// `s`'deki çizginin kıvrımın içine uzanabileceği yarı boy: dönüşte komşu çizgiler
    /// (`step` aralıklı, en çok `THICKEST` kalınlığında) birbirine değmez.
    fn depth(&self, s: f32, step: f32) -> f32 {
        let s = s.min(self.length - s);
        let away = (self.turn.0 - s).max(s - self.turn.1).max(0.0);
        let half_turn = (step / 2.0 / TURN).min(1.4);
        let tight = TURN - THICKEST * step / 2.0 / half_turn.tan() - 1.0;
        (tight + away * EASE).min(TALLEST)
    }

    /// Tam boylu hayali çizgilerin kutusu (x, y, en, boy): biçim herkeste aynı yerde durur.
    fn bounds(&self) -> (f32, f32, f32, f32) {
        let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for i in 0..=400 {
            let (a, b) = self
                .at(self.length * i as f32 / 400.0)
                .ends(TALLEST, TALLEST);
            for (x, y) in [a, b] {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x);
                y1 = y1.max(y);
            }
        }
        (x0, y0, x1 - x0, y1 - y0)
    }

    /// Günleri yola dizer ve `area`'nın (x, y, en, boy) ortasına oranı koruyarak sığdırır.
    /// `months` her günün ay sırasıdır; `reference` tam boylu çizginin dakikasıdır.
    pub fn lay(
        &self,
        minutes: &[u32],
        months: &[usize],
        reference: f32,
        area: (f32, f32, f32, f32),
    ) -> Laid {
        let (bx, by, bw, bh) = self.bounds();
        let k = (area.2 / bw).min(area.3 / bh).max(0.0);
        let (width, height) = (bw * k, bh * k);
        let x = area.0 + (area.2 - width) / 2.0;
        let y = area.1 + (area.3 - height) / 2.0;
        let (dx, dy) = (x - bx * k, y - by * k);
        let put = |(x, y): (f32, f32)| (dx + x * k, dy + y * k);
        let gaps = months.last().map_or(0.0, |m| *m as f32) * MONTH_GAP;
        let step = (self.length - 2.0 * END - gaps) / minutes.len().saturating_sub(1).max(1) as f32;
        let days = minutes
            .iter()
            .enumerate()
            .map(|(i, m)| {
                let month = months.get(i).copied().unwrap_or(0);
                let s = END + i as f32 * step + MONTH_GAP * month as f32;
                let spot = self.at(s);
                let h = half(*m, reference);
                let (outer, inner) = spot.ends(h, h.min(self.depth(s, step)));
                Day {
                    month,
                    s,
                    listened: *m > 0,
                    at: put((spot.x, spot.y)),
                    normal: (spot.nx, spot.ny),
                    outer: put(outer),
                    inner: put(inner),
                }
            })
            .collect();
        Laid {
            trace: self.clone(),
            k,
            dx,
            dy,
            x,
            y,
            width,
            height,
            step: step * k,
            days,
        }
    }
}

/// İki komşu nokta arasında `t` oranındaki nokta.
fn blend(a: &Spot, b: &Spot, t: f32) -> Spot {
    let mix = |a: f32, b: f32| a + (b - a) * t;
    let (nx, ny) = (mix(a.nx, b.nx), mix(a.ny, b.ny));
    let n = nx.hypot(ny).max(1e-6);
    Spot {
        x: mix(a.x, b.x),
        y: mix(a.y, b.y),
        nx: nx / n,
        ny: ny / n,
    }
}

/// Dinlenen `minutes` dakikanın yarı boyu; dinlenmeyen günde çizgi yoktur.
fn half(minutes: u32, reference: f32) -> f32 {
    if minutes == 0 {
        return 0.0;
    }
    let part = (minutes as f32 / reference.max(1.0)).powf(0.72).min(1.0);
    SHORTEST + (TALLEST - SHORTEST) * part
}

/// Tam boylu çizginin dakikası: dinlenen günlerin %95'lik değeri, 60 ile 240 arasında. Alt sınır
/// az dinleyenin izini ince, üst sınır çok dinleyeninkini dolgun bırakır.
pub fn reference(minutes: &[u32]) -> f32 {
    let mut v: Vec<u32> = minutes.iter().copied().filter(|m| *m > 0).collect();
    v.sort_unstable();
    let p95 = v
        .get((v.len() * 95 / 100).min(v.len().saturating_sub(1)))
        .copied()
        .unwrap_or(60);
    (p95 as f32).clamp(60.0, 240.0)
}

/// Karta yerleşmiş bir gün.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Day {
    pub month: usize,
    s: f32,
    pub listened: bool,
    /// Omurgadaki yeri ve dışa bakan yönü.
    pub at: (f32, f32),
    pub normal: (f32, f32),
    pub outer: (f32, f32),
    pub inner: (f32, f32),
}

/// Karta yerleşmiş iz.
#[derive(Debug, Clone)]
pub struct Laid {
    trace: Trace,
    /// Izgara biriminden kart birimine ölçek.
    pub k: f32,
    dx: f32,
    dy: f32,
    /// Tam boylu izin kutusu.
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    /// İki gün arası (kart birimi).
    pub step: f32,
    pub days: Vec<Day>,
}

impl Laid {
    /// Izgaradaki bir noktanın karttaki yeri.
    fn grid(&self, x: f32, y: f32) -> (f32, f32) {
        (self.dx + x * self.k, self.dy + y * self.k)
    }

    /// Günün, izin yakındaki ucundan dışarı bakan yönü; gün uçta değilse yok.
    pub fn tip(&self, day: usize) -> Option<(f32, f32)> {
        const NEAR: f32 = 30.0;
        let d = self.days.get(day)?;
        // Normal iki yarıda ters yana baktığı için çeyrek dönmüşü iki uçta da yoldan dışarıdır.
        let end = d.s < NEAR || d.s > self.trace.length - NEAR;
        end.then_some((d.normal.1, -d.normal.0))
    }

    /// `(x, y, en, boy)` kutusunun `pad` yakınında omurga ya da gün çizgisi yok mu.
    pub fn clear(&self, (x, y, w, h): (f32, f32, f32, f32), pad: f32) -> bool {
        let hit = |p: (f32, f32)| {
            p.0 > x - pad && p.0 < x + w + pad && p.1 > y - pad && p.1 < y + h + pad
        };
        let spine = (self.trace.length / 2.0) as usize;
        !(0..=spine).any(|i| {
            let p = self.trace.at(i as f32 * 2.0);
            hit(self.grid(p.x, p.y))
        }) && !self.days.iter().filter(|d| d.listened).any(|d| {
            let (a, b) = (d.outer, d.inner);
            let n = ((a.0 - b.0).hypot(a.1 - b.1) / 2.0).ceil().max(1.0);
            (0..=n as usize).any(|i| {
                let t = i as f32 / n;
                hit((a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t))
            })
        })
    }

    /// Dinlenen günün en uzun yarı boyu (kart birimi).
    pub fn reach(&self) -> f32 {
        TALLEST * self.k
    }

    /// Omurga: yolun başından `day` gününe (yoksa sonuna) kadar.
    pub fn spine(&self, day: Option<usize>) -> String {
        let end = day
            .and_then(|d| self.days.get(d))
            .map_or(self.trace.length, |d| d.s.min(self.trace.length));
        self.path(0.0, end)
    }

    /// Yolun `day` gününden sonrası (henüz yaşanmamış günler).
    pub fn ahead(&self, day: usize) -> String {
        let from = self.days.get(day).map_or(0.0, |d| d.s);
        self.path(from, self.trace.length)
    }

    fn path(&self, from: f32, to: f32) -> String {
        let mut d = String::new();
        let mut s = from;
        loop {
            let p = self.trace.at(s.min(to));
            let (x, y) = self.grid(p.x, p.y);
            let _ = write!(d, "{}{x:.2} {y:.2}", if d.is_empty() { 'M' } else { 'L' });
            if s >= to {
                return d;
            }
            s += 2.0;
        }
    }

    /// `month` ayının günleri tek yolda; dinlenmeyen günde çizgi yoktur.
    pub fn month(&self, month: usize) -> String {
        let mut d = String::new();
        for day in self.days.iter().filter(|d| d.month == month && d.listened) {
            line(&mut d, day.outer, day.inner);
        }
        d
    }

    /// Ay kartı: günler, zemin renginde bir levhada dörtgen deliklerdir (çift-tek kuralı).
    pub fn holes(&self, thickness: f32) -> String {
        let (x, y, w, h) = (self.x, self.y, self.width, self.height);
        let mut d = format!(
            "M{:.2} {:.2}H{:.2}V{:.2}H{:.2}Z",
            x - 2.0,
            y - 2.0,
            x + w + 2.0,
            y + h + 2.0,
            x - 2.0
        );
        let half = thickness / 2.0;
        for day in self.days.iter().filter(|d| d.listened) {
            let (tx, ty) = (-day.normal.1 * half, day.normal.0 * half);
            let (a, b) = (day.outer, day.inner);
            let _ = write!(
                d,
                "M{:.2} {:.2}L{:.2} {:.2}L{:.2} {:.2}L{:.2} {:.2}Z",
                a.0 + tx,
                a.1 + ty,
                a.0 - tx,
                a.1 - ty,
                b.0 - tx,
                b.1 - ty,
                b.0 + tx,
                b.1 + ty
            );
        }
        d
    }
}

/// Yola tek çizgi ekler.
pub fn line(d: &mut String, a: (f32, f32), b: (f32, f32)) {
    let _ = write!(d, "M{:.2} {:.2}L{:.2} {:.2}", a.0, a.1, b.0, b.1);
}

/// İzin (kartın çizgi yollarının) üstüne binen ilk metin. Kart ve slayt testleri kullanır.
#[cfg(test)]
pub(super) fn struck_text(
    card: &super::draw::Card,
    measure: &dyn super::fit::Measure,
) -> Option<String> {
    use super::draw::{Align, Item};
    let mut ink: Vec<(f32, f32)> = Vec::new();
    for item in &card.items {
        let Item::Stroke { path, .. } = item else {
            continue;
        };
        for part in path.split('M').filter(|p| !p.is_empty()) {
            let points: Vec<(f32, f32)> = part
                .split('L')
                .filter_map(|p| {
                    let (x, y) = p.split_once(' ')?;
                    Some((x.parse().ok()?, y.parse().ok()?))
                })
                .collect();
            ink.extend(&points);
            for w in points.windows(2) {
                let (a, b) = (w[0], w[1]);
                let n = (a.0 - b.0).hypot(a.1 - b.1).ceil().max(1.0);
                ink.extend((0..n as usize).map(|i| {
                    let t = i as f32 / n;
                    (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t)
                }));
            }
        }
    }
    assert!(!ink.is_empty(), "kartta çizgi yok");
    card.items.iter().find_map(|item| {
        let Item::Text {
            x,
            y,
            w,
            h,
            text,
            px,
            weight,
            align,
            ..
        } = item
        else {
            return None;
        };
        let wide = measure.width(text, *px, *weight).min(*w);
        let left = match align {
            Align::Left => *x,
            Align::Right => x + w - wide,
            Align::Center => x + (w - wide) / 2.0,
        };
        let on = |p: &(f32, f32)| {
            p.0 > left - 2.0 && p.0 < left + wide + 2.0 && p.1 > y - 1.0 && p.1 < y + h + 1.0
        };
        ink.iter().any(on).then(|| text.clone())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAYS: [usize; 12] = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];

    fn months() -> Vec<usize> {
        (0..12)
            .flat_map(|m| std::iter::repeat_n(m, DAYS[m]))
            .collect()
    }

    fn near(a: f32, b: f32) -> bool {
        (a - b).abs() < 0.06
    }

    const CARD: (f32, f32, f32, f32) = (24.0, 22.0, 312.0, 324.0);

    fn full(n: usize) -> Laid {
        let mut m = if n > 31 { months() } else { vec![0; n] };
        m.resize(n, 11);
        Trace::new().lay(&vec![999; n], &m, 60.0, CARD)
    }

    /// Yolun köşe noktaları işaretin kendi geometrisinden: plakların tepesi ve dibi, dalganın
    /// ortası, iki uç. Yarılar yana kayık durur.
    #[test]
    fn the_path_follows_the_mark() {
        let t = Trace::new();
        assert!((t.length() - 1362.0).abs() < 6.0, "{}", t.length());
        let (first, last) = (t.at(0.0), t.at(t.length()));
        assert!(near(first.x, 32.93) && near(first.y, 237.9), "{first:?}");
        assert!(near(first.x + last.x, GRID) && near(first.y + last.y, GRID));
        let middle = t.at(t.length() / 2.0);
        assert!((middle.x - MIDDLE).abs() < 0.3 && (middle.y - MIDDLE).abs() < 0.3);
        let all: Vec<Spot> = (0..=2800)
            .map(|i| t.at(t.length() * i as f32 / 2800.0))
            .collect();
        let top = all.iter().min_by(|a, b| a.y.total_cmp(&b.y)).unwrap();
        let low = all.iter().max_by(|a, b| a.y.total_cmp(&b.y)).unwrap();
        assert!(near(top.y, 80.0) && (top.x - 208.0).abs() < 1.0, "{top:?}");
        assert!(near(low.y, 432.0) && (low.x - 304.0).abs() < 1.0, "{low:?}");
        // Kesintisiz ve yumuşak: ne yer ne yön sıçrar (yalnız dalganın ortasında dış yan değişir).
        let mut flips = 0;
        for w in all.windows(2) {
            assert!((w[0].x - w[1].x).hypot(w[0].y - w[1].y) < 0.6);
            let dot = w[0].nx * w[1].nx + w[0].ny * w[1].ny;
            assert!(dot.abs() > 0.9995, "{:?} {:?}", w[0], w[1]);
            flips += usize::from(dot < 0.0);
        }
        assert_eq!(flips, 1);
        // Yaylar plağın üstünde, orta bölüm dalganın üstünde.
        for p in &all {
            let up = (p.x - 208.0).hypot(p.y - 256.0);
            let down = (p.x - 304.0).hypot(p.y - 256.0);
            let on_mark = (up - DISC).abs() < 0.1
                || (down - DISC).abs() < 0.1
                || (wave(p.x).y - p.y).abs() < 0.1;
            let turn = |x: f32, y: f32| (x - 339.0).hypot(y - 236.0) < 60.0;
            assert!(
                on_mark || turn(p.x, p.y) || turn(GRID - p.x, GRID - p.y),
                "{p:?}"
            );
        }
    }

    #[test]
    fn days_run_from_the_left_tip_to_the_right_tip() {
        let l = full(365);
        let (jan, dec) = (l.days[0].at, l.days[364].at);
        assert!(jan.0 < l.x + l.width * 0.1 && dec.0 > l.x + l.width * 0.9);
        // Nisan sağ üstte, temmuz başı ortada, ekim altta.
        assert!(l.days[60].at.1 < l.y + l.height * 0.2);
        let middle = l.days[182].at;
        assert!((middle.0 - l.x - l.width / 2.0).abs() < 3.0);
        assert!((middle.1 - l.y - l.height / 2.0).abs() < 3.0);
        assert!(l.days[300].at.1 > l.y + l.height * 0.8);
        // Dinlenmeyen günde çizgi yok.
        let mut minutes = vec![0; 365];
        minutes[3] = 40;
        let l = Trace::new().lay(&minutes, &months(), 60.0, CARD);
        assert!(!l.days[200].listened && l.days[200].outer == l.days[200].inner);
        assert_eq!(l.month(6), "");
        assert_eq!(l.month(0).matches('M').count(), 1);
    }

    type Point = (f32, f32);

    /// İki doğru parçası kesişiyor mu.
    fn cross(a: (Point, Point), b: (Point, Point)) -> bool {
        let side =
            |p: Point, q: Point, r: Point| (q.0 - p.0) * (r.1 - p.1) - (q.1 - p.1) * (r.0 - p.0);
        side(a.0, a.1, b.0) * side(a.0, a.1, b.1) < 0.0
            && side(b.0, b.1, a.0) * side(b.0, b.1, a.1) < 0.0
    }

    /// Çizginin `width` kalınlığındaki dört kenarı.
    fn sides(d: &Day, width: f32) -> [(Point, Point); 4] {
        let (tx, ty) = (-d.normal.1 * width / 2.0, d.normal.0 * width / 2.0);
        let (a, b) = (d.outer, d.inner);
        let c = [
            (a.0 + tx, a.1 + ty),
            (a.0 - tx, a.1 - ty),
            (b.0 - tx, b.1 - ty),
            (b.0 + tx, b.1 + ty),
        ];
        [(c[0], c[1]), (c[1], c[2]), (c[2], c[3]), (c[3], c[0])]
    }

    /// Her gün tam boyda dinlenmişken bile çizgiler, kendi kalınlıklarıyla, birbirine değmez.
    #[test]
    fn no_two_days_cross() {
        for n in [28, 29, 30, 31, 365, 366] {
            let l = full(n);
            let boxes: Vec<_> = l.days.iter().map(|d| sides(d, THICKEST * l.step)).collect();
            for (i, a) in boxes.iter().enumerate() {
                for (j, b) in boxes.iter().enumerate().skip(i + 1) {
                    let hit = a.iter().any(|x| b.iter().any(|y| cross(*x, *y)));
                    assert!(!hit, "{n} günde {i} ile {j}");
                }
            }
        }
    }

    /// Bütün yıllar ve aylar yolu doldurur, kutunun dışına çıkmaz; kutu verilen alanın ortasında.
    #[test]
    fn every_length_fills_the_path_without_leaving_the_box() {
        for n in [28, 29, 30, 31, 365, 366] {
            for area in [
                CARD,
                (28.0, 140.0, 334.0, 180.0),
                (454.0, 90.0, 464.0, 540.0),
            ] {
                let mut m = if n > 31 { months() } else { Vec::new() };
                m.resize(if n > 31 { n } else { 0 }, 11);
                let l = Trace::new().lay(&vec![999; n], &m, 60.0, area);
                assert!(l.x >= area.0 - 0.01 && l.x + l.width <= area.0 + area.2 + 0.01);
                assert!(l.y >= area.1 - 0.01 && l.y + l.height <= area.1 + area.3 + 0.01);
                let (left, right) = (l.x - area.0, area.0 + area.2 - l.x - l.width);
                assert!((left - right).abs() < 0.01);
                let last = l.days.last().unwrap().s;
                assert!(near(last, l.trace.length() - END), "{n}: {last}");
                for p in l.days.iter().flat_map(|d| [d.outer, d.inner]) {
                    assert!(p.0 >= l.x - 0.5 && p.0 <= l.x + l.width + 0.5, "{n}: {p:?}");
                    assert!(
                        p.1 >= l.y - 0.5 && p.1 <= l.y + l.height + 0.5,
                        "{n}: {p:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_box_on_the_path_is_not_clear() {
        let l = full(365);
        let d = l.days[60];
        assert!(!l.clear((d.at.0 - 2.0, d.at.1 - 2.0, 4.0, 4.0), 0.0));
        assert!(!l.clear((d.outer.0 - 2.0, d.outer.1 - 8.0, 4.0, 4.0), 6.0));
        assert!(l.clear((l.x, l.y - 30.0, l.width, 20.0), 4.0));
        // Üst plağın içi boştur.
        let (x, y) = l.grid(208.0, 150.0);
        assert!(l.clear((x - 15.0, y - 8.0, 30.0, 16.0), 2.0));
        // Uçta yön yolun dışına bakar: ocakta aşağı, aralıkta yukarı.
        assert!(l.tip(0).unwrap().1 > 0.9 && l.tip(364).unwrap().1 < -0.9);
        assert!(l.tip(60).is_none());
    }

    #[test]
    fn the_scale_is_bounded_for_light_and_heavy_listeners() {
        assert_eq!(reference(&[]), 60.0);
        assert_eq!(reference(&[0, 0, 12, 20]), 60.0);
        assert_eq!(reference(&[700; 300]), 240.0);
        assert_eq!(reference(&[0, 100, 100, 100]), 100.0);
        assert_eq!(half(0, 60.0), 0.0);
        assert!((half(1, 240.0) - SHORTEST) < 1.0);
        assert_eq!(half(9000, 240.0), TALLEST);
    }

    /// Yaşanmamış günler ayrı yoldadır; omurga bugünde biter.
    #[test]
    fn the_future_is_not_part_of_the_spine() {
        let t = Trace::new();
        let l = t.lay(&[30; 365], &months(), 60.0, (24.0, 22.0, 312.0, 324.0));
        let count = |s: &str| s.matches(['M', 'L']).count();
        let (whole, half, rest) = (l.spine(None), l.spine(Some(180)), l.ahead(180));
        assert!(count(&half) < count(&whole) && count(&rest) < count(&whole));
        assert!((count(&half) + count(&rest)).abs_diff(count(&whole)) <= 3);
        let month = t.lay(&[30; 28], &[], 60.0, (24.0, 22.0, 312.0, 324.0));
        assert_eq!(month.holes(5.0).matches('Z').count(), 29);
    }
}
