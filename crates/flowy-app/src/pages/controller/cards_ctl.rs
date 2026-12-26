//! Paylaşım kartlarının ve yıl özetinin verisi: istatistikler depodan, kapaklar görsel
//! önbelleğinden, dalga kayıtlıysa depodan okunur. Hepsi bu cihazdaki dinlemelerdir. Arayüz
//! beklemez: kart, veri hazır olunca açılır.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use flowy_plugin_api::Track;
use flowy_store::{
    ListeningStats, LocalDate, PersonalityDetail, PersonalityKind, StatsPreset, StatsRange, Store,
    TrackStat, YearSummary,
};

use super::*;
use crate::StoryState;
use crate::card_sheet::{self, CardSource, Spec, TextAction};
use crate::cards::color;
use crate::cards::draw::{Card, Cover, Format};
use crate::cards::fit::Measure;
use crate::cards::share::{self, List, MAX_SLICES, Month, Slice, Week};
use crate::cards::story::{Artist, Profile, Repeat, Story};
use crate::cards::when::{self, Date};
use crate::cards::year::{Days, Picture, Song, Year};
use crate::i18n::t;
use crate::lyric_card::clean_line;

/// Kapaklar için en çok beklenen süre; gelmeyen kapak yok sayılır (sonra önbellekten gelir).
const COVER_WAIT: Duration = Duration::from_secs(4);
/// Kart genişliğindeki kapak (1080 piksellik dışa aktarmada keskin).
const FULL_PX: u32 = 1080;
/// Şerit ve dilim kapağı.
const PART_PX: u32 = 480;
/// Yalnız rengi okunan kapak.
const SEED_PX: u32 = 160;
/// En çok dinlenenlerden yapılan listenin boyu.
pub(super) const TOP_LIST: usize = 25;

type Want = (String, u32);
type Covers = HashMap<Want, Arc<Cover>>;

/// Dinleme geçmişindeki şarkılar: istatistik satırının kapağı ve süresi buradan bulunur.
struct Known {
    tracks: HashMap<(String, String), Track>,
    artists: HashMap<String, Track>,
}

impl Known {
    fn load(st: &Store) -> Known {
        let plays = st.recent_plays(10_000).unwrap_or_else(|e| {
            warn(format!("kart kapakları okunamadı: {e:#}"));
            Vec::new()
        });
        let mut out = Known {
            tracks: HashMap::new(),
            artists: HashMap::new(),
        };
        for (track, _) in plays {
            if !track.thumbnails.is_empty() {
                for a in &track.artists {
                    let key = a.id.as_ref().filter(|i| !i.is_empty()).map_or_else(
                        || format!("name:{}", flowy_store::normalize_name(&a.name)),
                        |id| format!("id:{}:{id}", track.provider),
                    );
                    out.artists.entry(key).or_insert_with(|| track.clone());
                }
            }
            out.tracks
                .entry((track.provider.clone(), track.id.clone()))
                .or_insert(track);
        }
        out
    }

    fn track(&self, s: &TrackStat) -> Option<&Track> {
        self.tracks.get(&(s.provider.clone(), s.track_id.clone()))
    }
}

/// İstatistikteki adlarla, kapağı ve süresi bilinmeyen şarkı.
pub(super) fn bare_track(s: &TrackStat) -> Track {
    Track {
        provider: s.provider.clone(),
        id: s.track_id.clone(),
        title: s.title.clone(),
        artists: s
            .artists
            .iter()
            .map(|name| flowy_plugin_api::ArtistRef {
                id: None,
                name: name.clone(),
            })
            .collect(),
        album: None,
        duration_ms: None,
        thumbnails: Vec::new(),
        explicit: false,
        view_count: None,
    }
}

fn want(track: Option<&Track>, px: u32) -> Option<Want> {
    let url = super::super::thumb_url(&track?.thumbnails, px);
    (!url.is_empty()).then(|| (super::super::sized_thumb(&url, px), px))
}

fn picture(covers: &Covers, want: &Option<Want>) -> Picture {
    Picture::new(want.as_ref().and_then(|w| covers.get(w)).cloned())
}

/// Bir şarkının kapaksız verisi ve istediği kapak.
#[derive(Clone, Default)]
struct Raw {
    song: Song,
    art: Option<Want>,
}

impl Raw {
    fn stat(st: &Store, known: &Known, s: &TrackStat, px: u32) -> Raw {
        let track = known.track(s);
        Raw {
            song: Song {
                title: clean_line(&s.title),
                artist: clean_line(&s.artists.join(", ")),
                peaks: st
                    .peaks_get(&s.provider, &s.track_id, flowy_core::PEAKS_VERSION)
                    .unwrap_or_default(),
                plays: s.plays,
                minutes: s.minutes,
                seconds: track.and_then(|t| t.duration_ms).unwrap_or(0) / 1000,
                ..Song::default()
            },
            art: want(track, px),
        }
    }

    fn track(st: &Store, t: &Track, px: u32) -> Raw {
        let names: Vec<&str> = t.artists.iter().map(|a| a.name.as_str()).collect();
        Raw {
            song: Song {
                title: clean_line(&t.title),
                artist: clean_line(&names.join(", ")),
                peaks: st
                    .peaks_get(&t.provider, &t.id, flowy_core::PEAKS_VERSION)
                    .unwrap_or_default(),
                seconds: t.duration_ms.unwrap_or(0) / 1000,
                ..Song::default()
            },
            art: want(Some(t), px),
        }
    }

    fn done(self, covers: &Covers) -> Song {
        Song {
            picture: picture(covers, &self.art),
            ..self.song
        }
    }
}

fn date(d: LocalDate) -> Date {
    Date {
        month: usize::from(d.month).saturating_sub(1),
        day: u32::from(d.day),
    }
}

/// Yılın kaçıncı günü (0'dan); başka yılın günü `None`.
fn day_of_year(year: i32, d: LocalDate) -> Option<usize> {
    if d.year != year {
        return None;
    }
    let before: u32 = (0..usize::from(d.month).saturating_sub(1))
        .map(|m| when::month_days(year, m))
        .sum();
    Some((before + u32::from(d.day)).saturating_sub(1) as usize)
}

/// Dinlenmiş gün, süresi yarım dakikanın altında kalsa da çizgisiz görünmez.
fn day_minutes(d: &flowy_store::DayStat) -> u32 {
    let least = u64::from(d.plays > 0);
    d.minutes.max(least).min(u64::from(u32::MAX)) as u32
}

/// Yılın günleri. `daily` bugüne kadar gelir; geçmiş yılda son güne kadar.
fn year_days(y: &YearSummary) -> Days {
    let length: u32 = (0..12).map(|m| when::month_days(y.year, m)).sum();
    let mut minutes = vec![0; length as usize];
    let mut today = 0;
    for d in &y.stats.daily {
        if let Some(i) = day_of_year(y.year, d.date).filter(|i| *i < minutes.len()) {
            minutes[i] = day_minutes(d);
            today = today.max(i);
        }
    }
    Days {
        year: y.year,
        minutes,
        today,
        listened: y.days_listened,
    }
}

fn percent(share: f64) -> u64 {
    share.round().clamp(0.0, 100.0) as u64
}

/// Yılın kapaksız hâli ve gereken kapaklar.
struct RawYear {
    story: Story,
    song: Option<Raw>,
    artist: Option<Want>,
    months: [Option<Want>; 12],
    five: Vec<Raw>,
    repeat: Option<Raw>,
}

impl RawYear {
    fn new(st: &Store, y: &YearSummary) -> RawYear {
        let known = Known::load(st);
        let stats = &y.stats;
        let song = stats
            .top_tracks
            .first()
            .map(|s| Raw::stat(st, &known, s, FULL_PX));
        let five: Vec<Raw> = stats
            .top_tracks
            .iter()
            .take(5)
            .map(|s| Raw::stat(st, &known, s, PART_PX))
            .collect();
        let artist_art = |key: &str, px| want(known.artists.get(key), px);
        let top = stats.top_artists.first();
        let repeat = stats.most_repeated_in_a_day.as_ref().map(|r| {
            let track = known.tracks.get(&(r.provider.clone(), r.track_id.clone()));
            let raw = Raw {
                song: Song {
                    title: clean_line(&r.title),
                    artist: clean_line(&r.artists.join(", ")),
                    ..Song::default()
                },
                art: want(track, PART_PX),
            };
            (raw, r)
        });
        let days = year_days(y);
        let profile = y.primary_label.as_ref().and_then(|l| {
            Some(match (l.kind, &l.detail) {
                (PersonalityKind::GeceKusu, PersonalityDetail::Percent(p)) => Profile::Night(*p),
                (PersonalityKind::Sabahci, PersonalityDetail::Percent(p)) => Profile::Morning(*p),
                (PersonalityKind::HaftaSonuDinleyicisi, PersonalityDetail::Percent(p)) => {
                    Profile::Weekend(*p)
                }
                (PersonalityKind::Dengeli, _) => Profile::Balanced,
                (
                    PersonalityKind::Kasif,
                    PersonalityDetail::Explorer {
                        artists,
                        new_artists,
                    },
                ) => Profile::Explorer {
                    artists: *artists,
                    new_artists: *new_artists,
                },
                (PersonalityKind::SadikHayran, PersonalityDetail::Loyal { percent, artist }) => {
                    Profile::Loyal {
                        percent: *percent,
                        artist: clean_line(artist),
                        picture: Picture::default(),
                    }
                }
                (PersonalityKind::Tekrarci, PersonalityDetail::Repeat { track, plays }) => {
                    Profile::Repeater {
                        track: clean_line(track),
                        plays: *plays,
                        picture: Picture::default(),
                    }
                }
                _ => return None,
            })
        });
        let story = Story {
            month_minutes: std::array::from_fn(|m| y.months.get(m).map_or(0, |m| m.minutes)),
            artist: top.map(|a| Artist {
                name: clean_line(&a.name),
                picture: Picture::default(),
                share: percent(a.share_pct),
                months: std::array::from_fn(|m| {
                    y.months
                        .get(m)
                        .and_then(|m| m.top_artist.as_ref())
                        .is_some_and(|x| x.key == a.key)
                }),
            }),
            five: Vec::new(),
            repeat: repeat.as_ref().map(|(_, r)| Repeat {
                song: Song::default(),
                date: date(r.date),
                plays: r.plays,
            }),
            streak: stats.longest_streak.as_ref().and_then(|s| {
                let at = |d| day_of_year(y.year, d);
                Some((at(s.start)?, at(s.end)?))
            }),
            top_day: y
                .top_day
                .as_ref()
                .and_then(|d| Some((day_of_year(y.year, d.date)?, d.minutes))),
            profile,
            heat: stats.heatmap_minutes,
            counted_minutes: stats.counted_listened_ms / 60_000,
            short: y.insufficient_data,
            year: Year {
                days,
                total_minutes: stats.total_minutes,
                artist: top.map(|a| clean_line(&a.name)),
                ..Year::default()
            },
        };
        RawYear {
            story,
            song,
            artist: top.and_then(|a| artist_art(&a.key, PART_PX * 2)),
            months: std::array::from_fn(|m| {
                let a = y.months.get(m)?.top_artist.as_ref()?;
                artist_art(&a.key, SEED_PX)
            }),
            five,
            repeat: repeat.map(|(raw, _)| raw),
        }
    }

    fn wants(&self) -> Vec<Want> {
        let mut out: Vec<Want> = Vec::new();
        let song = self.song.iter().chain(&self.five).chain(&self.repeat);
        out.extend(song.filter_map(|r| r.art.clone()));
        out.extend(self.artist.clone());
        out.extend(self.months.iter().flatten().cloned());
        out
    }

    fn done(self, covers: &Covers) -> Story {
        let mut s = self.story;
        s.year.song = self.song.map(|r| r.done(covers));
        s.year.month_seeds = self.months.map(|w| picture(covers, &w).seed);
        s.five = self.five.into_iter().map(|r| r.done(covers)).collect();
        let artist = picture(covers, &self.artist);
        if let Some(a) = &mut s.artist {
            a.picture = artist.clone();
        }
        if let (Some(r), Some(raw)) = (&mut s.repeat, self.repeat) {
            r.song = raw.done(covers);
        }
        match &mut s.profile {
            Some(Profile::Loyal { picture, .. }) => *picture = artist,
            Some(Profile::Repeater { picture, .. }) => {
                *picture = s
                    .year
                    .song
                    .as_ref()
                    .map(|s| s.picture.clone())
                    .unwrap_or_default();
            }
            _ => {}
        }
        s
    }
}

fn raw_week(stats: &ListeningStats, song: Option<Raw>) -> (Week, Option<Raw>) {
    let mut minutes = [None; 7];
    for d in &stats.daily {
        minutes[d.date.weekday().min(6)] = Some(day_minutes(d));
    }
    // Aralık pazartesiden başlar; hafta her zaman yedi gündür.
    let from = stats.daily.first().map(|d| d.date);
    let (from, to) = from.map_or_else(Default::default, |d| {
        let monday = d.weekday() as u32;
        let start = date(d);
        let mut end = Date {
            month: start.month,
            day: start.day + 6 - monday,
        };
        let length = when::month_days(d.year, start.month);
        if end.day > length {
            end = Date {
                month: (start.month + 1) % 12,
                day: end.day - length,
            };
        }
        (start, end)
    });
    let week = Week {
        from,
        to,
        minutes,
        song: None,
    };
    (week, song)
}

fn raw_month(stats: &ListeningStats) -> Option<Month> {
    let first = stats.daily.first()?.date;
    let month = date(first).month;
    let mut minutes = vec![0; when::month_days(first.year, month) as usize];
    let mut today = 0;
    for d in stats.daily.iter().filter(|d| d.date.month == first.month) {
        let i = usize::from(d.date.day).saturating_sub(1);
        if let Some(m) = minutes.get_mut(i) {
            *m = day_minutes(d);
            today = today.max(i);
        }
    }
    Some(Month {
        year: first.year,
        month,
        minutes,
        today,
        song: None,
    })
}

/// Tek görünümlü kartların çizimi.
enum One {
    Song(Song),
    List(List),
    Week(Week),
    Month(Month),
}

impl CardSource for One {
    fn card(&self, _look: i32, format: Format, measure: &dyn Measure) -> Card {
        match self {
            One::Song(s) => share::song(s, format, measure),
            One::List(l) => share::list(l, format, measure),
            One::Week(w) => share::week(w, format, measure),
            One::Month(m) => share::month(m, format, measure),
        }
    }
}

impl One {
    fn seed(&self) -> Option<color::Seed> {
        let song = |s: &Option<Song>| s.as_ref().and_then(|s| s.picture.seed);
        match self {
            One::Song(s) => s.picture.seed,
            One::List(l) => l.slices.iter().find_map(|s| s.picture.seed),
            One::Week(w) => song(&w.song),
            One::Month(m) => song(&m.song),
        }
    }

    fn spec(self, link: Option<String>) -> Spec {
        let link_action = link.map(TextAction::link);
        let song_line = |s: &Option<Song>| {
            s.as_ref().map(|s| {
                let name = if s.artist.is_empty() {
                    s.title.clone()
                } else {
                    format!("{} ({})", s.title, s.artist)
                };
                format!(
                    " {}",
                    crate::i18n::tf("En çok çalan şarkı: {song}.", &[("song", &name)])
                )
            })
        };
        let summary = |head: String, minutes: u64, song: &Option<Song>| {
            let song = song_line(song).unwrap_or_default();
            TextAction::text(format!("{head}: {}.{song} Flowy", when::length(minutes)))
        };
        let (kind, title, text, name) = match &self {
            One::Song(s) => ("song", t("Şarkıyı paylaş"), link_action, s.title.clone()),
            One::List(l) => ("list", t("Listeyi paylaş"), link_action, l.name.clone()),
            One::Week(w) => {
                let range = when::span(w.from, w.to);
                let text = summary(range.clone(), w.total(), &w.song);
                ("week", t("Haftanı paylaş"), Some(text), range)
            }
            One::Month(m) => {
                let name = when::month_year(m.month, m.year);
                let text = summary(name.clone(), m.total(), &m.song);
                ("month", t("Ayını paylaş"), Some(text), name)
            }
        };
        Spec {
            kind,
            title: title.to_string(),
            looks: vec![(0, String::new())],
            format: Format::Post,
            accent: color::on_surface(self.seed().as_ref(), card_sheet::SURFACE),
            text,
            file: card_sheet::file_stem("Flowy", &name),
            source: Arc::new(self),
        }
    }
}

/// Dalgası beklenen şarkı kartı.
struct WaitingSong {
    key: String,
    song: Song,
    source: Arc<dyn CardSource>,
}

thread_local! {
    static WAITING: std::cell::RefCell<Option<WaitingSong>> = const { std::cell::RefCell::new(None) };
    static STORY_KEY: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

/// Kart sayfası kapandı: beklenen şarkının kapağı bellekte durmasın.
pub(crate) fn card_closed() {
    WAITING.set(None);
}

/// İstenen dalga geldi: açık şarkı kartı ve yıl özeti onunla yenilenir.
pub(super) fn on_peaks(ui: &AppWindow, key: &str, peaks: &[u8]) {
    let updated = WAITING.with_borrow_mut(|w| {
        let w = w.as_mut().filter(|w| w.key == key)?;
        w.song.peaks = peaks.to_vec();
        let source: Arc<dyn CardSource> = Arc::new(One::Song(w.song.clone()));
        Some((std::mem::replace(&mut w.source, source.clone()), source))
    });
    if let Some((old, new)) = updated {
        card_sheet::replace(ui, &old, new, vec![(0, String::new())]);
    }
    if STORY_KEY.with_borrow(|k| k == key) {
        crate::year_story::on_peaks(ui, peaks);
    }
}

impl PagesCtl {
    /// Depodan okuyup kapakları bekler, sonucu arayüzde `open`'a verir. Aynı anda tek iş.
    fn prepare_card<R: Send + 'static, D: Send + 'static>(
        &mut self,
        read: impl FnOnce(&Store) -> anyhow::Result<Option<R>> + Send + 'static,
        wants: fn(&R) -> Vec<Want>,
        done: impl FnOnce(R, &Covers) -> D + Send + 'static,
        open: impl FnOnce(&mut PagesCtl, &AppWindow, D) + Send + 'static,
    ) {
        let Some(ui) = self.ui() else { return };
        let busy = ui.global::<StoryState>();
        if busy.get_loading() {
            return;
        }
        busy.set_loading(true);
        let thumbs = self.thumbs.clone();
        self.store(move |st| {
            let raw = read(st);
            let work = move || {
                let result = raw.map(|raw| {
                    raw.map(|raw| {
                        let covers = thumbs
                            .map(|l| l.covers(wants(&raw), COVER_WAIT))
                            .unwrap_or_default();
                        done(raw, &covers)
                    })
                });
                post_pages(move |p| {
                    let Some(ui) = p.ui() else { return };
                    ui.global::<StoryState>().set_loading(false);
                    match result {
                        Ok(Some(d)) => open(p, &ui, d),
                        Ok(None) => toast(t("Bu aralıkta dinleme kaydı yok.")),
                        Err(e) => {
                            warn(format!("kart verisi okunamadı: {e:#}"));
                            toast(t("Kart hazırlanamadı. Yeniden dene."));
                        }
                    }
                });
            };
            // Kapak beklemek depo iş parçacığını tutmasın.
            let started = std::thread::Builder::new()
                .name("flowy-kart-veri".into())
                .spawn(work);
            if let Err(e) = started {
                warn(format!("kart verisi başlatılamadı: {e}"));
                post_pages(|p| {
                    if let Some(ui) = p.ui() {
                        ui.global::<StoryState>().set_loading(false);
                    }
                });
            }
        });
    }

    /// Yılın özeti: hikâyeyi açar.
    pub(super) fn open_year_story(&mut self) {
        self.year(|p, ui, (story, track)| {
            // Hazırlanırken sayfadan çıkıldıysa hikâye kendiliğinden açılmaz.
            if p.route.0 != Page::Statistics {
                return;
            }
            p.story_wave(&story, track);
            crate::year_story::open(ui, Arc::new(story));
        });
    }

    fn year(
        &mut self,
        open: impl FnOnce(&mut PagesCtl, &AppWindow, (Story, Option<Track>)) + Send + 'static,
    ) {
        let offset = flowy_store::local_utc_offset_min();
        let now = flowy_store::format_local(flowy_store::unix_now_ms(), offset);
        let Some(year) = now.split('-').next().and_then(|y| y.parse().ok()) else {
            return;
        };
        self.prepare_card(
            move |st| {
                let y = st.year_summary(year, offset)?;
                let track = y
                    .stats
                    .top_tracks
                    .first()
                    .and_then(|s| Known::load(st).track(s).cloned());
                Ok(Some((RawYear::new(st, &y), track)))
            },
            |(raw, _)| raw.wants(),
            |(raw, track), covers| (raw.done(covers), track),
            open,
        );
    }

    /// Yılın şarkısının dalgası kayıtlı değilse (ses bu cihazdaysa) hesaplatılır.
    fn story_wave(&mut self, story: &Story, track: Option<Track>) {
        let missing = story.year.song.as_ref().is_some_and(|s| s.peaks.is_empty());
        if let Some(track) = track.filter(|_| missing) {
            STORY_KEY.set(track_key(&track));
            self.card_wave_for(track);
        }
    }

    /// "Paylaş": seçili aralığın kartı (hafta, ay ya da yıl).
    pub(super) fn share_range(&mut self, range: i32) {
        let offset = flowy_store::local_utc_offset_min();
        let now = flowy_store::unix_now_ms();
        let top = |st: &Store, stats: &ListeningStats| {
            let first = stats.top_tracks.first()?;
            Some(Raw::stat(st, &Known::load(st), first, FULL_PX))
        };
        match range {
            0 => self.prepare_card(
                move |st| {
                    let range = StatsRange::preset(StatsPreset::ThisWeek, now, offset);
                    let stats = st.listening_stats(range)?;
                    if stats.total_events == 0 {
                        return Ok(None);
                    }
                    let song = top(st, &stats);
                    Ok(Some(raw_week(&stats, song)))
                },
                |(_, song)| song.iter().filter_map(|s| s.art.clone()).collect(),
                |(mut week, song), covers| {
                    week.song = song.map(|s| s.done(covers));
                    One::Week(week)
                },
                |_, ui, one| card_sheet::open(ui, one.spec(None)),
            ),
            1 => self.prepare_card(
                move |st| {
                    let range = StatsRange::preset(StatsPreset::ThisMonth, now, offset);
                    let stats = st.listening_stats(range)?;
                    if stats.total_events == 0 {
                        return Ok(None);
                    }
                    let song = top(st, &stats);
                    Ok(raw_month(&stats).map(|m| (m, song)))
                },
                |(_, song)| song.iter().filter_map(|s| s.art.clone()).collect(),
                |(mut month, song), covers| {
                    month.song = song.map(|s| s.done(covers));
                    One::Month(month)
                },
                |_, ui, one| card_sheet::open(ui, one.spec(None)),
            ),
            2 => self.year(|_, ui, (story, _)| {
                if story.short {
                    toast(t("Bu yılın izi henüz kısa"));
                } else {
                    crate::year_story::share(ui, &story.year);
                }
            }),
            _ => {}
        }
    }

    /// Şarkı kartı.
    pub(super) fn share_song(&mut self, track: Track) {
        let link = (!flowy_core::is_local(&track))
            .then(|| crate::pages::share::track_url(&track.id))
            .flatten();
        let read = track.clone();
        self.prepare_card(
            move |st| Ok(Some(Raw::track(st, &read, FULL_PX))),
            |raw| raw.art.iter().cloned().collect(),
            |raw, covers| raw.done(covers),
            move |p, ui, song| {
                let missing = song.peaks.is_empty();
                let spec = One::Song(song.clone()).spec(link);
                let source = spec.source.clone();
                card_sheet::open(ui, spec);
                if missing {
                    WAITING.set(Some(WaitingSong {
                        key: track_key(&track),
                        song,
                        source,
                    }));
                    p.card_wave_for(track);
                }
            },
        );
    }

    /// İstatistiklerdeki `index`. şarkının kartı.
    pub(super) fn share_top_song(&mut self, index: i32) {
        let song = usize::try_from(index)
            .ok()
            .and_then(|i| self.statistics.top.get(i))
            .cloned();
        if let Some(track) = song {
            self.share_song(track);
        }
    }

    /// İstatistiklerdeki aralığın en çok dinlenenleri, liste kartı olarak.
    pub(super) fn share_top_list(&mut self, range: i32) {
        let tracks: Vec<Track> = self.statistics.top.iter().take(TOP_LIST).cloned().collect();
        let name = match range {
            0 => t("Bu hafta en çok dinlediklerim"),
            1 => t("Bu ay en çok dinlediklerim"),
            2 => t("Bu yıl en çok dinlediklerim"),
            _ => t("En çok dinlediklerim"),
        };
        self.share_list(name.to_string(), None, move |_| Ok(tracks));
    }

    /// Liste kartı. `link` listenin paylaşılabilir adresidir.
    pub(super) fn share_list(
        &mut self,
        name: String,
        link: Option<String>,
        tracks: impl FnOnce(&Store) -> anyhow::Result<Vec<Track>> + Send + 'static,
    ) {
        self.prepare_card(
            move |st| {
                let tracks = tracks(st)?;
                if tracks.is_empty() {
                    return Ok(None);
                }
                let seconds = |t: &Track| t.duration_ms.unwrap_or(0) / 1000;
                let list = List {
                    name: clean_line(&name),
                    songs: tracks.len() as u64,
                    seconds: tracks.iter().map(seconds).sum(),
                    slices: Vec::new(),
                };
                let slices: Vec<(Option<Want>, u64)> = tracks
                    .iter()
                    .take(MAX_SLICES)
                    .map(|t| (want(Some(t), PART_PX), seconds(t)))
                    .collect();
                Ok(Some((list, slices)))
            },
            |(_, slices)| slices.iter().filter_map(|(w, _)| w.clone()).collect(),
            |(mut list, slices), covers| {
                list.slices = slices
                    .into_iter()
                    .map(|(want, seconds)| Slice {
                        picture: picture(covers, &want),
                        seconds,
                    })
                    .collect();
                One::List(list)
            },
            move |_, ui, one| card_sheet::open(ui, one.spec(link)),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(year: i32, month: u8, day: u8, minutes: u64) -> flowy_store::DayStat {
        flowy_store::DayStat {
            date: LocalDate { year, month, day },
            listened_ms: minutes * 60_000,
            minutes,
            plays: u64::from(minutes > 0),
        }
    }

    #[test]
    fn days_find_their_place_in_the_year() {
        let at = |y, month, day| {
            day_of_year(
                y,
                LocalDate {
                    year: y,
                    month,
                    day,
                },
            )
        };
        assert_eq!(at(2026, 1, 1), Some(0));
        assert_eq!(at(2026, 3, 14), Some(72));
        assert_eq!(at(2028, 12, 31), Some(365));
        let other = LocalDate {
            year: 2025,
            month: 12,
            day: 31,
        };
        assert_eq!(day_of_year(2026, other), None);
        // 20 saniyelik dinleme de o gün dinlenmiştir.
        let mut d = day(2026, 1, 1, 0);
        d.plays = 1;
        assert_eq!(day_minutes(&d), 1);
        assert_eq!(day_minutes(&day(2026, 1, 1, 0)), 0);
    }

    /// Ekranda yazan sınır, deponun uyguladığı sınırdır.
    #[test]
    fn the_short_year_floor_is_the_one_the_store_applies() {
        let offset = flowy_store::local_utc_offset_min();
        let now = flowy_store::unix_now_ms();
        let year = flowy_store::format_local(now, offset)[..4].parse().unwrap();
        let store = Store::open_in_memory().unwrap();
        let track = Track {
            provider: "yt".into(),
            id: "a".into(),
            title: "Şarkı".into(),
            artists: Vec::new(),
            album: None,
            duration_ms: Some(600_000),
            thumbnails: Vec::new(),
            explicit: false,
            view_count: None,
        };
        let mut short = Vec::new();
        for i in 0..crate::cards::story::MIN_MINUTES as i64 {
            let ev = flowy_store::ListenEvent::from_track(
                &track,
                60_000,
                now - 1000 - i,
                flowy_store::EndedReason::Completed,
                offset,
            );
            assert!(store.record_listen(ev).unwrap());
            short.push(store.year_summary(year, offset).unwrap().insufficient_data);
        }
        let last = short.pop();
        assert!(short.iter().all(|s| *s) && last == Some(false));
    }

    #[test]
    fn weeks_and_months_leave_the_future_open() {
        let store = Store::open_in_memory().unwrap();
        let mut stats = store.listening_stats(StatsRange::new(0, 1, 0)).unwrap();
        // 28 Aralık 2026 pazartesi: hafta yeni yıla taşar.
        stats.daily = vec![
            day(2026, 12, 28, 40),
            day(2026, 12, 29, 0),
            day(2026, 12, 30, 25),
        ];
        let (w, _) = raw_week(&stats, None);
        assert_eq!(
            w.minutes,
            [Some(40), Some(0), Some(25), None, None, None, None]
        );
        assert_eq!((w.from.month, w.from.day), (11, 28));
        assert_eq!((w.to.month, w.to.day), (0, 3));

        stats.daily = (1..=12).map(|d| day(2028, 2, d, 5)).collect();
        let m = raw_month(&stats).unwrap();
        assert_eq!((m.minutes.len(), m.today, m.month), (29, 11, 1));
        assert_eq!(m.total(), 60);
        stats.daily.clear();
        assert!(raw_month(&stats).is_none());
    }
}
