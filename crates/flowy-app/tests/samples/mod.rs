//! Yıl özeti testlerinin örnek verisi. `FLOWY_KAPAK_DIR` verilirse onaylı taslağın kapakları,
//! dalgaları ve günleri kullanılır; yoksa hepsi burada üretilir.
#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::Arc;

use flowy_app::cards::draw::Cover;
use flowy_app::cards::story::{Artist, Profile, Repeat, Story};
use flowy_app::cards::when::Date;
use flowy_app::cards::year::{Days, Picture, Song, Year};

pub fn dir(name: &str) -> Option<std::path::PathBuf> {
    std::env::var_os(name).map(Into::into)
}

/// Kimlik, ad, sanatçı, saniye.
pub const SONGS: &[(&str, &str, &str, u64)] = &[
    ("cam", "Cam Kenarı", "Mor Liman", 222),
    ("kagit", "Beyaz Sayfa", "Kâğıt Evler", 187),
    ("kuyu", "Dipte Işık", "Sarnıç", 301),
    ("beton", "Boş Kat", "Dördüncü Blok", 244),
    ("karpuz", "Ağustos", "Çekirdek Çetesi", 174),
    ("vapur", "Son Vapur", "Kıyı Notaları", 259),
    ("limon", "Limon Ağacı", "Aşure Kuşları", 203),
    ("tarla", "Uzak Tarla", "Yarım Ay Kulübü", 276),
    ("merdiven", "Yedi Basamak", "Bulut Atölyesi", 231),
    ("orman", "Ağaçların Arkası", "Telgraf Hattı", 318),
    ("semsiye", "Gölgede Yer Var", "Pazar Takımı", 195),
    ("gol", "İki Balık", "Göl Saati", 248),
];

pub struct Samples {
    pub pictures: HashMap<&'static str, Picture>,
    waves: HashMap<String, Vec<u8>>,
    years: serde_json::Value,
}

impl Samples {
    pub fn load() -> Samples {
        let from = dir("FLOWY_KAPAK_DIR");
        let read = |name: &str| std::fs::read_to_string(from.as_ref()?.join(name)).ok();
        let picture = |id: &str| {
            let file = from
                .as_ref()
                .and_then(|d| image::open(d.join(format!("{id}.jpg"))).ok());
            let hue = id.bytes().map(u32::from).sum::<u32>();
            let img = file.map_or_else(
                || {
                    image::RgbaImage::from_fn(200, 200, |x, y| {
                        if (x as i32 - 130).pow(2) + (y as i32 - 70).pow(2) < 1800 {
                            image::Rgba([240, 200, (hue % 160) as u8, 255])
                        } else {
                            image::Rgba([(hue * 7 % 200) as u8, (y / 2) as u8, 90, 255])
                        }
                    })
                },
                |i| i.to_rgba8(),
            );
            Picture::new(Some(Arc::new(Cover {
                width: img.width(),
                height: img.height(),
                rgba: img.into_raw(),
            })))
        };
        Samples {
            pictures: SONGS.iter().map(|s| (s.0, picture(s.0))).collect(),
            waves: read("dalga.txt")
                .unwrap_or_default()
                .lines()
                .filter_map(|l| {
                    let (id, v) = l.split_once(' ')?;
                    let v = v.split(',').filter_map(|v| v.parse().ok()).collect();
                    Some((id.to_string(), v))
                })
                .collect(),
            years: read("yil.json")
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default(),
        }
    }

    pub fn picture(&self, id: &str) -> Picture {
        self.pictures.get(id).cloned().unwrap_or_default()
    }

    pub fn song(&self, id: &str, plays: u64, minutes: u64) -> Song {
        let (_, title, artist, seconds) = *SONGS.iter().find(|s| s.0 == id).unwrap();
        Song {
            title: title.into(),
            artist: artist.into(),
            picture: self.picture(id),
            peaks: self.waves.get(id).cloned().unwrap_or_else(|| {
                (0..400)
                    .map(|i| (60.0 + 190.0 * (i as f32 * 0.21).sin().abs()) as u8)
                    .collect()
            }),
            plays,
            minutes,
            seconds,
        }
    }

    pub fn days(&self, kind: &str) -> Days {
        let y = &self.years[kind];
        let today = y["bugun"]
            .as_u64()
            .unwrap_or(if kind == "kismi" { 220 } else { 356 }) as usize;
        let minutes: Vec<u32> = match y["gun"].as_array() {
            Some(v) => v.iter().map(|m| m.as_u64().unwrap() as u32).collect(),
            None => (0..365)
                .map(|i| {
                    let on = match kind {
                        "seyrek" => i % 31 == 20,
                        "az" => i == 352,
                        _ => i % 6 != 4,
                    };
                    let most = if kind == "agir" { 420 } else { 90 };
                    if on && i <= today {
                        8 + (i as u32 * 37) % most
                    } else {
                        0
                    }
                })
                .collect(),
        };
        Days {
            year: 2026,
            listened: minutes.iter().filter(|m| **m > 0).count() as u32,
            minutes,
            today,
        }
    }

    /// Ayın en çok dinlenen sanatçısının kapağı (taslaktaki sıra).
    const MONTHS: [&'static str; 12] = [
        "cam", "vapur", "gol", "gol", "karpuz", "limon", "cam", "gol", "gol", "gol", "orman", "cam",
    ];

    pub fn year(&self, kind: &str, song: &str, artist: &str) -> Year {
        let days = self.days(kind);
        Year {
            total_minutes: days.minutes.iter().map(|m| u64::from(*m)).sum(),
            days,
            month_seeds: Self::MONTHS.map(|id| self.picture(id).seed),
            song: Some(self.song(song, 87, 322)),
            artist: Some(artist.into()),
        }
    }

    pub fn story(&self, kind: &str, profile: Profile) -> Story {
        let year = self.year(kind, "cam", "Göl Saati");
        let months = year.days.months();
        let mut month_minutes = [0; 12];
        for (i, m) in year.days.minutes.iter().enumerate() {
            month_minutes[months[i]] += u64::from(*m);
        }
        let most = year.days.minutes.iter().copied().max().unwrap_or(0);
        let top = year.days.minutes.iter().position(|m| *m == most);
        // En uzun kesintisiz dinleme.
        let (mut best, mut start) = ((0, 0), 0);
        for (i, m) in year.days.minutes.iter().enumerate() {
            if *m == 0 {
                start = i + 1;
            } else if i - start > best.1 - best.0 {
                best = (start, i);
            }
        }
        let shape = profile.clone();
        let bump = |h: usize, at: f32, wide: f32| {
            let d = (h as f32 - at + 36.0).rem_euclid(24.0) - 12.0;
            (-d * d / wide).exp()
        };
        let heat = std::array::from_fn(|day| {
            std::array::from_fn(|h| {
                let noise = 0.6 + 0.6 * ((day * 24 + h * 7) % 11) as f32 / 11.0;
                let v = match shape {
                    Profile::Morning(_) => {
                        0.09 + 0.3 * bump(h, 18.0, 9.0) + 0.85 * bump(h, 7.0, 4.0)
                    }
                    Profile::Weekend(_) if day > 4 => 0.15 + 0.85 * bump(h, 15.0, 26.0),
                    Profile::Weekend(_) => 0.05 + 0.26 * bump(h, 19.0, 9.0),
                    Profile::Balanced => 0.2 + 0.5 * bump(h, 15.0, 60.0),
                    _ => 0.1 + 0.24 * bump(h, 19.0, 10.0) + 0.8 * bump(h, 1.0, 7.0),
                };
                (300.0 * noise * v) as u32
            })
        });
        Story {
            month_minutes,
            artist: Some(Artist {
                name: "Göl Saati".into(),
                picture: self.picture("gol"),
                share: 18,
                months: std::array::from_fn(|m| month_minutes[m] > 0 && Self::MONTHS[m] == "gol"),
            }),
            five: [
                ("cam", 87),
                ("gol", 64),
                ("limon", 41),
                ("karpuz", 38),
                ("orman", 22),
            ]
            .map(|(id, n)| self.song(id, n, n * 4))
            .to_vec(),
            repeat: Some(Repeat {
                song: self.song("karpuz", 38, 120),
                date: Date { month: 7, day: 9 },
                plays: 14,
            }),
            streak: Some(best),
            top_day: top.map(|i| (i, u64::from(most))),
            profile: Some(profile),
            heat,
            counted_minutes: year.total_minutes,
            short: kind == "az",
            year,
        }
    }
}

/// Bütün kapaklar kaldırılmış hâli.
pub fn bare(mut d: Story) -> Story {
    d.year.month_seeds = [None; 12];
    for s in d.year.song.iter_mut().chain(&mut d.five) {
        s.picture = Picture::default();
    }
    if let Some(a) = &mut d.artist {
        a.picture = Picture::default();
    }
    if let Some(r) = &mut d.repeat {
        r.song.picture = Picture::default();
    }
    d
}
