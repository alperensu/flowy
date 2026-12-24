//! Söz kartının üç görünümü (Kapak, Söz, Gece) ve iki biçimi. Aynı fikrin üç hâli: kapağı
//! şarkının kendi dalgası keser. Ölçüler tasarım sözleşmesindendir (`DESIGN.md` bölüm 4).

use std::sync::Arc;

use super::color::{Mode, Palette, Seed};
use super::draw::{BOLD, Card, Cover, Format, Item, MARGIN, SEMIBOLD, WIDTH};
use super::fit::{Fitted, Measure, Rules, fit, truncate};
use super::wave;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Look {
    #[default]
    Cover,
    Words,
    Night,
}

impl Look {
    pub fn from_index(i: i32) -> Look {
        match i {
            1 => Look::Words,
            2 => Look::Night,
            _ => Look::Cover,
        }
    }

    pub fn index(self) -> i32 {
        match self {
            Look::Cover => 0,
            Look::Words => 1,
            Look::Night => 2,
        }
    }
}

/// Kartın verisi. Olmayan şey uydurulmaz: kapak ya da dalga yoksa yerleşim ona göre değişir.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Lyrics {
    pub lines: Vec<String>,
    pub title: String,
    pub artist: String,
    pub cover: Option<Arc<Cover>>,
    pub seed: Option<Seed>,
    pub peaks: Vec<u8>,
    /// Seçilen sözlerin şarkıdaki yeri (0..1); yalnız zaman eşli sözde bilinir.
    pub moment: Option<(f32, f32)>,
}

impl Lyrics {
    fn has_wave(&self) -> bool {
        self.peaks.iter().any(|v| *v > 0)
    }

    /// Bu şarkıda seçilebilen görünümler: ne kapak ne dalga varsa "Kapak" anlamsızdır.
    pub fn looks(&self) -> Vec<Look> {
        if self.cover.is_none() && !self.has_wave() {
            vec![Look::Words, Look::Night]
        } else {
            vec![Look::Cover, Look::Words, Look::Night]
        }
    }

    /// İstenen görünüm yoksa ilk uygun olan.
    pub fn usable(&self, look: Look) -> Look {
        let all = self.looks();
        if all.contains(&look) { look } else { all[0] }
    }
}

/// Görselin adım adım küçülen boyları. Her adım metne kalan kutuyu verir; metnin sığdığı ilk
/// adım seçilir, hiçbirinde sığmazsa son adımda metin tam sözcükte kısalır.
fn tiers<T: Copy>(
    measure: &dyn Measure,
    lines: &[String],
    steps: &[T],
    rules: impl Fn(T) -> Rules,
) -> (Fitted, T) {
    let mut last = None;
    for step in steps {
        let r = rules(*step);
        let f = fit(measure, lines, &r);
        if f.fits {
            return (f, *step);
        }
        last = Some((f, r, *step));
    }
    // `steps` her çağrıda sabit ve doludur.
    let (f, r, step) = last.expect("en az bir adım");
    (truncate(measure, f, lines, &r), step)
}

pub fn card(d: &Lyrics, look: Look, format: Format, measure: &dyn Measure) -> Card {
    match d.usable(look) {
        Look::Cover => cover_card(d, format, measure),
        Look::Words => words_card(d, format, measure),
        Look::Night => night_card(d, format, measure),
    }
}

/// Söz kutusu. İki birimlik pay, taslakta kutuya kıl payı sığan satırın yazı tipi farkıyla
/// kırılmasını önler; sağ boşluk yine 26 birimdir.
const TEXT_W: f32 = WIDTH - 2.0 * MARGIN + 2.0;
const CREDIT_W: f32 = 212.0;

fn cover_card(d: &Lyrics, format: Format, measure: &dyn Measure) -> Card {
    let p = Palette::new(d.seed.as_ref(), Mode::Color);
    let height = format.height();
    let (_, below) = format.safe();
    let credit_y = height - below - 38.0;
    let max_px = match d.lines.len() {
        0..=2 => 54.0,
        3 => 38.0,
        _ => 32.0,
    };
    // [en küçük kapak yüksekliği, dalga boyu, en küçük yazı]
    let steps: [(f32, f32, f32); 3] = match format {
        Format::Post => [
            (140.0, 40.0, 19.0),
            (112.0, 32.0, 17.0),
            (112.0, 32.0, 15.0),
        ],
        Format::Story => [
            (236.0, 56.0, 19.0),
            (180.0, 48.0, 17.0),
            (180.0, 48.0, 15.0),
        ],
    };
    let (f, (_, depth, _)) = tiers(measure, &d.lines, &steps, |(least, _, min_px)| Rules {
        min_px,
        max_px,
        weight: BOLD,
        ..Rules::new(TEXT_W, credit_y - 24.0 - least - 16.0)
    });
    let text_y = credit_y - 24.0 - f.height;
    let edge_y = text_y - 16.0 - depth;

    let mut c = Card::new(format, p.ground);
    match &d.cover {
        Some(cover) => {
            let full = edge_y + depth;
            c.items.push(Item::Image {
                x: 0.0,
                y: 0.0,
                w: WIDTH,
                h: if d.has_wave() { full + 1.0 } else { full },
                cover: cover.clone(),
                focus: (0.5, 0.42),
                radius: 0.0,
            });
            if d.has_wave() {
                c.items.push(Item::Fill {
                    path: wave::cut_edge(&d.peaks, WIDTH, edge_y, depth, height, 5.0, 3.0),
                    color: p.ground,
                });
            }
        }
        None => c.items.push(Item::Stroke {
            path: wave::hanging_lines(&d.peaks, 36, 10.0, edge_y + depth, 4.0),
            color: p.accent,
            alpha: 1.0,
            width: 6.0,
            round: false,
        }),
    }
    c.fitted(&f, MARGIN, text_y, p.ink);
    c.credit(&d.title, &d.artist, (MARGIN, credit_y), CREDIT_W, &p);
    c.brand(WIDTH - MARGIN, credit_y + 20.0, &p);
    c
}

fn words_card(d: &Lyrics, format: Format, measure: &dyn Measure) -> Card {
    let p = Palette::new(d.seed.as_ref(), Mode::Color);
    let height = format.height();
    let (above, below) = format.safe();
    let story = format == Format::Story;
    let text_y = above + 38.0 + if story { 30.0 } else { 24.0 };
    let floor = if story { below } else { MARGIN };
    // [bant yüksekliği, en küçük yazı]; dalga yoksa bant da yoktur.
    let steps: &[(f32, f32)] = match (d.has_wave(), format) {
        (false, _) => &[(0.0, 15.0)],
        (true, Format::Post) => &[(112.0, 19.0), (64.0, 15.0)],
        (true, Format::Story) => &[(176.0, 19.0), (120.0, 15.0)],
    };
    let (f, (band, _)) = tiers(measure, &d.lines, steps, |(band, min_px)| {
        let used = if band > 0.0 { band + 14.0 } else { floor };
        Rules {
            min_px,
            weight: BOLD,
            ..Rules::new(TEXT_W, height - used - text_y)
        }
    });

    let mut c = Card::new(format, p.ground);
    c.credit(&d.title, &d.artist, (MARGIN, above - 2.0), CREDIT_W, &p);
    c.brand(WIDTH - MARGIN, above + 2.0, &p);
    if band > 0.0 {
        let y = height - band;
        match &d.cover {
            Some(cover) => {
                c.items.push(Item::Image {
                    x: 0.0,
                    y,
                    w: WIDTH,
                    h: band,
                    cover: cover.clone(),
                    focus: (0.5, 0.45),
                    radius: 0.0,
                });
                // Kapak yalnız çubukların içinden görünür.
                c.items.push(Item::Fill {
                    path: wave::cut_band(&d.peaks, WIDTH, y, band, 10.0, 7.0),
                    color: p.ground,
                });
            }
            None => c.items.push(Item::Stroke {
                path: wave::rising_lines(&d.peaks, 36, 10.0, height, band, 3.0),
                color: p.accent,
                alpha: 1.0,
                width: 7.0,
                round: false,
            }),
        }
    }
    c.fitted(&f, MARGIN, text_y, p.ink);
    c
}

fn night_card(d: &Lyrics, format: Format, measure: &dyn Measure) -> Card {
    let p = Palette::new(d.seed.as_ref(), Mode::Night);
    let height = format.height();
    let (above, below) = format.safe();
    let story = format == Format::Story;
    let max_px = match d.lines.len() {
        0..=1 => 54.0,
        2 => 43.0,
        _ => 34.0,
    };
    // [alt blok, en küçük yazı]
    let steps: [(f32, f32); 2] = if story {
        [(168.0, 19.0), (120.0, 15.0)]
    } else {
        [(124.0, 19.0), (84.0, 15.0)]
    };
    let space = if story { 36.0 } else { 24.0 };
    let (f, (mut block, _)) = tiers(measure, &d.lines, &steps, |(block, min_px)| Rules {
        min_px,
        max_px,
        weight: SEMIBOLD,
        line: 1.2,
        gap: 0.42,
        ..Rules::new(TEXT_W, height - below - block - above - space)
    });
    if block > 100.0 {
        // Boş yer kaldıysa kapak büyür.
        let room = height - below - above - f.height - if story { 36.0 } else { 28.0 };
        block = block.max(room.min(if story { 176.0 } else { 156.0 }));
    }
    let top = height - below - block;

    let mut c = Card::new(format, p.ground);
    c.fitted(&f, MARGIN, above - 4.0, p.ink);
    let x = match &d.cover {
        Some(cover) => {
            c.items.push(Item::Image {
                x: MARGIN,
                y: top,
                w: block,
                h: block,
                cover: cover.clone(),
                focus: (0.5, 0.5),
                radius: 4.0,
            });
            MARGIN + block + 18.0
        }
        None => MARGIN,
    };
    let width = WIDTH - MARGIN - x;
    c.brand(WIDTH - MARGIN, top + 1.0, &p);
    if d.has_wave() {
        let small = block < 110.0;
        let middle = if small {
            top + 31.0
        } else {
            top + block / 2.0 - 2.0
        };
        let half = match (small, &d.cover) {
            (true, _) => 8.0,
            (false, Some(_)) => 18.0,
            (false, None) => 22.0,
        };
        let (rest, lit) = wave::fine_lines(&d.peaks, x, width, middle, half, d.moment);
        c.items.push(Item::Stroke {
            path: rest,
            color: p.secondary,
            alpha: if d.moment.is_some() { 0.62 } else { 1.0 },
            width: 1.4,
            round: false,
        });
        if !lit.is_empty() {
            // Seçilen sözlerin şarkıdaki yeri.
            let color = match &d.seed {
                Some(s) => p.fit(s.accent.unwrap_or(s.ground), 6.0),
                None => p.accent,
            };
            c.items.push(Item::Stroke {
                path: lit,
                color,
                alpha: 1.0,
                width: 2.0,
                round: false,
            });
        }
    }
    c.credit(&d.title, &d.artist, (x, top + block - 37.0), width, &p);
    c
}

/// Seçilen satırların şarkıdaki yeri: ilk satırın başlangıcından son satırın bitişine (0..1).
/// `starts` bütün satırların başlangıcıdır (ms); son satır şarkının sonuna kadar sayılmaz, en
/// çok 8 saniye sürer.
pub fn moment(starts: &[i32], picked: &[usize], duration_ms: i32) -> Option<(f32, f32)> {
    let (first, last) = (*picked.first()?, *picked.last()?);
    if duration_ms <= 0 {
        return None;
    }
    let from = *starts.get(first)?;
    let tail = *starts.get(last)?;
    let to = starts
        .get(last + 1)
        .copied()
        .unwrap_or(duration_ms)
        .min(tail.saturating_add(8000))
        .min(duration_ms);
    let part = |ms: i32| (ms as f32 / duration_ms as f32).clamp(0.0, 1.0);
    (to > from).then(|| (part(from), part(to)))
}

#[cfg(test)]
mod tests {
    use super::super::color;
    use super::super::fit::Average;
    use super::*;

    fn song(lines: &[&str]) -> Lyrics {
        let rgba: Vec<u8> = (0..64 * 64)
            .flat_map(|i| {
                if i % 64 < 40 {
                    [190, 80, 40, 255]
                } else {
                    [20, 60, 70, 255]
                }
            })
            .collect();
        Lyrics {
            lines: lines.iter().map(|s| s.to_string()).collect(),
            title: "Cam Kenarı".into(),
            artist: "Mor Liman".into(),
            seed: color::seed(&rgba, 64, 64),
            cover: Some(Arc::new(Cover {
                width: 64,
                height: 64,
                rgba,
            })),
            peaks: (0..400).map(|i| (40 + i % 200) as u8).collect(),
            moment: Some((0.27, 0.35)),
        }
    }

    const LONG: &str = "Sokak lambaları tek tek sönerken senin mahallenden geçtim yine ve sabaha \
                        kadar hiç durmadan söyledik onu";

    fn every() -> impl Iterator<Item = (Look, Format)> {
        [Look::Cover, Look::Words, Look::Night]
            .into_iter()
            .flat_map(|l| [(l, Format::Post), (l, Format::Story)])
    }

    /// Bütün metinler kartın içinde ve hikâyede güvenli alanın içinde, birbirine binmeden durur.
    fn assert_clean(d: &Lyrics, label: &str) {
        for (look, format) in every() {
            let c = card(d, look, format, &Average);
            let (above, below) = format.safe();
            let mut boxes: Vec<(f32, f32, f32, f32)> = Vec::new();
            for item in &c.items {
                let Item::Text {
                    x,
                    y,
                    h,
                    text,
                    px,
                    w,
                    ..
                } = item
                else {
                    continue;
                };
                let wide = Average.width(text, *px, 650).min(*w);
                assert!(!text.is_empty(), "{label} {look:?} {format:?}: boş satır");
                assert!(
                    *y >= above - 5.0 && y + h <= c.height - below + 5.0,
                    "{label} {look:?} {format:?}: '{text}' {y}+{h} güvenli alanın dışında"
                );
                assert!(x + wide <= WIDTH - MARGIN + 6.0, "{label}: '{text}' taştı");
                for (bx, by, bw, bh) in &boxes {
                    let apart =
                        x + wide <= *bx || bx + bw <= *x || y + h <= by + 0.5 || by + bh <= y + 0.5;
                    assert!(
                        apart,
                        "{label} {look:?} {format:?}: '{text}' başka metne bindi"
                    );
                }
                boxes.push((*x, *y, wide, *h));
            }
        }
    }

    #[test]
    fn every_length_fits_without_overlaps() {
        assert_clean(&song(&["Gel"]), "tek sözcük");
        assert_clean(&song(&["Işığı açık bırak"]), "1 satır");
        assert_clean(
            &song(&[
                "Işığı açık bırak",
                "Belki bu gece dönerim",
                "Belki yol uzar",
            ]),
            "3 satır",
        );
        assert_clean(&song(&[LONG]), "1 uzun");
        assert_clean(&song(&[LONG; 3]), "3 uzun");
        assert_clean(&song(&[LONG; 5]), "5 uzun");
        assert_clean(
            &song(&["Donaudampfschifffahrtsgesellschaftskapitänsmütze"]),
            "dev sözcük",
        );
    }

    #[test]
    fn missing_cover_or_wave_never_leaves_a_fake_picture() {
        let full = song(&["Işığı açık bırak"]);
        let no_cover = Lyrics {
            cover: None,
            seed: None,
            ..full.clone()
        };
        let no_wave = Lyrics {
            peaks: Vec::new(),
            ..full.clone()
        };
        let bare = Lyrics {
            cover: None,
            seed: None,
            peaks: vec![0; 400],
            ..full.clone()
        };
        for (d, name) in [
            (&no_cover, "kapaksız"),
            (&no_wave, "dalgasız"),
            (&bare, "ikisi de yok"),
        ] {
            assert_clean(d, name);
        }
        let count = |d: &Lyrics, l, f: fn(&Item) -> bool| {
            card(d, l, Format::Post, &Average)
                .items
                .iter()
                .filter(|i| f(i))
                .count()
        };
        let image = |i: &Item| matches!(i, Item::Image { .. });
        let drawn = |i: &Item| matches!(i, Item::Fill { .. } | Item::Stroke { .. });
        for look in [Look::Cover, Look::Words, Look::Night] {
            assert_eq!(count(&no_cover, look, image), 0);
            assert!(
                count(&no_cover, look, drawn) > 0,
                "dalga kapağın yerini tutar"
            );
            assert_eq!(count(&no_wave, look, drawn), 0, "{look:?}: sahte dalga");
        }
        // Dalgasız "Söz" görünümünde bant da kapak da yoktur.
        assert_eq!(count(&no_wave, Look::Words, image), 0);
        assert_eq!(count(&no_wave, Look::Cover, image), 1);
        // İkisi de yoksa "Kapak" seçilemez.
        assert_eq!(bare.looks(), [Look::Words, Look::Night]);
        assert_eq!(bare.usable(Look::Cover), Look::Words);
        assert_eq!(bare.usable(Look::Night), Look::Night);
    }

    #[test]
    fn the_picture_never_shrinks_below_its_floor() {
        for format in [Format::Post, Format::Story] {
            let (cover_floor, block_floor) = match format {
                Format::Post => (112.0, 84.0),
                Format::Story => (180.0, 120.0),
            };
            let d = song(&[LONG; 5]);
            let height = |look| {
                card(&d, look, format, &Average)
                    .items
                    .iter()
                    .find_map(|i| match i {
                        Item::Image { h, .. } => Some(*h),
                        _ => None,
                    })
            };
            assert!(height(Look::Cover).unwrap() >= cover_floor);
            assert!(height(Look::Night).unwrap() >= block_floor);
        }
    }

    #[test]
    fn the_moment_covers_the_picked_lines() {
        let starts = [0, 10_000, 14_000, 18_000, 60_000];
        assert_eq!(moment(&starts, &[1, 2], 100_000), Some((0.10, 0.18)));
        // Son satırdan sonra uzun boşluk varsa en çok 8 saniye sayılır.
        assert_eq!(moment(&starts, &[3], 100_000), Some((0.18, 0.26)));
        assert_eq!(moment(&starts, &[4], 64_000), Some((0.9375, 1.0)));
        assert_eq!(moment(&starts, &[], 100_000), None);
        assert_eq!(moment(&starts, &[9], 100_000), None);
        assert_eq!(moment(&starts, &[1], 0), None);
        assert_eq!(moment(&[], &[0], 100_000), None);
    }

    #[test]
    fn indexes_round_trip() {
        for l in [Look::Cover, Look::Words, Look::Night] {
            assert_eq!(Look::from_index(l.index()), l);
        }
        for f in [Format::Post, Format::Story] {
            assert_eq!(Format::from_index(f.index()), f);
        }
        assert_eq!(Look::from_index(-7), Look::Cover);
    }
}
