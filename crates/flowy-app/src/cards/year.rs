//! Yıl kartı: üstte yılın izi, altında toplam, en altta en çok çalan şarkı ve sanatçı. Üç
//! görünümü (Gece, Renk, Kâğıt) yalnız renk ayırır.

use std::sync::Arc;

use super::color::{Mode, Palette, Rgb, Seed};
use super::draw::{BOLD, Card, Cover, Format, Item, MARGIN, SEMIBOLD, WIDTH};
use super::fit::{Measure, Rules, fit};
use super::trace::{Laid, Trace, reference};
use super::when::{self, Date};
use crate::i18n::{t, tf};

/// Bir şarkının ya da sanatçının kapağı ve ondan çıkan renk; ikisi birlikte var ya da yoktur.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Picture {
    pub cover: Option<Arc<Cover>>,
    pub seed: Option<Seed>,
}

impl Picture {
    /// Rengi okunamayan (boş) görüntü kapak sayılmaz.
    pub fn new(cover: Option<Arc<Cover>>) -> Picture {
        let seed = cover
            .as_ref()
            .and_then(|c| super::color::seed(&c.rgba, c.width as usize, c.height as usize));
        Picture {
            cover: cover.filter(|_| seed.is_some()),
            seed,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Song {
    pub title: String,
    pub artist: String,
    pub picture: Picture,
    pub peaks: Vec<u8>,
    pub plays: u64,
    pub minutes: u64,
    pub seconds: u64,
}

/// Bir yılın günleri. Gelecek günler `minutes`'ta sıfırdır ama `today`'den sonra oldukları için
/// "dinlenmeyen gün" sayılmaz.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Days {
    pub year: i32,
    /// Yılın bütün günleri (365 ya da 366).
    pub minutes: Vec<u32>,
    /// Bugünün (geçmiş yılda son günün) sırası.
    pub today: usize,
    pub listened: u32,
}

impl Days {
    pub fn date(&self, mut i: usize) -> Date {
        for month in 0..12 {
            let n = when::month_days(self.year, month) as usize;
            if i < n {
                return Date {
                    month,
                    day: i as u32 + 1,
                };
            }
            i -= n;
        }
        Date { month: 11, day: 31 }
    }

    pub fn months(&self) -> Vec<usize> {
        (0..12)
            .flat_map(|m| std::iter::repeat_n(m, when::month_days(self.year, m) as usize))
            .collect()
    }

    /// 60 günden az dinleyende omurga belirginleşir, çizgiler kalınlaşır.
    pub fn sparse(&self) -> bool {
        self.listened < 60
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Year {
    pub days: Days,
    pub total_minutes: u64,
    /// Ayın en çok dinlenen sanatçısının rengi.
    pub month_seeds: [Option<Seed>; 12],
    pub song: Option<Song>,
    /// En çok dinlenen sanatçının adı.
    pub artist: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Look {
    Night,
    Color,
    Paper,
}

impl Look {
    pub const ALL: [Look; 3] = [Look::Night, Look::Color, Look::Paper];

    pub fn from_index(i: i32) -> Look {
        match i {
            1 => Look::Color,
            2 => Look::Paper,
            _ => Look::Night,
        }
    }

    pub fn index(self) -> i32 {
        self as i32
    }

    fn mode(self) -> Mode {
        match self {
            Look::Night => Mode::Night,
            Look::Color => Mode::Color,
            Look::Paper => Mode::Paper,
        }
    }
}

/// Bir ayın rengi: tohumun zemini renkliyse o, değilse vurgusu. Kapak yoksa kartın vurgusu.
pub fn month_color(p: &Palette, seed: Option<&Seed>) -> Rgb {
    seed.map_or(p.accent, |s| {
        let c = match s.accent {
            Some(a) if s.ground[1] < 0.05 => a,
            _ => s.ground,
        };
        p.fit(c, 3.2)
    })
}

/// Yaşanmamış günlerin yolunun kalınlığı (işaret ızgarasında).
pub(super) const AHEAD: f32 = 1.6;

/// İzin bütün yolları: gelecek günler, omurga ve on iki ay (dinlenmeyen ay boş yol verir).
pub fn trace_items(laid: &Laid, days: &Days, p: &Palette, seeds: &[Option<Seed>; 12]) -> Vec<Item> {
    let sparse = days.sparse();
    let stroke = |path, color, width| Item::Stroke {
        path,
        color,
        alpha: 1.0,
        width,
        round: true,
    };
    let (spine_color, spine, day) = if sparse {
        (p.secondary, 4.4, 1.5)
    } else {
        (p.faint, 2.0, 0.6)
    };
    let mut items = vec![
        stroke(laid.ahead(days.today), p.faint, AHEAD * laid.k),
        stroke(laid.spine(Some(days.today)), spine_color, spine * laid.k),
    ];
    for (month, seed) in seeds.iter().enumerate() {
        let color = month_color(p, seed.as_ref());
        items.push(stroke(laid.month(month), color, day * laid.step));
    }
    items
}

pub fn lay(days: &Days, area: (f32, f32, f32, f32)) -> Laid {
    Trace::new().lay(
        &days.minutes,
        &days.months(),
        reference(&days.minutes),
        area,
    )
}

pub fn palette(d: &Year, look: Look) -> Palette {
    let seed = d.song.as_ref().and_then(|s| s.picture.seed.as_ref());
    Palette::new(seed, look.mode())
}

pub fn card(d: &Year, look: Look, format: Format, measure: &dyn Measure) -> Card {
    let p = palette(d, look);
    let height = format.height();
    let (above, below) = format.safe();
    let story = format == Format::Story;
    let mut c = Card::new(format, p.ground);
    // İz işaretin oranındadır (yatık): kartın üstünü boydan boya alır, yazılar altındadır.
    let (top, tall, y) = if story {
        (above - 6.0, 256.0, 350.0)
    } else {
        (22.0, 246.0, 280.0)
    };
    let area = (MARGIN - 4.0, top, WIDTH - 2.0 * MARGIN + 8.0, tall);
    let laid = lay(&d.days, area);
    c.items = trace_items(&laid, &d.days, &p, &d.month_seeds);

    let (x, w) = (MARGIN, WIDTH - 2.0 * MARGIN);
    let year = d.days.year.to_string();
    let bottom = big_number(&mut c, measure, &p, &year, d.total_minutes, (x, y), w);
    let song = d.song.as_ref().map_or("", |s| s.title.as_str());
    let artist = d.artist.as_deref().unwrap_or("");
    let mut fact = |label: &str, value: &str, (x, y): (f32, f32), w: f32| {
        if value.is_empty() {
            return false;
        }
        let (drop, px) = if story { (15.0, 15.0) } else { (16.0, 14.0) };
        c.text(label, (x, y), w, 12.0, 400, 1.3, p.secondary);
        c.text(value, (x, y + drop), w, px, BOLD, 1.3, p.ink);
        true
    };
    if story {
        let mut y = bottom + 24.0;
        if fact(t("En çok çalan şarkı"), song, (x, y), w) {
            y += 46.0;
        }
        fact(t("En çok çalan sanatçı"), artist, (x, y), w);
        c.brand(WIDTH - MARGIN, height - below - 16.0, &p);
    } else {
        let y = height - below - 36.0;
        fact(t("Şarkı"), song, (MARGIN, y), 112.0);
        fact(t("Sanatçı"), artist, (MARGIN + 124.0, y), 104.0);
        c.brand(WIDTH - MARGIN, y + 18.0, &p);
    }
    c
}

/// İzin altındaki blok: başlık, altında büyük toplam ve aynı satırda birimi. Sayının alt kenarını
/// döner.
pub(super) fn big_number(
    c: &mut Card,
    measure: &dyn Measure,
    p: &Palette,
    title: &str,
    minutes: u64,
    (x, y): (f32, f32),
    w: f32,
) -> f32 {
    let (number, unit) = when::total_parts(minutes);
    const UNIT: f32 = 20.0;
    // Birim sayının sağında, aynı taban çizgisinde; sayı ona yer bırakarak sığar.
    let unit_w = measure.width(&unit, UNIT, SEMIBOLD) * 1.06 + 2.0;
    let rules = Rules {
        weight: BOLD,
        ..Rules::new(w - unit_w - 10.0, 80.0)
    };
    let f = fit(measure, std::slice::from_ref(&number), &rules);
    c.text(title, (x, y), w, 15.0, SEMIBOLD, 1.3, p.secondary);
    c.fitted(&f, x - 2.0, y + 18.0, p.ink);
    let number_w = measure.width(&number, f.px, f.weight);
    // Satır kutusunun ortasından taban çizgisine uzaklık yazı boyunun yaklaşık %35'idir.
    let middle = y + 18.0 + f.line_height / 2.0 + 0.35 * (f.px - UNIT);
    let at = (x + number_w + 6.0, middle - UNIT * 0.65);
    c.text(&unit, at, unit_w, UNIT, SEMIBOLD, 1.3, p.ink);
    y + 18.0 + f.height
}

/// Yılın metin hâli.
pub fn share_text(d: &Year) -> String {
    let mut parts = vec![tf(
        "{year}: {total}, {days}.",
        &[
            ("year", &d.days.year),
            ("total", &when::total(d.total_minutes).1),
            ("days", &when::days(u64::from(d.days.listened))),
        ],
    )];
    if let Some(s) = &d.song {
        let song = if s.artist.is_empty() {
            s.title.clone()
        } else {
            format!("{} ({})", s.title, s.artist)
        };
        parts.push(tf("En çok çalan şarkı: {song}.", &[("song", &song)]));
    }
    if let Some(a) = &d.artist {
        parts.push(tf("En çok çalan sanatçı: {artist}.", &[("artist", a)]));
    }
    parts.push("Flowy".into());
    parts.join(" ")
}

#[cfg(test)]
mod tests {
    use super::super::fit::Average;
    use super::super::trace::struck_text;
    use super::*;

    fn year(total: u64, listened: u32, today: usize) -> Year {
        let minutes: Vec<u32> = (0..365u32)
            .map(|i| {
                let on = i * listened / 365 != (i + 1) * listened / 365;
                if on && i as usize <= today {
                    5 + (i * 37) % 190
                } else {
                    0
                }
            })
            .collect();
        Year {
            days: Days {
                year: 2026,
                minutes,
                today,
                listened,
            },
            total_minutes: total,
            song: Some(Song {
                title: "Donnerstagnachmittagsregen über der alten Brücke (Akustikversion)".into(),
                artist: "Mor Liman".into(),
                ..Song::default()
            }),
            artist: Some("Уличные музыканты старого города и друзья".into()),
            ..Year::default()
        }
    }

    #[test]
    fn dates_follow_the_calendar_of_the_year() {
        let d = Days {
            year: 2028,
            ..Days::default()
        };
        assert_eq!(d.months().len(), 366);
        assert_eq!(d.date(59), Date { month: 1, day: 29 });
        assert_eq!(d.date(365), Date { month: 11, day: 31 });
        let d = Days { year: 2026, ..d };
        assert_eq!(d.date(59), Date { month: 2, day: 1 });
        assert_eq!(d.date(72), Date { month: 2, day: 14 });
    }

    /// Metinler kartın içinde ve birbirine binmeden durur.
    #[test]
    fn texts_stay_clear_of_each_other_and_the_edges() {
        // Her gün dolu, sıradan ve neredeyse boş yıl.
        let years = [
            (75, 3, 356),
            (520, 12, 356),
            (10_440, 280, 356),
            (63_540, 280, 180),
            (525_600, 365, 364),
        ];
        for (total, listened, today) in years {
            for format in [Format::Post, Format::Story] {
                let c = card(&year(total, listened, today), Look::Night, format, &Average);
                assert_eq!(struck_text(&c, &Average), None, "{total} {format:?}");
                let (above, below) = format.safe();
                let mut seen: Vec<(f32, f32, f32, f32)> = Vec::new();
                for i in &c.items {
                    let Item::Text {
                        x,
                        y,
                        w,
                        h,
                        text,
                        px,
                        ..
                    } = i
                    else {
                        continue;
                    };
                    let wide = Average.width(text, *px, 700).min(*w);
                    assert!(x + wide <= WIDTH - MARGIN + 6.0, "{total}: {text}");
                    assert!(
                        *y >= above - 5.0 && y + h <= c.height - below + 5.0,
                        "{text}"
                    );
                    for (a, b, u, v) in &seen {
                        let apart =
                            x + wide <= *a || a + u <= *x || y + h <= b + 4.0 || b + v <= y + 4.0;
                        assert!(apart, "{total} {format:?}: '{text}' başka metne bindi");
                    }
                    seen.push((*x, *y, wide, *h));
                }
            }
        }
    }

    #[test]
    fn sparse_and_unfinished_years_are_drawn_honestly() {
        let widths = |d: &Year| -> Vec<f32> {
            card(d, Look::Night, Format::Post, &Average)
                .items
                .iter()
                .filter_map(|i| match i {
                    Item::Stroke { width, .. } => Some(*width),
                    _ => None,
                })
                .collect()
        };
        let (few, many) = (widths(&year(530, 12, 356)), widths(&year(9000, 280, 356)));
        assert!(few[1] > many[1] * 2.0, "omurga belirgin");
        assert!(few[2] > many[2] * 2.0, "çizgiler kalın");
        // Temmuz ortasından sonrası yaşanmadı: o aylarda çizgi yok, soluk yol var.
        let c = card(&year(5000, 200, 195), Look::Paper, Format::Story, &Average);
        let paths: Vec<&String> = c
            .items
            .iter()
            .filter_map(|i| match i {
                Item::Stroke { path, .. } => Some(path),
                _ => None,
            })
            .collect();
        assert_eq!(paths.len(), 14);
        assert!(paths[0].len() > 500 && !paths[8].is_empty());
        assert!(paths[9..].iter().all(|p| p.is_empty()));
    }

    #[test]
    fn text_share_is_the_agreed_sentence() {
        let mut d = year(10_440, 286, 356);
        d.song.as_mut().unwrap().title = "Cam Kenarı".into();
        d.artist = Some("Göl Saati".into());
        assert_eq!(
            share_text(&d),
            "2026: 174 saat, 286 gün. En çok çalan şarkı: Cam Kenarı (Mor Liman). \
             En çok çalan sanatçı: Göl Saati. Flowy"
        );
        d.song = None;
        d.artist = None;
        assert_eq!(share_text(&d), "2026: 174 saat, 286 gün. Flowy");
    }
}
