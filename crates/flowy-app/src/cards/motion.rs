//! Yıl özeti slaytlarının hareketi. Slaytın son hâli bir çizim listesidir ([`Card`]); her öğenin
//! yanında oraya nasıl geldiği durur. `t` anındaki görüntü saf bir hesaptır: hareket kapalıyken
//! yalnız son hâl çizilir ve paylaşılan görüntüyle aynıdır (`DESIGN.md` bölüm 7).

use std::fmt::Write as _;

use super::draw::{Card, Item};
use super::trace::line;
use super::when::number;

/// `Motion.ease`: cubic-bezier(0.2, 0.8, 0.2, 1).
pub fn ease(t: f32) -> f32 {
    if t <= 0.0 || t >= 1.0 {
        return t.clamp(0.0, 1.0);
    }
    let curve = |a: f32, b: f32, u: f32| {
        let v = 1.0 - u;
        3.0 * v * v * u * a + 3.0 * v * u * u * b + u * u * u
    };
    let (mut low, mut high) = (0.0, 1.0);
    for _ in 0..18 {
        let mid = (low + high) / 2.0;
        if curve(0.2, 0.2, mid) < t {
            low = mid;
        } else {
            high = mid;
        }
    }
    curve(0.8, 1.0, (low + high) / 2.0)
}

/// `at` ms'de başlayıp `over` ms süren hareketin ilerlemesi (0..1, doğrusal).
fn part(t: f32, at: f32, over: f32) -> f32 {
    if t < at {
        0.0
    } else if over <= 0.0 {
        1.0
    } else {
        ((t - at) / over).min(1.0)
    }
}

/// Kökünden iki yana uzayan çizgi.
#[derive(Debug, Clone, PartialEq)]
pub struct Grow {
    pub root: (f32, f32),
    pub a: (f32, f32),
    pub b: (f32, f32),
    pub at: f32,
}

/// Zemin renginde levha; çubukların boyu hareketle değişir.
#[derive(Debug, Clone, PartialEq)]
pub enum Shape {
    /// Kapağın alt kenarı: çubuklar `edge`'den aşağı sarkar.
    Edge {
        width: f32,
        edge: f32,
        bottom: f32,
        step: f32,
        bar: f32,
    },
    /// Kapağın sol kenarı: çubuklar `edge`'den sola uzanır (aynı yol, 90° dönük).
    Side {
        height: f32,
        edge: f32,
        step: f32,
        bar: f32,
    },
    /// `base`'den yükselen çubukların dışı.
    Rise {
        left: Vec<f32>,
        bar: f32,
        x: (f32, f32),
        top: f32,
        base: f32,
    },
    /// `base`'den yükselen çubukların kendisi.
    Bars { left: Vec<f32>, bar: f32, base: f32 },
    /// Yükselen çubukların tepesindeki çizgi.
    Caps { left: Vec<f32>, bar: f32, base: f32 },
}

impl Shape {
    /// Verilen çubuk boylarıyla yol.
    pub fn path(&self, sizes: &[f32]) -> String {
        let mut d = String::new();
        match self {
            Shape::Edge {
                width,
                edge,
                bottom,
                step,
                bar,
            } => {
                let _ = write!(d, "M0 {bottom:.2}V{edge:.2}");
                for (i, h) in sizes.iter().enumerate() {
                    let x = i as f32 * step + (step - bar) / 2.0;
                    let _ = write!(d, "H{x:.2}V{:.2}H{:.2}V{edge:.2}", edge + h, x + bar);
                }
                let _ = write!(d, "H{width:.2}V{bottom:.2}Z");
            }
            Shape::Side {
                height,
                edge,
                step,
                bar,
            } => {
                let _ = write!(d, "M0 0H{edge:.2}");
                for (i, w) in sizes.iter().enumerate() {
                    let y = i as f32 * step + (step - bar) / 2.0;
                    let _ = write!(d, "V{y:.2}H{:.2}V{:.2}H{edge:.2}", edge - w, y + bar);
                }
                let _ = write!(d, "V{height:.2}H0Z");
            }
            Shape::Rise {
                left,
                bar,
                x,
                top,
                base,
            } => {
                let (top, under) = (top - 1.0, base + 1.0);
                let _ = write!(d, "M{:.2} {top:.2}V{under:.2}", x.0 - 1.0);
                for (l, h) in left.iter().zip(sizes) {
                    let _ = write!(d, "H{l:.2}V{:.2}H{:.2}V{under:.2}", base - h, l + bar);
                }
                let _ = write!(d, "H{:.2}V{top:.2}Z", x.1 + 1.0);
            }
            Shape::Bars { left, bar, base } => {
                for (l, h) in left.iter().zip(sizes).filter(|(_, h)| **h > 0.0) {
                    let _ = write!(
                        d,
                        "M{l:.2} {base:.2}V{:.2}H{:.2}V{base:.2}Z",
                        base - h,
                        l + bar
                    );
                }
            }
            Shape::Caps { left, bar, base } => {
                for (l, h) in left.iter().zip(sizes).filter(|(_, h)| **h > 0.0) {
                    let _ = write!(d, "M{l:.2} {:.2}H{:.2}", base - h + 1.0, l + bar);
                }
            }
        }
        d
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub enum Play {
    #[default]
    Still,
    /// Metindeki ilk sayı sıfırdan (kapak destesinde birden) sayar.
    Count { to: u64, over: f32, linear: bool },
    /// Çizgiler sırası gelince uzar.
    Lines { list: Vec<Grow>, over: f32 },
    /// Çubuklar sırası gelince boyuna ulaşır.
    Bars {
        shape: Shape,
        sizes: Vec<f32>,
        at: Vec<f32>,
        over: f32,
    },
    /// Yol baştan sona çizilir.
    Draw { over: f32 },
    /// Görüntü soldan açılır.
    Wipe { at: f32, over: f32 },
}

/// Bir öğenin hareketi. `fade`: başlangıç, süre ve aşağıdan yükseldiği yol.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Motion {
    pub fade: Option<(f32, f32, f32)>,
    pub play: Play,
}

impl Motion {
    /// Son hâle ulaştığı an (ms).
    pub fn end(&self) -> f32 {
        let last = |v: &mut dyn Iterator<Item = f32>| v.fold(0.0_f32, f32::max);
        let play = match &self.play {
            Play::Still => 0.0,
            Play::Count { over, .. } | Play::Draw { over } => *over,
            Play::Lines { list, over } => last(&mut list.iter().map(|g| g.at)) + over,
            Play::Bars { at, over, .. } => last(&mut at.iter().copied()) + over,
            Play::Wipe { at, over } => at + over,
        };
        play.max(self.fade.map_or(0.0, |(at, over, _)| at + over))
    }
}

/// Bir öğenin `t` anındaki hâli.
#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    pub item: Item,
    /// 0 görünmez, 1 tam.
    pub alpha: f32,
    /// Görüntünün henüz açılmamış genişliği.
    pub cut: f32,
}

/// Slayt: son hâli ve hareketi.
#[derive(Debug, Clone, PartialEq)]
pub struct Scene {
    pub card: Card,
    /// `card.items` ile aynı sırada.
    pub motions: Vec<Motion>,
    /// Bütün hareketlerin bittiği an (ms).
    pub length: f32,
}

impl Scene {
    pub fn frame(&self, i: usize, t: f32) -> Option<Frame> {
        let item = self.card.items.get(i)?;
        let mut out = Frame {
            item: item.clone(),
            alpha: 1.0,
            cut: 0.0,
        };
        let Some(motion) = self.motions.get(i).filter(|m| t < m.end()) else {
            return Some(out);
        };
        if let Some((at, over, rise)) = motion.fade {
            let k = ease(part(t, at, over));
            out.alpha = k;
            if let Item::Text { y, .. } | Item::Image { y, .. } | Item::Box { y, .. } =
                &mut out.item
            {
                *y += rise * (1.0 - k);
            }
        }
        match (&motion.play, &mut out.item) {
            (Play::Count { to, over, linear }, Item::Text { text, .. }) => {
                let now = if *linear {
                    ((part(t, 0.0, *over) * *to as f32).floor() as u64 + 1).min(*to)
                } else {
                    (ease(part(t, 0.0, *over)) * *to as f32).round() as u64
                };
                *text = text.replacen(&number(*to), &number(now), 1);
            }
            (Play::Lines { list, over }, Item::Stroke { path, .. }) => {
                path.clear();
                for g in list.iter().filter(|g| t >= g.at) {
                    let k = ease(part(t, g.at, *over));
                    let to = |p: (f32, f32)| {
                        (
                            g.root.0 + (p.0 - g.root.0) * k,
                            g.root.1 + (p.1 - g.root.1) * k,
                        )
                    };
                    line(path, to(g.a), to(g.b));
                }
            }
            (
                Play::Bars {
                    shape,
                    sizes,
                    at,
                    over,
                },
                Item::Fill { path, .. } | Item::Stroke { path, .. },
            ) => {
                let now: Vec<f32> = sizes
                    .iter()
                    .zip(at)
                    .map(|(s, at)| s * ease(part(t, *at, *over)))
                    .collect();
                *path = shape.path(&now);
            }
            (Play::Draw { over }, Item::Stroke { path, .. }) => {
                let points = path.matches('L').count();
                let keep = (points as f32 * part(t, 0.0, *over)) as usize;
                if let Some((end, _)) = path.match_indices('L').nth(keep) {
                    path.truncate(end);
                }
            }
            (Play::Wipe { at, over }, Item::Image { w, .. }) => {
                out.cut = *w * (1.0 - ease(part(t, *at, *over)));
            }
            _ => {}
        }
        Some(out)
    }

    /// `from`–`to` arasında (ms) görüntüsü değişen öğe mi.
    pub fn moves(&self, i: usize, from: f32) -> bool {
        self.motions.get(i).is_some_and(|m| from < m.end())
    }
}

#[cfg(test)]
mod tests {
    use super::super::draw::{Align, Format};
    use super::*;

    #[test]
    fn the_curve_starts_fast_and_lands_exactly() {
        assert_eq!(ease(0.0), 0.0);
        assert!((ease(1.0) - 1.0).abs() < 1e-4);
        assert!(ease(0.2) > 0.45);
        let v: Vec<f32> = (0..=50).map(|i| ease(i as f32 / 50.0)).collect();
        assert!(v.windows(2).all(|w| w[0] <= w[1] + 1e-5), "geri gitmez");
    }

    fn scene(item: Item, motion: Motion) -> Scene {
        let mut card = Card::new(Format::Post, [0, 0, 0]);
        card.items.push(item);
        Scene {
            card,
            length: motion.end(),
            motions: vec![motion],
        }
    }

    fn stroke(path: &str) -> Item {
        Item::Stroke {
            path: path.into(),
            color: [9; 3],
            alpha: 1.0,
            width: 1.0,
            round: false,
        }
    }

    fn path(s: &Scene, t: f32) -> String {
        match s.frame(0, t).unwrap().item {
            Item::Stroke { path, .. } | Item::Fill { path, .. } => path,
            _ => unreachable!(),
        }
    }

    #[test]
    fn every_motion_ends_on_the_drawn_card() {
        let text = Item::Text {
            x: 0.0,
            y: 50.0,
            w: 300.0,
            h: 60.0,
            text: "1.740 saat".into(),
            px: 54.0,
            weight: 700,
            color: [255; 3],
            display: true,
            align: Align::Left,
        };
        let s = scene(
            text.clone(),
            Motion {
                fade: Some((60.0, 300.0, 12.0)),
                play: Play::Count {
                    to: 1740,
                    over: 1400.0,
                    linear: false,
                },
            },
        );
        assert_eq!(s.length, 1400.0);
        let first = s.frame(0, 0.0).unwrap();
        assert_eq!(first.alpha, 0.0);
        assert!(
            matches!(&first.item, Item::Text { text, y, .. } if text == "0 saat" && *y == 62.0)
        );
        let last = s.frame(0, 1400.0).unwrap();
        assert_eq!((last.item, last.alpha), (text, 1.0));

        let shape = Shape::Caps {
            left: vec![0.0, 10.0],
            bar: 6.0,
            base: 100.0,
        };
        let sizes = vec![50.0, 20.0];
        let full = shape.path(&sizes);
        let s = scene(
            stroke(&full),
            Motion {
                play: Play::Bars {
                    shape,
                    sizes,
                    at: vec![0.0, 40.0],
                    over: 500.0,
                },
                ..Motion::default()
            },
        );
        assert_eq!(path(&s, 0.0), "", "başta çubuk yok");
        assert_eq!(path(&s, 30.0).matches('M').count(), 1);
        assert_eq!(path(&s, 540.0), full);
    }

    #[test]
    fn a_path_is_drawn_from_its_start() {
        let s = scene(
            stroke("M0 0L1 0L2 0L3 0L4 0"),
            Motion {
                play: Play::Draw { over: 100.0 },
                ..Motion::default()
            },
        );
        assert_eq!(path(&s, 0.0), "M0 0");
        assert_eq!(path(&s, 50.0), "M0 0L1 0L2 0");
        assert_eq!(path(&s, 100.0), "M0 0L1 0L2 0L3 0L4 0");
        assert!(s.moves(0, 99.0) && !s.moves(0, 100.0));
    }
}
