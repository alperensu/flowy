//! Yılın izi: Flowy işaretinin yolu üstünde günler. Ocak soldaki kuyruktan girer, gövdeden
//! yukarı çıkar, kıvrılır ve aralıkta merkezde biter (`DESIGN.md` bölüm 5). Ay kartı aynı yolu
//! 28–31 kalın çizgiyle kullanır.

use std::fmt::Write as _;

/// Gövdenin yatay yeri ve kıvrımın başladığı yükseklik (işaretin 512'lik ızgarası).
const STEM_X: f32 = 209.5;
const TURN_Y: f32 = 185.2;
const TAIL: f32 = 44.0;
/// En uzun günün yarı boyu ve dinlenen en kısa günün yarı boyu.
const TALLEST: f32 = 27.0;
const SHORTEST: f32 = 2.2;
/// Yolun iki ucundaki pay ve aylar arasındaki ek boşluk.
const END: f32 = 4.0;
const MONTH_GAP: f32 = 3.2;

#[derive(Debug, Clone, Copy)]
enum Piece {
    Line {
        from: (f32, f32),
        to: (f32, f32),
    },
    /// Merkez, yarıçap, başlangıç ve bitiş açısı (derece, ekran yönünde).
    Arc {
        center: (f32, f32),
        r: f32,
        from: f32,
        to: f32,
    },
}

impl Piece {
    fn length(self) -> f32 {
        match self {
            Piece::Line { from, to } => (to.0 - from.0).hypot(to.1 - from.1),
            Piece::Arc { r, from, to, .. } => (to - from).abs().to_radians() * r,
        }
    }
}

/// Yol üstünde bir nokta, dışa bakan normali ve eğrilik yarıçapı.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spot {
    pub x: f32,
    pub y: f32,
    pub nx: f32,
    pub ny: f32,
    r: f32,
}

impl Spot {
    /// `h` yarı boylu çizginin dış ve iç ucu. İç uç kıvrımın merkezini geçmez.
    fn ends(&self, h: f32) -> ((f32, f32), (f32, f32)) {
        let inner = h.min(self.r * 0.72);
        (
            (self.x + self.nx * h, self.y + self.ny * h),
            (self.x - self.nx * inner, self.y - self.ny * inner),
        )
    }
}

/// Bir kartta kullanılan yol; yalnız gövde boyu değişir.
#[derive(Debug, Clone)]
pub struct Trace {
    pieces: [Piece; 6],
    length: f32,
}

impl Trace {
    pub fn new(body: f32) -> Trace {
        let (x, top, bottom) = (STEM_X, TURN_Y, TURN_Y + body);
        let arc = |cx: f32, cy: f32, r: f32, from: f32, to: f32| Piece::Arc {
            center: (cx, cy),
            r,
            from,
            to,
        };
        let pieces = [
            Piece::Line {
                from: (x - 59.6 - TAIL, bottom + 59.6),
                to: (x - 59.6, bottom + 59.6),
            },
            arc(x - 59.6, bottom, 59.6, 90.0, 0.0),
            Piece::Line {
                from: (x, bottom),
                to: (x, top),
            },
            arc(x + 109.8, top, 109.8, 180.0, 360.0),
            arc(x + 157.6, top, 62.0, 0.0, 180.0),
            arc(x + 131.6, top, 36.0, 180.0, 330.0),
        ];
        Trace {
            length: pieces.iter().map(|p| p.length()).sum(),
            pieces,
        }
    }

    pub fn length(&self) -> f32 {
        self.length
    }

    /// Baştan `s` birim uzaktaki nokta.
    pub fn at(&self, s: f32) -> Spot {
        let mut start = 0.0;
        let mut found = (self.pieces[5], self.pieces[5].length(), 0.0);
        for piece in self.pieces {
            let len = piece.length();
            found = (piece, len, start);
            if s <= start + len + 1e-3 {
                break;
            }
            start += len;
        }
        let (piece, len, start) = found;
        let t = ((s - start) / len).clamp(0.0, 1.0);
        match piece {
            Piece::Line { from, to } => {
                let (dx, dy) = ((to.0 - from.0) / len, (to.1 - from.1) / len);
                Spot {
                    x: from.0 + (to.0 - from.0) * t,
                    y: from.1 + (to.1 - from.1) * t,
                    nx: dy,
                    ny: -dx,
                    r: f32::MAX,
                }
            }
            Piece::Arc {
                center,
                r,
                from,
                to,
            } => {
                let (sin, cos) = (from + (to - from) * t).to_radians().sin_cos();
                let side = if to > from { 1.0 } else { -1.0 };
                Spot {
                    x: center.0 + r * cos,
                    y: center.1 + r * sin,
                    nx: cos * side,
                    ny: sin * side,
                    r,
                }
            }
        }
    }

    /// Tam boylu hayali çizgilerin kutusu (x, y, en, boy): biçim herkeste aynı yerde durur.
    fn bounds(&self) -> (f32, f32, f32, f32) {
        let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for i in 0..=200 {
            let (a, b) = self.at(self.length * i as f32 / 200.0).ends(TALLEST);
            for (x, y) in [a, b] {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x);
                y1 = y1.max(y);
            }
        }
        (x0, y0, x1 - x0, y1 - y0)
    }

    /// Günleri yola dizer ve `area`'ya (x, y, en, boy) oranı koruyarak sığdırır. `months` her
    /// günün ay sırasıdır; `reference` tam boylu çizginin dakikasıdır.
    pub fn lay(
        &self,
        minutes: &[u32],
        months: &[usize],
        reference: f32,
        area: (f32, f32, f32, f32),
    ) -> Laid {
        let (bx, by, bw, bh) = self.bounds();
        let k = (area.2 / bw).min(area.3 / bh);
        let (dx, dy) = (area.0 - bx * k, area.1 - by * k);
        let put = |(x, y): (f32, f32)| (dx + x * k, dy + y * k);
        let step = (self.length - 2.0 * END - 11.0 * MONTH_GAP)
            / minutes.len().saturating_sub(1).max(1) as f32;
        let days = minutes
            .iter()
            .enumerate()
            .map(|(i, m)| {
                let month = months.get(i).copied().unwrap_or(0);
                let s = END + i as f32 * step + MONTH_GAP * month as f32;
                let spot = self.at(s);
                let h = half(*m, reference);
                let (outer, inner) = spot.ends(h);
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
            width: bw * k,
            height: bh * k,
            step: step * k,
            days,
        }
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
    pub width: f32,
    pub height: f32,
    /// İki gün arası (kart birimi).
    pub step: f32,
    pub days: Vec<Day>,
}

impl Laid {
    /// Izgaradaki bir noktanın karttaki yeri.
    pub fn grid(&self, x: f32, y: f32) -> (f32, f32) {
        (self.dx + x * self.k, self.dy + y * self.k)
    }

    /// Kıvrımın altında, gövdenin sağındaki boşluğun köşesi (telefon slaytındaki metin).
    pub fn hollow(&self) -> (f32, f32) {
        self.grid(STEM_X + 57.9, TURN_Y + 202.8)
    }

    /// Gün en içteki kıvrımda mı: orada çizgilerin dışında yazıya yer yoktur.
    pub fn crowded(&self, day: usize) -> bool {
        let core = self.trace.length - self.trace.pieces[5].length();
        self.days.get(day).is_some_and(|d| d.s > core - 20.0)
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
    pub fn holes(&self, thickness: f32, x: f32, y: f32) -> String {
        let (w, h) = (self.width, self.height);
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

    /// Değerler taslağın kendi kodundan (`cekirdek.js`, gövde 140) alındı.
    #[test]
    fn days_sit_where_the_design_puts_them() {
        let t = Trace::new(140.0);
        assert!(near(t.length(), 911.5929));
        let (x, y, w, h) = t.bounds();
        assert!(near(x, 105.9) && near(y, 48.4074) && near(w, 350.1593) && near(h, 363.3925));
        let mut minutes = vec![0; 365];
        (minutes[0], minutes[72], minutes[356]) = (8, 312, 22);
        // Kutu ızgaranın kendisi: ölçek 1, kayma yok.
        let l = t.lay(&minutes, &months(), 82.0, (x, y, w, h));
        assert!(near(l.k, 1.0) && near(l.step, 2.3857));
        let day = |i: usize| (l.days[i].at, l.days[i].outer, l.days[i].inner);
        for (i, at, outer, inner) in [
            (0, (109.9, 384.8), (109.9, 377.9577), (109.9, 391.6423)),
            (72, (209.5, 280.6494), (182.5, 280.6494), (236.5, 280.6494)),
            (
                200,
                (367.8106, 86.6974),
                (367.8106, 86.6974),
                (367.8106, 86.6974),
            ),
            (
                356,
                (355.3155, 152.1255),
                (359.9818, 141.2686),
                (350.6492, 162.9825),
            ),
        ] {
            let got = day(i);
            for (g, w) in [(got.0, at), (got.1, outer), (got.2, inner)] {
                assert!(near(g.0, w.0) && near(g.1, w.1), "gün {i}: {g:?} {w:?}");
            }
        }
        assert!(!l.days[200].listened);
        assert_eq!(l.month(6), "", "dinlenmeyen ayda çizgi yok");
        assert_eq!(l.month(0).matches('M').count(), 1);
    }

    #[test]
    fn every_length_of_year_fills_the_path_without_leaving_it() {
        for (body, n) in [(140.0, 365), (288.0, 366), (350.0, 365), (150.0, 366)] {
            let t = Trace::new(body);
            let mut m = months();
            m.resize(n, 11);
            let area = (24.0, 22.0, 312.0, 470.0);
            let l = t.lay(&vec![999; n], &m, 60.0, area);
            assert!(l.width <= area.2 + 0.01 && l.height <= area.3 + 0.01);
            let last = l.days.last().unwrap().s;
            assert!(near(last, t.length() - END), "{body}: {last}");
            for d in &l.days {
                for p in [d.outer, d.inner] {
                    assert!(
                        p.0 >= area.0 - 0.5
                            && p.1 >= area.1 - 0.5
                            && p.0 <= area.0 + l.width + 0.5
                            && p.1 <= area.1 + l.height + 0.5
                    );
                }
            }
        }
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
        let t = Trace::new(140.0);
        let l = t.lay(&[30; 365], &months(), 60.0, (24.0, 22.0, 312.0, 324.0));
        let count = |s: &str| s.matches(['M', 'L']).count();
        let (whole, half, rest) = (l.spine(None), l.spine(Some(180)), l.ahead(180));
        assert!(count(&half) < count(&whole) && count(&rest) < count(&whole));
        assert!((count(&half) + count(&rest)).abs_diff(count(&whole)) <= 3);
        let month = t.lay(&[30; 28], &[], 60.0, (24.0, 22.0, 312.0, 324.0));
        assert_eq!(month.holes(5.0, 24.0, 22.0).matches('Z').count(), 29);
    }
}
