//! Yılın özeti: slaytların yerleşimi ve hareketi (`DESIGN.md` bölüm 6 ve 7). Her slayt bir
//! sahnedir ([`Scene`]): telefon düzeni tam ekran, geniş düzen iki sütundur. Düğmeler, ilerleme
//! çubuğu ve kapatma arayüzdedir (`ui/pages/year_story.slint`).

use std::fmt::Write as _;

use super::color::{Lch, Mode, Palette, Rgb, Seed, to_rgb};
use super::draw::{Align, BOLD, Card, Format, Item, SEMIBOLD, WIDTH};
use super::fit::{Fitted, Measure, Rules, fit, set, truncate};
use super::motion::{Grow, Motion, Play, Scene, Shape};
use super::share::{plain, shows_through};
use super::trace::{Laid, line};
use super::wave;
use super::when::{self, Date};
use super::year::{self, AHEAD, Look, Picture, Song, Year, lay, month_color, trace_items};
use crate::i18n::{t, tf, tn};

/// Özetin başladığı dinleme (dakika). Sınırı depo uygular (`YearSummary::insufficient_data`);
/// burada yalnız cümlede geçer, `cards_ctl` testi ikisini bir tutar.
pub const MIN_MINUTES: u64 = 60;
/// Yılın izi slaytında çizimin süresi.
const DRAW: f32 = 2600.0;
/// Sayılan çizgilerin ve üst üste kapakların üst sınırı.
const MAX_MARKS: u64 = 320;
const MAX_COVERS: u64 = 40;
/// Tekrar günü slaytı için en az çalma, seri slaytı için en az gün.
const REPEAT_FLOOR: u64 = 5;
const STREAK_FLOOR: usize = 3;

/// Slaytın çizildiği alan (birim). Telefonda ekranın kendisi, geniş düzende panel.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stage {
    pub w: f32,
    pub h: f32,
    pub wide: bool,
    /// İlerleme çubuğunun yeri.
    pub top: f32,
    /// İçeriğin altındaki pay.
    pub bottom: f32,
}

impl Stage {
    /// Pencere alanından (mantıksal piksel) sahne ve ölçeği. `above` ve `below` sistem çubukları.
    pub fn new(width: f32, height: f32, above: f32, below: f32) -> (Stage, f32) {
        let wide = width >= 640.0 && width > height * 0.9;
        let ratio = |w: f32, h: f32| (width / w).min(height / h);
        let k = if wide {
            ratio(964.0, 692.0).clamp(0.4, 1.6)
        } else {
            // Büyük telefonda ölçü aynı kalır, boş yer genişler; küçükte sığana dek küçülür.
            match ratio(390.0, 844.0) {
                k if k > 1.25 => k.min(1.8),
                _ => ratio(340.0, 700.0).min(1.0),
            }
        };
        let (w, h) = (width / k, height / k);
        let stage = if wide {
            Stage {
                w,
                h,
                wide,
                top: 24.0 + above / k,
                bottom: 40.0 + below / k,
            }
        } else {
            Stage {
                w,
                h,
                wide,
                top: (above / k + 10.0).max(20.0),
                bottom: (below / k + 20.0).max(44.0),
            }
        };
        (stage, k)
    }

    /// Kenar boşluğu.
    pub fn margin(&self) -> f32 {
        if self.wide { 40.0 } else { 24.0 }
    }

    pub fn foot(&self) -> f32 {
        self.h - self.bottom
    }

    fn text_w(&self) -> f32 {
        if self.wide { 360.0 } else { self.w - 48.0 }
    }

    /// İçeriğin üst kenarı.
    fn head(&self) -> f32 {
        self.top + 68.0
    }

    /// Resmin solu ve sağı.
    fn picture_x(&self) -> (f32, f32) {
        let left = if self.wide { 440.0 } else { 24.0 };
        (left, self.w - self.margin())
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Artist {
    pub name: String,
    pub picture: Picture,
    /// Dinlemenin yüzdesi.
    pub share: u64,
    /// Birinci olduğu aylar.
    pub months: [bool; 12],
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Repeat {
    pub song: Song,
    pub date: Date,
    /// O gün içindeki toplam çalma; art arda olduğu anlamına gelmez.
    pub plays: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Profile {
    Night(u64),
    Morning(u64),
    Weekend(u64),
    Balanced,
    Explorer {
        artists: u64,
        new_artists: u64,
    },
    Loyal {
        percent: u64,
        artist: String,
        picture: Picture,
    },
    Repeater {
        track: String,
        plays: u64,
        picture: Picture,
    },
}

impl Profile {
    fn title(&self) -> &'static str {
        match self {
            Profile::Night(_) => t("Gece Kuşu"),
            Profile::Morning(_) => t("Sabahçı"),
            Profile::Weekend(_) => t("Hafta Sonu Dinleyicisi"),
            Profile::Balanced => t("Dengeli Dinleyici"),
            Profile::Explorer { .. } => t("Kâşif"),
            Profile::Loyal { .. } => t("Sadık Hayran"),
            Profile::Repeater { .. } => t("Tekrarcı"),
        }
    }

    fn sentence(&self) -> String {
        match self {
            Profile::Night(percent) => tf(
                "Dinlemelerinin %{percent} kadarı gece 22.00 ile 04.00 arasında geçti.",
                &[("percent", percent)],
            ),
            Profile::Morning(percent) => tf(
                "Dinlemelerinin %{percent} kadarı sabah 05.00 ile 10.00 arasında geçti.",
                &[("percent", percent)],
            ),
            Profile::Weekend(percent) => tf(
                "Dinlemelerinin %{percent} kadarı cumartesi ve pazar günlerine denk geldi.",
                &[("percent", percent)],
            ),
            Profile::Balanced => {
                t("Dinlemelerin güne, haftaya ve sanatçılara dengeli yayılıyor.").to_owned()
            }
            Profile::Explorer {
                artists,
                new_artists,
            } => tf(
                "Bu yıl dinlediğin {artists} sanatçıdan {new_artists} tanesini ilk kez keşfettin.",
                &[
                    ("artists", &when::number(*artists)),
                    ("new_artists", &when::number(*new_artists)),
                ],
            ),
            Profile::Loyal {
                percent, artist, ..
            } => tf(
                "Dinlemelerinin %{percent} kadarı {artist} ile geçti.",
                &[("percent", percent), ("artist", artist)],
            ),
            Profile::Repeater { track, plays, .. } => tf(
                "“{track}” şarkısını {plays} kez dinledin.",
                &[("track", track), ("plays", &when::number(*plays))],
            ),
        }
    }
}

/// Hikâyenin bütün verisi.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Story {
    pub year: Year,
    pub month_minutes: [u64; 12],
    pub artist: Option<Artist>,
    pub five: Vec<Song>,
    pub repeat: Option<Repeat>,
    /// En uzun serinin ilk ve son günü (yılın günü).
    pub streak: Option<(usize, usize)>,
    /// En çok dinlenen gün ve dakikası.
    pub top_day: Option<(usize, u64)>,
    pub profile: Option<Profile>,
    /// Dakikalar: haftanın günü (0 pazartesi) ve saat.
    pub heat: [[u32; 24]; 7],
    /// Özet için sayılan dinleme (dakika); 60'ın altında hikâye başlamaz.
    pub counted_minutes: u64,
    pub short: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Total,
    Trace,
    Song,
    Artist,
    Five,
    Repeat,
    Streak,
    Profile,
    End,
    /// Veri yetmiyor.
    Short,
}

impl Story {
    fn has_month_colors(&self) -> bool {
        self.year.month_seeds.iter().any(Option::is_some)
    }

    /// Verisi olan slaytlar, sırayla.
    pub fn slides(&self) -> Vec<Kind> {
        if self.short {
            return vec![Kind::Short];
        }
        let repeat = self
            .repeat
            .as_ref()
            .is_some_and(|r| r.plays >= REPEAT_FLOOR);
        let streak = self
            .streak
            .is_some_and(|(a, b)| b >= a && b - a + 1 >= STREAK_FLOOR);
        [
            (Kind::Total, true),
            (Kind::Trace, true),
            (Kind::Song, self.year.song.is_some()),
            (Kind::Artist, self.artist.is_some()),
            (Kind::Five, self.five.len() >= 3),
            (Kind::Repeat, repeat),
            (Kind::Streak, !repeat && streak),
            (Kind::Profile, self.profile.is_some()),
            (Kind::End, true),
        ]
        .into_iter()
        .filter_map(|(k, on)| on.then_some(k))
        .collect()
    }
}

/// Metin satırı: boy (34 ve üstü sığana dek küçülür), ton, üstündeki boşluk.
struct Row {
    text: String,
    px: f32,
    dim: bool,
    gap: f32,
    count: Option<Play>,
}

fn row(text: impl Into<String>, px: f32, gap: f32) -> Row {
    Row {
        text: text.into(),
        px,
        dim: false,
        gap,
        count: None,
    }
}

fn dim(text: impl Into<String>, px: f32, gap: f32) -> Row {
    Row {
        dim: true,
        ..row(text, px, gap)
    }
}

/// Alt alta dizilmiş metinler.
struct Block {
    height: f32,
    rows: Vec<(f32, Fitted, Row)>,
}

struct Build<'a> {
    stage: Stage,
    measure: &'a dyn Measure,
    p: Palette,
    card: Card,
    motions: Vec<Motion>,
    /// Kademeli gelen metin satırı sayısı.
    spoken: usize,
}

impl<'a> Build<'a> {
    fn new(stage: Stage, p: Palette, measure: &'a dyn Measure) -> Build<'a> {
        Build {
            stage,
            measure,
            p,
            card: Card {
                width: stage.w,
                height: stage.h,
                ground: p.ground,
                items: Vec::new(),
            },
            motions: Vec::new(),
            spoken: 0,
        }
    }

    fn push(&mut self, item: Item, play: Play) {
        self.push_with(
            item,
            Motion {
                play,
                ..Motion::default()
            },
        );
    }

    fn push_with(&mut self, item: Item, motion: Motion) {
        self.card.items.push(item);
        self.motions.push(motion);
    }

    fn fading(&mut self, item: Item, at: f32, over: f32) {
        self.push_with(
            item,
            Motion {
                fade: Some((at, over, 0.0)),
                ..Motion::default()
            },
        );
    }

    /// `at` ms'de belirmeye başlayan çizgiler; boş yol eklenmez.
    fn reveal(&mut self, path: String, color: Rgb, alpha: f32, width: f32, round: bool, at: f32) {
        if path.is_empty() {
            return;
        }
        let item = Item::Stroke {
            path,
            color,
            alpha,
            width,
            round,
        };
        self.fading(item, at, if at > 0.0 { 400.0 } else { 200.0 });
    }

    fn stroke(&mut self, path: String, color: Rgb, width: f32, round: bool, play: Play) {
        self.push(
            Item::Stroke {
                path,
                color,
                alpha: 1.0,
                width,
                round,
            },
            play,
        );
    }

    fn block(&self, width: f32, rows: Vec<Row>) -> Block {
        let mut height = 0.0;
        let rows = rows
            .into_iter()
            .map(|r| {
                let big = r.px >= 26.0;
                let weight = if big { BOLD } else { 400 };
                let f = if r.px >= 34.0 {
                    let rules = Rules {
                        max_px: r.px,
                        min_px: 24.0,
                        weight,
                        line: 1.1,
                        ..Rules::new(width, r.px * 1.1 * 3.2)
                    };
                    let lines = [r.text.clone()];
                    let f = fit(self.measure, &lines, &rules);
                    if f.fits {
                        f
                    } else {
                        truncate(self.measure, f, &lines, &rules)
                    }
                } else {
                    let line = if big { 1.1 } else { 1.36 };
                    set(self.measure, &r.text, r.px, weight, width, line)
                };
                let y = height + r.gap;
                height = y + f.height;
                (y, f, r)
            })
            .collect();
        Block { height, rows }
    }

    /// Bloğu yerleştirir; satır satır belirir. `x` metnin solu, `y` bloğun üstüdür.
    fn write(&mut self, b: Block, x: f32, y: f32) {
        for (top, f, r) in b.rows {
            let mut at = y + top;
            let fade = Some((self.spoken as f32 * 60.0, 300.0, 12.0));
            self.spoken += 1;
            for line in f.lines.iter().flatten() {
                // Sayı yalnız geçtiği satırda sayar.
                let play = match &r.count {
                    Some(Play::Count { to, .. }) if line.contains(&when::number(*to)) => {
                        r.count.clone().unwrap_or_default()
                    }
                    _ => Play::Still,
                };
                self.push_with(
                    Item::Text {
                        x,
                        y: at,
                        w: self.stage.w - x,
                        h: f.line_height,
                        text: line.clone(),
                        px: f.px,
                        weight: f.weight,
                        color: if r.dim { self.p.secondary } else { self.p.ink },
                        display: f.px >= 20.0,
                        align: Align::Left,
                    },
                    Motion { fade, play },
                );
                at += f.line_height;
            }
        }
    }

    /// Telefonda üste, geniş düzende sol alta yaslı metin. Resmin üst kenarını döner.
    fn header(&mut self, rows: Vec<Row>, gap: f32) -> f32 {
        let s = self.stage;
        let b = self.block(s.text_w(), rows);
        let height = b.height;
        if s.wide {
            self.write(b, s.margin(), s.foot() - height);
            s.head()
        } else {
            self.write(b, s.margin(), s.head());
            s.head() + height + gap
        }
    }

    fn label(&mut self, text: &str, at: (f32, f32), w: f32, on: bool, align: Align) {
        let (weight, color) = if on {
            (BOLD, self.p.ink)
        } else {
            (400, self.p.secondary)
        };
        self.card
            .aligned(text, at, w, 12.0, weight, 1.3, color, align);
        self.motions.push(Motion::default());
    }

    fn finish(self) -> Scene {
        Scene {
            length: self.motions.iter().map(Motion::end).fold(0.0, f32::max),
            card: self.card,
            motions: self.motions,
        }
    }
}

pub fn scene(d: &Story, kind: Kind, stage: Stage, measure: &dyn Measure) -> Scene {
    let build = |p: Palette| Build::new(stage, p, measure);
    let top_seed = d.year.song.as_ref().and_then(|s| s.picture.seed.as_ref());
    let artist_seed = d.artist.as_ref().and_then(|a| a.picture.seed.as_ref());
    // Komşu slaytların zemini ayrışsın diye sıradaki şarkıların kapakları kullanılır.
    let five = |i: usize| {
        d.five
            .get(i)
            .and_then(|s| s.picture.seed.as_ref())
            .or(top_seed)
    };
    let night = |s: Option<&Seed>| Palette::new(s, Mode::Night);
    let color = |s: Option<&Seed>| Palette::new(s, Mode::Color);
    match kind {
        Kind::Total => total(d, build(night(five(4)))),
        Kind::Trace => trace(d, build(year::palette(&d.year, Look::Night))),
        Kind::Song => song(d, build(color(top_seed))),
        Kind::Artist => artist(d, build(night(artist_seed))),
        Kind::Five => best_five(d, build(color(five(2)))),
        Kind::Repeat => {
            let seed = d.repeat.as_ref().and_then(|r| r.song.picture.seed.as_ref());
            repeat(d, build(color(seed)))
        }
        Kind::Streak => streak(d, build(night(five(1)))),
        Kind::Profile => profile(d, build(night(profile_seed(d))), &five),
        Kind::End => end(d, build(year::palette(&d.year, Look::Night))),
        Kind::Short => short(d, build(night(None))),
    }
}

/// Toplam süreyi çizen birim: çizginin dakikası, sıradaki çizgi sayısı ve açıklaması.
fn unit(minutes: u64) -> (u64, usize, &'static str) {
    if minutes < 24 * 60 {
        (5, 12, t("Her çizgi beş dakika, her sıra bir saat."))
    } else if minutes <= 336 * 60 {
        (60, 24, t("Her çizgi bir saat, her sıra bir gün."))
    } else {
        (
            24 * 60,
            7,
            t("Her çizgi 24 saatlik müzik, her sıra bir hafta."),
        )
    }
}

fn total(d: &Story, mut b: Build) -> Scene {
    const FILL: f32 = 1400.0;
    let s = b.stage;
    let (n, text) = when::total(d.year.total_minutes);
    let listened = d.year.days.listened as usize;
    let (each, per_row, note) = unit(d.year.total_minutes);
    // Hiçbir ayın kapağı yoksa çizgiler tek renktir.
    let note = if d.has_month_colors() {
        format!("{note} {}", t("Renkler aylardan geliyor."))
    } else {
        note.to_string()
    };
    let mut headline = row(text, 60.0, 2.0);
    headline.count = Some(Play::Count {
        to: n,
        over: FILL,
        linear: false,
    });
    let y0 = b.header(
        vec![
            dim(d.year.days.year.to_string(), 20.0, 0.0),
            headline,
            row(tn("müzik dinledin. {n} güne yayıldı.", listened), 20.0, 6.0),
            dim(note, 15.0, 14.0),
        ],
        36.0,
    );
    // Ayların payı toplamdan sırayla kesilir: yuvarlama hatası birikmez.
    let mut marks: Vec<usize> = Vec::new();
    let mut sum = 0;
    for (m, minutes) in d.month_minutes.iter().enumerate() {
        sum += minutes;
        marks.resize(((sum + each / 2) / each) as usize, m);
    }
    if marks.is_empty() {
        marks.push(d.month_minutes.iter().position(|m| *m > 0).unwrap_or(0));
    }
    let (x0, x1) = s.picture_x();
    let rows = marks.len().div_ceil(per_row);
    let sh = ((s.foot() - y0) / rows as f32).min(96.0);
    let step = (x1 - x0) / per_row as f32;
    let tall = (sh - 7.0).max(sh * 0.45);
    let count = marks.len() as f32;
    for (month, seed) in d.year.month_seeds.iter().enumerate() {
        let list: Vec<Grow> = marks
            .iter()
            .enumerate()
            .filter(|(_, m)| **m == month)
            .map(|(i, _)| {
                let x = x0 + (i % per_row) as f32 * step + step * 0.25;
                let y = y0 + (i / per_row) as f32 * sh + 2.0;
                Grow {
                    root: (x, y),
                    a: (x, y),
                    b: (x, y + tall),
                    at: (FILL - 160.0) * i as f32 / count,
                }
            })
            .collect();
        if !list.is_empty() {
            let color = month_color(&b.p, seed.as_ref());
            let width: f32 = if s.wide { 7.0 } else { 5.0 };
            lines(&mut b, list, 160.0, color, width.min(tall), true);
        }
    }
    b.finish()
}

fn lines(b: &mut Build, list: Vec<Grow>, over: f32, color: Rgb, width: f32, round: bool) {
    let mut path = String::new();
    for g in &list {
        line(&mut path, g.a, g.b);
    }
    b.stroke(path, color, width, round, Play::Lines { list, over });
}

fn trace(d: &Story, mut b: Build) -> Scene {
    let s = b.stage;
    let days = &d.year.days;
    let colors = if d.has_month_colors() {
        t("Her ayın rengi, o ay en çok dinlediğin sanatçının kapağından geliyor.")
    } else {
        ""
    };
    let top = d.top_day.filter(|(i, _)| *i < days.minutes.len());
    let said = top.map(|(day, minutes)| [when::date(days.date(day)), when::length(minutes)]);
    let words = |note: Option<&[String; 2]>| {
        let line = if s.wide {
            t("Her çizgi bir gün; uzadıkça o gün daha çok dinlemişsin. Boş yerler sessiz günler.")
        } else {
            t("Her çizgi bir gün. Uzadıkça daha çok dinlemişsin.")
        };
        let title = if s.wide { 48.0 } else { 38.0 };
        let mut rows = vec![row(t("Yılın izi"), title, 0.0), row(line, 17.0, 10.0)];
        rows.extend(note.map(|[day, length]| {
            let text = tf(
                "En uzun günün: {day}, {length}.",
                &[("day", day), ("length", length)],
            );
            row(text, 17.0, 8.0)
        }));
        if !colors.is_empty() {
            rows.push(dim(colors, 15.0, 14.0));
        }
        rows
    };
    let text_w = if s.wide { 320.0 } else { s.text_w() };
    // İz, telefonda metnin üstünde kalan yerin, geniş düzende sağ sütunun ortasındadır.
    let place = |text: &Block| {
        let y = s.foot() - text.height;
        if s.wide {
            let area = (454.0, s.head() + 16.0, s.w - 500.0, s.h - s.head() - 60.0);
            (y, area, (400.0, s.top, s.w - 14.0, s.h - 14.0))
        } else {
            let top = s.head() + 20.0;
            let area = (28.0, top, s.w - 56.0, (y - 40.0 - top).max(60.0));
            (y, area, (14.0, s.head() - 20.0, s.w - 14.0, y - 10.0))
        }
    };
    let mut text = b.block(text_w, words(None));
    let (mut text_y, mut area, mut room) = place(&text);
    let mut laid = lay(days, area);
    let main = top
        .zip(said.as_ref())
        .and_then(|((day, _), said)| beside(&b, &laid, day, said, (10.0, 13.0), room, &[]));
    if let (None, Some(said)) = (&main, &said) {
        // Günün yanında yazıya yer yok: en uzun gün metinde söylenir.
        text = b.block(text_w, words(Some(said)));
        (text_y, area, room) = place(&text);
        laid = lay(days, area);
    }
    let on = days.today.max(1) as f32;
    for (i, item) in trace_items(&laid, days, &b.p, &d.year.month_seeds)
        .into_iter()
        .enumerate()
    {
        match i {
            0 => b.fading(item, DRAW, 250.0),
            1 => b.push(item, Play::Draw { over: DRAW }),
            _ => {
                let list: Vec<Grow> = laid
                    .days
                    .iter()
                    .enumerate()
                    .filter(|(_, x)| x.month == i - 2 && x.listened)
                    .map(|(n, x)| Grow {
                        root: x.at,
                        a: x.outer,
                        b: x.inner,
                        at: DRAW * n as f32 / on,
                    })
                    .collect();
                if !list.is_empty() {
                    b.push(item, Play::Lines { list, over: 90.0 });
                }
            }
        }
    }

    // En uzun günün etiketi kendi ayının adını zaten söyler.
    let named = main.is_some();
    let mut taken: Vec<Label> = main.into_iter().collect();
    for (i, month) in [(3, 0), (105, 3), (196, 6), (288, 9)] {
        if !named || top.is_none_or(|(day, _)| day.abs_diff(i) > 18) {
            let text = [when::month_short(month)];
            taken.extend(beside(&b, &laid, i, &text, (13.0, 12.0), room, &taken));
        }
    }
    for l in taken {
        let main = l.px == 13.0;
        let line = l.at.3 / l.text.len() as f32;
        for (i, t) in l.text.into_iter().enumerate() {
            let item = Item::Text {
                x: l.at.0,
                y: l.at.1 + line * i as f32,
                w: l.at.2,
                h: line,
                text: t,
                px: l.px,
                weight: SEMIBOLD,
                color: if main { b.p.ink } else { b.p.secondary },
                display: false,
                align: l.align,
            };
            if main {
                b.fading(item, DRAW, 250.0);
            } else {
                b.push(item, Play::Still);
            }
        }
    }
    b.write(text, s.margin(), text_y);
    b.finish()
}

/// Günün yanındaki etiket: kutusu (x, y, en, boy) ve satırları.
struct Label {
    at: (f32, f32, f32, f32),
    text: Vec<String>,
    px: f32,
    align: Align,
}

/// Günün yanında ize, `taken` etiketlerine ve `room` (sol, üst, sağ, alt) kenarlarına değmeyen
/// yer: önce izin ucu (gün uçtaysa), sonra kıvrımın dışı, sonra içi. Yer yoksa `None`.
fn beside(
    b: &Build,
    l: &Laid,
    day: usize,
    text: &[String],
    (away, px): (f32, f32),
    room: (f32, f32, f32, f32),
    taken: &[Label],
) -> Option<Label> {
    let d = l.days.get(day)?;
    let (n, line) = (d.normal, px * 1.25);
    let tall = line * text.len() as f32;
    let wide = text
        .iter()
        .map(|t| b.measure.width(t, px, SEMIBOLD) * 1.06 + 2.0)
        .fold(0.0, f32::max);
    let tip = l.tip(day).map(|t| (t, away + 4.0));
    let around = [n, (-n.0, -n.1)].map(|n| (n, l.reach() + away));
    for (n, from) in tip.into_iter().chain(around) {
        for more in [0.0, 6.0, 12.0] {
            // İki satırlık etiket yukarıda ve aşağıda çizgilere binmesin.
            let reach = from + more + (tall - line) / 2.0 * n.1.abs();
            let (x, y) = (d.at.0 + n.0 * reach, d.at.1 + n.1 * reach);
            let (left, align) = if n.0 < -0.5 {
                (x - wide, Align::Right)
            } else if n.0 > 0.5 {
                (x, Align::Left)
            } else {
                (x - wide / 2.0, Align::Center)
            };
            let left = left.min(room.2 - wide).max(room.0);
            let at = (left, y - tall / 2.0, wide, tall);
            let apart = |o: &Label| {
                let (x, y, w, h) = o.at;
                at.0 + at.2 + 6.0 <= x
                    || x + w + 6.0 <= at.0
                    || at.1 + at.3 + 4.0 <= y
                    || y + h + 4.0 <= at.1
            };
            if at.1 >= room.1
                && at.1 + tall <= room.3
                && at.0 + wide <= room.2 + 0.01
                && l.clear(at, 3.0)
                && taken.iter().all(apart)
            {
                return Some(Label {
                    at,
                    text: text.to_vec(),
                    px,
                    align,
                });
            }
        }
    }
    None
}

fn song(d: &Story, mut b: Build) -> Scene {
    let Some(song) = &d.year.song else {
        return b.finish();
    };
    let s = b.stage;
    let mut rows = vec![
        dim(t("En çok bunu çaldın"), 17.0, 0.0),
        row(&song.title, 54.0, 4.0),
    ];
    if !song.artist.is_empty() {
        rows.push(row(&song.artist, 20.0, 4.0));
    }
    rows.push(dim(
        tf(
            "{times}, toplam {length}",
            &[
                ("times", &when::times(song.plays)),
                ("length", &when::length(song.minutes)),
            ],
        ),
        15.0,
        16.0,
    ));
    let text = b.block(s.text_w(), rows);
    let text_y = s.foot() - text.height;
    let has_wave = song.peaks.iter().any(|v| *v > 0);
    let depth = if s.wide { 72.0 } else { 64.0 };
    let (step, bar) = if s.wide { (6.0, 3.6) } else { (5.0, 3.0) };
    let n = (if s.wide { s.h } else { s.w } / step).round() as usize;
    let sizes: Vec<f32> = wave::buckets(&song.peaks, n)
        .into_iter()
        .map(|v| (depth * v).max(2.0))
        .collect();
    let at = (0..n).map(|i| i as f32 * 6.0).collect();
    // Telefonda dalganın başladığı yükseklik, geniş düzende sol kenarı.
    let edge = if s.wide {
        440.0 + depth - 10.0
    } else {
        text_y - 28.0 - depth
    };
    if let Some(cover) = &song.picture.cover {
        let (x, y, w, h, focus) = if s.wide {
            let x = if has_wave { 430.0 } else { edge };
            (x, 0.0, s.w - x, s.h, (0.6, 0.5))
        } else {
            let over = if has_wave { 1.0 } else { 0.0 };
            (0.0, 0.0, s.w, edge + depth + over, (0.5, 0.4))
        };
        b.push(
            Item::Image {
                x,
                y,
                w,
                h,
                cover: cover.clone(),
                focus,
                radius: 0.0,
            },
            Play::Still,
        );
        if has_wave {
            let shape = if s.wide {
                Shape::Side {
                    height: s.h,
                    edge,
                    step,
                    bar,
                }
            } else {
                Shape::Edge {
                    width: s.w,
                    edge,
                    bottom: s.h,
                    step,
                    bar,
                }
            };
            bars(&mut b, shape, sizes, at, 700.0, None);
        }
        // Kapağın üstündeki düğmeler okunsun.
        let color = if b.p.light {
            b.p.ground
        } else {
            Palette::new(song.picture.seed.as_ref(), Mode::Night).ground
        };
        let (x, h) = if s.wide {
            (500.0, 110.0)
        } else {
            (0.0, s.top + 94.0)
        };
        b.push(
            Item::Shade {
                x,
                y: 0.0,
                w: s.w - x,
                h,
                color,
            },
            Play::Still,
        );
    } else if has_wave {
        // Kapaksız şarkıda dalganın kendisi resimdir.
        let accent = b.p.accent;
        let (x0, x1) = s.picture_x();
        let (n, middle, half) = if s.wide {
            (54, s.h / 2.0, 150.0)
        } else {
            let top = s.head();
            let room = text_y - 40.0 - top;
            (40, top + room / 2.0, room / 2.0)
        };
        let step = (x1 - x0) / n as f32;
        let list = wave::buckets(&song.peaks, n)
            .into_iter()
            .enumerate()
            .map(|(i, v)| {
                let x = x0 + (i as f32 + 0.5) * step;
                let h = (half * v).max(2.0);
                Grow {
                    root: (x, middle),
                    a: (x, middle - h),
                    b: (x, middle + h),
                    at: i as f32 * 6.0,
                }
            })
            .collect();
        lines(&mut b, list, 700.0, accent, step * 0.6, false);
    }
    b.write(text, s.margin(), text_y);
    b.finish()
}

/// Çubuklu levha (`cap` yoksa zemin renginde dolu, varsa o renkte çizgi).
fn bars(b: &mut Build, shape: Shape, sizes: Vec<f32>, at: Vec<f32>, over: f32, cap: Option<Rgb>) {
    let path = shape.path(&sizes);
    let play = Play::Bars {
        shape,
        sizes,
        at,
        over,
    };
    match cap {
        Some(color) => b.stroke(path, color, 2.0, false, play),
        None => {
            let color = b.p.ground;
            b.push(Item::Fill { path, color }, play);
        }
    }
}

fn artist(d: &Story, mut b: Build) -> Scene {
    let Some(a) = &d.artist else {
        return b.finish();
    };
    let s = b.stage;
    let mut rows = vec![
        dim(t("En çok dinlediğin sanatçı"), 17.0, 0.0),
        row(&a.name, 54.0, 4.0),
    ];
    if a.share > 0 {
        let share = tf(
            "Dinlemenin %{percent} kadarı onunla geçti.",
            &[("percent", &a.share)],
        );
        rows.push(row(when::keep_percent(&share), 20.0, 6.0));
    }
    let through = shows_through(&a.picture, &b.p);
    let first = a.months.iter().filter(|m| **m).count();
    let bars_note = match (first, through) {
        (0, _) => t("Çubuklar aylık dinlemen."),
        (_, true) => t("Çubuklar aylık dinlemen; resim görünen aylar onun."),
        (_, false) => t("Çubuklar aylık dinlemen; renkli aylar onun."),
    };
    rows.push(dim(
        if first > 0 {
            format!("{} {bars_note}", tn("{n} ay boyunca ilk sıradaydı.", first))
        } else {
            bars_note.to_string()
        },
        15.0,
        14.0,
    ));
    let y0 = b.header(rows, 40.0);

    let (x0, x1) = s.picture_x();
    let base = s.foot() - 22.0;
    let tall = base - y0;
    let step = (x1 - x0 + 5.0) / 12.0;
    let bar = step - 5.0;
    let most = d.month_minutes.iter().copied().max().unwrap_or(0).max(1);
    // Yaşanmamış ayın çubuğu yoktur; dinlenmeyen ay ince bir iz bırakır.
    let now = d.year.days.date(d.year.days.today).month;
    let of = |own: bool| -> (Vec<f32>, Vec<f32>) {
        (0..12)
            .filter(|m| a.months[*m] == own && *m <= now)
            .map(|m| {
                let h = tall * d.month_minutes[m] as f32 / most as f32;
                (x0 + m as f32 * step, h.max(3.0))
            })
            .unzip()
    };
    let delays = |n: usize, from: usize| (0..n).map(|i| (from + i) as f32 * 40.0).collect();
    let (others, other_sizes) = of(false);
    let (own, own_sizes) = of(true);
    let waited = others.len();
    if !own.is_empty() {
        let area = |cover| Item::Image {
            x: x0,
            y: y0,
            w: x1 - x0,
            h: tall,
            cover,
            focus: (0.5, 0.5),
            radius: 0.0,
        };
        let item = match &a.picture.cover {
            Some(cover) if through => area(cover.clone()),
            _ => Item::Box {
                x: x0,
                y: y0,
                w: x1 - x0,
                h: tall,
                color: plain(&b.p),
                radius: 0.0,
            },
        };
        b.push(item, Play::Still);
        let shape = Shape::Rise {
            left: own.clone(),
            bar,
            x: (x0, x1),
            top: y0,
            base,
        };
        let at = delays(own.len(), waited);
        bars(&mut b, shape, own_sizes.clone(), at, 500.0, None);
        let shape = Shape::Caps {
            left: own.clone(),
            bar,
            base,
        };
        let at = delays(own.len(), waited);
        let color = b.p.secondary;
        bars(&mut b, shape, own_sizes, at, 500.0, Some(color));
    }
    if !others.is_empty() {
        let shape = Shape::Bars {
            left: others,
            bar,
            base,
        };
        let path = shape.path(&other_sizes);
        let color = b.p.faint;
        let play = Play::Bars {
            shape,
            sizes: other_sizes,
            at: delays(waited, 0),
            over: 500.0,
        };
        b.push(Item::Fill { path, color }, play);
    }
    for (m, own) in a.months.iter().enumerate() {
        let x = x0 + m as f32 * step;
        if s.wide {
            let at = (x, base + 5.0);
            b.label(&when::month_short(m), at, step, *own, Align::Left);
        } else {
            let at = (x - 4.0, base + 5.0);
            let w = bar + 8.0;
            b.label(&when::month_letter(m), at, w, *own, Align::Center);
        }
    }
    b.finish()
}

fn best_five(d: &Story, mut b: Build) -> Scene {
    let s = b.stage;
    let title = if s.wide { 48.0 } else { 38.0 };
    let name = match d.five.len() {
        5 => t("Yılın beş şarkısı").to_string(),
        n => tn("Yılın {n} şarkısı", n),
    };
    let rows = vec![
        row(name, title, 0.0),
        dim(t("Şeridin boyu, kaç kez çaldığın kadar."), 15.0, 8.0),
    ];
    let y0 = b.header(rows, 26.0) - if s.wide { 2.0 } else { 0.0 };
    let (x0, text_x) = if s.wide { (440.0, 440.0) } else { (0.0, 24.0) };
    let width = s.w - x0 - s.margin();
    let n = d.five.len() as f32;
    let (names, gap) = (42.0, if s.wide { 12.0 } else { 14.0 });
    // Beşten az şarkıda şeritler kocaman olmasın.
    let one = ((s.foot() - y0 - n * names - (n - 1.0) * gap) / (1.7 + n - 1.0)).min(90.0);
    let most = d.five.iter().map(|s| s.plays).max().unwrap_or(0).max(1) as f32;
    let mut y = y0;
    for (i, song) in d.five.iter().enumerate() {
        let h = one * if i == 0 { 1.7 } else { 1.0 };
        let w = (width * song.plays as f32 / most).max(4.0);
        let play = Play::Wipe {
            at: (d.five.len() - 1 - i) as f32 * 90.0,
            over: 450.0,
        };
        match &song.picture.cover {
            Some(cover) => b.push(
                Item::Image {
                    x: x0,
                    y,
                    w,
                    h,
                    cover: cover.clone(),
                    focus: (0.5, 0.45),
                    radius: 0.0,
                },
                play,
            ),
            None => {
                let color = b.p.secondary;
                b.push(
                    Item::Box {
                        x: x0,
                        y,
                        w,
                        h,
                        color,
                        radius: 0.0,
                    },
                    Play::Still,
                );
            }
        }
        let (ink, soft) = (b.p.ink, b.p.secondary);
        let right = s.w - s.margin();
        let count = when::times(song.plays);
        let taken = b.measure.width(&count, 15.0, SEMIBOLD) * 1.08 + 4.0;
        let room = right - text_x - taken - 12.0;
        b.card.text(
            &song.title,
            (text_x, y + h + 4.0),
            room,
            15.0,
            BOLD,
            1.3,
            ink,
        );
        b.card.text(
            &song.artist,
            (text_x, y + h + 22.0),
            room,
            13.0,
            400,
            1.3,
            soft,
        );
        b.card.aligned(
            &count,
            (right - taken, y + h + 4.0),
            taken,
            15.0,
            SEMIBOLD,
            1.3,
            ink,
            Align::Right,
        );
        b.motions.resize(b.card.items.len(), Motion::default());
        y += h + names + gap;
    }
    b.finish()
}

fn repeat(d: &Story, mut b: Build) -> Scene {
    const DEAL: f32 = 1200.0;
    let Some(r) = &d.repeat else {
        return b.finish();
    };
    let s = b.stage;
    let kicker = tf(
        "En çok tekrar ettiğin gün, {date}",
        &[("date", &when::date(r.date))],
    );
    let times = tn("Bir günde {n} kez", r.plays as usize).replacen(
        &r.plays.to_string(),
        &when::number(r.plays),
        1,
    );
    let mut headline = row(times, 54.0, 4.0);
    headline.count = Some(Play::Count {
        to: r.plays,
        over: DEAL,
        linear: true,
    });
    let who = if r.song.artist.is_empty() {
        r.song.title.clone()
    } else {
        format!("{}, {}", r.song.title, r.song.artist)
    };
    let rows = vec![dim(kicker, 17.0, 0.0), headline, row(who, 20.0, 6.0)];
    let text = b.block(s.text_w(), rows);
    let text_y = s.foot() - text.height;
    let n = r.plays.min(MAX_COVERS) as usize;
    let (x, y, room_w, room_h, side) = if s.wide {
        let side = 300.0;
        let (x, y) = (430.0, s.head() - 16.0);
        (x, y, s.w - 40.0 - x - side, s.foot() - y - side, side)
    } else {
        let y = s.head() + 6.0;
        let side = 200.0;
        (24.0, y, s.w - 48.0 - side, text_y - 44.0 - y - side, side)
    };
    let (room_w, room_h) = (room_w.max(0.0), room_h.max(0.0));
    // Arkadan öne: en öndeki kapak tam görünür.
    for i in (0..n).rev() {
        let k = i as f32 / (n - 1).max(1) as f32;
        let (left, top) = (x + room_w * k, y + room_h * (1.0 - k));
        let fade = Some((DEAL * (n - 1 - i) as f32 / n as f32, 140.0, -16.0));
        let motion = Motion {
            fade,
            play: Play::Still,
        };
        let ground = b.p.ground;
        b.push_with(
            Item::Box {
                x: left,
                y: top,
                w: side + 1.5,
                h: side + 1.5,
                color: ground,
                radius: 0.0,
            },
            motion.clone(),
        );
        let item = match &r.song.picture.cover {
            Some(cover) => Item::Image {
                x: left,
                y: top + 1.5,
                w: side,
                h: side,
                cover: cover.clone(),
                focus: (0.5, 0.5),
                radius: 0.0,
            },
            None => Item::Box {
                x: left,
                y: top + 1.5,
                w: side,
                h: side,
                color: plain(&b.p),
                radius: 0.0,
            },
        };
        b.push_with(item, motion);
    }
    b.write(text, s.margin(), text_y);
    b.finish()
}

fn streak(d: &Story, mut b: Build) -> Scene {
    let Some((from, to)) = d.streak else {
        return b.finish();
    };
    let s = b.stage;
    let days = &d.year.days;
    let n = to - from + 1;
    let (first, last) = (days.date(from), days.date(to));
    let range = tf(
        "Hiç ara vermeden, {range}",
        &[("range", &when::between(first, last))],
    );
    let rows = vec![
        dim(t("En uzun serin"), 17.0, 0.0),
        row(when::days(n as u64), 60.0, 2.0),
        row(range, 20.0, 4.0),
    ];
    let y0 = b.header(rows, 40.0);
    let (x0, x1) = s.picture_x();
    let tall = (s.foot() - 24.0 - y0).min(560.0);
    let middle = y0 + tall / 2.0;
    let step = (x1 - x0) / (n as f32 - 0.4);
    let faint = b.p.faint;
    let mut spine = String::new();
    line(&mut spine, (x0, middle), (x1, middle));
    b.stroke(spine, faint, 1.0, false, Play::Still);
    let minutes = days.minutes.get(from..=to).unwrap_or_default();
    let most = minutes.iter().copied().max().unwrap_or(0).max(1) as f32;
    let wait = (25.0_f32).min(1000.0 / n as f32);
    let months = d.year.month_seeds.iter().enumerate();
    for (month, seed) in months.take(last.month + 1).skip(first.month) {
        let list: Vec<Grow> = minutes
            .iter()
            .enumerate()
            .filter(|(i, _)| days.date(from + i).month == month)
            .map(|(i, m)| {
                let h = tall / 2.0 * (0.08 + 0.92 * (*m as f32 / most).powf(0.72));
                let x = x0 + i as f32 * step + step * 0.3;
                Grow {
                    root: (x, middle),
                    a: (x, middle - h),
                    b: (x, middle + h),
                    at: i as f32 * wait,
                }
            })
            .collect();
        let color = month_color(&b.p, seed.as_ref());
        lines(&mut b, list, 400.0, color, (step * 0.6).min(28.0), false);
    }
    let y = y0 + tall + 8.0;
    b.label(&when::date(first), (x0, y), 140.0, false, Align::Left);
    b.label(
        &when::date(last),
        (x1 - 140.0, y),
        140.0,
        false,
        Align::Right,
    );
    b.finish()
}

fn profile_seed(d: &Story) -> Option<&Seed> {
    let own = match &d.profile {
        Some(Profile::Loyal { picture, .. } | Profile::Repeater { picture, .. }) => {
            picture.seed.as_ref()
        }
        _ => None,
    };
    let song = |i: usize| d.five.get(i).and_then(|s| s.picture.seed.as_ref());
    own.or_else(|| song(3)).or_else(|| song(1)).or(d
        .year
        .song
        .as_ref()
        .and_then(|s| s.picture.seed.as_ref()))
}

/// Isı resminin düzeni: ilk sütunun saati, işaretlenen saatler ve eksendeki yazılar.
struct Hours {
    start: usize,
    lit: fn(usize, usize) -> bool,
    axis: [(usize, bool); 4],
    /// Hafta sonu sıralarının adı belirgin.
    weekend: bool,
}

const DAY_AXIS: [(usize, bool); 4] = [(6, false), (12, false), (18, false), (0, false)];

fn hours(p: &Profile) -> Option<Hours> {
    Some(match p {
        Profile::Night(_) => Hours {
            start: 12,
            lit: |_, h| !(4..22).contains(&h),
            axis: [(12, false), (18, false), (22, true), (4, true)],
            weekend: false,
        },
        Profile::Morning(_) => Hours {
            start: 0,
            lit: |_, h| (5..10).contains(&h),
            axis: [(0, false), (5, true), (10, true), (18, false)],
            weekend: false,
        },
        Profile::Weekend(_) => Hours {
            start: 6,
            lit: |day, _| day > 4,
            axis: DAY_AXIS,
            weekend: true,
        },
        Profile::Balanced => Hours {
            start: 6,
            lit: |_, _| true,
            axis: DAY_AXIS,
            weekend: false,
        },
        _ => return None,
    })
}

fn profile<'s>(d: &'s Story, mut b: Build, five: &dyn Fn(usize) -> Option<&'s Seed>) -> Scene {
    let Some(p) = &d.profile else {
        return b.finish();
    };
    // Vurgu, zeminden ayrılan canlı bir kapak rengidir.
    let vivid = [2, 0, 1, 4]
        .into_iter()
        .filter_map(five)
        .flat_map(|s| [Some(s.ground), s.accent])
        .flatten()
        .find(|c: &Lch| c[1] >= 0.05);
    let accent = vivid.map_or(b.p.accent, |c| b.p.fit(c, 6.0));

    let marks = match p {
        Profile::Explorer {
            artists,
            new_artists,
        } => Some((
            *artists,
            *new_artists,
            16,
            true,
            None,
            t("Her çizgi bir sanatçı. Uzun olanlar bu yıl tanıştıkların."),
        )),
        Profile::Loyal {
            percent, picture, ..
        } => Some((
            100,
            *percent,
            20,
            false,
            Some(picture),
            if shows_through(picture, &b.p) {
                t("Yüz çizgi bütün yılın. Resim görünenler onun payı.")
            } else {
                t("Yüz çizgi bütün yılın. Uzun olanlar onun payı.")
            },
        )),
        Profile::Repeater { plays, picture, .. } => Some((
            *plays,
            *plays,
            16,
            false,
            Some(picture),
            t("Her çizgi bir çalma."),
        )),
        _ => None,
    };
    let mut rows = vec![
        dim(t("Dinleyici profilin"), 17.0, 0.0),
        row(p.title(), 54.0, 4.0),
        row(when::keep_percent(&p.sentence()), 20.0, 6.0),
    ];
    // 320'den fazlası çizilmez; o zaman çizgi başına anlam da yazılmaz.
    if let Some((.., note)) = marks.filter(|m| m.0 <= MAX_MARKS) {
        rows.push(dim(note, 15.0, 14.0));
    }
    let y0 = b.header(rows, 44.0) + if b.stage.wide { 4.0 } else { 0.0 };
    if let Some(h) = hours(p) {
        heat(d, &mut b, &h, y0, accent);
    } else if let Some((n, lit, columns, last, picture, _)) = marks {
        let drawn = n.clamp(1, MAX_MARKS);
        let lit = if n > drawn { lit * drawn / n } else { lit }.min(drawn);
        let marks = Marks {
            n: drawn as usize,
            lit: lit as usize,
            columns,
            last,
            picture,
        };
        counted(&mut b, &marks, y0, accent);
    }
    b.finish()
}

fn heat(d: &Story, b: &mut Build, h: &Hours, y0: f32, accent: Rgb) {
    let s = b.stage;
    let (left, x1) = s.picture_x();
    let x0 = left + 34.0;
    let sh = (s.foot() - 26.0 - y0) / 7.0;
    let step = (x1 - x0) / 24.0;
    let most = d.heat.iter().flatten().copied().max().unwrap_or(0).max(1) as f32;
    let (mut all, mut lit) = (String::new(), String::new());
    for (day, row) in d.heat.iter().enumerate() {
        for i in 0..24 {
            let hour = (i + h.start) % 24;
            let half = (row[hour] as f32 / most).max(0.03) * (sh - 10.0) / 2.0;
            let x = x0 + (i as f32 + 0.5) * step;
            let y = y0 + (day as f32 + 0.5) * sh;
            line(&mut all, (x, y - half), (x, y + half));
            if (h.lit)(day, hour) {
                line(&mut lit, (x, y - half), (x, y + half));
            }
        }
    }
    // Önce bütün saatler aynı renkte gelir, 300 ms sonra işaretlenenler renk alır.
    let (width, soft) = (step * 0.5, b.p.secondary);
    b.reveal(all, soft, 0.55, width, true, 0.0);
    b.reveal(lit, accent, 1.0, width, true, 300.0);
    for day in 0..7 {
        let at = (left, y0 + (day as f32 + 0.5) * sh - 8.0);
        let on = h.weekend && day > 4;
        b.label(&when::weekday(day), at, 36.0, on, Align::Left);
    }
    for (hour, on) in h.axis {
        let x = x0 + ((hour + 24 - h.start) % 24) as f32 * step;
        let color = if on { b.p.ink } else { b.p.secondary };
        let at = (x, s.foot() - 16.0);
        b.card
            .text(&when::hour(hour), at, 60.0, 12.0, 400, 1.3, color);
        b.motions.push(Motion::default());
    }
}

/// Sayılan çizgiler: `lit` tanesi (baştan ya da sondan) uzun ve renkli, resmi varsa içinden
/// resim görünür.
struct Marks<'m> {
    n: usize,
    lit: usize,
    columns: usize,
    last: bool,
    picture: Option<&'m Picture>,
}

fn counted(b: &mut Build, m: &Marks, y0: f32, accent: Rgb) {
    let s = b.stage;
    let (x0, x1) = s.picture_x();
    let step = (x1 - x0) / (m.columns as f32 - 0.45);
    let bar = step * 0.55;
    let rows = m.n.div_ceil(m.columns);
    let sh = ((s.foot() - y0) / rows as f32).min(96.0);
    let tall = (sh - 8.0).max(sh * 0.6);
    let bottom = y0 + sh * rows as f32;
    let through = m
        .picture
        .filter(|p| shows_through(p, &b.p))
        .and_then(|p| p.cover.clone());
    let mut mask = format!(
        "M{:.2} {:.2}V{:.2}H{:.2}V{:.2}Z",
        x0 - 1.0,
        y0 - 1.0,
        bottom + 1.0,
        x1 + 1.0,
        y0 - 1.0
    );
    let (mut others, mut lit) = (String::new(), String::new());
    for i in 0..m.n {
        let x = x0 + (i % m.columns) as f32 * step;
        let y = y0 + (i / m.columns) as f32 * sh;
        let on = if m.last { i >= m.n - m.lit } else { i < m.lit };
        let middle = x + bar / 2.0;
        if !on {
            let y = y + tall * 0.3;
            line(&mut others, (middle, y), (middle, y + tall * 0.4));
        } else if through.is_some() {
            let _ = write!(mask, "M{x:.2} {y:.2}h{bar:.2}v{tall:.2}h-{bar:.2}Z");
        } else {
            line(&mut lit, (middle, y), (middle, y + tall));
        }
    }
    if let Some(cover) = through {
        let image = Item::Image {
            x: x0,
            y: y0,
            w: x1 - x0,
            h: bottom - y0,
            cover,
            focus: (0.5, 0.5),
            radius: 0.0,
        };
        b.fading(image, 300.0, 400.0);
        let color = b.p.ground;
        b.push(Item::Fill { path: mask, color }, Play::Still);
    }
    let soft = b.p.secondary;
    b.reveal(others, soft, 0.6, bar, false, 0.0);
    b.reveal(lit, accent, 1.0, bar, false, 300.0);
}

/// Kapanış: yıl kartının kendisi. Telefonda ekranın zemini kartın zeminidir.
fn end(d: &Story, mut b: Build) -> Scene {
    let s = b.stage;
    let (format, k, x, y) = if s.wide {
        let y = s.top + 43.0;
        let k = ((s.foot() - 27.0 - y) / 450.0)
            .min((s.w - 500.0) / WIDTH)
            .min(1.24);
        (Format::Post, k, 460.0, y)
    } else {
        // Kartın güvenli alanı (altta 72 birim) düğmelerin üstünde biter.
        let y = s.top - 22.0;
        let k = (s.w / WIDTH).min((s.foot() - 72.0 - y) / 568.0);
        (Format::Story, k, (s.w - WIDTH * k) / 2.0, y)
    };
    let card = year::card(&d.year, Look::Night, format, b.measure);
    if s.wide {
        let hue = d
            .year
            .song
            .as_ref()
            .and_then(|s| s.picture.seed)
            .map_or(72.0, |s| s.ground[2]);
        b.card.ground = to_rgb([0.235, 0.035, hue]);
        b.p.ground = b.card.ground;
        b.push(
            Item::Box {
                x,
                y,
                w: WIDTH * k,
                h: card.height * k,
                color: card.ground,
                radius: 12.0,
            },
            Play::Still,
        );
        let rows = vec![
            row(t("Kartın hazır"), 48.0, 0.0),
            dim(
                t("Paylaşmadan önce görünümünü ve biçimini seçebilirsin."),
                17.0,
                10.0,
            ),
        ];
        let text = b.block(s.text_w(), rows);
        let top = s.foot() - text.height - 68.0;
        b.write(text, s.margin(), top);
    }
    for item in &card.items {
        let item = moved(item, k, x, y);
        // İz yerindedir; sayı ve adlar solarak gelir.
        match item {
            Item::Stroke { .. } => b.push(item, Play::Still),
            _ => b.fading(item, 0.0, 300.0),
        }
    }
    b.finish()
}

/// Kart öğesinin sahnedeki hâli: `k` kat büyütülür, köşesi (`x0`, `y0`)'a taşınır.
fn moved(item: &Item, k: f32, x0: f32, y0: f32) -> Item {
    let mut item = item.clone();
    match &mut item {
        Item::Text { x, y, w, h, px, .. } => {
            *px *= k;
            (*x, *y) = (x0 + *x * k, y0 + *y * k);
            (*w, *h) = (*w * k, *h * k);
        }
        Item::Mark { x, y, size, .. } => {
            (*x, *y) = (x0 + *x * k, y0 + *y * k);
            *size *= k;
        }
        Item::Stroke { path, width, .. } => {
            *width *= k;
            *path = moved_path(path, k, x0, y0);
        }
        // Yıl kartında başka öğe yoktur.
        _ => {}
    }
    item
}

/// Yalnız `M` ve `L` komutlu (iz) yolun taşınmış hâli.
fn moved_path(path: &str, k: f32, x0: f32, y0: f32) -> String {
    let mut out = String::with_capacity(path.len());
    let mut rest = path;
    while let Some(command) = rest.chars().next() {
        rest = &rest[1..];
        let end = rest.find(['M', 'L']).unwrap_or(rest.len());
        let point = rest[..end]
            .split_once(' ')
            .and_then(|(x, y)| Some((x.parse::<f32>().ok()?, y.parse::<f32>().ok()?)));
        if let Some((x, y)) = point {
            let _ = write!(out, "{command}{:.2} {:.2}", x0 + x * k, y0 + y * k);
        }
        rest = &rest[end..];
    }
    out
}

/// Az veri: izin boş yolu ve varsa dinlenen günler.
fn short(d: &Story, mut b: Build) -> Scene {
    let s = b.stage;
    let title = if s.wide { 48.0 } else { 38.0 };
    let need = tn(
        "Yılın özeti için en az {n} dakika dinlemen gerekiyor.",
        MIN_MINUTES as usize,
    );
    let now = tn("Şu an {n} dakikadasın.", d.counted_minutes as usize);
    let rows = vec![
        row(t("Bu yılın izi henüz kısa"), title, 0.0),
        dim(format!("{need} {now}"), 17.0, 10.0),
    ];
    let text = b.block(s.text_w(), rows);
    let text_y = s.foot() - text.height - if s.wide { 68.0 } else { 76.0 };
    let days = &d.year.days;
    let area = if s.wide {
        let y = s.head() - 10.0;
        (454.0, y, s.w - 500.0, s.h - s.head() - 30.0)
    } else {
        let y = s.head() + 4.0;
        (28.0, y, s.w - 56.0, text_y - 24.0 - y)
    };
    let laid = lay(days, area);
    let (faint, accent) = (b.p.faint, b.p.accent);
    let still = Play::Still;
    b.stroke(
        laid.ahead(days.today),
        faint,
        AHEAD * laid.k,
        true,
        still.clone(),
    );
    let spine = laid.spine(Some(days.today));
    b.stroke(spine, faint, 3.4 * laid.k, true, still.clone());
    let listened: String = (0..12).map(|m| laid.month(m)).collect();
    b.stroke(listened, accent, 1.5 * laid.step, true, still);
    b.write(text, s.margin(), text_y);
    b.finish()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::super::draw::Cover;
    use super::super::fit::Average;
    use super::super::trace::struck_text;
    use super::super::year::Days;
    use super::*;

    fn picture(rgb: [u8; 3]) -> Picture {
        let rgba = (0..32 * 32).flat_map(|_| [rgb[0], rgb[1], rgb[2], 255]);
        Picture::new(Some(Arc::new(Cover {
            width: 32,
            height: 32,
            rgba: rgba.collect(),
        })))
    }

    const LONG: &str = "Donnerstagnachmittagsregen über der alten Brücke im letzten Winter \
                        (Akustikversion, Remastered 2026)";

    fn a_song(title: &str, plays: u64, cover: bool) -> Song {
        Song {
            title: title.into(),
            artist: "Уличные музыканты старого города и друзья".into(),
            picture: if cover {
                picture([200, 80, 40])
            } else {
                Picture::default()
            },
            peaks: (0..400).map(|i| (i % 250) as u8).collect(),
            plays,
            minutes: plays * 4,
            seconds: 240,
        }
    }

    /// `per_day` dakika, her `every` günde bir, `today`'e kadar.
    fn story(per_day: u32, every: usize, today: usize, title: &str, cover: bool) -> Story {
        let minutes: Vec<u32> = (0..365)
            .map(|i| {
                if i <= today && i % every == 0 {
                    per_day + (i as u32 * 7) % per_day
                } else {
                    0
                }
            })
            .collect();
        let days = Days {
            year: 2026,
            listened: minutes.iter().filter(|m| **m > 0).count() as u32,
            minutes,
            today,
        };
        let months = days.months();
        let mut month_minutes = [0; 12];
        for (i, m) in days.minutes.iter().enumerate() {
            month_minutes[months[i]] += u64::from(*m);
        }
        let mut heat = [[0; 24]; 7];
        heat[2][23] = 90;
        heat[5][1] = 40;
        Story {
            month_minutes,
            artist: Some(Artist {
                name: title.into(),
                picture: a_song("", 1, cover).picture,
                share: 18,
                months: std::array::from_fn(|m| m % 3 == 0),
            }),
            five: (0..5).map(|i| a_song(title, 90 - i * 17, cover)).collect(),
            repeat: Some(Repeat {
                song: a_song(title, 14, cover),
                date: Date { month: 7, day: 9 },
                plays: 14,
            }),
            streak: Some((12, 37)),
            top_day: Some((72.min(today), 312)),
            profile: Some(Profile::Night(55)),
            heat,
            counted_minutes: 5000,
            short: false,
            year: Year {
                total_minutes: month_minutes.iter().sum(),
                days,
                month_seeds: std::array::from_fn(|m| {
                    picture([(m * 20) as u8, 120, 200 - (m * 15) as u8]).seed
                }),
                song: Some(a_song(title, 87, cover)),
                artist: Some(title.into()),
            },
        }
    }

    const KINDS: [Kind; 10] = [
        Kind::Total,
        Kind::Trace,
        Kind::Song,
        Kind::Artist,
        Kind::Five,
        Kind::Repeat,
        Kind::Streak,
        Kind::Profile,
        Kind::End,
        Kind::Short,
    ];

    fn stages() -> Vec<Stage> {
        [
            (390.0, 844.0, 47.0, 24.0),
            (393.0, 873.0, 30.0, 16.0),
            (360.0, 640.0, 24.0, 48.0),
            (320.0, 568.0, 24.0, 0.0),
            (964.0, 692.0, 0.0, 0.0),
            (700.0, 420.0, 0.0, 0.0),
            (1600.0, 960.0, 0.0, 0.0),
            (844.0, 390.0, 24.0, 0.0),
        ]
        .map(|(w, h, a, b)| Stage::new(w, h, a, b).0)
        .to_vec()
    }

    /// Her slayt, her ekran boyunda: metinler ekranda kalır ve birbirine binmez.
    fn assert_clean(d: &Story, label: &str) {
        for stage in stages() {
            for kind in KINDS {
                let s = scene(d, kind, stage, &Average);
                assert_eq!(s.card.items.len(), s.motions.len(), "{label} {kind:?}");
                if matches!(kind, Kind::Trace | Kind::End | Kind::Short) {
                    let hit = struck_text(&s.card, &Average);
                    let at = format!("{label} {kind:?} {:.0}x{:.0}", stage.w, stage.h);
                    assert_eq!(hit, None, "{at}: metin izin üstünde");
                }
                let mut seen: Vec<(f32, f32, f32, f32, String)> = Vec::new();
                for i in &s.card.items {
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
                    } = i
                    else {
                        continue;
                    };
                    let wide = Average.width(text, *px, *weight).min(*w);
                    let left = match align {
                        Align::Left => *x,
                        Align::Right => x + w - wide,
                        Align::Center => x + (w - wide) / 2.0,
                    };
                    let at = format!("{label} {kind:?} {:.0}x{:.0} '{text}'", stage.w, stage.h);
                    assert!(left >= 13.0 && left + wide <= stage.w - 13.0, "{at}: yatay");
                    assert!(
                        *y >= stage.top && y + h <= stage.h - 8.0,
                        "{at}: {y}+{h} dikey"
                    );
                    for (a, b, u, v, other) in &seen {
                        let apart = left + wide <= *a
                            || a + u <= left
                            || y + h <= b + 4.0
                            || b + v <= y + 4.0;
                        assert!(apart, "{at} şuna bindi: '{other}'");
                    }
                    seen.push((left, *y, wide, *h, text.clone()));
                }
            }
        }
    }

    #[test]
    fn every_slide_is_clean_for_every_listener_and_screen() {
        assert_clean(&story(30, 1, 356, "Cam Kenarı", true), "orta");
        assert_clean(&story(40, 30, 356, "Çığ", true), "12 gün");
        assert_clean(&story(400, 1, 364, "Ağustos", true), "çok dinleyen");
        assert_clean(&story(30, 2, 180, "Son Vapur", true), "yarım yıl");
        assert_clean(&story(30, 1, 356, "Yok", false), "kapaksız");
        assert_clean(&story(30, 1, 356, LONG, true), "uzun ad");
        let profiles = [
            Profile::Morning(41),
            Profile::Weekend(62),
            Profile::Balanced,
            Profile::Explorer {
                artists: 1148,
                new_artists: 711,
            },
            Profile::Explorer {
                artists: 5,
                new_artists: 5,
            },
            Profile::Loyal {
                percent: 34,
                artist: LONG.into(),
                picture: picture([200, 80, 40]),
            },
            Profile::Repeater {
                track: LONG.into(),
                plays: 112,
                picture: Picture::default(),
            },
        ];
        for p in profiles {
            let label = format!("{p:?}").chars().take(12).collect::<String>();
            let d = Story {
                profile: Some(p),
                ..story(30, 1, 356, "Cam Kenarı", true)
            };
            assert_clean(&d, &label);
        }
        assert_clean(&Story::default(), "boş");
    }

    /// En uzun gün yılın neresinde olursa olsun ya izin yanında ya metinde söylenir; etiket izin,
    /// ay adlarının ve metnin üstüne binmez.
    #[test]
    fn the_longest_day_is_always_told() {
        let mut d = story(400, 1, 364, "Ağustos", true);
        let mut beside = 0;
        for day in (0..365).step_by(4) {
            d.top_day = Some((day, 1312));
            let date = when::date(d.year.days.date(day));
            for (n, stage) in stages().into_iter().enumerate() {
                let s = scene(&d, Kind::Trace, stage, &Average);
                let texts: Vec<&str> = s
                    .card
                    .items
                    .iter()
                    .filter_map(|i| match i {
                        Item::Text { text, .. } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect();
                let own = texts.contains(&date.as_str());
                let told = texts.concat().replace(' ', "");
                assert!(told.contains(&date.replace(' ', "")), "{date} {n}");
                assert_eq!(struck_text(&s.card, &Average), None, "{date} {n}");
                beside += usize::from(own && n == 0);
            }
        }
        // Her günün tam boy olduğu en sıkışık yılda bile telefonda yarıdan çoğu izin yanındadır.
        assert!(beside > 46, "{beside}/92");
    }

    #[test]
    fn slides_without_data_are_dropped() {
        let full = story(30, 1, 356, "Cam Kenarı", true);
        let kinds = full.slides();
        assert_eq!(kinds.len(), 8);
        assert!(kinds.contains(&Kind::Repeat) && !kinds.contains(&Kind::Streak));
        // Bir günde dört çalma tekrar günü sayılmaz: yerine seri gelir.
        let mut d = full.clone();
        d.repeat.as_mut().unwrap().plays = 4;
        assert!(d.slides().contains(&Kind::Streak));
        d.streak = Some((10, 11));
        d.profile = None;
        d.five.truncate(2);
        assert_eq!(
            d.slides(),
            [
                Kind::Total,
                Kind::Trace,
                Kind::Song,
                Kind::Artist,
                Kind::End
            ]
        );
        d.short = true;
        assert_eq!(d.slides(), [Kind::Short]);
    }

    /// Toplam slaytındaki çizgi sayısı toplam süreyle tutar.
    #[test]
    fn the_total_is_drawn_in_whole_units() {
        let marks = |d: &Story| {
            scene(d, Kind::Total, stages()[0], &Average)
                .motions
                .iter()
                .map(|m| match &m.play {
                    Play::Lines { list, .. } => list.len(),
                    _ => 0,
                })
                .sum::<usize>()
        };
        let d = story(30, 1, 356, "Cam Kenarı", true);
        let hours = (d.year.total_minutes + 30) / 60;
        assert!((24..=336).contains(&hours));
        assert_eq!(marks(&d) as u64, hours);
        let few = story(40, 30, 356, "Cam Kenarı", true);
        assert_eq!(marks(&few) as u64, (few.year.total_minutes + 2) / 5);
        let many = story(400, 1, 364, "Cam Kenarı", true);
        assert_eq!(marks(&many) as u64, (many.year.total_minutes + 720) / 1440);
    }

    /// Yaşanmamış aylar ve günler boş gibi çizilmez.
    #[test]
    fn the_rest_of_an_unfinished_year_is_not_shown_as_silence() {
        let d = story(30, 1, 180, "Son Vapur", true);
        let s = scene(&d, Kind::Artist, stages()[0], &Average);
        let drawn: usize = s
            .motions
            .iter()
            .map(|m| match &m.play {
                Play::Bars {
                    shape: Shape::Rise { left, .. } | Shape::Bars { left, .. },
                    ..
                } => left.len(),
                _ => 0,
            })
            .sum();
        assert_eq!(drawn, 6, "haziran sonu: altı ay");
    }

    #[test]
    fn motion_ends_where_the_still_slide_is() {
        let d = story(30, 1, 356, "Cam Kenarı", true);
        for kind in d.slides() {
            let s = scene(&d, kind, stages()[0], &Average);
            assert!(s.length <= 3000.0, "{kind:?}: {}", s.length);
            for i in 0..s.card.items.len() {
                let f = s.frame(i, s.length).unwrap();
                assert_eq!((&f.item, f.alpha, f.cut), (&s.card.items[i], 1.0, 0.0));
                assert!(s.frame(i, s.length * 0.4).is_some());
            }
        }
    }

    #[test]
    fn paths_move_with_the_card() {
        assert_eq!(
            moved_path("M1.00 2.00L3.50 -4.00", 2.0, 10.0, 20.0),
            "M12.00 24.00L17.00 12.00"
        );
        assert_eq!(moved_path("", 2.0, 0.0, 0.0), "");
    }
}
