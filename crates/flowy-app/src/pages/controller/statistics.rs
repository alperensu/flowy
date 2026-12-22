use std::collections::HashMap;

use flowy_plugin_api::Track;
use flowy_store::{
    ListeningStats, PersonalityDetail, PersonalityKind, PersonalityLabel, StatsPreset, StatsRange,
    YearSummary, format_local,
};
use slint::Model;

use super::*;
use crate::{HistoryRow, StatisticRow, StatisticsState, StorySlide};

const HISTORY_PAGE: usize = 48;

type Played = (i64, Track, i64);

#[derive(Default)]
pub(super) struct Statistics {
    generation: u64,
    plays: Vec<Played>,
}

pub(super) fn install(ui: &AppWindow) {
    let state = ui.global::<StatisticsState>();
    state.on_range_selected(|range| {
        with_pages(|p| {
            if let Some(ui) = p.ui() {
                ui.global::<StatisticsState>().set_range(range);
                p.load_statistics();
            }
        })
    });
    state.on_tab_selected(|history| {
        with_pages(|p| {
            if let Some(ui) = p.ui() {
                ui.global::<StatisticsState>().set_history_tab(history);
                p.load_statistics();
            }
        })
    });
    state.on_more_history(|| with_pages(|p| p.load_history(true)));
    state.on_play_history(|id| {
        with_pages(|p| {
            if let Ok(id) = id.parse::<i64>()
                && let Some((_, track, _)) = p.statistics.plays.iter().find(|x| x.0 == id)
            {
                p.send(AppCommand::PlayTrack(track.clone()));
            }
        })
    });
    state.on_remove_history(|id| {
        with_pages(|p| {
            let Ok(id) = id.parse::<i64>() else { return };
            p.store(move |store| match store.remove_play(id) {
                Ok(()) => post_pages(move |p| {
                    p.home_loaded = None;
                    p.invalidate_home_taste();
                    p.statistics.plays.retain(|row| row.0 != id);
                    toast(crate::i18n::t(
                        "Geçmişten kaldırıldı; dinleme istatistikleri değişmez",
                    ));
                    if p.route.0 != Page::Statistics {
                        return;
                    }
                    if let Some(ui) = p.ui() {
                        p.render_history(&ui);
                    }
                }),
                Err(err) => {
                    warn(format!("dinleme kaydı kaldırılamadı: {err:#}"));
                    toast(crate::i18n::t("Dinleme kaydı kaldırılamadı"));
                }
            });
        })
    });
    state.on_open_story(|| with_pages(|p| p.load_year_story()));
    state.on_create_history_list(|| with_pages(|p| p.open_history_range_dialog()));
    let weak = ui.as_weak();
    state.on_save_story(move |x, y, w, h| {
        if let Some(ui) = weak.upgrade() {
            save_story(&ui, x, y, w, h);
        }
    });
}

impl PagesCtl {
    pub(super) fn load_statistics(&mut self) {
        let Some(ui) = self.ui() else { return };
        let s = ui.global::<StatisticsState>();
        s.set_slide(-1);
        s.set_message(crate::i18n::t("Yükleniyor…").into());
        if s.get_history_tab() {
            self.load_history(false);
            return;
        }
        let range = match s.get_range() {
            1 => StatsPreset::ThisMonth,
            2 => StatsPreset::ThisYear,
            3 => StatsPreset::AllTime,
            _ => StatsPreset::ThisWeek,
        };
        self.statistics.generation += 1;
        let generation = self.statistics.generation;
        self.store(move |st| {
            let range = StatsRange::preset(
                range,
                flowy_store::unix_now_ms(),
                flowy_store::local_utc_offset_min(),
            );
            let stats = st.listening_stats(range);
            let covers = match st.recent_plays(10_000) {
                Ok(plays) => plays,
                Err(err) => {
                    warn(format!("istatistik kapakları okunamadı: {err:#}"));
                    Vec::new()
                }
            };
            post_pages(move |p| {
                let Some(ui) = p.statistics_ui(generation) else {
                    return;
                };
                match stats {
                    Ok(stats) => p.render_statistics(&ui, stats, covers),
                    Err(err) => {
                        warn(format!("istatistikler okunamadı: {err:#}"));
                        ui.global::<StatisticsState>()
                            .set_message(crate::i18n::t("İstatistikler okunamadı.").into());
                    }
                }
            });
        });
    }

    fn statistics_ui(&self, generation: u64) -> Option<AppWindow> {
        (generation == self.statistics.generation && self.route.0 == Page::Statistics)
            .then(|| self.ui())
            .flatten()
    }

    fn render_statistics(
        &mut self,
        ui: &AppWindow,
        stats: ListeningStats,
        covers: Vec<(Track, i64)>,
    ) {
        let s = ui.global::<StatisticsState>();
        s.set_minutes(stats.total_minutes.to_string().into());
        s.set_streak(crate::i18n::tn("{n} gün", stats.current_streak_days as usize).into());
        s.set_longest(
            crate::i18n::tn(
                "{n} gün",
                stats.longest_streak.as_ref().map_or(0, |r| r.days) as usize,
            )
            .into(),
        );
        s.set_message(if stats.total_events == 0 {
            crate::i18n::t("Bu aralıkta dinleme kaydı yok.").into()
        } else {
            "".into()
        });
        let hours: [u64; 24] = std::array::from_fn(|i| {
            stats
                .heatmap_minutes
                .iter()
                .map(|day| u64::from(day[i]))
                .sum()
        });
        let peak = hours.iter().copied().max().unwrap_or(0);
        s.set_hours(vec_model(
            hours
                .iter()
                .map(|&n| n as f32 / peak.max(1) as f32)
                .collect(),
        ));
        s.set_peak(hours.iter().position(|&n| n == peak && n != 0).map_or_else(
            SharedString::new,
            |i| {
                crate::i18n::tf(
                    "En yoğun saat {h}:00 · {n} dk",
                    &[("h", &format!("{i:02}")), ("n", &peak)],
                )
                .into()
            },
        ));

        let mut songs = HashMap::new();
        let mut albums = HashMap::new();
        let mut artists = HashMap::new();
        for (track, _) in &covers {
            let art = super::super::row_art_url(track);
            if art.is_empty() {
                continue;
            }
            songs
                .entry((track.provider.as_str(), track.id.as_str()))
                .or_insert_with(|| art.clone());
            if let Some(album) = &track.album {
                albums
                    .entry((track.provider.as_str(), album.id.as_str()))
                    .or_insert_with(|| art.clone());
            }
            for artist in &track.artists {
                let key = artist.id.as_ref().map_or_else(
                    || format!("name:{}", flowy_store::normalize_name(&artist.name)),
                    |id| format!("id:{}:{id}", track.provider),
                );
                artists.entry(key).or_insert_with(|| art.clone());
            }
        }
        let row = |title: &str, plays, art: Option<&SharedString>| StatisticRow {
            title: super::super::ui_text(title),
            subtitle: crate::i18n::tn("{n} dinleme", plays as usize).into(),
            art_url: art.cloned().unwrap_or_default(),
            art: Image::default(),
        };
        s.set_songs(vec_model(
            stats
                .top_tracks
                .iter()
                .take(8)
                .map(|t| {
                    row(
                        &t.title,
                        t.plays,
                        songs.get(&(t.provider.as_str(), t.track_id.as_str())),
                    )
                })
                .collect(),
        ));
        s.set_artists(vec_model(
            stats
                .top_artists
                .iter()
                .take(8)
                .map(|t| row(&t.name, t.plays, artists.get(&t.key)))
                .collect(),
        ));
        s.set_albums(vec_model(
            stats
                .top_albums
                .iter()
                .take(8)
                .map(|t| {
                    row(
                        &t.name,
                        t.plays,
                        albums.get(&(t.provider.as_str(), t.album_id.as_str())),
                    )
                })
                .collect(),
        ));
        for model in [s.get_songs(), s.get_artists(), s.get_albums()] {
            for r in model.iter() {
                self.want_art(r.art_url, 42, false);
            }
        }
    }

    fn load_history(&mut self, append: bool) {
        let Some(ui) = self.ui() else { return };
        let s = ui.global::<StatisticsState>();
        if append && s.get_busy() {
            return;
        }
        if !append {
            self.statistics.plays.clear();
            s.set_history(vec_model(Vec::new()));
        }
        s.set_busy(true);
        self.statistics.generation += 1;
        let generation = self.statistics.generation;
        let before = self.statistics.plays.last().map(|(seq, _, at)| (*at, *seq));
        self.store(move |st| {
            let rows = st.play_history(before, HISTORY_PAGE + 1);
            post_pages(move |p| {
                let Some(ui) = p.statistics_ui(generation) else {
                    return;
                };
                let s = ui.global::<StatisticsState>();
                s.set_busy(false);
                match rows {
                    Ok(rows) => {
                        s.set_history_more(rows.len() > HISTORY_PAGE);
                        p.statistics
                            .plays
                            .extend(rows.into_iter().take(HISTORY_PAGE));
                        p.render_history(&ui);
                    }
                    Err(err) => {
                        warn(format!("dinleme geçmişi okunamadı: {err:#}"));
                        s.set_message(crate::i18n::t("Dinleme geçmişi okunamadı.").into());
                    }
                }
            });
        });
    }

    fn render_history(&mut self, ui: &AppWindow) {
        let s = ui.global::<StatisticsState>();
        let offset = flowy_store::local_utc_offset_min();
        let mut previous = String::new();
        let rows = self
            .statistics
            .plays
            .iter()
            .map(|(seq, track, at)| {
                let stamp = format_local(at.saturating_mul(1000), offset);
                let (date, time) = stamp.split_once(' ').unwrap_or((&stamp, ""));
                let day = if previous == date {
                    SharedString::new()
                } else {
                    previous = date.to_owned();
                    date.split('-').rev().collect::<Vec<_>>().join(".").into()
                };
                HistoryRow {
                    id: seq.to_string().into(),
                    day,
                    time: time.into(),
                    track: StatisticRow {
                        title: super::super::ui_text(&track.title),
                        subtitle: super::super::ui_text(
                            &track
                                .artists
                                .iter()
                                .map(|a| a.name.as_str())
                                .collect::<Vec<_>>()
                                .join(", "),
                        ),
                        art_url: super::super::row_art_url(track),
                        art: Image::default(),
                    },
                }
            })
            .collect::<Vec<_>>();
        s.set_message(if rows.is_empty() {
            crate::i18n::t("Dinleme geçmişi boş.").into()
        } else {
            "".into()
        });
        s.set_history(vec_model(rows));
        for row in s.get_history().iter() {
            self.want_art(row.track.art_url, 42, false);
        }
    }

    fn load_year_story(&self) {
        let year = format_local(
            flowy_store::unix_now_ms(),
            flowy_store::local_utc_offset_min(),
        )
        .split('-')
        .next()
        .and_then(|s| s.parse::<i32>().ok());
        let Some(year) = year else { return };
        let generation = self.statistics.generation;
        self.store(move |st| {
            let result = st.year_summary(year, flowy_store::local_utc_offset_min());
            post_pages(move |p| {
                let Some(ui) = p.statistics_ui(generation) else {
                    return;
                };
                match result {
                    Ok(summary) => {
                        let s = ui.global::<StatisticsState>();
                        s.set_slides(vec_model(year_slides(summary)));
                        s.set_paused(false);
                        s.set_slide(0);
                    }
                    Err(err) => {
                        warn(format!("yılın özeti hazırlanamadı: {err:#}"));
                        toast(crate::i18n::t("Yılın özeti hazırlanamadı"));
                    }
                }
            });
        });
    }
}

/// Kişilik etiketinin adı. Kaynak metin Türkçedir; gösterim dilini `t` seçer.
fn personality_title(kind: PersonalityKind) -> &'static str {
    use crate::i18n::t;
    match kind {
        PersonalityKind::GeceKusu => t("Gece Kuşu"),
        PersonalityKind::Kasif => t("Kâşif"),
        PersonalityKind::SadikHayran => t("Sadık Hayran"),
        PersonalityKind::Tekrarci => t("Tekrarcı"),
        PersonalityKind::HaftaSonuDinleyicisi => t("Hafta Sonu Dinleyicisi"),
        PersonalityKind::Sabahci => t("Sabahçı"),
        PersonalityKind::Dengeli => t("Dengeli Dinleyici"),
    }
}

/// Kişilik etiketinin açıklaması. `flowy-store` yalnız sayıları verir; cümleleri
/// buradaki çeviri kataloğu kurar. Store'un ürettiği kind ve detail eşleşmeleri
/// dışındaki kombinasyonlar boş metin verir.
fn personality_description(label: &PersonalityLabel) -> String {
    use crate::i18n::{t, tf};
    match (label.kind, &label.detail) {
        (PersonalityKind::GeceKusu, PersonalityDetail::Percent(percent)) => tf(
            "Dinlemelerinin %{percent} kadarı gece 22:00 ile 04:00 arasında geçti.",
            &[("percent", percent)],
        ),
        (PersonalityKind::HaftaSonuDinleyicisi, PersonalityDetail::Percent(percent)) => tf(
            "Dinlemelerinin %{percent} kadarı cumartesi ve pazar günlerine denk geldi.",
            &[("percent", percent)],
        ),
        (PersonalityKind::Sabahci, PersonalityDetail::Percent(percent)) => tf(
            "Dinlemelerinin %{percent} kadarı sabah 05:00 ile 10:00 arasında geçti.",
            &[("percent", percent)],
        ),
        (
            PersonalityKind::Kasif,
            PersonalityDetail::Explorer {
                artists,
                new_artists,
            },
        ) => tf(
            "Bu yıl dinlediğin {artists} sanatçıdan {new_artists} tanesini ilk kez keşfettin.",
            &[("artists", artists), ("new_artists", new_artists)],
        ),
        (PersonalityKind::SadikHayran, PersonalityDetail::Loyal { percent, artist }) => tf(
            "Dinlemelerinin %{percent} kadarı {artist} ile geçti.",
            &[("percent", percent), ("artist", artist)],
        ),
        (PersonalityKind::Tekrarci, PersonalityDetail::Repeat { track, plays }) => tf(
            "\"{track}\" şarkısını tam {plays} kez dinledin.",
            &[("track", track), ("plays", plays)],
        ),
        (PersonalityKind::Dengeli, PersonalityDetail::Plain) => {
            t("Dinlemelerin güne, haftaya ve sanatçılara dengeli yayılıyor.").to_owned()
        }
        _ => String::new(),
    }
}

fn year_slides(y: YearSummary) -> Vec<StorySlide> {
    let slide =
        |kicker: &str, title: String, detail: String, count: Option<(u64, &str)>| StorySlide {
            kicker: kicker.into(),
            title: super::super::ui_text(&title),
            detail: super::super::ui_text(&detail),
            count: count.map_or(-1, |(n, _)| i32::try_from(n).unwrap_or(i32::MAX)),
            count_label: count.map_or("", |(_, label)| label).into(),
        };
    let mut slides = vec![slide(
        crate::i18n::t("Yılın özeti"),
        crate::i18n::tf("{year} senin ritminle", &[("year", &y.year)]),
        crate::i18n::tn("{n} gün dinledin", y.days_listened as usize),
        Some((y.stats.total_minutes, crate::i18n::t("dakika"))),
    )];
    if let Some(song) = y.stats.top_tracks.first() {
        slides.push(slide(
            crate::i18n::t("En çok dinlediğin şarkı"),
            song.title.clone(),
            song.artists.join(", "),
            None,
        ));
    }
    if let Some(artist) = y.stats.top_artists.first() {
        slides.push(slide(
            crate::i18n::t("En çok dinlediğin sanatçı"),
            artist.name.clone(),
            String::new(),
            Some((artist.plays, crate::i18n::t("dinleme"))),
        ));
    }
    if let Some(label) = &y.primary_label {
        slides.push(slide(
            crate::i18n::t("Dinleyici profilin"),
            personality_title(label.kind).to_owned(),
            personality_description(label),
            None,
        ));
    }
    slides.push(slide(
        crate::i18n::t("Flowy · Yılın özeti"),
        y.year.to_string(),
        match (y.stats.top_artists.first(), y.stats.top_tracks.first()) {
            (Some(a), Some(t)) => crate::i18n::tf(
                "{artist} · {track}\n{artists} farklı sanatçı · {tracks} farklı şarkı",
                &[
                    ("artist", &a.name),
                    ("track", &t.title),
                    ("artists", &y.stats.distinct_artists),
                    ("tracks", &y.stats.distinct_tracks),
                ],
            ),
            _ => crate::i18n::t("Bu yıl için henüz yeterli dinleme kaydı yok.").into(),
        },
        Some((y.stats.total_minutes, crate::i18n::t("dakika"))),
    ));
    slides
}

pub(super) fn apply_art(ui: &AppWindow, url: &str, img: &Image) {
    let s = ui.global::<StatisticsState>();
    for model in [s.get_songs(), s.get_artists(), s.get_albums()] {
        fill(&model, url, img, |r| &r.art_url, |r, i| r.art = i);
    }
    fill(
        &s.get_history(),
        url,
        img,
        |r| &r.track.art_url,
        |r, i| r.track.art = i,
    );
}

/// Sayfadan çıkınca kapakları bırakır: modeller globaldir, görüntüler bellekte kalırdı.
pub(super) fn strip_art(ui: &AppWindow) {
    let s = ui.global::<StatisticsState>();
    for model in [s.get_songs(), s.get_artists(), s.get_albums()] {
        for (i, mut row) in model.iter().enumerate() {
            if row.art.size().width != 0 {
                row.art = Image::default();
                model.set_row_data(i, row);
            }
        }
    }
    let history = s.get_history();
    for (i, mut row) in history.iter().enumerate() {
        if row.track.art.size().width != 0 {
            row.track.art = Image::default();
            history.set_row_data(i, row);
        }
    }
}

fn save_story(ui: &AppWindow, x: f32, y: f32, w: f32, h: f32) {
    let window = ui.window();
    let Ok(pixels) = window.take_snapshot() else {
        toast(crate::i18n::t("Özet kartı görüntülenemedi"));
        return;
    };
    let scale = window.scale_factor();
    let units = |v: f32| (v * scale).round().max(0.0) as u32;
    let (x, y, w, h) = (units(x), units(y), units(w), units(h));
    if w == 0
        || h == 0
        || x.saturating_add(w) > pixels.width()
        || y.saturating_add(h) > pixels.height()
    {
        toast(crate::i18n::t("Özet kartı görüntülenemedi"));
        return;
    }
    let mut card = image::RgbaImage::new(w, h);
    for (i, line) in card
        .as_flat_samples_mut()
        .samples
        .chunks_exact_mut((w * 4) as usize)
        .enumerate()
    {
        let start = ((y as usize + i) * pixels.width() as usize + x as usize) * 4;
        line.copy_from_slice(&pixels.as_bytes()[start..start + line.len()]);
    }
    if !crate::window::save_png(window, "Yılın özeti kartını kaydet", move |path| {
        let Some(path) = path else { return };
        if card.save_with_format(path, image::ImageFormat::Png).is_ok() {
            toast(crate::i18n::t("Özet kartı kaydedildi"));
        } else {
            toast(crate::i18n::t("Özet kartı kaydedilemedi"));
        }
    }) {
        toast(crate::i18n::t("Kaydetme penceresi açılamadı"));
    }
}
