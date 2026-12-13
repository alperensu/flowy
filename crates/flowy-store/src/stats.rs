//! Listening statistics and the year-end summary, computed locally from
//! `listen_events`.
//!
//! Conventions:
//! - Ranges are `[start_ms, end_ms)` in unix milliseconds; range boundaries
//!   (week, month, year) use the caller's UTC offset.
//! - Each event is bucketed (hour, weekday, day, month) by the UTC offset
//!   stored with it, i.e. the user's local time when they listened.
//! - "Minutes" are actual listened time of every stored event (>= 5 s),
//!   counted or not. "Plays" are counted listens (>= 30 s, or completed after
//!   hearing at least half of the track).
//! - Artist identity: `id:<provider>:<artist id>` when the credit has an id,
//!   else `name:<normalized name>`. Every credited artist of a track gets the
//!   full listen, so artist shares can add up to more than 100 %.

use std::collections::{BTreeMap, HashMap, HashSet};

use rusqlite::types::ValueRef;
use rusqlite::{Connection, Row, params};
use serde::Serialize;

use crate::Store;
use crate::listening::{COUNTED_LISTEN_MS, COUNTED_SQL, artists_from_json};
use crate::taste::normalize_name;

const MS_PER_MIN: u64 = 60_000;
const MS_PER_HOUR: i64 = 3_600_000;
const MS_PER_DAY: i64 = 86_400_000;
/// Local time of an event, in SQL.
const LOCAL_SQL: &str = "(started_at + utc_offset_min * 60000)";

pub const TOP_TRACKS: usize = 50;
pub const TOP_ARTISTS: usize = 50;
pub const TOP_ALBUMS: usize = 20;
pub const TOP_NEW_ARTISTS: usize = 50;
/// Accumulator maps stop admitting new artists beyond this size.
const MAX_ARTIST_KEYS: usize = 50_000;
/// Daily series length cap (most recent days kept).
const MAX_DAILY_DAYS: i64 = 2_000;
/// Below this many counted minutes a year summary is marked insufficient.
pub const MIN_SUMMARY_COUNTED_MS: u64 = 60 * MS_PER_MIN;

const MONTHS_TR: [&str; 12] = [
    "Ocak", "Şubat", "Mart", "Nisan", "Mayıs", "Haziran", "Temmuz", "Ağustos", "Eylül", "Ekim",
    "Kasım", "Aralık",
];
const WEEKDAYS_TR: [&str; 7] = [
    "Pazartesi",
    "Salı",
    "Çarşamba",
    "Perşembe",
    "Cuma",
    "Cumartesi",
    "Pazar",
];

// ---- calendar ----------------------------------------------------------------------------

/// Days since 1970-01-01 for a proleptic Gregorian date.
pub(crate) fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = m as i64;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Inverse of [`days_from_civil`].
pub(crate) fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Local day number of a UTC instant.
fn local_day(ms: i64, utc_offset_min: i32) -> i64 {
    ms.saturating_add(utc_offset_min as i64 * 60_000)
        .div_euclid(MS_PER_DAY)
}

/// UTC instant of local midnight starting `day`.
fn day_start_ms(day: i64, utc_offset_min: i32) -> i64 {
    day.saturating_mul(MS_PER_DAY)
        .saturating_sub(utc_offset_min as i64 * 60_000)
}

/// Monday = 0 ... Sunday = 6 (1970-01-01 was a Thursday).
fn weekday_of_day(day: i64) -> usize {
    (day + 3).rem_euclid(7) as usize
}

/// `YYYY-MM-DD HH:MM` in the event's local time.
pub fn format_local(ms: i64, utc_offset_min: i32) -> String {
    let local = ms.saturating_add(utc_offset_min as i64 * 60_000);
    let day = local.div_euclid(MS_PER_DAY);
    let rem = local.rem_euclid(MS_PER_DAY);
    let (y, m, d) = civil_from_days(day);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}",
        rem / MS_PER_HOUR,
        (rem % MS_PER_HOUR) / 60_000
    )
}

/// A calendar date in the user's local time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct LocalDate {
    pub year: i32,
    pub month: u8,
    pub day: u8,
}

impl LocalDate {
    fn from_day(day: i64) -> LocalDate {
        let (y, m, d) = civil_from_days(day);
        LocalDate {
            year: y as i32,
            month: m as u8,
            day: d as u8,
        }
    }

    fn day_number(self) -> i64 {
        days_from_civil(self.year as i64, self.month as u32, self.day as u32)
    }

    /// Monday = 0 ... Sunday = 6.
    pub fn weekday(self) -> usize {
        weekday_of_day(self.day_number())
    }

    /// Turkish weekday name ("Pazartesi").
    pub fn weekday_name(self) -> &'static str {
        WEEKDAYS_TR[self.weekday()]
    }

    /// Turkish long form, e.g. "12 Aralık 2026".
    pub fn label(self) -> String {
        format!(
            "{} {} {}",
            self.day,
            month_name_tr(self.month).unwrap_or(""),
            self.year
        )
    }
}

/// Turkish month name for 1..=12.
pub fn month_name_tr(month: u8) -> Option<&'static str> {
    MONTHS_TR.get((month as usize).checked_sub(1)?).copied()
}

/// Turkish weekday name, Monday = 0.
pub fn weekday_name_tr(weekday: usize) -> Option<&'static str> {
    WEEKDAYS_TR.get(weekday).copied()
}

// ---- ranges ------------------------------------------------------------------------------

/// Preset ranges for the statistics page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum StatsPreset {
    /// Monday 00:00 (local) until now.
    ThisWeek,
    /// The 1st of this month until now.
    ThisMonth,
    /// January 1st until now.
    ThisYear,
    /// Today and the 6 days before it.
    Last7Days,
    /// Today and the 29 days before it.
    Last30Days,
    AllTime,
}

/// How [`StatsRange::previous`] picks the comparison range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum RangeAlign {
    /// The equal-length span right before.
    Rolling,
    /// The same elapsed span from the previous Monday.
    Week,
    /// The same elapsed span from the 1st of the previous month (clamped to
    /// that month's end).
    Month,
    /// The same elapsed span from January 1st of the previous year (clamped).
    Year,
}

/// `[start_ms, end_ms)` in unix ms, plus the offset used for range-level
/// calendar maths (today, streak reference day, calendar comparison).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct StatsRange {
    pub start_ms: i64,
    pub end_ms: i64,
    pub utc_offset_min: i32,
    pub align: RangeAlign,
}

impl StatsRange {
    /// A custom range; compared with the equal-length span right before it.
    pub fn new(start_ms: i64, end_ms: i64, utc_offset_min: i32) -> StatsRange {
        StatsRange {
            start_ms: start_ms.max(0),
            end_ms: end_ms.max(start_ms.max(0)),
            utc_offset_min,
            align: RangeAlign::Rolling,
        }
    }

    fn aligned(mut self, align: RangeAlign) -> StatsRange {
        self.align = align;
        self
    }

    pub fn preset(p: StatsPreset, now_ms: i64, utc_offset_min: i32) -> StatsRange {
        let today = local_day(now_ms, utc_offset_min);
        let end = now_ms.saturating_add(1);
        let (start_day, align) = match p {
            StatsPreset::ThisWeek => (today - weekday_of_day(today) as i64, RangeAlign::Week),
            StatsPreset::ThisMonth => {
                let (y, m, _) = civil_from_days(today);
                (days_from_civil(y, m, 1), RangeAlign::Month)
            }
            StatsPreset::ThisYear => {
                let (y, _, _) = civil_from_days(today);
                (days_from_civil(y, 1, 1), RangeAlign::Year)
            }
            StatsPreset::Last7Days => (today - 6, RangeAlign::Rolling),
            StatsPreset::Last30Days => (today - 29, RangeAlign::Rolling),
            StatsPreset::AllTime => return StatsRange::new(0, end, utc_offset_min),
        };
        StatsRange::new(day_start_ms(start_day, utc_offset_min), end, utc_offset_min).aligned(align)
    }

    pub fn this_week(now_ms: i64, utc_offset_min: i32) -> StatsRange {
        Self::preset(StatsPreset::ThisWeek, now_ms, utc_offset_min)
    }

    pub fn this_month(now_ms: i64, utc_offset_min: i32) -> StatsRange {
        Self::preset(StatsPreset::ThisMonth, now_ms, utc_offset_min)
    }

    pub fn this_year(now_ms: i64, utc_offset_min: i32) -> StatsRange {
        Self::preset(StatsPreset::ThisYear, now_ms, utc_offset_min)
    }

    pub fn last_7_days(now_ms: i64, utc_offset_min: i32) -> StatsRange {
        Self::preset(StatsPreset::Last7Days, now_ms, utc_offset_min)
    }

    pub fn last_30_days(now_ms: i64, utc_offset_min: i32) -> StatsRange {
        Self::preset(StatsPreset::Last30Days, now_ms, utc_offset_min)
    }

    pub fn all_time(now_ms: i64, utc_offset_min: i32) -> StatsRange {
        Self::preset(StatsPreset::AllTime, now_ms, utc_offset_min)
    }

    /// The whole local calendar year (compared with the previous year).
    pub fn year(year: i32, utc_offset_min: i32) -> StatsRange {
        let y = (year as i64).clamp(-1_000_000, 1_000_000);
        StatsRange::new(
            day_start_ms(days_from_civil(y, 1, 1), utc_offset_min),
            day_start_ms(days_from_civil(y + 1, 1, 1), utc_offset_min),
            utc_offset_min,
        )
        .aligned(RangeAlign::Year)
    }

    /// The comparison range (see [`RangeAlign`]); `None` for unbounded ("all
    /// time") or empty ranges.
    pub fn previous(&self) -> Option<StatsRange> {
        if self.start_ms <= 0 {
            return None;
        }
        let len = self.end_ms.checked_sub(self.start_ms).filter(|l| *l > 0)?;
        let off = self.utc_offset_min;
        let start_day = local_day(self.start_ms, off);
        let (y, m, _) = civil_from_days(start_day);
        // (previous period start, this period's end).
        let (start, period_end) = match self.align {
            RangeAlign::Rolling => (self.start_ms.checked_sub(len)?, i64::MAX),
            RangeAlign::Week => (self.start_ms.checked_sub(7 * MS_PER_DAY)?, i64::MAX),
            RangeAlign::Month => {
                let (py, pm) = if m == 1 { (y - 1, 12) } else { (y, m - 1) };
                let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
                (
                    day_start_ms(days_from_civil(py, pm, 1), off),
                    day_start_ms(days_from_civil(ny, nm, 1), off),
                )
            }
            RangeAlign::Year => (
                day_start_ms(days_from_civil(y - 1, 1, 1), off),
                day_start_ms(days_from_civil(y + 1, 1, 1), off),
            ),
        };
        if start < 0 {
            return None;
        }
        // A whole month/year compares with the whole previous one.
        let end = if self.end_ms >= period_end {
            self.start_ms
        } else {
            start.checked_add(len)?.min(self.start_ms)
        };
        Some(StatsRange {
            start_ms: start,
            end_ms: end,
            utc_offset_min: off,
            align: self.align,
        })
    }
}

// ---- results -----------------------------------------------------------------------------

fn minutes(ms: u64) -> u64 {
    (ms + MS_PER_MIN / 2) / MS_PER_MIN
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TrackStat {
    pub provider: String,
    pub track_id: String,
    pub title: String,
    pub artists: Vec<String>,
    pub album_name: Option<String>,
    /// Counted plays.
    pub plays: u64,
    pub listened_ms: u64,
    pub minutes: u64,
}

/// Window of the artist page's "most played track" (the 30-day play count is inside it).
pub const ARTIST_TOP_WINDOW_DAYS: i64 = 90;
/// Upper bound on events examined for one artist page: far above any realistic 90-day
/// history (about 5,500 counted plays a day), so it only guards pathological databases.
pub const ARTIST_SCAN_ROWS: usize = 500_000;

/// Personal listening history for an artist page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArtistListeningStats {
    pub plays_last_30_days: u64,
    /// Most played track of the last `ARTIST_TOP_WINDOW_DAYS` days.
    pub top_track: Option<String>,
    pub first_listen: Option<LocalDate>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ArtistStat {
    /// Stable identity (see module docs).
    pub key: String,
    pub id: Option<String>,
    pub name: String,
    pub plays: u64,
    pub listened_ms: u64,
    pub minutes: u64,
    /// Share of the range's total listened time, 0..=100.
    pub share_pct: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AlbumStat {
    pub provider: String,
    pub album_id: String,
    pub name: String,
    pub artists: Vec<String>,
    pub plays: u64,
    pub listened_ms: u64,
    pub minutes: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DayStat {
    pub date: LocalDate,
    pub listened_ms: u64,
    pub minutes: u64,
    pub plays: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Streak {
    pub days: u32,
    pub start: LocalDate,
    pub end: LocalDate,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RepeatDay {
    pub date: LocalDate,
    pub provider: String,
    pub track_id: String,
    pub title: String,
    pub artists: Vec<String>,
    pub plays: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Comparison {
    pub previous: StatsRange,
    pub previous_listened_ms: u64,
    pub previous_minutes: u64,
    pub previous_plays: u64,
    /// `None` when the previous range had nothing to compare with.
    pub minutes_change_pct: Option<f64>,
    pub plays_change_pct: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ListeningStats {
    pub range: StatsRange,
    pub total_listened_ms: u64,
    pub total_minutes: u64,
    /// Listened time of counted listens only.
    pub counted_listened_ms: u64,
    pub counted_plays: u64,
    /// Every stored event (>= 5 s), counted or not.
    pub total_events: u64,
    pub skipped: u64,
    /// `skipped / total_events`, 0..=1.
    pub skip_rate: f64,
    pub distinct_tracks: u64,
    pub distinct_artists: u64,
    pub distinct_albums: u64,
    pub top_tracks: Vec<TrackStat>,
    pub top_artists: Vec<ArtistStat>,
    pub top_albums: Vec<AlbumStat>,
    /// Minutes by `[weekday (Monday = 0)][local hour]`.
    pub heatmap_minutes: [[u32; 24]; 7],
    /// One entry per local day, gaps filled with zeros.
    pub daily: Vec<DayStat>,
    pub longest_streak: Option<Streak>,
    /// Consecutive listening days ending today (or yesterday) as of the range
    /// end, looking at all history.
    pub current_streak_days: u32,
    /// Artists whose first-ever counted listen falls inside the range.
    pub new_artist_count: u64,
    pub new_artists: Vec<ArtistStat>,
    pub most_repeated_in_a_day: Option<RepeatDay>,
    pub peak_day: Option<DayStat>,
    pub comparison: Option<Comparison>,
}

/// Year-end "dinleyici kişiliği".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub enum PersonalityKind {
    GeceKusu,
    Kasif,
    SadikHayran,
    Tekrarci,
    HaftaSonuDinleyicisi,
    Sabahci,
    /// Fallback when no other label applies.
    Dengeli,
}

/// The values a personality label's text is built from. Titles and sentences
/// are written by the UI layer (flowy-app), so the store stays language-neutral.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum PersonalityDetail {
    /// No numbers (the fallback label).
    Plain,
    /// Rounded share of listening, in percent.
    Percent(u64),
    /// `artists`: artists listened to this year; `new_artists`: first heard this year.
    Explorer { artists: u64, new_artists: u64 },
    /// `percent`: share of listening; `artist`: the top artist's name.
    Loyal { percent: u64, artist: String },
    /// `track`: the most repeated track's title; `plays`: its play count.
    Repeat { track: String, plays: u64 },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PersonalityLabel {
    pub kind: PersonalityKind,
    /// Values for the localized title and description.
    pub detail: PersonalityDetail,
    /// How far past its threshold (>= 1.0 for qualifying labels).
    pub score: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MonthSummary {
    pub month: u8,
    pub listened_ms: u64,
    pub minutes: u64,
    pub plays: u64,
    pub top_artist: Option<ArtistStat>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FirstListen {
    pub provider: String,
    pub track_id: String,
    pub title: String,
    pub artists: Vec<String>,
    pub started_at_ms: i64,
    pub date: LocalDate,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct YearSummary {
    pub year: i32,
    pub stats: ListeningStats,
    /// Fewer than 60 counted minutes: the UI should show an empty state
    /// instead of a summary; labels are empty.
    pub insufficient_data: bool,
    pub primary_label: Option<PersonalityLabel>,
    /// Up to two.
    pub secondary_labels: Vec<PersonalityLabel>,
    /// Always 12 entries (January first).
    pub months: Vec<MonthSummary>,
    pub first_listen: Option<FirstListen>,
    pub days_listened: u32,
    /// "En çok dinlediğin gün".
    pub top_day: Option<DayStat>,
}

// ---- computation -------------------------------------------------------------------------

/// Stable artist identity (see module docs).
pub(crate) fn artist_key(provider: &str, id: Option<&str>, name: &str) -> Option<String> {
    match id.filter(|i| !i.is_empty()) {
        Some(id) => Some(format!("id:{provider}:{id}")),
        None => {
            let n = normalize_name(name);
            (!n.is_empty()).then(|| format!("name:{n}"))
        }
    }
}

/// Distinct artist keys (with display data) of one stored credit list.
pub(crate) fn credit_keys(provider: &str, json: &str) -> Vec<(String, Option<String>, String)> {
    let mut seen = HashSet::new();
    artists_from_json(json)
        .into_iter()
        .filter_map(|a| {
            let key = artist_key(provider, a.id.as_deref(), &a.name)?;
            seen.insert(key.clone()).then_some((key, a.id, a.name))
        })
        .collect()
}

fn names(json: &str) -> Vec<String> {
    artists_from_json(json)
        .into_iter()
        .map(|a| a.name)
        .collect()
}

fn pct_change(cur: u64, prev: u64) -> Option<f64> {
    (prev > 0).then(|| (cur as f64 - prev as f64) * 100.0 / prev as f64)
}

/// Borrowed text column (NULL and non-text read as "").
fn text<'a>(row: &'a Row<'_>, i: usize) -> rusqlite::Result<&'a str> {
    match row.get_ref(i)? {
        ValueRef::Text(t) => std::str::from_utf8(t).map_err(rusqlite::Error::Utf8Error),
        _ => Ok(""),
    }
}

/// Range totals: (events, listened ms, counted plays). Served by the covering
/// `listen_events_started_at` index.
fn totals(conn: &Connection, r: &StatsRange) -> rusqlite::Result<(u64, u64, u64)> {
    conn.query_row(
        &format!(
            "SELECT COUNT(*), COALESCE(SUM(listened_ms), 0), COALESCE(SUM({COUNTED_SQL}), 0)
             FROM listen_events WHERE started_at >= ?1 AND started_at < ?2"
        ),
        params![r.start_ms, r.end_ms],
        |row| {
            Ok((
                row.get::<_, i64>(0)? as u64,
                row.get::<_, i64>(1)? as u64,
                row.get::<_, i64>(2)? as u64,
            ))
        },
    )
}

#[derive(Default)]
struct PlayAcc {
    plays: u64,
    ms: u64,
}

struct TrackAcc {
    provider: String,
    track_id: String,
    acc: PlayAcc,
}

struct AlbumAcc {
    provider: String,
    album_id: String,
    /// A track of the album, for display data.
    track: u32,
    acc: PlayAcc,
}

struct ArtistAcc {
    key: String,
    id: Option<String>,
    name: String,
    /// Listened time of the credit list `name` came from.
    name_ms: u64,
    acc: PlayAcc,
    /// Per-month (ms, plays), only for year summaries.
    months: Option<Box<[(u64, u64); 12]>>,
}

/// One distinct stored credit list.
struct CreditAcc {
    artists: Vec<(u32, String)>,
    ms: u64,
}

/// Interning accumulators for one pass over the range.
#[derive(Default)]
struct Pass {
    track_idx: HashMap<String, u32>,
    tracks: Vec<TrackAcc>,
    albums: HashMap<String, AlbumAcc>,
    credits: HashMap<String, CreditAcc>,
    artist_idx: HashMap<String, u32>,
    artists: Vec<ArtistAcc>,
    /// Counted plays per (track, local day).
    track_days: HashMap<(u32, i64), u32>,
    days: BTreeMap<i64, (u64, u64)>,
    heat_ms: [[u64; 24]; 7],
    month_tot: [(u64, u64); 12],
    total_events: u64,
    total_ms: u64,
    counted: u64,
    counted_ms: u64,
    skipped: u64,
}

/// What a pass over a range produces besides the public stats.
struct Extras {
    heat_ms: [[u64; 24]; 7],
    distinct_artists: u64,
    month_tot: [(u64, u64); 12],
    /// Per-month best artist (12 entries) for year summaries.
    month_top: Vec<Option<ArtistStat>>,
    /// Some counted listen exists before the range (enables Kâşif).
    has_prior_history: bool,
}

fn artist_stat(a: &ArtistAcc, ms: u64, plays: u64, total_ms: u64) -> ArtistStat {
    ArtistStat {
        key: a.key.clone(),
        id: a.id.clone(),
        name: a.name.clone(),
        plays,
        listened_ms: ms,
        minutes: minutes(ms),
        share_pct: if total_ms > 0 {
            ms as f64 * 100.0 / total_ms as f64
        } else {
            0.0
        },
    }
}

fn rank_artists(v: &mut [ArtistStat]) {
    v.sort_by(|a, b| {
        b.listened_ms
            .cmp(&a.listened_ms)
            .then(b.plays.cmp(&a.plays))
            .then_with(|| a.key.cmp(&b.key))
    });
}

/// Latest display data of a track: (title, artists, album name).
fn track_display(
    conn: &Connection,
    provider: &str,
    track_id: &str,
) -> rusqlite::Result<(String, Vec<String>, Option<String>)> {
    conn.query_row(
        "SELECT title, artists_json, album_name FROM listen_events
         WHERE provider = ?1 AND track_id = ?2 ORDER BY started_at DESC, id DESC LIMIT 1",
        params![provider, track_id],
        |row| Ok((row.get(0)?, names(&row.get::<_, String>(1)?), row.get(2)?)),
    )
}

impl Pass {
    #[allow(clippy::too_many_arguments)]
    fn add(
        &mut self,
        buf: &mut String,
        provider: &str,
        track_id: &str,
        json: &str,
        album_id: Option<&str>,
        ms: u64,
        counted: bool,
        skipped: bool,
        local_ms: i64,
        month: Option<usize>,
    ) {
        let c = u64::from(counted);
        self.total_events += 1;
        self.total_ms += ms;
        self.counted += c;
        self.skipped += u64::from(skipped);
        if counted {
            self.counted_ms += ms;
        }
        let day = local_ms.div_euclid(MS_PER_DAY);
        let hour = (local_ms.rem_euclid(MS_PER_DAY) / MS_PER_HOUR) as usize;
        self.heat_ms[weekday_of_day(day)][hour.min(23)] += ms;
        let d = self.days.entry(day).or_default();
        d.0 += ms;
        d.1 += c;
        if let Some(m) = month {
            self.month_tot[m].0 += ms;
            self.month_tot[m].1 += c;
        }

        buf.clear();
        buf.push_str(provider);
        buf.push('\u{1f}');
        buf.push_str(track_id);
        let t = match self.track_idx.get(buf.as_str()) {
            Some(&t) => t,
            None => {
                let t = self.tracks.len() as u32;
                self.track_idx.insert(buf.clone(), t);
                self.tracks.push(TrackAcc {
                    provider: provider.to_string(),
                    track_id: track_id.to_string(),
                    acc: PlayAcc::default(),
                });
                t
            }
        };
        let ta = &mut self.tracks[t as usize].acc;
        ta.plays += c;
        ta.ms += ms;
        if counted {
            *self.track_days.entry((t, day)).or_default() += 1;
        }

        if let Some(album_id) = album_id.filter(|a| !a.is_empty()) {
            buf.clear();
            buf.push_str(provider);
            buf.push('\u{1f}');
            buf.push_str(album_id);
            if !self.albums.contains_key(buf.as_str()) {
                self.albums.insert(
                    buf.clone(),
                    AlbumAcc {
                        provider: provider.to_string(),
                        album_id: album_id.to_string(),
                        track: t,
                        acc: PlayAcc::default(),
                    },
                );
            }
            if let Some(a) = self.albums.get_mut(buf.as_str()) {
                a.acc.plays += c;
                a.acc.ms += ms;
            }
        }

        buf.clear();
        buf.push_str(provider);
        buf.push('\u{1f}');
        buf.push_str(json);
        if !self.credits.contains_key(buf.as_str()) {
            let mut artists = Vec::new();
            for (key, id, name) in credit_keys(provider, json) {
                let idx = match self.artist_idx.get(&key) {
                    Some(&i) => i,
                    None if self.artists.len() < MAX_ARTIST_KEYS => {
                        let i = self.artists.len() as u32;
                        self.artist_idx.insert(key.clone(), i);
                        self.artists.push(ArtistAcc {
                            key,
                            id,
                            name: name.clone(),
                            name_ms: 0,
                            acc: PlayAcc::default(),
                            months: month.map(|_| Box::new([(0, 0); 12])),
                        });
                        i
                    }
                    None => continue,
                };
                artists.push((idx, name));
            }
            self.credits
                .insert(buf.clone(), CreditAcc { artists, ms: 0 });
        }
        if let Some(cr) = self.credits.get_mut(buf.as_str()) {
            cr.ms += ms;
            for (i, _) in &cr.artists {
                let a = &mut self.artists[*i as usize];
                a.acc.plays += c;
                a.acc.ms += ms;
                if let (Some(m), Some(months)) = (month, a.months.as_mut()) {
                    months[m].0 += ms;
                    months[m].1 += c;
                }
            }
        }
    }

    /// Display each artist under its most listened spelling.
    fn settle_names(&mut self) {
        for cr in self.credits.values() {
            for (i, name) in &cr.artists {
                let a = &mut self.artists[*i as usize];
                if cr.ms > a.name_ms {
                    a.name_ms = cr.ms;
                    a.name.clone_from(name);
                }
            }
        }
    }
}

/// Month slot (0..12) of a local day within `year`; neighbouring-year days
/// (possible with a different stored offset) clamp to January / December.
fn month_slot(day: i64, year: i32) -> usize {
    let (y, m, _) = civil_from_days(day);
    match y.cmp(&(year as i64)) {
        std::cmp::Ordering::Less => 0,
        std::cmp::Ordering::Greater => 11,
        std::cmp::Ordering::Equal => (m as usize).clamp(1, 12) - 1,
    }
}

fn compute(
    conn: &Connection,
    r: StatsRange,
    now_ms: i64,
    year: Option<i32>,
) -> rusqlite::Result<(ListeningStats, Extras)> {
    // A full scan beats index lookups when the range covers much of the table.
    let (in_range, _, _) = totals(conn, &r)?;
    let table_rows: i64 =
        conn.query_row("SELECT COUNT(*) FROM listen_events", [], |row| row.get(0))?;
    let hint = if in_range.saturating_mul(3) > table_rows as u64 {
        "NOT INDEXED"
    } else {
        ""
    };
    let mut pass = Pass::default();
    {
        let mut stmt = conn.prepare(&format!(
            "SELECT provider, track_id, artists_json, album_id, listened_ms, started_at,
                    utc_offset_min, ended_reason, counted
             FROM listen_events {hint} WHERE started_at >= ?1 AND started_at < ?2"
        ))?;
        let mut rows = stmt.query(params![r.start_ms, r.end_ms])?;
        let mut buf = String::new();
        while let Some(row) = rows.next()? {
            let ms = row.get::<_, i64>(4)?.max(0) as u64;
            let started: i64 = row.get(5)?;
            let off: i64 = row.get(6)?;
            let reason = text(row, 7)?;
            let counted = row.get::<_, i64>(8)? != 0;
            let skipped = reason == "skipped" && ms < COUNTED_LISTEN_MS;
            let local_ms = started + off * 60_000;
            let month = year.map(|y| month_slot(local_ms.div_euclid(MS_PER_DAY), y));
            let album = match row.get_ref(3)? {
                ValueRef::Text(_) => Some(text(row, 3)?),
                _ => None,
            };
            pass.add(
                &mut buf,
                text(row, 0)?,
                text(row, 1)?,
                text(row, 2)?,
                album,
                ms,
                counted,
                skipped,
                local_ms,
                month,
            );
        }
    }
    pass.settle_names();
    let total_ms = pass.total_ms;

    // Top tracks (by counted plays).
    let mut order: Vec<usize> = (0..pass.tracks.len())
        .filter(|&i| pass.tracks[i].acc.plays > 0)
        .collect();
    let distinct_tracks = order.len() as u64;
    order.sort_by(|&a, &b| {
        let (x, y) = (&pass.tracks[a], &pass.tracks[b]);
        y.acc
            .plays
            .cmp(&x.acc.plays)
            .then(y.acc.ms.cmp(&x.acc.ms))
            .then_with(|| x.provider.cmp(&y.provider))
            .then_with(|| x.track_id.cmp(&y.track_id))
    });
    let mut top_tracks = Vec::with_capacity(TOP_TRACKS);
    for &i in order.iter().take(TOP_TRACKS) {
        let t = &pass.tracks[i];
        let (title, artists, album_name) = track_display(conn, &t.provider, &t.track_id)?;
        top_tracks.push(TrackStat {
            provider: t.provider.clone(),
            track_id: t.track_id.clone(),
            title,
            artists,
            album_name,
            plays: t.acc.plays,
            listened_ms: t.acc.ms,
            minutes: minutes(t.acc.ms),
        });
    }

    // Top albums (by minutes).
    let mut albums: Vec<&AlbumAcc> = pass.albums.values().filter(|a| a.acc.plays > 0).collect();
    let distinct_albums = albums.len() as u64;
    albums.sort_by(|x, y| {
        y.acc
            .ms
            .cmp(&x.acc.ms)
            .then(y.acc.plays.cmp(&x.acc.plays))
            .then_with(|| x.provider.cmp(&y.provider))
            .then_with(|| x.album_id.cmp(&y.album_id))
    });
    let mut top_albums = Vec::with_capacity(TOP_ALBUMS);
    for a in albums.into_iter().take(TOP_ALBUMS) {
        let t = &pass.tracks[a.track as usize];
        let (_, artists, album_name) = track_display(conn, &t.provider, &t.track_id)?;
        top_albums.push(AlbumStat {
            provider: a.provider.clone(),
            album_id: a.album_id.clone(),
            name: album_name.unwrap_or_default(),
            artists,
            plays: a.acc.plays,
            listened_ms: a.acc.ms,
            minutes: minutes(a.acc.ms),
        });
    }

    // Artists (by minutes); new = first-ever counted listen inside the range.
    let new_keys: HashSet<String> = {
        let mut stmt = conn.prepare(
            "SELECT key FROM listen_artist_first
             WHERE first_counted_at >= ?1 AND first_counted_at < ?2",
        )?;
        stmt.query_map(params![r.start_ms, r.end_ms], |row| row.get(0))?
            .collect::<Result<_, _>>()?
    };
    let mut all_artists: Vec<ArtistStat> = pass
        .artists
        .iter()
        .filter(|a| a.acc.plays > 0)
        .map(|a| artist_stat(a, a.acc.ms, a.acc.plays, total_ms))
        .collect();
    rank_artists(&mut all_artists);
    let distinct_artists = all_artists.len() as u64;
    let new_list: Vec<&ArtistStat> = all_artists
        .iter()
        .filter(|a| new_keys.contains(&a.key))
        .collect();
    let new_artist_count = new_list.len() as u64;
    let new_artists: Vec<ArtistStat> = new_list
        .into_iter()
        .take(TOP_NEW_ARTISTS)
        .cloned()
        .collect();
    let month_top: Vec<Option<ArtistStat>> = if year.is_some() {
        (0..12)
            .map(|m| {
                let mut v: Vec<ArtistStat> = pass
                    .artists
                    .iter()
                    .filter_map(|a| {
                        let (ms, plays) = a.months.as_ref()?[m];
                        (plays > 0).then(|| artist_stat(a, ms, plays, pass.month_tot[m].0))
                    })
                    .collect();
                rank_artists(&mut v);
                v.into_iter().next()
            })
            .collect()
    } else {
        Vec::new()
    };
    all_artists.truncate(TOP_ARTISTS);
    let top_artists = all_artists;

    // Heatmap.
    let mut heatmap_minutes = [[0u32; 24]; 7];
    for (wd, hours) in pass.heat_ms.iter().enumerate() {
        for (h, ms) in hours.iter().enumerate() {
            heatmap_minutes[wd][h] = minutes(*ms).min(u32::MAX as u64) as u32;
        }
    }

    // Daily series, gaps filled.
    let days = &pass.days;
    let to_day = local_day(r.end_ms.min(now_ms.saturating_add(1)) - 1, r.utc_offset_min);
    let mut from_day = if r.start_ms > 0 {
        local_day(r.start_ms, r.utc_offset_min)
    } else {
        days.keys().next().copied().unwrap_or(to_day)
    };
    let mut last_day = to_day;
    if let (Some(&lo), Some(&hi)) = (days.keys().next(), days.keys().next_back()) {
        from_day = from_day.min(lo);
        last_day = last_day.max(hi);
    }
    from_day = from_day.max(last_day - MAX_DAILY_DAYS + 1);
    let daily: Vec<DayStat> = if days.is_empty() && r.start_ms <= 0 {
        Vec::new()
    } else {
        (from_day..=last_day)
            .map(|d| {
                let (ms, plays) = days.get(&d).copied().unwrap_or_default();
                DayStat {
                    date: LocalDate::from_day(d),
                    listened_ms: ms,
                    minutes: minutes(ms),
                    plays,
                }
            })
            .collect()
    };
    let peak_day = daily
        .iter()
        .filter(|d| d.listened_ms > 0)
        .fold(None::<&DayStat>, |best, d| match best {
            Some(b) if b.listened_ms >= d.listened_ms => Some(b),
            _ => Some(d),
        })
        .cloned();

    // Longest streak of days with a counted listen, inside the range.
    let mut longest_streak: Option<Streak> = None;
    let mut run: Option<(i64, i64)> = None;
    for (&d, &(_, plays)) in days {
        if plays == 0 {
            continue;
        }
        let (s, e) = match run {
            Some((s, e)) if e + 1 == d => (s, d),
            _ => (d, d),
        };
        run = Some((s, e));
        let len = (e - s + 1) as u32;
        if longest_streak.as_ref().is_none_or(|b| len > b.days) {
            longest_streak = Some(Streak {
                days: len,
                start: LocalDate::from_day(s),
                end: LocalDate::from_day(e),
            });
        }
    }

    // Current streak as of the range end: walk back over the range's days,
    // then over older history only if the streak reaches the range start.
    let reference = r.end_ms.min(now_ms.saturating_add(1)) - 1;
    let today = local_day(reference, r.utc_offset_min);
    let mut current_streak_days = 0u32;
    let mut expect: Option<i64> = None;
    let mut step = |d: i64| -> bool {
        match expect {
            _ if d > today => true, // another offset put it past "today"
            None if d == today || d == today - 1 => {
                current_streak_days = 1;
                expect = Some(d - 1);
                true
            }
            Some(e) if d == e => {
                current_streak_days += 1;
                expect = Some(d - 1);
                true
            }
            Some(e) if d > e => true, // same day seen again
            _ => false,
        }
    };
    let mut open = true;
    for (&d, &(_, plays)) in days.iter().rev() {
        if plays > 0 && !step(d) {
            open = false;
            break;
        }
    }
    if open && r.start_ms > 0 {
        let mut stmt = conn.prepare(&format!(
            "SELECT DISTINCT {LOCAL_SQL} / 86400000 AS d FROM listen_events
             WHERE started_at < ?1 AND {COUNTED_SQL} ORDER BY d DESC"
        ))?;
        let mut rows = stmt.query(params![r.start_ms])?;
        while let Some(row) = rows.next()? {
            if !step(row.get(0)?) {
                break;
            }
        }
    }

    // Most repeated track within a single local day.
    let best = pass
        .track_days
        .iter()
        .map(|(&(t, d), &n)| (n, d, t))
        .filter(|&(n, _, _)| n >= 2)
        .min_by(|a, b| {
            let (x, y) = (&pass.tracks[a.2 as usize], &pass.tracks[b.2 as usize]);
            b.0.cmp(&a.0)
                .then(a.1.cmp(&b.1))
                .then_with(|| x.provider.cmp(&y.provider))
                .then_with(|| x.track_id.cmp(&y.track_id))
        });
    let most_repeated_in_a_day = match best {
        Some((n, d, t)) => {
            let tr = &pass.tracks[t as usize];
            let (title, artists, _) = track_display(conn, &tr.provider, &tr.track_id)?;
            Some(RepeatDay {
                date: LocalDate::from_day(d),
                provider: tr.provider.clone(),
                track_id: tr.track_id.clone(),
                title,
                artists,
                plays: n as u64,
            })
        }
        None => None,
    };

    let has_prior_history = r.start_ms > 0
        && conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM listen_artist_first WHERE first_counted_at < ?1)",
            params![r.start_ms],
            |row| row.get::<_, bool>(0),
        )?;

    let comparison = match r.previous() {
        Some(prev) => {
            let (_, pms, pplays) = totals(conn, &prev)?;
            Some(Comparison {
                previous: prev,
                previous_listened_ms: pms,
                previous_minutes: minutes(pms),
                previous_plays: pplays,
                minutes_change_pct: pct_change(total_ms, pms),
                plays_change_pct: pct_change(pass.counted, pplays),
            })
        }
        None => None,
    };

    let stats = ListeningStats {
        range: r,
        total_listened_ms: total_ms,
        total_minutes: minutes(total_ms),
        counted_listened_ms: pass.counted_ms,
        counted_plays: pass.counted,
        total_events: pass.total_events,
        skipped: pass.skipped,
        skip_rate: if pass.total_events > 0 {
            pass.skipped as f64 / pass.total_events as f64
        } else {
            0.0
        },
        distinct_tracks,
        distinct_artists,
        distinct_albums,
        top_tracks,
        top_artists,
        top_albums,
        heatmap_minutes,
        daily,
        longest_streak,
        current_streak_days,
        new_artist_count,
        new_artists,
        most_repeated_in_a_day,
        peak_day,
        comparison,
    };
    Ok((
        stats,
        Extras {
            heat_ms: pass.heat_ms,
            distinct_artists,
            month_tot: pass.month_tot,
            month_top,
            has_prior_history,
        },
    ))
}

// ---- personality labels ------------------------------------------------------------------

/// Thresholds (shares are of total listened time).
pub const NIGHT_SHARE: f64 = 0.35;
pub const EXPLORER_SHARE: f64 = 0.40;
/// Kâşif needs at least this many distinct artists, and listening history from
/// before the year (otherwise every artist of a first year would be "new").
pub const EXPLORER_MIN_ARTISTS: u64 = 5;
pub const LOYAL_SHARE: f64 = 0.20;
pub const REPEAT_PLAYS: u64 = 50;
pub const WEEKEND_SHARE: f64 = 0.40;
pub const MORNING_SHARE: f64 = 0.25;

fn pct(share: f64) -> u64 {
    (share * 100.0).round() as u64
}

fn hour_share(heat: &[[u64; 24]; 7], total: u64, hours: &[usize]) -> f64 {
    if total == 0 {
        return 0.0;
    }
    let s: u64 = heat
        .iter()
        .map(|d| hours.iter().map(|&h| d[h]).sum::<u64>())
        .sum();
    s as f64 / total as f64
}

/// All qualifying labels, best first (deterministic).
fn personality(stats: &ListeningStats, ex: &Extras) -> Vec<PersonalityLabel> {
    let total: u64 = ex.heat_ms.iter().flatten().sum();
    let mut out = Vec::new();
    let mut push = |kind, detail: PersonalityDetail, value: f64, threshold: f64| {
        if threshold > 0.0 {
            out.push(PersonalityLabel {
                kind,
                detail,
                score: value / threshold,
            });
        }
    };

    let night = hour_share(&ex.heat_ms, total, &[22, 23, 0, 1, 2, 3]);
    if night > NIGHT_SHARE {
        push(
            PersonalityKind::GeceKusu,
            PersonalityDetail::Percent(pct(night)),
            night,
            NIGHT_SHARE,
        );
    }
    if ex.has_prior_history && ex.distinct_artists >= EXPLORER_MIN_ARTISTS {
        let share = stats.new_artist_count as f64 / ex.distinct_artists as f64;
        if share > EXPLORER_SHARE {
            push(
                PersonalityKind::Kasif,
                PersonalityDetail::Explorer {
                    artists: ex.distinct_artists,
                    new_artists: stats.new_artist_count,
                },
                share,
                EXPLORER_SHARE,
            );
        }
    }
    if let Some(a) = stats.top_artists.first() {
        let share = a.share_pct / 100.0;
        if share >= LOYAL_SHARE {
            push(
                PersonalityKind::SadikHayran,
                PersonalityDetail::Loyal {
                    percent: pct(share),
                    artist: a.name.clone(),
                },
                share,
                LOYAL_SHARE,
            );
        }
    }
    if let Some(t) = stats.top_tracks.first()
        && t.plays >= REPEAT_PLAYS
    {
        push(
            PersonalityKind::Tekrarci,
            PersonalityDetail::Repeat {
                track: t.title.clone(),
                plays: t.plays,
            },
            t.plays as f64,
            REPEAT_PLAYS as f64,
        );
    }
    let weekend = if total > 0 {
        (ex.heat_ms[5].iter().sum::<u64>() + ex.heat_ms[6].iter().sum::<u64>()) as f64
            / total as f64
    } else {
        0.0
    };
    if weekend > WEEKEND_SHARE {
        push(
            PersonalityKind::HaftaSonuDinleyicisi,
            PersonalityDetail::Percent(pct(weekend)),
            weekend,
            WEEKEND_SHARE,
        );
    }
    let morning = hour_share(&ex.heat_ms, total, &[5, 6, 7, 8, 9]);
    if morning > MORNING_SHARE {
        push(
            PersonalityKind::Sabahci,
            PersonalityDetail::Percent(pct(morning)),
            morning,
            MORNING_SHARE,
        );
    }
    // Stable sort: ties keep the declaration order above.
    out.sort_by(|a, b| b.score.total_cmp(&a.score));
    out
}

impl Store {
    /// Uses the same counted-listen and artist identities as the listening
    /// dashboard. Older name-only credits match by their normalized name.
    pub fn artist_listening_stats(
        &self,
        provider: &str,
        id: &str,
        name: &str,
        utc_offset_min: i32,
    ) -> anyhow::Result<ArtistListeningStats> {
        let id_key = artist_key(provider, Some(id), name);
        let name_key = artist_key(provider, None, name);
        let is_artist =
            |key: &str| id_key.as_deref() == Some(key) || name_key.as_deref() == Some(key);
        let range = StatsRange::last_30_days(self.now_ms(), utc_offset_min);
        let conn = self.conn();
        // Bounded: an indexed range scan over the last `ARTIST_TOP_WINDOW_DAYS` days and
        // at most `ARTIST_SCAN_ROWS` rows, generous enough that unrelated listens do not
        // crowd out this artist's credits in any realistic history.
        let window_start = range
            .end_ms
            .saturating_sub(ARTIST_TOP_WINDOW_DAYS * 86_400_000)
            .min(range.start_ms);
        let mut query = conn.prepare(&format!(
            "SELECT provider, track_id, title, artists_json, started_at FROM listen_events
             WHERE started_at >= ?1 AND started_at < ?2 AND {COUNTED_SQL}
             ORDER BY started_at DESC LIMIT {ARTIST_SCAN_ROWS}"
        ))?;
        let mut rows = query.query([window_start, range.end_ms])?;
        let mut stats = ArtistListeningStats::default();
        let mut tracks: HashMap<(String, String), (u64, String)> = HashMap::new();
        while let Some(row) = rows.next()? {
            let provider = text(row, 0)?;
            if !credit_keys(provider, text(row, 3)?)
                .iter()
                .any(|(key, _, _)| is_artist(key))
            {
                continue;
            }
            let at: i64 = row.get(4)?;
            stats.plays_last_30_days += u64::from(at >= range.start_ms);
            let key = (provider.to_owned(), text(row, 1)?.to_owned());
            let title = text(row, 2)?;
            let track = tracks.entry(key).or_default();
            track.0 += 1;
            if track.1.is_empty() {
                title.clone_into(&mut track.1);
            }
        }
        stats.top_track = tracks
            .into_iter()
            .filter(|(_, (_, title))| !title.is_empty())
            .min_by(|(ka, (a, _)), (kb, (b, _))| b.cmp(a).then_with(|| ka.cmp(kb)))
            .map(|(_, (_, title))| title);
        let recorded_first: Option<i64> = conn.query_row(
            "SELECT MIN(first_counted_at) FROM listen_artist_first WHERE key IN (?1, ?2)
             AND first_counted_at < ?3",
            params![id_key, name_key, range.end_ms],
            |row| row.get(0),
        )?;
        stats.first_listen =
            recorded_first.map(|at| LocalDate::from_day(local_day(at, utc_offset_min)));
        Ok(stats)
    }

    /// Total listened time over the retained history (one covering-index scan).
    pub fn total_listened_ms(&self) -> anyhow::Result<u64> {
        let n: i64 = self.conn().query_row(
            "SELECT COALESCE(SUM(listened_ms), 0) FROM listen_events",
            [],
            |r| r.get(0),
        )?;
        Ok(n.max(0) as u64)
    }

    /// Counted local plays per track id of one provider (indexed by
    /// `listen_events_identity`, bounded by the number of ids asked for).
    pub fn track_play_counts(
        &self,
        provider: &str,
        ids: &[String],
    ) -> anyhow::Result<HashMap<String, u64>> {
        let conn = self.conn();
        let mut query = conn.prepare(&format!(
            "SELECT COUNT(*) FROM listen_events
             WHERE provider = ?1 AND track_id = ?2 AND {COUNTED_SQL}"
        ))?;
        let mut out = HashMap::new();
        for id in ids.iter().take(200) {
            let n: i64 = query.query_row(params![provider, id], |r| r.get(0))?;
            if n > 0 {
                out.insert(id.clone(), n as u64);
            }
        }
        Ok(out)
    }

    fn now_ms(&self) -> i64 {
        self.now().saturating_mul(1000)
    }

    /// Statistics for `range`. See the module docs for conventions.
    pub fn listening_stats(&self, range: StatsRange) -> anyhow::Result<ListeningStats> {
        let now = self.now_ms();
        let conn = self.conn();
        Ok(compute(&conn, range, now, None)?.0)
    }

    /// Year-end summary for the local calendar `year`.
    pub fn year_summary(&self, year: i32, utc_offset_min: i32) -> anyhow::Result<YearSummary> {
        let range = StatsRange::year(year, utc_offset_min);
        let now = self.now_ms();
        let conn = self.conn();
        let (stats, extras) = compute(&conn, range, now, Some(year))?;

        let months: Vec<MonthSummary> = (0..12)
            .map(|i| {
                let (ms, plays) = extras.month_tot[i];
                MonthSummary {
                    month: i as u8 + 1,
                    listened_ms: ms,
                    minutes: minutes(ms),
                    plays,
                    top_artist: extras.month_top.get(i).cloned().flatten(),
                }
            })
            .collect();

        let first_listen = conn
            .query_row(
                &format!(
                    "SELECT provider, track_id, title, artists_json, started_at, utc_offset_min
                     FROM listen_events
                     WHERE started_at >= ?1 AND started_at < ?2 AND {COUNTED_SQL}
                     ORDER BY started_at, id LIMIT 1"
                ),
                params![range.start_ms, range.end_ms],
                |row| {
                    let at: i64 = row.get(4)?;
                    let off: i32 = row.get(5)?;
                    Ok(FirstListen {
                        provider: row.get(0)?,
                        track_id: row.get(1)?,
                        title: row.get(2)?,
                        artists: names(&row.get::<_, String>(3)?),
                        started_at_ms: at,
                        date: LocalDate::from_day(local_day(at, off)),
                    })
                },
            )
            .map(Some)
            .or_else(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Ok(None),
                e => Err(e),
            })?;
        drop(conn);

        let days_listened = stats.daily.iter().filter(|d| d.plays > 0).count() as u32;
        let insufficient_data = stats.counted_listened_ms < MIN_SUMMARY_COUNTED_MS;
        let (primary_label, secondary_labels) = if insufficient_data {
            (None, Vec::new())
        } else {
            let mut labels = personality(&stats, &extras);
            if labels.is_empty() {
                labels.push(PersonalityLabel {
                    kind: PersonalityKind::Dengeli,
                    detail: PersonalityDetail::Plain,
                    score: 1.0,
                });
            }
            let mut it = labels.into_iter();
            let primary = it.next();
            (primary, it.take(2).collect())
        };
        let top_day = stats.peak_day.clone();
        Ok(YearSummary {
            year,
            stats,
            insufficient_data,
            primary_label,
            secondary_labels,
            months,
            first_listen,
            days_listened,
            top_day,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn artist_page_counts_older_matches_in_a_dense_history() {
        const NOW_S: i64 = 1_800_000_000;
        let store = Store::open_in_memory()
            .unwrap()
            .with_clock(std::sync::Arc::new(|| NOW_S));
        let now_ms = NOW_S * 1000;
        let conn = store.conn();
        // More than the former 50k-row limit in the same 30-day window, all newer
        // than the target artist's three listens.
        conn.execute(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 50001)
             INSERT INTO listen_events (provider, track_id, title, artists_json, listened_ms,
                started_at, ended_reason, utc_offset_min, counted)
             SELECT 'ytmusic', 't' || i, 'Parça', '[{\"id\":\"x\",\"name\":\"Başka\"}]', 60000,
                ?1 - i * 1000, 'completed', 0, 1 FROM n",
            [now_ms - 1],
        )
        .unwrap();
        for k in 0..3 {
            conn.execute(
                "INSERT INTO listen_events (provider, track_id, title, artists_json, listened_ms,
                    started_at, ended_reason, utc_offset_min, counted)
                 VALUES ('ytmusic', 'mine', 'Benim', '[{\"id\":\"UCme\",\"name\":\"Ben\"}]',
                    60000, ?1, 'completed', 0, 1)",
                [now_ms - 86_400_000 - k],
            )
            .unwrap();
        }
        let plan: String = conn
            .prepare(&format!(
                "EXPLAIN QUERY PLAN SELECT provider, track_id, title, artists_json, started_at
                 FROM listen_events WHERE started_at >= ?1 AND started_at < ?2 AND {COUNTED_SQL}
                 ORDER BY started_at DESC LIMIT {ARTIST_SCAN_ROWS}"
            ))
            .unwrap()
            .query_map([0i64, 1], |r| r.get::<_, String>(3))
            .unwrap()
            .map(Result::unwrap)
            .collect::<Vec<_>>()
            .join(" | ");
        assert!(
            plan.contains("SEARCH") && plan.contains("listen_events_started_at"),
            "{plan}"
        );
        drop(conn);
        let t = std::time::Instant::now();
        let stats = store
            .artist_listening_stats("ytmusic", "UCme", "Ben", 0)
            .unwrap();
        assert_eq!(stats.plays_last_30_days, 3);
        assert_eq!(stats.top_track.as_deref(), Some("Benim"));
        assert!(
            t.elapsed() < std::time::Duration::from_secs(2),
            "{:?}",
            t.elapsed()
        );
        let counts = store
            .track_play_counts("ytmusic", &["mine".into(), "yok".into()])
            .unwrap();
        assert_eq!(counts.get("mine"), Some(&3));
        assert!(!counts.contains_key("yok"));
    }

    #[test]
    fn civil_roundtrip() {
        for z in [-1000i64, 0, 1, 59, 365, 10_957, 20_000, 20_799, 30_000] {
            let (y, m, d) = civil_from_days(z);
            assert_eq!(days_from_civil(y, m, d), z);
        }
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
        assert_eq!(weekday_of_day(0), 3); // Thursday
        // 2026-12-14 is a Monday.
        assert_eq!(weekday_of_day(days_from_civil(2026, 12, 14)), 0);
    }

    #[test]
    fn extreme_inputs_do_not_overflow() {
        for y in [i32::MIN, -1, 0, i32::MAX] {
            let r = StatsRange::year(y, 840);
            assert!(r.end_ms >= r.start_ms);
            let _ = r.previous();
        }
        for now in [i64::MIN, -1, 0, i64::MAX] {
            for p in [
                StatsPreset::ThisWeek,
                StatsPreset::ThisYear,
                StatsPreset::AllTime,
            ] {
                let _ = StatsRange::preset(p, now, -840).previous();
            }
        }
    }

    #[test]
    fn format_local_uses_offset() {
        // 2026-12-31 21:30 UTC is 2027-01-01 00:30 in UTC+3.
        let ms = day_start_ms(days_from_civil(2026, 12, 31), 0) + 21 * MS_PER_HOUR + 1_800_000;
        assert_eq!(format_local(ms, 180), "2027-01-01 00:30");
        assert_eq!(format_local(ms, 0), "2026-12-31 21:30");
    }
}
