//! Renk kuralı: kapaktan iki tohum renk, tohumdan okunur palet.
//!
//! Hesap OKLab/OKLCH'de yapılır, karşıtlık WCAG 2 oranıdır ve her zaman ekrana çizilecek
//! 8 bitlik renkler üzerinden ölçülür. Gamut dışında kalan renkte kroma ×0,93 ile düşürülür.

/// Ekrana çizilen renk.
pub type Rgb = [u8; 3];
/// Açıklık, kroma, ton (derece).
pub type Lch = [f64; 3];

/// Flowy vurgusu (`Theme.source-accent` varsayılanı).
pub const BRAND: Rgb = [0xe6, 0xb9, 0x80];
/// Tohum çıkarılırken kapağın indirildiği kenar.
const SEED_SIDE: usize = 40;

/// Kapaktan çıkan renkler. Kapak başına bir kez hesaplanır.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Seed {
    /// Zemin tohumu: en çok yer kaplayan (renkli olana ağırlık veren) renk.
    pub ground: Lch,
    /// Zeminden belirgin ayrılan ikinci renk; tek renkli kapakta yok.
    pub accent: Option<Lch>,
    /// Kapağın ortalaması.
    pub mean: Lch,
}

/// Kapaksız şarkının tohumu: Flowy vurgusunun tonu.
pub const DEFAULT_GROUND: Lch = [0.30, 0.045, 72.0];
pub const DEFAULT_ACCENT: Lch = [0.82, 0.092, 75.0];

/// Paletin kipi.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Kapağın kendi rengi (koyu temadaki mini oynatıcı, "Kapak" kartı).
    Color,
    /// Koyu, sakin zemin.
    Night,
    /// Kâğıt gibi açık zemin (açık temadaki mini oynatıcı).
    Paper,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Palette {
    pub ground: Rgb,
    /// Ana metin ve simge.
    pub ink: Rgb,
    /// İkincil metin (en az 4,6:1).
    pub secondary: Rgb,
    /// Taban çizgisi; metinde kullanılmaz.
    pub faint: Rgb,
    pub accent: Rgb,
    /// Flowy işaretinin rengi.
    pub brand: Rgb,
    /// Zemin açık (mürekkep koyu).
    pub light: bool,
}

fn to_linear(c: f64) -> f64 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn to_gamma(c: f64) -> f64 {
    if c <= 0.003_130_8 {
        12.92 * c
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

/// sRGB (0..1) → OKLab.
fn rgb_to_lab(rgb: [f64; 3]) -> [f64; 3] {
    let [r, g, b] = rgb.map(to_linear);
    let l = (0.412_221_470_8 * r + 0.536_332_536_3 * g + 0.051_445_992_9 * b).cbrt();
    let m = (0.211_903_498_2 * r + 0.680_699_545_1 * g + 0.107_396_956_6 * b).cbrt();
    let s = (0.088_302_461_9 * r + 0.281_718_837_6 * g + 0.629_978_700_5 * b).cbrt();
    [
        0.210_454_255_3 * l + 0.793_617_785 * m - 0.004_072_046_8 * s,
        1.977_998_495_1 * l - 2.428_592_205 * m + 0.450_593_709_9 * s,
        0.025_904_037_1 * l + 0.782_771_766_2 * m - 0.808_675_766 * s,
    ]
}

/// OKLab → doğrusal sRGB (gamut dışına taşabilir).
fn lab_to_linear([l, a, b]: [f64; 3]) -> [f64; 3] {
    let x = (l + 0.396_337_777_4 * a + 0.215_803_757_3 * b).powi(3);
    let y = (l - 0.105_561_345_8 * a - 0.063_854_172_8 * b).powi(3);
    let z = (l - 0.089_484_177_5 * a - 1.291_485_548 * b).powi(3);
    [
        4.076_741_662_1 * x - 3.307_711_591_3 * y + 0.230_969_929_2 * z,
        -1.268_438_004_6 * x + 2.609_757_401_1 * y - 0.341_319_396_5 * z,
        -0.004_196_086_3 * x - 0.703_418_614_7 * y + 1.707_614_701 * z,
    ]
}

fn lab_to_lch([l, a, b]: [f64; 3]) -> Lch {
    [l, a.hypot(b), (b.atan2(a).to_degrees() + 360.0) % 360.0]
}

fn lch_to_lab([l, c, h]: Lch) -> [f64; 3] {
    [l, c * h.to_radians().cos(), c * h.to_radians().sin()]
}

fn unit(rgb: Rgb) -> [f64; 3] {
    rgb.map(|v| f64::from(v) / 255.0)
}

/// OKLCH → ekran rengi; gamut dışındaysa kroma adım adım düşürülür.
pub fn to_rgb([l, c, h]: Lch) -> Rgb {
    let l = l.clamp(0.0, 1.0);
    let mut chroma = c;
    let mut v = [0.0; 3];
    for _ in 0..40 {
        v = lab_to_linear(lch_to_lab([l, chroma, h]));
        if v.iter().all(|x| (-0.0005..=1.0005).contains(x)) {
            break;
        }
        chroma *= 0.93;
    }
    v.map(|x| (255.0 * to_gamma(x.clamp(0.0, 1.0)).clamp(0.0, 1.0)).round() as u8)
}

/// WCAG 2 karşıtlık oranı.
pub fn contrast(a: Rgb, b: Rgb) -> f64 {
    let luminance = |c: Rgb| {
        let [r, g, b] = unit(c).map(to_linear);
        0.2126 * r + 0.7152 * g + 0.0722 * b
    };
    let (x, y) = (luminance(a), luminance(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

/// İki rengin sRGB karışımı (`t` = 1 ise `to`).
pub fn mix(from: Rgb, to: Rgb, t: f64) -> Rgb {
    let (a, b) = (unit(from), unit(to));
    std::array::from_fn(|i| (255.0 * (a[i] + (b[i] - a[i]) * t)).round() as u8)
}

/// Tohum adayı: payı, OKLab ortalaması ve aynı rengin OKLCH hâli.
type Candidate = (f64, [f64; 3], Lch);

/// Kapaktan tohum renkler. `rgba`: `width`×`height` 8 bit RGBA. Boyut tutarsızsa `None`.
pub fn seed(rgba: &[u8], width: usize, height: usize) -> Option<Seed> {
    if width == 0 || height == 0 || rgba.len() != width.checked_mul(height)?.checked_mul(4)? {
        return None;
    }
    #[derive(Clone, Copy, Default)]
    struct Bucket {
        count: usize,
        sum: [f64; 3],
    }
    // Ton: 0 renksiz, 1..=12 otuz derecelik dilimler. Açıklık: beş kademe.
    let mut buckets = [[Bucket::default(); 5]; 13];
    for cell in 0..SEED_SIDE * SEED_SIDE {
        let (cx, cy) = (cell % SEED_SIDE, cell / SEED_SIDE);
        let span = |i: usize, n: usize| {
            let start = i * n / SEED_SIDE;
            start..((i + 1) * n / SEED_SIDE).max(start + 1)
        };
        let mut sum = [0u64; 3];
        let mut count = 0u64;
        for y in span(cy, height) {
            for x in span(cx, width) {
                let at = (y * width + x) * 4;
                for (s, v) in sum.iter_mut().zip(&rgba[at..at + 3]) {
                    *s += u64::from(*v);
                }
                count += 1;
            }
        }
        let lab = rgb_to_lab(sum.map(|s| s as f64 / count as f64 / 255.0));
        let [l, c, h] = lab_to_lch(lab);
        let hue = if c < 0.035 {
            0
        } else {
            1 + ((h / 30.0) as usize).min(11)
        };
        let bucket = &mut buckets[hue][((l * 5.0) as usize).min(4)];
        bucket.count += 1;
        for (s, v) in bucket.sum.iter_mut().zip(lab) {
            *s += v;
        }
    }
    let total = (SEED_SIDE * SEED_SIDE) as f64;
    let mut all: Vec<Candidate> = buckets
        .iter()
        .flatten()
        .filter(|b| b.count > 0)
        .map(|b| {
            let lab = b.sum.map(|s| s / b.count as f64);
            (b.count as f64 / total, lab, lab_to_lch(lab))
        })
        .collect();
    all.sort_by(|a, b| b.0.total_cmp(&a.0));

    let best = |score: &dyn Fn(&Candidate) -> Option<f64>| {
        let mut top = None;
        let mut top_score = 0.0;
        for b in &all {
            if let Some(s) = score(b)
                && s > top_score
            {
                (top, top_score) = (Some(*b), s);
            }
        }
        top
    };
    let ground = best(&|(share, _, lch)| Some(share * (0.45 + lch[1].min(0.15) / 0.15)))?;
    let accent = best(&|(share, lab, lch)| {
        let far = lab
            .iter()
            .zip(ground.1)
            .map(|(a, b)| (a - b).powi(2))
            .sum::<f64>()
            .sqrt();
        (*share >= 0.012 && far >= 0.16).then(|| share.sqrt() * (lch[1] + 0.02))
    });
    let mut mean = [0.0; 3];
    for (share, lab, _) in &all {
        for (m, v) in mean.iter_mut().zip(lab) {
            *m += share * v;
        }
    }
    Some(Seed {
        ground: ground.2,
        accent: accent.map(|a| a.2),
        mean: lab_to_lch(mean),
    })
}

/// Rengi, zemine karşı en az `min` karşıtlığa ulaşana dek açar ya da koyulaştırır.
fn push([l, c, h]: Lch, ground: Rgb, min: f64, light: bool) -> Rgb {
    let step = if light { -0.01 } else { 0.01 };
    let mut l = l;
    let mut tries = 0;
    while contrast(to_rgb([l, c, h]), ground) < min && tries < 100 {
        tries += 1;
        l += step;
        if l >= 1.0 || l <= 0.0 {
            break;
        }
    }
    to_rgb([l.clamp(0.08, 0.985), c, h])
}

/// Kapağın rengini koyu bir arayüz yüzeyinde seçim rengi yapar; renksiz kapakta Flowy vurgusu.
pub fn on_surface(seed: Option<&Seed>, surface: Rgb) -> Rgb {
    let color = seed.and_then(|s| {
        [Some(s.ground), s.accent]
            .into_iter()
            .flatten()
            .find(|c| c[1] >= 0.05)
    });
    color.map_or(BRAND, |[l, c, h]| {
        push([l, c.min(0.16), h], surface, 5.5, false)
    })
}

impl Palette {
    /// Tohumdan palet; `None` kapaksız şarkıdır (Flowy tonu).
    pub fn new(seed: Option<&Seed>, mode: Mode) -> Palette {
        let (base, accent_seed) = match seed {
            Some(s) => (s.ground, s.accent),
            None => (DEFAULT_GROUND, Some(DEFAULT_ACCENT)),
        };
        let [mut l, mut c, h] = base;
        match mode {
            Mode::Night => {
                l = 0.17;
                c = c.min(0.035);
            }
            Mode::Paper => {
                l = 0.93;
                c = (c * 0.4).min(0.016);
            }
            Mode::Color => {
                if l > 0.40 && l < 0.74 {
                    l = 0.40;
                }
                l = l.clamp(0.19, 0.93);
                // Zemin kapağın kenarıyla kaynaşmasın.
                if seed.is_some() && (l - base[0]).abs() < 0.07 {
                    l = if l < 0.6 {
                        l + 0.09
                    } else {
                        (l + 0.08).min(0.97)
                    };
                }
                c = c.min(if l < 0.6 { 0.12 } else { 0.15 });
            }
        }
        let light = l >= 0.6;
        let ink = to_rgb(if light {
            [0.20, c.min(0.04), h]
        } else {
            [0.965, c.min(0.018), h]
        });
        let mut ground = to_rgb([l, c, h]);
        let away = if light { 0.01 } else { -0.01 };
        for _ in 0..60 {
            if contrast(ink, ground) >= 7.0 {
                break;
            }
            l += away;
            ground = to_rgb([l, c, h]);
        }

        let (from, to) = (rgb_to_lab(unit(ground)), rgb_to_lab(unit(ink)));
        let blend = |t: f64| {
            to_rgb(lab_to_lch(std::array::from_fn(|i| {
                from[i] + (to[i] - from[i]) * t
            })))
        };
        let first = |start: f64, end: f64, min: f64| {
            let mut t = start;
            while t <= end {
                let x = blend(t);
                if contrast(x, ground) >= min {
                    return Some(x);
                }
                t += 0.02;
            }
            None
        };
        let secondary = first(0.62, 1.0, 4.6).unwrap_or(ink);
        let faint = first(0.14, 0.6, 1.5).unwrap_or(secondary);
        let accent = match accent_seed {
            Some(a) if a[1] > 0.04 => Some(a),
            _ if c > 0.03 && mode != Mode::Color => Some(base),
            _ => None,
        }
        .map_or(ink, |[al, ac, ah]| {
            push([al, ac.min(0.17), ah], ground, 3.2, light)
        });
        Palette {
            ground,
            ink,
            secondary,
            faint,
            accent,
            brand: if contrast(BRAND, ground) >= 3.0 {
                BRAND
            } else {
                ink
            },
            light,
        }
    }

    /// Herhangi bir rengi bu zeminde en az `min` karşıtlıkta okunur kılar.
    pub fn fit(&self, [l, c, h]: Lch, min: f64) -> Rgb {
        push([l, c.min(0.16), h], self.ground, min, self.light)
    }

    /// Şarkının çalınmış kısmı ve dolu kalp: vurgu tohumu, renksiz kapakta mürekkep.
    pub fn played(&self, seed: Option<&Seed>) -> Rgb {
        let v = match seed {
            Some(s) => s.accent.filter(|a| a[1] > 0.05).unwrap_or(s.ground),
            None => DEFAULT_ACCENT,
        };
        if v[1] > 0.04 {
            self.fit(v, 5.0)
        } else {
            self.ink
        }
    }

    /// Şarkının çalınmamış kısmı: bilerek sessiz, zemine en az 2:1.
    pub fn remaining(&self) -> Rgb {
        let mut t = 0.3;
        while t < 0.8 {
            let c = mix(self.ground, self.ink, t);
            if contrast(c, self.ground) >= 2.0 {
                return c;
            }
            t += 0.02;
        }
        self.secondary
    }

    /// Üzerine gelinen düğmenin zemini.
    pub fn hover(&self) -> Rgb {
        mix(self.ground, self.ink, 0.16)
    }

    /// Pencere kenarı.
    pub fn border(&self) -> Rgb {
        mix(self.ground, self.ink, if self.light { 0.14 } else { 0.2 })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_lch(s: &str) -> Option<Lch> {
        let v: Vec<f64> = s.split(' ').filter_map(|p| p.parse().ok()).collect();
        v.try_into().ok()
    }

    fn hex(c: Rgb) -> String {
        format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
    }

    /// Tasarımın kendi kodundan (`cekirdek.js`, `mini.js`) üretilmiş 183 palet: aynı tohumdan
    /// aynı renkler çıkmalı.
    #[test]
    fn palettes_match_the_design_source() {
        let mut checked = 0;
        for line in include_str!("palette_samples.txt").lines() {
            let f: Vec<&str> = line.split('|').collect();
            let seed = parse_lch(f[0]).map(|ground| Seed {
                ground,
                accent: parse_lch(f[1]),
                mean: ground,
            });
            let mode = match f[2] {
                "renk" => Mode::Color,
                "gece" => Mode::Night,
                _ => Mode::Paper,
            };
            let p = Palette::new(seed.as_ref(), mode);
            let got = [
                p.ground,
                p.ink,
                p.secondary,
                p.faint,
                p.accent,
                p.brand,
                p.remaining(),
                p.played(seed.as_ref()),
            ]
            .map(hex);
            assert_eq!(got.as_slice(), &f[3..], "{line}");
            checked += 1;
        }
        assert_eq!(checked, 183);
    }

    /// Tekrarlanabilir rastgele sayı (0..1).
    fn rng(mut s: u64) -> impl FnMut() -> f64 {
        move || {
            s = s * 16_807 % 2_147_483_647;
            s as f64 / 2_147_483_647.0
        }
    }

    fn assert_readable(seed: Option<&Seed>, label: &str) {
        for mode in [Mode::Color, Mode::Night, Mode::Paper] {
            let p = Palette::new(seed, mode);
            let at_least = |name: &str, c: Rgb, on: Rgb, min: f64| {
                let k = contrast(c, on);
                assert!(k >= min, "{label} {mode:?} {name}: {k:.2} < {min}");
            };
            at_least("mürekkep", p.ink, p.ground, 7.0);
            at_least("ikincil", p.secondary, p.ground, 4.6);
            at_least("vurgu", p.accent, p.ground, 3.2);
            at_least("marka", p.brand, p.ground, 3.0);
            if mode != Mode::Night {
                at_least("mürekkep / düğme", p.ink, p.hover(), 4.5);
                at_least("çalınan", p.played(seed), p.ground, 5.0);
                at_least("kalan", p.remaining(), p.ground, 1.99);
                at_least("çalınan / kalan", p.played(seed), p.remaining(), 1.9);
            }
        }
    }

    #[test]
    fn contrast_floor_holds_for_random_seeds() {
        assert_readable(None, "kapaksız");
        let mut r = rng(3);
        for i in 0..4000 {
            let ground = [r(), r() * 0.3, r() * 360.0];
            let accent = (r() >= 0.2).then(|| [r(), r() * 0.3, r() * 360.0]);
            let seed = Seed {
                ground,
                accent,
                mean: ground,
            };
            assert_readable(Some(&seed), &format!("tohum {i}"));
        }
    }

    /// Uydurma kapaklar: düz, iki ve üç renkli, geçişli, gürültülü.
    #[test]
    fn contrast_floor_holds_for_many_covers() {
        let mut r = rng(41);
        for i in 0..400 {
            let mut color = || {
                [
                    (r() * 255.0) as u8,
                    (r() * 255.0) as u8,
                    (r() * 255.0) as u8,
                ]
            };
            let (a, b, c) = (color(), color(), color());
            let mut px = Vec::with_capacity(64 * 64 * 4);
            for y in 0..64usize {
                for x in 0..64usize {
                    let v = match i % 4 {
                        0 => a,
                        1 if x < 24 => b,
                        1 => a,
                        2 => mix(a, b, (x + y) as f64 / 126.0),
                        _ if (x / 8 + y / 8) % 3 == 0 => c,
                        _ if y > 40 => b,
                        _ => a,
                    };
                    px.extend_from_slice(&[v[0], v[1], v[2], 255]);
                }
            }
            let s = seed(&px, 64, 64).unwrap();
            assert_readable(Some(&s), &format!("kapak {i}"));
        }
    }

    #[test]
    fn seed_finds_the_dominant_and_the_distinct_color() {
        let mut px = Vec::new();
        for y in 0..100 {
            for x in 0..100 {
                // Büyük lacivert alan, küçük turuncu daire.
                let sun = (x - 70_i32).pow(2) + (y - 30_i32).pow(2) < 200;
                px.extend_from_slice(if sun {
                    &[240, 150, 40, 255]
                } else {
                    &[20, 40, 110, 255]
                });
            }
        }
        let s = seed(&px, 100, 100).unwrap();
        assert!((250.0..290.0).contains(&s.ground[2]), "{:?}", s.ground);
        let accent = s.accent.expect("turuncu ayrı bir renktir");
        assert!((40.0..90.0).contains(&accent[2]), "{accent:?}");
    }

    #[test]
    fn the_selection_color_is_readable_on_the_sheet() {
        let sheet = [0x1c, 0x1d, 0x23];
        assert_eq!(on_surface(None, sheet), BRAND);
        let mut r = rng(5);
        for _ in 0..500 {
            let ground = [r(), r() * 0.3, r() * 360.0];
            let seed = Seed {
                ground,
                accent: None,
                mean: ground,
            };
            assert!(contrast(on_surface(Some(&seed), sheet), sheet) >= 5.4);
        }
    }

    #[test]
    fn single_color_and_broken_covers() {
        let gray = [128u8, 128, 128, 255].repeat(50 * 50);
        let s = seed(&gray, 50, 50).unwrap();
        assert_eq!(s.accent, None);
        // Renksiz kapakta çalınan dalga mürekkeptir, uydurma renk yoktur.
        let p = Palette::new(Some(&s), Mode::Color);
        assert_eq!(p.played(Some(&s)), p.ink);
        assert_eq!(seed(&gray, 50, 49), None);
        assert_eq!(seed(&[], 0, 0), None);
        // Küçük kapak da olur (hücreler paylaşılır).
        assert!(seed(&[200, 30, 30, 255], 1, 1).is_some());
    }
}
