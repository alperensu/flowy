//! Detailed listening log (`listen_events`): one row per listened track
//! instance, with the time actually listened and why it ended. Used only for
//! the local statistics and the year-end summary; nothing leaves the machine.
//!
//! Separate from `plays` (the capped recent-history list), which is unchanged.

use std::io::Write;

use flowy_plugin_api::Track;
use rusqlite::params;
use serde::{Deserialize, Serialize};

use crate::Store;

/// Setting key (bool, default `true`); when `false` nothing is recorded.
pub const STATS_ENABLED_KEY: &str = "stats.enabled";

/// Events shorter than this are ignored.
pub const MIN_LISTEN_MS: u64 = 5_000;
/// A listen "counts" (Spotify convention) at or above this, or when completed.
pub const COUNTED_LISTEN_MS: u64 = 30_000;
/// Retention: events older than this are pruned on insert.
pub const RETENTION_MS: i64 = 5 * 36_525 * 86_400_000 / 100; // 5 years (365.25 days each)
/// Hard row cap, a safety net on top of the time-based retention.
const MAX_EVENTS: i64 = 1_000_000;
/// Artists stored per event.
pub(crate) const MAX_ARTISTS: usize = 10;
/// Text fields (ids, names, titles) are truncated to this many chars.
pub(crate) const MAX_TEXT_CHARS: usize = 200;
/// Listened time is clamped to one day.
const MAX_LISTENED_MS: u64 = 86_400_000;
/// Real-world UTC offsets lie within +-14 h.
const MAX_OFFSET_MIN: i32 = 14 * 60;

/// SQL predicate for a counted listen.
pub(crate) const COUNTED_SQL: &str = "(listened_ms >= 30000 OR ended_reason = 'completed')";

/// Why a listened track instance ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EndedReason {
    /// Played to its natural end.
    Completed,
    /// The user moved to another track before the end.
    Skipped,
    /// Playback was stopped (or the app quit).
    Stopped,
    /// A playback error ended it.
    Error,
}

impl EndedReason {
    pub fn as_str(self) -> &'static str {
        match self {
            EndedReason::Completed => "completed",
            EndedReason::Skipped => "skipped",
            EndedReason::Stopped => "stopped",
            EndedReason::Error => "error",
        }
    }

    pub(crate) fn parse(s: &str) -> EndedReason {
        match s {
            "completed" => EndedReason::Completed,
            "skipped" => EndedReason::Skipped,
            "error" => EndedReason::Error,
            _ => EndedReason::Stopped,
        }
    }
}

/// One artist credit of a listen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListenArtist {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub name: String,
}

/// One listened track instance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ListenEvent {
    pub provider: String,
    pub track_id: String,
    pub title: String,
    pub artists: Vec<ListenArtist>,
    pub album_id: Option<String>,
    pub album_name: Option<String>,
    pub duration_ms: Option<u64>,
    /// Time actually listened (paused, buffering and skipped-over time excluded).
    pub listened_ms: u64,
    /// When the instance started, unix milliseconds (UTC).
    pub started_at_ms: i64,
    pub ended_reason: EndedReason,
    /// The user's UTC offset at listen time, in minutes (Istanbul: +180).
    pub utc_offset_min: i32,
}

impl ListenEvent {
    /// Builds an event from a track.
    pub fn from_track(
        track: &Track,
        listened_ms: u64,
        started_at_ms: i64,
        ended_reason: EndedReason,
        utc_offset_min: i32,
    ) -> ListenEvent {
        ListenEvent {
            provider: track.provider.clone(),
            track_id: track.id.clone(),
            title: track.title.clone(),
            artists: track
                .artists
                .iter()
                .map(|a| ListenArtist {
                    id: a.id.clone(),
                    name: a.name.clone(),
                })
                .collect(),
            album_id: track.album.as_ref().map(|a| a.id.clone()),
            album_name: track.album.as_ref().map(|a| a.name.clone()),
            duration_ms: track.duration_ms,
            listened_ms,
            started_at_ms,
            ended_reason,
            utc_offset_min,
        }
    }

    /// Counted per the Spotify convention (>= 30 s or completed).
    pub fn counts(&self) -> bool {
        self.listened_ms >= COUNTED_LISTEN_MS || self.ended_reason == EndedReason::Completed
    }
}

pub(crate) fn cap_text(s: &str) -> String {
    s.chars().take(MAX_TEXT_CHARS).collect()
}

fn cap_opt(s: &Option<String>) -> Option<String> {
    s.as_deref().map(cap_text).filter(|v| !v.trim().is_empty())
}

/// Serializes artists with the caps applied.
pub(crate) fn artists_to_json(artists: &[ListenArtist]) -> String {
    let capped: Vec<ListenArtist> = artists
        .iter()
        .filter(|a| !a.name.trim().is_empty() || a.id.as_deref().is_some_and(|i| !i.is_empty()))
        .take(MAX_ARTISTS)
        .map(|a| ListenArtist {
            id: cap_opt(&a.id),
            name: cap_text(&a.name),
        })
        .collect();
    serde_json::to_string(&capped).unwrap_or_else(|_| "[]".into())
}

/// Parses stored artists (at most `MAX_ARTISTS`, text capped). Bad JSON yields
/// no artists.
pub(crate) fn artists_from_json(json: &str) -> Vec<ListenArtist> {
    if json.len() > 64 * 1024 {
        return Vec::new();
    }
    let mut v: Vec<ListenArtist> = serde_json::from_str(json).unwrap_or_default();
    v.truncate(MAX_ARTISTS);
    for a in &mut v {
        a.name = cap_text(&a.name);
        a.id = cap_opt(&a.id);
    }
    v
}

/// Current unix time in milliseconds.
pub fn unix_now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// The system's current UTC offset in minutes (east positive), or 0 when it
/// cannot be determined.
pub fn local_utc_offset_min() -> i32 {
    tz::offset_min().clamp(-MAX_OFFSET_MIN, MAX_OFFSET_MIN)
}

#[cfg(windows)]
mod tz {
    #[repr(C)]
    struct SystemTime([u16; 8]);

    #[repr(C)]
    struct TimeZoneInformation {
        bias: i32,
        standard_name: [u16; 32],
        standard_date: SystemTime,
        standard_bias: i32,
        daylight_name: [u16; 32],
        daylight_date: SystemTime,
        daylight_bias: i32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetTimeZoneInformation(tzi: *mut TimeZoneInformation) -> u32;
    }

    pub(super) fn offset_min() -> i32 {
        let mut tzi = TimeZoneInformation {
            bias: 0,
            standard_name: [0; 32],
            standard_date: SystemTime([0; 8]),
            standard_bias: 0,
            daylight_name: [0; 32],
            daylight_date: SystemTime([0; 8]),
            daylight_bias: 0,
        };
        // SAFETY: `tzi` is a valid, writable TIME_ZONE_INFORMATION.
        let r = unsafe { GetTimeZoneInformation(&mut tzi) };
        // UTC = local + bias (minutes).
        let bias = match r {
            0 => tzi.bias,
            1 => tzi.bias.saturating_add(tzi.standard_bias),
            2 => tzi.bias.saturating_add(tzi.daylight_bias),
            _ => return 0,
        };
        bias.saturating_neg()
    }
}

#[cfg(all(
    unix,
    target_pointer_width = "64",
    any(target_os = "linux", target_os = "macos")
))]
mod tz {
    use std::ffi::{c_char, c_int, c_long};

    #[repr(C)]
    struct Tm {
        tm_sec: c_int,
        tm_min: c_int,
        tm_hour: c_int,
        tm_mday: c_int,
        tm_mon: c_int,
        tm_year: c_int,
        tm_wday: c_int,
        tm_yday: c_int,
        tm_isdst: c_int,
        tm_gmtoff: c_long,
        tm_zone: *const c_char,
    }

    unsafe extern "C" {
        fn localtime_r(t: *const i64, out: *mut Tm) -> *mut Tm;
    }

    pub(super) fn offset_min() -> i32 {
        let now = super::unix_now_ms() / 1000;
        let mut tm = Tm {
            tm_sec: 0,
            tm_min: 0,
            tm_hour: 0,
            tm_mday: 0,
            tm_mon: 0,
            tm_year: 0,
            tm_wday: 0,
            tm_yday: 0,
            tm_isdst: 0,
            tm_gmtoff: 0,
            tm_zone: std::ptr::null(),
        };
        // SAFETY: both pointers are valid for the duration of the call.
        let r = unsafe { localtime_r(&now, &mut tm) };
        if r.is_null() {
            return 0;
        }
        (tm.tm_gmtoff / 60) as i32
    }
}

#[cfg(not(any(
    windows,
    all(
        unix,
        target_pointer_width = "64",
        any(target_os = "linux", target_os = "macos")
    )
)))]
mod tz {
    pub(super) fn offset_min() -> i32 {
        0
    }
}

/// CSV cell: quote-prefixes formula-like text (CSV injection) and applies
/// RFC 4180 quoting.
pub(crate) fn csv_text_cell(s: &str) -> String {
    let mut v = String::with_capacity(s.len() + 2);
    if s.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        v.push('\'');
    }
    v.push_str(s);
    if v.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", v.replace('"', "\"\""))
    } else {
        v
    }
}

/// Records the artists of a counted listen in `listen_artist_first`.
fn note_first_listen(
    tx: &rusqlite::Transaction<'_>,
    provider: &str,
    artists_json: &str,
    at_ms: i64,
) -> rusqlite::Result<()> {
    let mut stmt = tx.prepare_cached(
        "INSERT INTO listen_artist_first (key, first_counted_at) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE
         SET first_counted_at = MIN(first_counted_at, excluded.first_counted_at)",
    )?;
    for (key, _, _) in crate::stats::credit_keys(provider, artists_json) {
        stmt.execute(params![key, at_ms])?;
    }
    Ok(())
}

/// Exported row shape (JSON export).
#[derive(Serialize)]
struct ExportRow {
    id: i64,
    #[serde(flatten)]
    event: ListenEvent,
}

impl Store {
    /// Whether listening statistics are recorded (setting `stats.enabled`).
    pub fn stats_enabled(&self) -> bool {
        self.get::<bool>(STATS_ENABLED_KEY).unwrap_or(true)
    }

    /// Records one listened track instance. Returns `Ok(false)` when the event
    /// was ignored (statistics off, shorter than 5 s, or invalid).
    pub fn record_listen(&self, ev: ListenEvent) -> anyhow::Result<bool> {
        if !self.stats_enabled()
            || ev.listened_ms < MIN_LISTEN_MS
            || ev.started_at_ms < 86_400_000
            || ev.provider.is_empty()
            || ev.track_id.is_empty()
        {
            return Ok(false);
        }
        let now_ms = self.now().saturating_mul(1000);
        let cutoff = now_ms.saturating_sub(RETENTION_MS);
        if ev.started_at_ms < cutoff {
            return Ok(false);
        }
        let provider = cap_text(&ev.provider);
        let artists_json = artists_to_json(&ev.artists);
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO listen_events (provider, track_id, title, artists_json, album_id,
                album_name, duration_ms, listened_ms, started_at, ended_reason, utc_offset_min)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                provider,
                cap_text(&ev.track_id),
                cap_text(&ev.title),
                artists_json,
                cap_opt(&ev.album_id),
                cap_opt(&ev.album_name),
                ev.duration_ms.map(|d| d.min(i64::MAX as u64) as i64),
                ev.listened_ms.min(MAX_LISTENED_MS) as i64,
                ev.started_at_ms,
                ev.ended_reason.as_str(),
                ev.utc_offset_min.clamp(-MAX_OFFSET_MIN, MAX_OFFSET_MIN),
            ],
        )?;
        if ev.counts() {
            note_first_listen(&tx, &provider, &artists_json, ev.started_at_ms)?;
        }
        // Retention: index range delete, a no-op on most inserts.
        tx.execute(
            "DELETE FROM listen_events WHERE started_at < ?1",
            params![cutoff],
        )?;
        tx.execute(
            "DELETE FROM listen_events WHERE id <= (SELECT MAX(id) FROM listen_events) - ?1",
            params![MAX_EVENTS],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// Deletes every listen event (statistics reset).
    pub fn clear_listen_events(&self) -> anyhow::Result<()> {
        self.conn()
            .execute_batch("DELETE FROM listen_events; DELETE FROM listen_artist_first;")?;
        Ok(())
    }

    /// Number of stored listen events.
    pub fn listen_event_count(&self) -> anyhow::Result<u64> {
        let n: i64 = self
            .conn()
            .query_row("SELECT COUNT(*) FROM listen_events", [], |r| r.get(0))?;
        Ok(n as u64)
    }

    /// All events, oldest first (with row ids).
    fn for_each_event(
        &self,
        mut f: impl FnMut(i64, ListenEvent) -> anyhow::Result<()>,
    ) -> anyhow::Result<usize> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, provider, track_id, title, artists_json, album_id, album_name,
                    duration_ms, listened_ms, started_at, ended_reason, utc_offset_min
             FROM listen_events ORDER BY started_at, id",
        )?;
        let mut rows = stmt.query([])?;
        let mut n = 0;
        while let Some(r) = rows.next()? {
            let ev = ListenEvent {
                provider: r.get(1)?,
                track_id: r.get(2)?,
                title: r.get(3)?,
                artists: artists_from_json(&r.get::<_, String>(4)?),
                album_id: r.get(5)?,
                album_name: r.get(6)?,
                duration_ms: r.get::<_, Option<i64>>(7)?.map(|d| d.max(0) as u64),
                listened_ms: r.get::<_, i64>(8)?.max(0) as u64,
                started_at_ms: r.get(9)?,
                ended_reason: EndedReason::parse(&r.get::<_, String>(10)?),
                utc_offset_min: r.get(11)?,
            };
            f(r.get(0)?, ev)?;
            n += 1;
        }
        Ok(n)
    }

    /// Writes all listen events as CSV (header + one row per event). Text
    /// cells are protected against spreadsheet formula injection. Returns the
    /// number of rows written.
    pub fn export_listen_events_csv<W: Write>(&self, mut w: W) -> anyhow::Result<usize> {
        writeln!(
            w,
            "id,provider,track_id,title,artists,album_id,album_name,duration_ms,listened_ms,\
             started_at_ms,started_at_local,utc_offset_min,ended_reason,counted"
        )?;
        let n = self.for_each_event(|id, ev| {
            let artists = ev
                .artists
                .iter()
                .map(|a| a.name.as_str())
                .collect::<Vec<_>>()
                .join("; ");
            let local = crate::stats::format_local(ev.started_at_ms, ev.utc_offset_min);
            writeln!(
                w,
                "{id},{},{},{},{},{},{},{},{},{},{},{},{},{}",
                csv_text_cell(&ev.provider),
                csv_text_cell(&ev.track_id),
                csv_text_cell(&ev.title),
                csv_text_cell(&artists),
                csv_text_cell(ev.album_id.as_deref().unwrap_or("")),
                csv_text_cell(ev.album_name.as_deref().unwrap_or("")),
                ev.duration_ms.map(|d| d.to_string()).unwrap_or_default(),
                ev.listened_ms,
                ev.started_at_ms,
                local,
                ev.utc_offset_min,
                ev.ended_reason.as_str(),
                u8::from(ev.counts()),
            )?;
            Ok(())
        })?;
        w.flush()?;
        Ok(n)
    }

    /// Writes all listen events as a JSON array. Returns the number of events.
    pub fn export_listen_events_json<W: Write>(&self, mut w: W) -> anyhow::Result<usize> {
        w.write_all(b"[")?;
        let mut first = true;
        let n = self.for_each_event(|id, event| {
            if !first {
                w.write_all(b",")?;
            }
            first = false;
            w.write_all(b"\n  ")?;
            serde_json::to_writer(&mut w, &ExportRow { id, event })?;
            Ok(())
        })?;
        w.write_all(if n == 0 { b"]\n" } else { b"\n]\n" })?;
        w.flush()?;
        Ok(n)
    }

    /// Bulk insert without checks or pruning (benchmarks and tests).
    #[doc(hidden)]
    pub fn insert_listen_events_unchecked(&self, events: &[ListenEvent]) -> anyhow::Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO listen_events (provider, track_id, title, artists_json, album_id,
                    album_name, duration_ms, listened_ms, started_at, ended_reason, utc_offset_min)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            )?;
            for ev in events {
                let artists_json = artists_to_json(&ev.artists);
                if ev.counts() {
                    note_first_listen(&tx, &ev.provider, &artists_json, ev.started_at_ms)?;
                }
                stmt.execute(params![
                    ev.provider,
                    ev.track_id,
                    ev.title,
                    artists_json,
                    ev.album_id,
                    ev.album_name,
                    ev.duration_ms.map(|d| d as i64),
                    ev.listened_ms as i64,
                    ev.started_at_ms,
                    ev.ended_reason.as_str(),
                    ev.utc_offset_min,
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }
}
