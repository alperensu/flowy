//! Şarkının kendi dalgası: `track_peaks` tepelerinden çubuk yükseklikleri ve çizim yolları.
//! Yollar Slint `Path.commands` dizgeleridir. Sahte dalga üretilmez: tepe yoksa yol da yoktur.

use std::fmt::Write as _;

/// `n` çubuğun yüksekliği (0..1): her çubuk kendi kovasının en yükseğidir.
pub fn buckets(peaks: &[u8], n: usize) -> Vec<f32> {
    if peaks.is_empty() {
        return Vec::new();
    }
    let len = peaks.len();
    (0..n)
        .map(|i| {
            let from = i * len / n;
            let to = ((i + 1) * len / n).clamp(from + 1, len.max(from + 1));
            let top = peaks[from.min(len - 1)..to.min(len)].iter().max();
            f32::from(top.copied().unwrap_or(0)) / 255.0
        })
        .collect()
}

/// Değeri ekranın fiziksel pikseline oturtur.
pub fn snap(v: f32, scale: f32) -> f32 {
    (v * scale).round() / scale
}

/// Mini oynatıcıdaki çubuk düzeni: çubuk ve boşluk ekran ölçeğinde tam fiziksel piksel.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bars {
    /// İlk çubuğun solu.
    pub x: f32,
    pub width: f32,
    pub bar: f32,
    pub gap: f32,
    pub count: usize,
}

impl Bars {
    pub fn new(x: f32, width: f32, bar: f32, gap: f32, scale: f32) -> Bars {
        let scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        let whole = |v: f32| (v * scale).round().max(1.0) / scale;
        let (bar, gap) = (whole(bar), whole(gap));
        Bars {
            x: snap(x, scale),
            width,
            bar,
            gap,
            count: ((width + gap) / (bar + gap) + 1e-3).floor().max(0.0) as usize,
        }
    }

    pub fn step(&self) -> f32 {
        self.bar + self.gap
    }

    /// `i`. çubuğun solu.
    pub fn left(&self, i: usize) -> f32 {
        self.x + i as f32 * self.step()
    }

    /// Çalınmış çubuk sayısı (`progress` 0..1): çubuğun ortası geçilince renk değişir.
    pub fn played(&self, progress: f32) -> usize {
        let n = self.count as f32;
        ((progress.clamp(0.0, 1.0) * n + 0.5).floor() as usize).min(self.count)
    }

    /// İmlecin (`x`) altındaki çubuk.
    pub fn at(&self, x: f32) -> usize {
        let i = ((x - self.x) / self.step()).floor().max(0.0) as usize;
        i.min(self.count.saturating_sub(1))
    }

    /// İmlecin (`x`) gösterdiği konum (0..1).
    pub fn progress_at(&self, x: f32) -> f32 {
        if self.width <= 0.0 {
            return 0.0;
        }
        ((x - self.x) / self.width).clamp(0.0, 1.0)
    }

    /// Çubuk yükseklikleri: `height` tepe boyu, `min` en kısa çubuk, `rise` 0..1 yükselme.
    pub fn heights(&self, peaks: &[u8], height: f32, min: f32, rise: f32, scale: f32) -> Vec<f32> {
        buckets(peaks, self.count)
            .into_iter()
            .map(|v| snap((height * v * rise).max(min), scale))
            .collect()
    }

    /// Tabandan (`base`) yükselen çubuklar; `down` ise tabandan aşağı sarkar.
    pub fn path(&self, heights: &[f32], base: f32, down: bool) -> String {
        let mut d = String::with_capacity(heights.len() * 40);
        for (i, h) in heights.iter().enumerate() {
            let top = if down { base } else { base - h };
            let _ = write!(
                d,
                "M{:.3} {top:.3}h{:.3}v{h:.3}h{:.3}z",
                self.left(i),
                self.bar,
                -self.bar
            );
        }
        d
    }

    /// Kapağın alt kenarını kesen zemin renginde tek yol: çubukların arası ve altı dolar,
    /// kapak yalnız `y0`'dan sarkan çubuklarda sürer.
    pub fn edge(&self, heights: &[f32], y0: f32, bottom: f32) -> String {
        let mut d = format!("M0 {bottom:.3}V{y0:.3}");
        for (i, h) in heights.iter().enumerate() {
            let x = self.left(i);
            let _ = write!(d, "H{x:.3}V{:.3}H{:.3}V{y0:.3}", y0 + h, x + self.bar);
        }
        let _ = write!(d, "H{:.3}V{bottom:.3}Z", self.width);
        d
    }
}

/// Kapaksız şarkının kapak alanı: ortalanmış, kalın çubuklar (8 adım, 4 çubuk).
pub fn cover_bars(peaks: &[u8], width: f32, height: f32) -> String {
    let n = (width / 8.0).floor() as usize;
    let left = ((width - n as f32 * 8.0) / 2.0).round();
    let mut d = String::new();
    for (i, v) in buckets(peaks, n).into_iter().enumerate() {
        let h = ((height * 0.62 * v / 2.0).round() * 2.0).max(4.0);
        let _ = write!(
            d,
            "M{} {}h4v{h}h-4z",
            left + i as f32 * 8.0 + 2.0,
            (height - h) / 2.0
        );
    }
    d
}

/// Kapağın alt kenarını dalga keser (kart): `y0`'ın altı zemin renginde dolar, kapak yalnız
/// `depth`'e kadar sarkan çubuklarda sürer. `step` adım, `bar` çubuk genişliği.
pub fn cut_edge(
    peaks: &[u8],
    width: f32,
    y0: f32,
    depth: f32,
    bottom: f32,
    step: f32,
    bar: f32,
) -> String {
    let n = (width / step).round() as usize;
    let mut d = format!("M0 {bottom:.2}V{y0:.2}");
    for (i, v) in buckets(peaks, n).into_iter().enumerate() {
        let x = i as f32 * step + (step - bar) / 2.0;
        let y = y0 + (depth * v).max(2.0);
        let _ = write!(d, "H{x:.2}V{y:.2}H{:.2}V{y0:.2}", x + bar);
    }
    let _ = write!(d, "H{width:.2}V{bottom:.2}Z");
    d
}

/// Kapak bandını dalga keser (kart): alttan yükselen çubukların dışı zemin renginde dolar.
pub fn cut_band(peaks: &[u8], width: f32, y0: f32, height: f32, step: f32, bar: f32) -> String {
    let n = (width / step).round() as usize;
    // Bir birim taşma: kapağın kenarında ince çizgi kalmaz.
    let (top, base) = (y0 - 1.0, y0 + height + 1.0);
    let mut d = format!("M-1 {top:.2}V{base:.2}");
    for (i, v) in buckets(peaks, n).into_iter().enumerate() {
        let x = i as f32 * step + (step - bar) / 2.0;
        let y = y0 + height - (height * v).max(3.0);
        let _ = write!(d, "H{x:.2}V{y:.2}H{:.2}V{base:.2}", x + bar);
    }
    let _ = write!(d, "H{:.2}V{top:.2}Z", width + 1.0);
    d
}

/// Kapaksız kartta kapağın yerini tutan, yukarıdan sarkan `n` çizgi.
pub fn hanging_lines(peaks: &[u8], n: usize, step: f32, height: f32, min: f32) -> String {
    let mut d = String::new();
    for (i, v) in buckets(peaks, n).into_iter().enumerate() {
        let x = (i as f32 + 0.5) * step;
        let _ = write!(d, "M{x:.2} 0V{:.2}", (height * v).max(min));
    }
    d
}

/// Kapaksız kartta `base`'den yükselen `n` çizgi.
pub fn rising_lines(peaks: &[u8], n: usize, step: f32, base: f32, height: f32, min: f32) -> String {
    let mut d = String::new();
    for (i, v) in buckets(peaks, n).into_iter().enumerate() {
        let x = (i as f32 + 0.5) * step;
        let _ = write!(d, "M{x:.2} {base:.2}V{:.2}", base - (height * v).max(min));
    }
    d
}

/// İnce dalga (üç birimde bir çizgi, `middle` çevresinde). İkinci yol `moment` aralığıdır.
pub fn fine_lines(
    peaks: &[u8],
    x: f32,
    width: f32,
    middle: f32,
    half: f32,
    moment: Option<(f32, f32)>,
) -> (String, String) {
    let n = (width / 3.0).floor().max(0.0) as usize;
    let (mut rest, mut lit) = (String::new(), String::new());
    for (i, v) in buckets(peaks, n).into_iter().enumerate() {
        let at = i as f32 / n as f32;
        let inside = moment.is_some_and(|(a, b)| at >= a && at < b);
        let h = (half * v).max(1.0);
        let _ = write!(
            if inside { &mut lit } else { &mut rest },
            "M{:.2} {:.2}V{:.2}",
            x + i as f32 * 3.0 + 1.0,
            middle - h,
            middle + h
        );
    }
    (rest, lit)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ramp() -> Vec<u8> {
        (0..400).map(|i| (i * 255 / 399) as u8).collect()
    }

    #[test]
    fn buckets_keep_the_loudest_value() {
        let mut p = vec![10u8; 400];
        p[7] = 255;
        p[399] = 200;
        let b = buckets(&p, 72);
        assert_eq!(b.len(), 72);
        assert_eq!(b[1], 1.0);
        assert_eq!(b[71], 200.0 / 255.0);
        assert!(buckets(&[], 72).is_empty());
        // Tepeden çok çubuk istenirse tepeler paylaşılır, taşma olmaz.
        assert_eq!(buckets(&[255, 0], 5).len(), 5);
        assert_eq!(buckets(&[9], 3), vec![9.0 / 255.0; 3]);
    }

    #[test]
    fn bar_counts_follow_the_design() {
        // Normal 216, şerit 246, büyük 280 (3+1).
        assert_eq!(Bars::new(116.0, 216.0, 2.0, 1.0, 1.0).count, 72);
        assert_eq!(Bars::new(66.0, 246.0, 2.0, 1.0, 1.0).count, 82);
        assert_eq!(Bars::new(0.0, 280.0, 3.0, 1.0, 1.0).count, 70);
        // %150: 3+2 fiziksel piksel.
        let b = Bars::new(116.0, 216.0, 2.0, 1.0, 1.5);
        assert!((b.bar * 1.5 - 3.0).abs() < 1e-4 && (b.gap * 1.5 - 2.0).abs() < 1e-4);
        assert_eq!(b.count, 65);
    }

    #[test]
    fn every_edge_lands_on_a_physical_pixel() {
        for scale in [1.0f32, 1.25, 1.5, 1.75, 2.0, 2.25, 3.0] {
            for (x, w, bar, gap) in [
                (66.0, 246.0, 2.0, 1.0),
                (116.0, 216.0, 2.0, 1.0),
                (0.0, 280.0, 3.0, 1.0),
            ] {
                let b = Bars::new(x, w, bar, gap, scale);
                let whole = |v: f32| ((v * scale) - (v * scale).round()).abs() < 1e-2;
                assert!((0..b.count).all(|i| whole(b.left(i)) && whole(b.left(i) + b.bar)));
                assert!(
                    b.heights(&ramp(), 18.0, 2.0, 1.0, scale)
                        .into_iter()
                        .all(whole)
                );
                // Son çubuk alanın dışına en çok yarım piksel taşar (başlangıç oturtması).
                assert!(b.left(b.count - 1) + b.bar <= x + w + 1.0);
            }
        }
    }

    #[test]
    fn played_bars_and_pointer_positions_agree() {
        let b = Bars::new(116.0, 216.0, 2.0, 1.0, 1.0);
        assert_eq!(b.played(0.0), 0);
        assert_eq!(b.played(1.0), 72);
        assert_eq!(b.played(0.31), 22);
        assert_eq!(b.played(f32::NAN.clamp(0.0, 1.0)), 0);
        assert_eq!(b.at(0.0), 0);
        assert_eq!(b.at(116.0 + 3.0 * 10.0 + 1.0), 10);
        assert_eq!(b.at(9999.0), 71);
        assert_eq!(b.progress_at(116.0), 0.0);
        assert_eq!(b.progress_at(116.0 + 108.0), 0.5);
        assert_eq!(b.progress_at(900.0), 1.0);
    }

    #[test]
    fn paths_have_one_shape_per_bar() {
        let b = Bars::new(10.0, 30.0, 2.0, 1.0, 1.0);
        let h = b.heights(&ramp(), 18.0, 2.0, 1.0, 1.0);
        assert_eq!(h.len(), b.count);
        assert_eq!(h.first(), Some(&2.0));
        assert_eq!(h.last(), Some(&18.0));
        let up = b.path(&h, 96.0, false);
        assert_eq!(up.matches('M').count(), b.count);
        assert!(up.starts_with("M10.000 94.000h2.000v2.000h-2.000z"), "{up}");
        assert!(b.path(&h, 204.0, true).starts_with("M10.000 204.000"));
        let edge = b.edge(&h, 204.0, 233.0);
        assert!(edge.starts_with("M0 233.000V204.000H10.000V206.000H12.000V204.000"));
        assert!(edge.ends_with("H30.000V233.000Z"), "{edge}");
        // Dalga inmişken yalnız en kısa çubuklar kalır.
        assert!(
            b.heights(&ramp(), 18.0, 2.0, 0.0, 1.0)
                .iter()
                .all(|v| *v == 2.0)
        );
        assert_eq!(b.path(&[], 96.0, false), "");
        assert_eq!(cover_bars(&ramp(), 104.0, 104.0).matches('M').count(), 13);
        assert_eq!(cover_bars(&[], 104.0, 104.0), "");
    }

    #[test]
    fn card_cuts_close_around_every_bar() {
        let edge = cut_edge(&ramp(), 360.0, 100.0, 40.0, 450.0, 5.0, 3.0);
        assert!(
            edge.starts_with("M0 450.00V100.00H1.00V102.00H4.00V100.00"),
            "{edge}"
        );
        assert!(edge.ends_with("H360.00V450.00Z"));
        assert_eq!(edge.matches("V100.00").count(), 73);
        assert!(edge.contains("V140.00"), "en uzun çubuk tam derinlikte");
        let band = cut_band(&ramp(), 360.0, 338.0, 112.0, 10.0, 7.0);
        assert!(
            band.starts_with("M-1 337.00V451.00H1.50V447.00H8.50V451.00"),
            "{band}"
        );
        assert!(band.contains("V338.00") && band.ends_with("H361.00V337.00Z"));
        assert_eq!(
            hanging_lines(&ramp(), 36, 10.0, 200.0, 4.0)
                .matches('M')
                .count(),
            36
        );
        assert!(
            rising_lines(&ramp(), 36, 10.0, 450.0, 112.0, 3.0).ends_with("M355.00 450.00V338.00")
        );
    }

    #[test]
    fn the_moment_splits_the_fine_wave() {
        let (rest, lit) = fine_lines(&ramp(), 28.0, 300.0, 300.0, 18.0, Some((0.27, 0.35)));
        let count = |s: &str| s.matches('M').count();
        assert_eq!((count(&rest), count(&lit)), (92, 8));
        let (rest, lit) = fine_lines(&ramp(), 28.0, 300.0, 300.0, 18.0, None);
        assert_eq!((count(&rest), lit.as_str()), (100, ""));
        assert_eq!(fine_lines(&[], 0.0, 300.0, 0.0, 9.0, None).0, "");
        assert_eq!(fine_lines(&ramp(), 0.0, 1.0, 0.0, 9.0, None).0, "");
    }
}
