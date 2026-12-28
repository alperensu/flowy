//! Şarkı, liste, hafta ve ay kartları. Hepsinin tek görünümü vardır.

use std::fmt::Write as _;

use super::color::{Mode, Palette, Rgb, contrast, to_rgb};
use super::draw::{Align, BOLD, Card, Format, Item, MARGIN, SEMIBOLD, WIDTH};
use super::fit::{Fitted, Measure, Rules, fit, truncate};
use super::trace::{THICKEST, Trace, reference};
use super::wave;
use super::when::{self, Date};
use super::year::{AHEAD, Picture, Song, big_number};

/// Söz kartındaki gibi iki birim pay (yazı tipi farkı satırı kırmasın).
const TEXT_W: f32 = WIDTH - 2.0 * MARGIN + 2.0;
const CREDIT_W: f32 = 212.0;
/// Listede en çok bu kadar dilim çizilir.
pub const MAX_SLICES: usize = 64;

/// Kapağın içinden göründüğü çubuk zeminden ayrışıyor mu; ayrışmıyorsa düz renkle dolar.
pub fn shows_through(picture: &Picture, p: &Palette) -> bool {
    picture.cover.is_some()
        && picture
            .seed
            .is_some_and(|s| contrast(to_rgb(s.mean), p.ground) >= 1.7)
}

/// Kapağın yerini tutan düz renk.
pub fn plain(p: &Palette) -> Rgb {
    if p.accent == p.ink {
        p.secondary
    } else {
        p.accent
    }
}

fn title(measure: &dyn Measure, text: &str) -> Fitted {
    let rules = Rules {
        max_px: 48.0,
        weight: BOLD,
        ..Rules::new(TEXT_W, 110.0)
    };
    let lines = [text.to_string()];
    let f = fit(measure, &lines, &rules);
    if f.fits {
        f
    } else {
        truncate(measure, f, &lines, &rules)
    }
}

fn clock(seconds: u64) -> String {
    let (h, m, s) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// Şarkı kartı: söz kartının "Kapak" görünümü, sözün yerinde şarkının adı.
pub fn song(s: &Song, format: Format, measure: &dyn Measure) -> Card {
    let p = Palette::new(s.picture.seed.as_ref(), Mode::Color);
    let height = format.height();
    let foot = height - format.safe().1 - 16.0;
    let f = title(measure, &s.title);
    let top = foot - 18.0 - 26.0 - f.height - 4.0;
    let depth = if format == Format::Story { 72.0 } else { 52.0 };
    let edge = top - 18.0 - depth;
    let has_wave = s.peaks.iter().any(|v| *v > 0);

    let mut c = Card::new(format, p.ground);
    if let Some(cover) = &s.picture.cover {
        c.items.push(Item::Image {
            x: 0.0,
            y: 0.0,
            w: WIDTH,
            h: edge + depth + if has_wave { 1.0 } else { 0.0 },
            cover: cover.clone(),
            focus: (0.5, 0.42),
            radius: 0.0,
        });
        if has_wave {
            c.items.push(Item::Fill {
                path: wave::cut_edge(&s.peaks, WIDTH, edge, depth, height, 5.0, 3.0),
                color: p.ground,
            });
        }
    } else if has_wave {
        c.items.push(Item::Stroke {
            path: wave::hanging_lines(&s.peaks, 36, 10.0, edge + depth, 4.0),
            color: p.accent,
            alpha: 1.0,
            width: 6.0,
            round: false,
        });
    }
    c.fitted(&f, MARGIN - 1.0, top, p.ink);
    let under = (MARGIN, top + f.height + 3.0);
    c.text(&s.artist, under, TEXT_W, 17.0, 400, 1.3, p.secondary);
    if s.seconds > 0 {
        let at = (MARGIN, foot - 1.0);
        c.text(&clock(s.seconds), at, 120.0, 13.0, 400, 1.3, p.secondary);
    }
    c.brand(WIDTH - MARGIN, foot, &p);
    c
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Slice {
    pub picture: Picture,
    pub seconds: u64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct List {
    pub name: String,
    /// Listenin gerçek şarkı sayısı ve süresi (dilimler [`MAX_SLICES`] ile sınırlıdır).
    pub songs: u64,
    pub seconds: u64,
    pub slices: Vec<Slice>,
}

impl List {
    /// "28 şarkı, 1 sa 52 dk"
    pub fn summary(&self) -> String {
        let songs = when::songs(self.songs);
        if self.seconds == 0 {
            return songs;
        }
        format!("{songs}, {}", when::length((self.seconds / 60).max(1)))
    }
}

/// Liste kartı ("raf"): her şarkı kapağından bir dilim, genişliği süresi kadar.
pub fn list(d: &List, format: Format, measure: &dyn Measure) -> Card {
    let slices = &d.slices[..d.slices.len().min(MAX_SLICES)];
    let first = slices.iter().find_map(|s| s.picture.seed.as_ref());
    let p = Palette::new(first, Mode::Color);
    let foot = format.height() - format.safe().1 - 16.0;
    let f = title(measure, &d.name);
    let top = foot - 18.0 - 26.0 - f.height - 4.0;
    let shelf = top - 22.0;

    // Süresi bilinmeyen şarkı ortalama genişlikte durur.
    let known: Vec<f32> = slices
        .iter()
        .filter(|s| s.seconds > 0)
        .map(|s| s.seconds as f32)
        .collect();
    let usual = if known.is_empty() {
        1.0
    } else {
        known.iter().sum::<f32>() / known.len() as f32
    };
    let length = |s: &Slice| match s.seconds {
        0 => usual,
        n => n as f32,
    };
    let total: f32 = slices.iter().map(length).sum();
    let gap = 1.5;
    let room = WIDTH - gap * slices.len().saturating_sub(1) as f32;
    let mut c = Card::new(format, p.ground);
    let mut x = 0.0;
    for (i, s) in slices.iter().enumerate() {
        let w = room * length(s) / total;
        c.items.push(match &s.picture.cover {
            Some(cover) => Item::Image {
                x,
                y: 0.0,
                w,
                h: shelf,
                cover: cover.clone(),
                focus: ((20 + (i * 29) % 60) as f32 / 100.0, 0.5),
                radius: 0.0,
            },
            None => Item::Box {
                x,
                y: 0.0,
                w,
                h: shelf,
                color: p.secondary,
                radius: 0.0,
            },
        });
        x += w + gap;
    }
    c.fitted(&f, MARGIN - 1.0, top, p.ink);
    let under = (MARGIN, top + f.height + 3.0);
    c.text(&d.summary(), under, TEXT_W, 17.0, 400, 1.3, p.secondary);
    c.brand(WIDTH - MARGIN, foot, &p);
    c
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Week {
    pub from: Date,
    pub to: Date,
    /// Pazartesiden pazara dakikalar; yaşanmamış gün `None`.
    pub minutes: [Option<u32>; 7],
    pub song: Option<Song>,
}

impl Week {
    pub fn total(&self) -> u64 {
        self.minutes.iter().flatten().map(|m| u64::from(*m)).sum()
    }
}

/// Hafta kartı: yedi çubuk, içlerinden haftanın şarkısının kapağı görünür.
pub fn week(d: &Week, format: Format, measure: &dyn Measure) -> Card {
    let picture = d
        .song
        .as_ref()
        .map(|s| s.picture.clone())
        .unwrap_or_default();
    let p = Palette::new(picture.seed.as_ref(), Mode::Night);
    let height = format.height();
    let (above, below) = format.safe();
    let width = WIDTH - 2.0 * MARGIN;
    let mut c = Card::new(format, p.ground);
    let head = (MARGIN, above - 3.0);
    let range = when::span(d.from, d.to);
    c.text(&range, head, width, 15.0, SEMIBOLD, 1.3, p.secondary);
    let rules = Rules {
        max_px: 48.0,
        weight: BOLD,
        ..Rules::new(TEXT_W, 70.0)
    };
    let f = fit(measure, &[when::length(d.total())], &rules);
    c.fitted(&f, MARGIN - 1.0, above + 18.0, p.ink);

    let top = above + 18.0 + f.height + 36.0;
    let credit = height - below - 38.0;
    let tall = credit - 46.0 - top;
    let base = top + tall;
    let most = d.minutes.iter().flatten().copied().max().unwrap_or(0);
    let step = (width + 6.0) / 7.0;
    let bar = step - 6.0;
    let left = |i: usize| MARGIN + i as f32 * step;
    let rise = |m: u32| match m {
        0 => 2.0,
        m => (tall * m as f32 / most as f32).max(4.0),
    };
    c.items.push(match &picture.cover {
        Some(cover) if shows_through(&picture, &p) => Item::Image {
            x: MARGIN,
            y: top,
            w: width,
            h: tall,
            cover: cover.clone(),
            focus: (0.5, 0.5),
            radius: 0.0,
        },
        _ => Item::Box {
            x: MARGIN,
            y: top,
            w: width,
            h: tall,
            color: plain(&p),
            radius: 0.0,
        },
    });
    let mut mask = format!("M{:.2} {:.2}V{:.2}", MARGIN - 1.0, top - 1.0, base + 1.0);
    let mut caps = String::new();
    for (i, m) in d.minutes.iter().enumerate() {
        // Yaşanmamış gün, boş gün gibi çizilmez.
        let Some(m) = m else { continue };
        let (x, y) = (left(i), base - rise(*m));
        let _ = write!(mask, "H{x:.2}V{y:.2}H{:.2}V{:.2}", x + bar, base + 1.0);
        let _ = write!(caps, "M{x:.2} {:.2}H{:.2}", y + 1.0, x + bar);
    }
    let _ = write!(mask, "H{:.2}V{:.2}Z", WIDTH - MARGIN + 1.0, top - 1.0);
    c.items.push(Item::Fill {
        path: mask,
        color: p.ground,
    });
    c.items.push(Item::Stroke {
        path: caps,
        color: p.secondary,
        alpha: 1.0,
        width: 2.0,
        round: false,
    });
    let longest = d.minutes.iter().position(|m| most > 0 && *m == Some(most));
    for i in 0..7 {
        let (weight, color) = if longest == Some(i) {
            (BOLD, p.ink)
        } else {
            (400, p.secondary)
        };
        let at = (left(i), base + 7.0);
        c.text(&when::weekday(i), at, bar + 5.0, 12.0, weight, 1.3, color);
    }
    if let Some(i) = longest {
        let y = base - rise(most) - 20.0;
        let (x, align) = if i > 3 {
            (left(i) + bar - 160.0, Align::Right)
        } else {
            (left(i), Align::Left)
        };
        let text = when::length(u64::from(most));
        c.aligned(&text, (x, y), 160.0, 13.0, SEMIBOLD, 1.3, p.ink, align);
    }
    if let Some(s) = &d.song {
        c.credit(&s.title, &s.artist, (MARGIN, credit), CREDIT_W, &p);
    }
    c.brand(WIDTH - MARGIN, credit + 20.0, &p);
    c
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Month {
    pub year: i32,
    /// 0 ocak.
    pub month: usize,
    /// Ayın bütün günleri.
    pub minutes: Vec<u32>,
    /// Bugünün (geçmiş ayda son günün) sırası.
    pub today: usize,
    pub song: Option<Song>,
}

impl Month {
    pub fn total(&self) -> u64 {
        self.minutes.iter().map(|m| u64::from(*m)).sum()
    }
}

/// Ay kartı: yılın iziyle aynı yol, 28–31 kalın çizgi; içlerinden ayın şarkısının kapağı görünür.
pub fn month(d: &Month, format: Format, measure: &dyn Measure) -> Card {
    let picture = d
        .song
        .as_ref()
        .map(|s| s.picture.clone())
        .unwrap_or_default();
    let p = Palette::new(picture.seed.as_ref(), Mode::Night);
    let height = format.height();
    let (above, below) = format.safe();
    let (top, tall, text_y) = if format == Format::Story {
        (above - 6.0, 256.0, 368.0)
    } else {
        (22.0, 246.0, 280.0)
    };
    let area = (MARGIN - 4.0, top, WIDTH - 2.0 * MARGIN + 8.0, tall);
    let laid = Trace::new().lay(&d.minutes, &[], reference(&d.minutes), area);
    let mut c = Card::new(format, p.ground);
    let stroke = |path, color, width, round| Item::Stroke {
        path,
        color,
        alpha: 1.0,
        width,
        round,
    };
    let through = picture
        .cover
        .as_ref()
        .filter(|_| shows_through(&picture, &p));
    if let Some(cover) = through {
        c.items.push(Item::Image {
            x: laid.x,
            y: laid.y,
            w: laid.width,
            h: laid.height,
            cover: cover.clone(),
            focus: (0.5, 0.5),
            radius: 0.0,
        });
        c.items.push(Item::Fill {
            path: laid.holes(THICKEST * laid.step),
            color: p.ground,
        });
    }
    // Ay sürüyorsa kalan günler, boş gün sanılmasın diye soluk yoldadır.
    if d.today + 1 < d.minutes.len() {
        let path = laid.ahead(d.today);
        c.items.push(stroke(path, p.faint, AHEAD * laid.k, true));
    }
    if through.is_none() {
        let path = laid.spine(Some(d.today));
        c.items.push(stroke(path, p.faint, 2.0 * laid.k, true));
        c.items.push(stroke(
            laid.month(0),
            plain(&p),
            THICKEST * laid.step,
            false,
        ));
    }
    let name = when::month_year(d.month, d.year);
    let w = WIDTH - 2.0 * MARGIN;
    big_number(&mut c, measure, &p, &name, d.total(), (MARGIN, text_y), w);
    let credit = height - below - 38.0;
    if let Some(s) = &d.song {
        c.credit(&s.title, &s.artist, (MARGIN, credit), CREDIT_W, &p);
    }
    c.brand(WIDTH - MARGIN, credit + 20.0, &p);
    c
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::super::draw::Cover;
    use super::super::fit::Average;
    use super::super::trace::struck_text;
    use super::*;

    fn picture(rgb: [u8; 3]) -> Picture {
        let rgba = (0..64 * 64).flat_map(|_| [rgb[0], rgb[1], rgb[2], 255]);
        Picture::new(Some(Arc::new(Cover {
            width: 64,
            height: 64,
            rgba: rgba.collect(),
        })))
    }

    fn a_song(title: &str, picture: Picture) -> Song {
        Song {
            title: title.into(),
            artist: "Mor Liman".into(),
            picture,
            peaks: vec![90; 400],
            seconds: 222,
            ..Song::default()
        }
    }

    fn assert_clean(c: &Card, format: Format, label: &str) {
        let (above, below) = format.safe();
        for i in &c.items {
            if let Item::Text {
                x,
                y,
                w,
                h,
                text,
                px,
                align,
                ..
            } = i
            {
                let wide = Average.width(text, *px, 700).min(*w);
                assert!(
                    *align != Align::Left || x + wide <= WIDTH - MARGIN + 6.0,
                    "{label}: {text}"
                );
                assert!(
                    *y >= above - 5.0 && y + h <= c.height - below + 5.0,
                    "{label}: '{text}' {y}+{h}"
                );
            }
        }
    }

    const LONG: &str = "Pazar sabahı kimse uyanmadan önce mutfakta çalanlar ve geri kalan bütün \
                        şarkılar, eski kasetlerden toplanmış uzun mu uzun bir liste adı";

    #[test]
    fn every_card_keeps_its_texts_inside() {
        for format in [Format::Post, Format::Story] {
            for name in [
                "Gel",
                "Yağmurlu Pazar",
                LONG,
                "Donaudampfschifffahrtsgesellschaft",
            ] {
                for pic in [picture([200, 80, 40]), Picture::default()] {
                    let s = a_song(name, pic.clone());
                    assert_clean(&song(&s, format, &Average), format, name);
                    let l = List {
                        name: name.into(),
                        songs: 1200,
                        seconds: 300_000,
                        slices: vec![
                            Slice {
                                picture: pic,
                                seconds: 200
                            };
                            70
                        ],
                    };
                    let c = list(&l, format, &Average);
                    assert_clean(&c, format, name);
                    let slices = c
                        .items
                        .iter()
                        .filter(|i| matches!(i, Item::Image { .. } | Item::Box { .. }));
                    assert_eq!(slices.count(), MAX_SLICES);
                }
            }
        }
    }

    #[test]
    fn list_slices_follow_the_song_lengths() {
        let slice = |seconds| Slice {
            picture: Picture::default(),
            seconds,
        };
        let d = List {
            name: "Üç Şarkı".into(),
            songs: 3,
            seconds: 720,
            slices: vec![slice(100), slice(300), slice(0)],
        };
        assert_eq!(d.summary(), "3 şarkı, 12 dk");
        let widths: Vec<f32> = list(&d, Format::Post, &Average)
            .items
            .iter()
            .filter_map(|i| match i {
                Item::Box { w, .. } => Some(*w),
                _ => None,
            })
            .collect();
        assert!((widths[1] / widths[0] - 3.0).abs() < 0.01);
        assert!(
            (widths[2] / widths[0] - 2.0).abs() < 0.01,
            "süresi bilinmeyen ortalama genişlikte"
        );
        assert!((widths.iter().sum::<f32>() + 3.0 - WIDTH).abs() < 0.01);
    }

    #[test]
    fn a_week_in_progress_has_no_bars_for_the_future() {
        let mut d = Week {
            from: Date { month: 11, day: 21 },
            to: Date { month: 11, day: 27 },
            minutes: [Some(40), Some(0), Some(90), None, None, None, None],
            song: Some(a_song("İki Balık", picture([30, 120, 130]))),
        };
        let bars = |d: &Week| {
            let c = week(d, Format::Post, &Average);
            assert_clean(&c, Format::Post, "hafta");
            c.items
                .iter()
                .find_map(|i| match i {
                    Item::Stroke { path, .. } => Some(path.matches('M').count()),
                    _ => None,
                })
                .unwrap()
        };
        assert_eq!(bars(&d), 3);
        // Hiç dinlenmeyen haftada da çökmez.
        d.minutes = [Some(0); 7];
        d.song = None;
        assert_eq!(bars(&d), 7);
    }

    #[test]
    fn a_cover_close_to_the_ground_is_replaced_by_a_plain_color() {
        let p = |pic: &Picture| Palette::new(pic.seed.as_ref(), Mode::Night);
        let (dark, bright) = (picture([12, 14, 18]), picture([210, 90, 60]));
        assert!(!shows_through(&dark, &p(&dark)));
        assert!(shows_through(&bright, &p(&bright)));
        let none = Picture::default();
        assert!(!shows_through(&none, &p(&none)));
        for (pic, images) in [(dark, 0), (bright, 1)] {
            let d = Month {
                year: 2026,
                month: 1,
                minutes: (0..28).map(|i| i * 5).collect(),
                today: 27,
                song: Some(a_song("Gölgede Yer Var", pic)),
            };
            let c = month(&d, Format::Post, &Average);
            assert_clean(&c, Format::Post, "ay");
            let n = c.items.iter().filter(|i| matches!(i, Item::Image { .. }));
            assert_eq!(n.count(), images);
        }
    }

    /// 28–31 günlük ay, yarım ay ve neredeyse boş ay: yazılar içeride, izin dışında.
    #[test]
    fn the_month_card_keeps_its_texts_off_the_trace() {
        for days in 28..=31 {
            for (today, every) in [(days - 1, 1), (11, 1), (days - 1, 13)] {
                let minutes = (0..days).map(|i| {
                    let on = i <= today && i % every == 0;
                    u32::from(on) * 1300
                });
                let d = Month {
                    year: 2026,
                    month: 11,
                    minutes: minutes.collect(),
                    today,
                    song: Some(a_song(LONG, Picture::default())),
                };
                for format in [Format::Post, Format::Story] {
                    let c = month(&d, format, &Average);
                    let label = format!("{days} gün, bugün {today}");
                    assert_clean(&c, format, &label);
                    assert_eq!(struck_text(&c, &Average), None, "{label} {format:?}");
                }
            }
        }
    }
}
