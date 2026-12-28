//! Yıl özeti slaytları ve yıl, şarkı, liste, hafta, ay kartları: gerçek çizim iş parçacığında,
//! penceresiz. `FLOWY_RENDER_DIR` verilirse PNG'ler oraya, onaylı taslaklarla aynı adla yazılır;
//! `FLOWY_KAPAK_DIR` taslağın örnek kapaklarını ve verisini verir (yoksa burada üretilir).

mod samples;

use std::sync::mpsc::channel;

use flowy_app::cards::draw::{Card, Format, Item};
use flowy_app::cards::paint;
use flowy_app::cards::share::{self, List, Month, Slice, Week};
use flowy_app::cards::story::{Kind, Profile, Stage, Story, scene};
use flowy_app::cards::when::Date;
use flowy_app::cards::year::{self, Look, Picture, Song, Year};
use samples::{SONGS, Samples, bare, dir};

fn on_painter<T: Send + 'static>(f: impl FnOnce(&paint::Painter) -> T + Send + 'static) -> T {
    let (tx, rx) = channel();
    assert!(paint::submit(move |p| {
        let _ = tx.send(f(p.expect("çizim yüzeyi")));
    }));
    rx.recv().expect("çizim iş parçacığı düştü")
}

fn write(name: &str, img: &image::RgbaImage) {
    if let Some(out) = dir("FLOWY_RENDER_DIR") {
        let file = out.join(format!("{name}.png"));
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        img.save(file).unwrap();
    }
}

/// Kartı çizer; tek renk (boş) çıkmadığını denetler.
fn draw(name: &str, scale: f32, make: impl FnOnce(&paint::Painter) -> Card + Send + 'static) {
    let (img, card) = on_painter(move |p| {
        let c = make(p);
        (p.paint(&c, scale).expect("çizilemedi"), c)
    });
    let expected = (
        (card.width * scale).round() as u32,
        (card.height * scale).round() as u32,
    );
    assert_eq!(img.dimensions(), expected, "{name}");
    let ground = card.ground;
    assert!(
        img.pixels().any(|p| p.0[..3] != ground) && img.pixels().all(|p| p[3] == 255),
        "{name}: boş kart"
    );
    write(name, &img);
}

fn long(s: Song) -> Song {
    Song {
        title: "Donnerstagnachmittagsregen über der alten Brücke (Akustikversion)".into(),
        artist: "Уличные музыканты старого города и друзья".into(),
        seconds: 412,
        ..s
    }
}

#[test]
fn year_cards_are_drawn() {
    let s = Samples::load();
    for (format, f) in [(Format::Post, "4x5"), (Format::Story, "9x16")] {
        let mut scenes: Vec<(String, Year, Look)> = Vec::new();
        for (look, l) in [
            (Look::Night, "gece"),
            (Look::Color, "renk"),
            (Look::Paper, "kagit"),
        ] {
            scenes.push((l.into(), s.year("orta", "cam", "Göl Saati"), look));
        }
        let night = |name: &str, y: Year| (name.to_string(), y, Look::Night);
        scenes.push(night("12gun", s.year("seyrek", "orman", "Telgraf Hattı")));
        scenes.push(night(
            "cok-dinleyen",
            s.year("agir", "karpuz", "Çekirdek Çetesi"),
        ));
        scenes.push(night(
            "yarim-yil",
            s.year("kismi", "vapur", "Kıyı Notaları"),
        ));
        let mut wordy = s.year("orta3", "gol", "Уличные музыканты старого города и друзья");
        wordy.song = wordy.song.map(long);
        scenes.push(night("uzun-ad", wordy));
        let mut plain = s.year("orta", "cam", "Göl Saati");
        plain.month_seeds = [None; 12];
        if let Some(s) = &mut plain.song {
            s.picture = Picture::default();
        }
        scenes.push(night("kapaksiz", plain));
        // Artık yıl, her gün tam boy: çizgilerin en sık olduğu hâl.
        let mut every_day = s.year("agir", "karpuz", "Çekirdek Çetesi");
        every_day.days.year = 2028;
        every_day.days.minutes = vec![300; 366];
        every_day.days.today = 365;
        every_day.days.listened = 366;
        every_day.total_minutes = 366 * 300;
        scenes.push(("366-dolu-kagit".into(), every_day.clone(), Look::Paper));
        scenes.push(night("366-dolu", every_day));
        for (name, y, look) in scenes {
            draw(&format!("yil-ozeti/kart-{f}-{name}"), 3.0, move |p| {
                year::card(&y, look, format, p)
            });
        }
    }
}

#[test]
fn song_list_week_and_month_cards_are_drawn() {
    let s = Samples::load();
    let order: Vec<(String, u64)> = dir("FLOWY_KAPAK_DIR")
        .and_then(|d| std::fs::read_to_string(d.join("liste.json")).ok())
        .and_then(|t| serde_json::from_str::<Vec<(String, f64)>>(&t).ok())
        .map_or_else(
            || {
                (0..64)
                    .map(|i| (SONGS[i % 12].0.to_string(), 150 + (i as u64 * 53) % 190))
                    .collect()
            },
            |v| v.into_iter().map(|(k, t)| (k, t as u64)).collect(),
        );
    let list = |name: &str, n: usize, seconds: u64| List {
        name: name.into(),
        songs: n as u64,
        seconds,
        slices: order[..n]
            .iter()
            .map(|(id, seconds)| Slice {
                picture: s.picture(id),
                seconds: *seconds,
            })
            .collect(),
    };
    let week = |id: &str| Week {
        from: Date { month: 11, day: 14 },
        to: Date { month: 11, day: 20 },
        minutes: [74, 41, 0, 96, 133, 208, 152].map(Some),
        song: Some(s.song(id, 9, 40)),
    };
    let days = s.days("orta8").minutes;
    let month = |id: &str| Month {
        year: 2026,
        month: 6,
        minutes: days[150..181]
            .iter()
            .enumerate()
            .map(|(i, m)| if i % 9 == 4 { 0 } else { m + 14 })
            .collect(),
        today: 30,
        song: Some(s.song(id, 9, 40)),
    };
    for (format, f) in [(Format::Post, "4x5"), (Format::Story, "9x16")] {
        let vapur = s.song("vapur", 1, 1);
        let mut big_word = s.song("tarla", 1, 1);
        big_word.title = "Donaudampfschifffahrtsgesellschaftskapitänsmütze".into();
        let mut plain = vapur.clone();
        plain.picture = Picture::default();
        let mut flat = s.song("gol", 1, 1);
        flat.peaks = Vec::new();
        for (name, d) in [
            ("sarki", vapur),
            ("sarki-uzun-ad", long(s.song("orman", 1, 1))),
            ("sarki-sigmayan-sozcuk", big_word),
            ("sarki-kapaksiz", plain),
            ("sarki-dalgasiz", flat),
        ] {
            let (kind, rest) = name.split_once('-').unwrap_or((name, ""));
            let dash = if rest.is_empty() { "" } else { "-" };
            draw(&format!("paylasim/{kind}-{f}{dash}{rest}"), 3.0, move |p| {
                share::song(&d, format, p)
            });
        }
        let mut empty = list("Kapaksız Liste", 12, 2800);
        for x in &mut empty.slices {
            x.picture = Picture::default();
        }
        for (name, d) in [
            ("", list("Yağmurlu Pazar", 28, 6720)),
            (
                "-uzun-ad",
                list(
                    "Pazar sabahı kimse uyanmadan önce mutfakta çalanlar",
                    64,
                    15_060,
                ),
            ),
            ("-3sarki", list("Üç Şarkı", 3, 720)),
            ("-kapaksiz", empty),
        ] {
            draw(&format!("paylasim/liste-{f}{name}"), 3.0, move |p| {
                share::list(&d, format, p)
            });
        }
        let mut running = week("gol");
        running.minutes[4..].fill(None);
        let mut plain = week("gol");
        plain.song = None;
        for (name, d) in [
            ("", week("gol")),
            ("-koyu-kapak", week("kuyu")),
            ("-suren", running),
            ("-kapaksiz", plain),
        ] {
            draw(&format!("paylasim/hafta-{f}{name}"), 3.0, move |p| {
                share::week(&d, format, p)
            });
        }
        let mut running = month("semsiye");
        running.today = 11;
        running.minutes[12..].fill(0);
        // Şubat, her gün tam boy.
        let mut short = month("semsiye");
        (short.month, short.minutes, short.today) = (1, vec![200; 28], 27);
        let mut plain = month("semsiye");
        plain.song = None;
        for (name, d) in [
            ("", month("semsiye")),
            ("-koyu-kapak", month("kuyu")),
            ("-suren", running),
            ("-kapaksiz", plain),
            ("-28-dolu", short),
        ] {
            draw(&format!("paylasim/ay-{f}{name}"), 3.0, move |p| {
                share::month(&d, format, p)
            });
        }
    }
}

const NAMES: [(Kind, &str); 10] = [
    (Kind::Total, "1-toplam"),
    (Kind::Trace, "2-iz"),
    (Kind::Song, "3-sarki"),
    (Kind::Artist, "4-sanatci"),
    (Kind::Five, "5-ilk-bes"),
    (Kind::Repeat, "6-tekrar-gunu"),
    (Kind::Streak, "6b-seri"),
    (Kind::Profile, "7-profil"),
    (Kind::End, "8-kapanis"),
    (Kind::Short, "az-veri"),
];

#[test]
fn every_slide_is_drawn_on_phone_and_desktop() {
    let s = Samples::load();
    // Taslağın ölçüsü ve 1080x2400 telefon (yoğunluk 2,75), masaüstü paneli.
    let screens = [
        ("telefon", Stage::new(390.0, 844.0, 46.0, 24.0), 2.0),
        (
            "telefon-1080x2400",
            Stage::new(1080.0 / 2.75, 2400.0 / 2.75, 30.0, 16.0),
            2.75,
        ),
        ("masaustu", Stage::new(964.0, 692.0, 0.0, 0.0), 1.5),
    ];
    let night = || Profile::Night(55);
    let mut stories: Vec<(&str, Story)> = vec![
        ("", s.story("orta", night())),
        ("-12gun", s.story("seyrek", night())),
        ("-cok-dinleyen", s.story("agir", night())),
        ("-yarim-yil", s.story("kismi", night())),
        ("-kapaksiz", bare(s.story("orta", night()))),
    ];
    let mut wordy = s.story("orta", night());
    wordy.year.song = wordy.year.song.map(long);
    wordy.five = wordy.five.into_iter().map(long).collect();
    if let Some(a) = &mut wordy.artist {
        a.name = "Уличные музыканты старого города и друзья".into();
    }
    if let Some(r) = &mut wordy.repeat {
        r.song = long(r.song.clone());
    }
    stories.push(("-uzun-ad", wordy));
    // Görüntü istenmiyorsa her düzenden bir ekran ve en farklı iki dinleyici yeter.
    let all = dir("FLOWY_RENDER_DIR").is_some();
    if !all {
        stories.retain(|(s, _)| ["-12gun", "-kapaksiz"].contains(s));
    }
    for (screen, (stage, k), density) in screens {
        if !all && screen == "telefon" {
            continue;
        }
        for (suffix, story) in &stories {
            for (kind, name) in NAMES {
                let d = if kind == Kind::Short {
                    let mut d = s.story("az", night());
                    d.counted_minutes = 34;
                    d
                } else {
                    story.clone()
                };
                draw(
                    &format!("slayt/{screen}-{name}{suffix}"),
                    density * k,
                    move |p| scene(&d, kind, stage, p).card,
                );
            }
        }
        for (name, profile) in [
            ("sabah", Profile::Morning(41)),
            ("haftasonu", Profile::Weekend(62)),
            ("dengeli", Profile::Balanced),
            (
                "kasif",
                Profile::Explorer {
                    artists: 148,
                    new_artists: 71,
                },
            ),
            (
                "sadik",
                Profile::Loyal {
                    percent: 34,
                    artist: "Göl Saati".into(),
                    picture: s.picture("gol"),
                },
            ),
            (
                "tekrarci",
                Profile::Repeater {
                    track: "Yedi Basamak".into(),
                    plays: 112,
                    picture: s.picture("merdiven"),
                },
            ),
        ] {
            let d = s.story("orta", profile);
            draw(
                &format!("slayt/{screen}-7-profil-{name}"),
                density * k,
                move |p| scene(&d, Kind::Profile, stage, p).card,
            );
        }
    }
}

/// Yılın izi çizilirken günler sırayla gelir: yarı yolda yazın sonrası yoktur.
#[test]
fn the_trace_is_drawn_day_by_day() {
    let s = Samples::load();
    let d = s.story("orta", Profile::Balanced);
    let (stage, k) = Stage::new(390.0, 844.0, 46.0, 24.0);
    let mut ink = Vec::new();
    for t in [450.0, 1250.0, 2100.0, 9000.0] {
        let d = d.clone();
        let img = on_painter(move |p| {
            let s = scene(&d, Kind::Trace, stage, p);
            let mut c = s.card.clone();
            c.items = (0..c.items.len())
                .filter_map(|i| s.frame(i, t))
                .filter(|f| f.alpha > 0.0)
                .map(|f| f.item)
                .collect();
            c.items.retain(|i| !matches!(i, Item::Text { .. }));
            p.paint(&c, k).unwrap()
        });
        let ground = *img.get_pixel(0, 0);
        ink.push(img.pixels().filter(|p| **p != ground).count());
        write(&format!("slayt/hareket-iz-{t}"), &img);
    }
    assert!(ink.windows(2).all(|w| w[0] < w[1]), "{ink:?}");
}
