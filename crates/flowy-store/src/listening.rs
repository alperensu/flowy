//! Detailed listening log (`listen_events`): one row per listened track
//! instance, with the time actually listened and why it ended. Used only for
//! the local statistics and the year-end summary; nothing leaves the machine.
//!
//! Separate from `plays` (the capped recent-history list), which is unchanged.

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};

use flowy_plugin_api::Track;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::Store;

/// Setting key (bool, default `true`); when `false` nothing is recorded.
pub const STATS_ENABLED_KEY: &str = "stats.enabled";

/// Setting key (bool, default `false`): contribute to the Flowy-wide listen counter (only
/// the artist's channel id and song id are sent). Nothing is sent before the user said yes.
pub const COUNTER_ENABLED_KEY: &str = "privacy.global_counter";
/// Setting key (bool): the one-time consent question was answered.
pub const COUNTER_ASKED_KEY: &str = "privacy.global_counter_asked";

/// Events shorter than this are ignored.
pub const MIN_LISTEN_MS: u64 = 5_000;
/// A listen "counts" (Spotify convention) at or above this, or when completed
/// after hearing at least half of the track.
pub const COUNTED_LISTEN_MS: u64 = 30_000;
/// Retention: events older than this are pruned on insert.
pub const RETENTION_MS: i64 = 5 * 36_525 * 86_400_000 / 100; // 5 years (365.25 days each)
/// Hard row cap, a safety net on top of the time-based retention (oldest
/// `started_at` go first).
const MAX_EVENTS: i64 = 1_000_000;
/// Events starting later than this past "now" are rejected (wrong clock).
const MAX_FUTURE_MS: i64 = 86_400_000;
/// Rows per export page; the store lock is released between pages.
const EXPORT_PAGE: i64 = 2_000;
/// Rows per import transaction.
const IMPORT_BATCH: usize = 5_000;
/// Events read per import at most; the rest is skipped (`truncated`).
const MAX_IMPORT_EVENTS: u64 = 2_000_000;
/// Rows kept in `listen_artist_first`; the oldest first listens go first.
const MAX_ARTIST_FIRST: i64 = 200_000;
/// `utc_offset_min` value meaning "unknown"; the importer's fallback applies.
pub const UNKNOWN_OFFSET: i32 = i32::MIN;
/// Artists stored per event.
pub(crate) const MAX_ARTISTS: usize = 10;
/// Text fields (ids, names, titles) are truncated to this many chars.
pub(crate) const MAX_TEXT_CHARS: usize = 200;
/// Listened time is clamped to one day.
const MAX_LISTENED_MS: u64 = 86_400_000;
/// Real-world UTC offsets lie within +-14 h.
const MAX_OFFSET_MIN: i32 = 14 * 60;

/// SQL predicate for a counted listen (the flag is computed by
/// [`ListenEvent::counts`] on insert).
pub(crate) const COUNTED_SQL: &str = "(counted = 1)";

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

    /// Counted per the Spotify convention: >= 30 s, or completed after hearing
    /// at least half of the track (seeking to the end does not count).
    pub fn counts(&self) -> bool {
        self.listened_ms >= COUNTED_LISTEN_MS
            || (self.ended_reason == EndedReason::Completed
                && self
                    .duration_ms
                    .is_none_or(|d| d == 0 || self.listened_ms.saturating_mul(2) >= d))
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
    any(target_os = "linux", target_os = "macos", target_os = "android")
))]
mod tz {
    // glibc, macOS and bionic (64-bit) share this layout and a 64-bit `time_t`.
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

    const _: () = assert!(size_of::<Tm>() == 56 && std::mem::offset_of!(Tm, tm_gmtoff) == 40);

    unsafe extern "C" {
        #[cfg(target_os = "android")]
        fn tzset();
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
        // `localtime_r` need not look at the zone again: without this a zone changed while the
        // app runs (travel) could stay unseen. bionic re-reads the system property here.
        // SAFETY: no arguments; bionic guards its zone state with its own lock.
        #[cfg(target_os = "android")]
        unsafe {
            tzset()
        };
        // SAFETY: both pointers are valid for the duration of the call.
        let r = unsafe { localtime_r(&now, &mut tm) };
        if r.is_null() {
            return 0;
        }
        (tm.tm_gmtoff / 60) as i32
    }
}

// A target without a real branch must not build: a silent 0 once made every phone show UTC.
#[cfg(not(any(
    windows,
    all(
        unix,
        target_pointer_width = "64",
        any(target_os = "linux", target_os = "macos", target_os = "android")
    )
)))]
compile_error!("flowy-store: this target has no UTC offset implementation (see `mod tz`)");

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

/// Records the artists of a counted listen in `listen_artist_first` (an
/// existing key only moves earlier, so repeated imports never add rows).
/// Returns how many new keys were added.
fn note_first_listen(
    tx: &rusqlite::Transaction<'_>,
    provider: &str,
    artists_json: &str,
    at_ms: i64,
) -> rusqlite::Result<usize> {
    let mut insert = tx.prepare_cached(
        "INSERT OR IGNORE INTO listen_artist_first (key, first_counted_at) VALUES (?1, ?2)",
    )?;
    let mut earlier = tx.prepare_cached(
        "UPDATE listen_artist_first SET first_counted_at = ?2
         WHERE key = ?1 AND first_counted_at > ?2",
    )?;
    let mut added = 0;
    for (key, _, _) in crate::stats::credit_keys(provider, artists_json) {
        if insert.execute(params![key, at_ms])? == 1 {
            added += 1;
        } else {
            earlier.execute(params![key, at_ms])?;
        }
    }
    Ok(added)
}

/// Keeps at most `cap` artist rows, dropping the oldest first listens.
fn cap_artist_first(tx: &rusqlite::Transaction<'_>, cap: i64) -> rusqlite::Result<()> {
    let n: i64 = tx.query_row("SELECT COUNT(*) FROM listen_artist_first", [], |r| r.get(0))?;
    if n > cap {
        tx.execute(
            "DELETE FROM listen_artist_first WHERE key IN (SELECT key FROM listen_artist_first
             ORDER BY first_counted_at, key LIMIT ?1)",
            params![n - cap],
        )?;
    }
    Ok(())
}

/// A validated, capped event ready for insertion.
struct Prepared {
    provider: String,
    track_id: String,
    title: String,
    artists_json: String,
    album_id: Option<String>,
    album_name: Option<String>,
    duration_ms: Option<i64>,
    listened_ms: i64,
    started_at: i64,
    reason: &'static str,
    offset: i32,
    counted: bool,
}

/// Validates and caps an event; `None` when it must be ignored (too short,
/// missing ids, implausible time). Retention is checked by the caller.
fn prepare(ev: &ListenEvent, now_ms: i64, offset_fallback: i32) -> Option<Prepared> {
    if ev.listened_ms < MIN_LISTEN_MS
        || ev.started_at_ms < 86_400_000
        || ev.started_at_ms > now_ms.saturating_add(MAX_FUTURE_MS)
        || ev.provider.trim().is_empty()
        || ev.track_id.trim().is_empty()
    {
        return None;
    }
    let mut capped = ev.clone();
    capped.listened_ms = ev.listened_ms.min(MAX_LISTENED_MS);
    let offset = if ev.utc_offset_min == UNKNOWN_OFFSET {
        offset_fallback
    } else {
        ev.utc_offset_min
    };
    Some(Prepared {
        provider: cap_text(&ev.provider),
        track_id: cap_text(&ev.track_id),
        title: cap_text(&ev.title),
        artists_json: artists_to_json(&ev.artists),
        album_id: cap_opt(&ev.album_id),
        album_name: cap_opt(&ev.album_name),
        duration_ms: ev.duration_ms.map(|d| d.min(i64::MAX as u64) as i64),
        listened_ms: capped.listened_ms as i64,
        started_at: ev.started_at_ms,
        reason: ev.ended_reason.as_str(),
        offset: offset.clamp(-MAX_OFFSET_MIN, MAX_OFFSET_MIN),
        counted: capped.counts(),
    })
}

/// Inserts unless the same (provider, track, start) exists. Returns whether a
/// row was added. Counted listens always update `listen_artist_first`; new
/// artist keys are added to `new_artists`.
fn insert_prepared(
    tx: &rusqlite::Transaction<'_>,
    p: &Prepared,
    new_artists: &mut usize,
) -> rusqlite::Result<bool> {
    let n = tx
        .prepare_cached(
            "INSERT OR IGNORE INTO listen_events (provider, track_id, title, artists_json,
                album_id, album_name, duration_ms, listened_ms, started_at, ended_reason,
                utc_offset_min, counted)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        )?
        .execute(params![
            p.provider,
            p.track_id,
            p.title,
            p.artists_json,
            p.album_id,
            p.album_name,
            p.duration_ms,
            p.listened_ms,
            p.started_at,
            p.reason,
            p.offset,
            p.counted,
        ])?;
    if p.counted {
        *new_artists += note_first_listen(tx, &p.provider, &p.artists_json, p.started_at)?;
    }
    Ok(n == 1)
}

/// Retention: drops events older than `cutoff`, then the oldest-started rows
/// beyond `cap`. The id-span check keeps the common case O(log n).
fn prune(tx: &rusqlite::Transaction<'_>, cutoff: i64, cap: i64) -> rusqlite::Result<()> {
    tx.execute(
        "DELETE FROM listen_events WHERE started_at < ?1",
        params![cutoff],
    )?;
    let span: i64 = tx.query_row(
        "SELECT COALESCE(MAX(id) - MIN(id) + 1, 0) FROM listen_events",
        [],
        |r| r.get(0),
    )?;
    if span > cap {
        tx.execute(
            "DELETE FROM listen_events WHERE id IN (SELECT id FROM listen_events
             ORDER BY started_at DESC, id DESC LIMIT -1 OFFSET ?1)",
            params![cap],
        )?;
    }
    Ok(())
}

/// Adds listens of another device (`sync`): `(event, taste_off, added)`. Same limits as a recorded
/// listen, but nothing is reported anywhere (scrobbling, counter) and rows recorded here are never
/// pushed out by them. `note` gets the row, whether it is new, and `added`. Returns whether a row
/// was added.
pub(crate) fn merge_listens_in(
    tx: &rusqlite::Transaction<'_>,
    events: impl Iterator<Item = (ListenEvent, bool, i64)>,
    now_ms: i64,
    mut note: impl FnMut(i64, bool, i64) -> anyhow::Result<()>,
) -> anyhow::Result<bool> {
    let cutoff = now_ms.saturating_sub(RETENTION_MS);
    let span: i64 = tx.query_row(
        "SELECT COALESCE(MAX(id) - MIN(id) + 1, 0) FROM listen_events",
        [],
        |r| r.get(0),
    )?;
    let mut rows = if span < MAX_EVENTS - i64::try_from(crate::sync::MAX_SYNC_EVENTS)? {
        0
    } else {
        tx.query_row("SELECT COUNT(*) FROM listen_events", [], |r| r.get(0))?
    };
    let (mut changed, mut new_artists) = (false, 0);
    for (ev, taste_off, added) in events {
        let Some(p) = prepare(&ev, now_ms, 0).filter(|p| p.started_at >= cutoff) else {
            continue;
        };
        let find = |tx: &rusqlite::Transaction<'_>| {
            tx.prepare_cached(
                "SELECT id FROM listen_events
                 WHERE provider = ?1 AND track_id = ?2 AND started_at = ?3",
            )?
            .query_row(params![p.provider, p.track_id, p.started_at], |r| r.get(0))
            .optional()
        };
        if let Some(id) = find(tx)? {
            note(id, false, added)?;
            continue;
        }
        if rows >= MAX_EVENTS || !insert_prepared(tx, &p, &mut new_artists)? {
            continue;
        }
        let id: i64 = find(tx)?.unwrap_or_default();
        if taste_off {
            tx.execute("UPDATE listen_events SET taste_off = 1 WHERE id = ?1", [id])?;
        }
        rows += 1;
        changed = true;
        note(id, true, added)?;
    }
    if new_artists > 0 {
        cap_artist_first(tx, MAX_ARTIST_FIRST)?;
    }
    Ok(changed)
}

/// Deletes the listens (all of them, or those recorded up to a mark of another device; `sync`) and
/// the lists made from them.
pub(crate) fn erase_listens_in(
    tx: &rusqlite::Transaction<'_>,
    upto: Option<i64>,
) -> anyhow::Result<()> {
    match upto {
        None => tx.execute("DELETE FROM listen_events", [])?,
        Some(mark) => tx.execute(
            "DELETE FROM listen_events WHERE id IN
               (SELECT local_id FROM sync_event
                WHERE stream = 'listens' AND coalesce(deleted, 0) = 0 AND added <= ?1)",
            [mark],
        )?,
    };
    tx.execute_batch(
        "DELETE FROM listen_artist_first; DELETE FROM gen_lists; DELETE FROM gen_release_seen;",
    )?;
    // The listen counts the lists are ordered by are statistics too; the last play time stays.
    match upto {
        None => tx.execute("UPDATE played_sources SET plays = 0", [])?,
        // Another device cleared: a source played here since then keeps its count.
        Some(mark) => {
            let offset = crate::sync::self_in(tx)?.map_or(0, |me| me.offset_ms);
            let cut = mark.saturating_mul(1000).saturating_sub(offset) / 1000;
            tx.execute(
                "UPDATE played_sources SET plays = 0 WHERE played_at < ?1",
                [cut],
            )?
        }
    };
    if upto.is_some() {
        let mut stmt = tx.prepare(&format!(
            "SELECT provider, artists_json, started_at FROM listen_events WHERE {COUNTED_SQL}"
        ))?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let (provider, artists): (String, String) = (r.get(0)?, r.get(1)?);
            note_first_listen(tx, &provider, &artists, r.get(2)?)?;
        }
    }
    crate::auto_lists::bump_history_generation(tx)?;
    // As in `clear_history`: the copy made before the first sync goes too.
    crate::sync::mark_backup_stale_in(tx)
}

/// Result of [`Store::import_listen_events`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ImportStats {
    /// Events read from the input.
    pub read: u64,
    /// New rows stored.
    pub inserted: u64,
    /// Already present (same provider, track and start): not stored again.
    pub duplicates: u64,
    /// Older than the 5-year retention: not stored (artists still remembered).
    pub too_old: u64,
    /// Invalid or shorter than 5 s.
    pub ignored: u64,
    /// Stopped by the cancel flag; batches before it stay imported.
    pub cancelled: bool,
    /// The input had more events than one import accepts; the rest was skipped.
    pub truncated: bool,
    /// User-visible note (Turkish), e.g. when truncated.
    pub note: Option<String>,
}

/// Per-import bounds (constants in production, small in tests).
struct ImportLimits {
    max_events: u64,
    max_rows: i64,
    max_artists: i64,
}

/// "2 milyon", "1 500" style count for user-visible notes.
fn count_label(n: u64) -> String {
    if n >= 1_000_000 && n.is_multiple_of(1_000_000) {
        format!("{} milyon", n / 1_000_000)
    } else {
        n.to_string()
    }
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

    /// Whether counted listens are reported to the Flowy-wide counter (default off: only
    /// after an explicit "Evet").
    pub fn counter_enabled(&self) -> bool {
        self.get::<bool>(COUNTER_ENABLED_KEY).unwrap_or(false)
    }

    /// Whether the one-time consent question has been answered.
    pub fn counter_asked(&self) -> bool {
        self.get::<bool>(COUNTER_ASKED_KEY).unwrap_or(false)
    }

    fn now_ms_store(&self) -> i64 {
        self.now().saturating_mul(1000)
    }

    /// Records one listened track instance. Returns `Ok(false)` when the event
    /// was ignored (statistics off, shorter than 5 s, invalid, older than the
    /// retention, in the future or already recorded).
    pub fn record_listen(&self, ev: ListenEvent) -> anyhow::Result<bool> {
        self.record_listen_with(ev, false)
    }

    /// Like [`Store::record_listen`]; with `taste_off` (a listen from a playlist the user
    /// excluded from their taste) the event counts in statistics but not in the home seeds.
    pub fn record_listen_with(&self, ev: ListenEvent, taste_off: bool) -> anyhow::Result<bool> {
        if !self.stats_enabled() {
            return Ok(false);
        }
        let now_ms = self.now_ms_store();
        let Some(p) = prepare(&ev, now_ms, local_utc_offset_min()) else {
            return Ok(false);
        };
        let cutoff = now_ms.saturating_sub(RETENTION_MS);
        if p.started_at < cutoff {
            return Ok(false);
        }
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut new_artists = 0;
        let added = insert_prepared(&tx, &p, &mut new_artists)?;
        if added && taste_off {
            tx.execute(
                "UPDATE listen_events SET taste_off = 1
                 WHERE provider = ?1 AND track_id = ?2 AND started_at = ?3",
                params![p.provider, p.track_id, p.started_at],
            )?;
        }
        prune(&tx, cutoff, MAX_EVENTS)?;
        if new_artists > 0 {
            cap_artist_first(&tx, MAX_ARTIST_FIRST)?;
        }
        tx.commit()?;
        Ok(added)
    }

    /// Bulk import (e.g. a Spotify history export) with the same validation and
    /// caps as [`Store::record_listen`]. Re-importing the same data adds nothing.
    /// Events with `utc_offset_min == UNKNOWN_OFFSET` get `offset_fallback`.
    /// Runs one transaction per 5 000 events, releasing the store lock between
    /// them; `progress` is called after each, and `cancel` is checked before
    /// each. Refused while statistics are disabled.
    pub fn import_listen_events<I>(
        &self,
        events: I,
        offset_fallback: i32,
        progress: impl FnMut(&ImportStats),
        cancel: &AtomicBool,
    ) -> anyhow::Result<ImportStats>
    where
        I: IntoIterator<Item = ListenEvent>,
    {
        self.import_with_limits(
            events,
            offset_fallback,
            progress,
            cancel,
            ImportLimits {
                max_events: MAX_IMPORT_EVENTS,
                max_rows: MAX_EVENTS,
                max_artists: MAX_ARTIST_FIRST,
            },
        )
    }

    fn import_with_limits<I>(
        &self,
        events: I,
        offset_fallback: i32,
        mut progress: impl FnMut(&ImportStats),
        cancel: &AtomicBool,
        limits: ImportLimits,
    ) -> anyhow::Result<ImportStats>
    where
        I: IntoIterator<Item = ListenEvent>,
    {
        if !self.stats_enabled() {
            anyhow::bail!("İstatistikler kapalı; içe aktarmak için aç");
        }
        let now_ms = self.now_ms_store();
        let cutoff = now_ms.saturating_sub(RETENTION_MS);
        let mut stats = ImportStats::default();
        let mut it = events.into_iter().peekable();
        while it.peek().is_some() {
            if cancel.load(Ordering::Relaxed) {
                stats.cancelled = true;
                break;
            }
            if stats.read >= limits.max_events {
                stats.truncated = true;
                stats.note = Some(format!(
                    "Çok fazla kayıt; ilk {} içe aktarıldı.",
                    count_label(limits.max_events)
                ));
                break;
            }
            let room = (limits.max_events - stats.read).min(IMPORT_BATCH as u64) as usize;
            let batch: Vec<ListenEvent> = it.by_ref().take(room).collect();
            let mut conn = self.conn();
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let mut new_artists = 0;
            for ev in &batch {
                stats.read += 1;
                let Some(p) = prepare(ev, now_ms, offset_fallback) else {
                    stats.ignored += 1;
                    continue;
                };
                if p.started_at < cutoff {
                    // Not stored, but old artists must not look new later.
                    if p.counted {
                        new_artists +=
                            note_first_listen(&tx, &p.provider, &p.artists_json, p.started_at)?;
                    }
                    stats.too_old += 1;
                } else if insert_prepared(&tx, &p, &mut new_artists)? {
                    stats.inserted += 1;
                } else {
                    stats.duplicates += 1;
                }
            }
            prune(&tx, cutoff, limits.max_rows)?;
            if new_artists > 0 {
                cap_artist_first(&tx, limits.max_artists)?;
            }
            tx.commit()?;
            drop(conn);
            progress(&stats);
        }
        Ok(stats)
    }

    /// Deletes every listen event (statistics reset) and the lists made from them.
    /// Freed pages are zeroed and the WAL is truncated so the history does not
    /// linger on disk.
    pub fn clear_listen_events(&self) -> anyhow::Result<()> {
        self.erase_securely(|tx| {
            crate::sync::note_clear_in(tx, true)?;
            erase_listens_in(tx, None)
        })
    }

    /// Runs one deleting transaction with freed pages zeroed, then empties the WAL and drops the
    /// copy made before the first sync.
    pub(crate) fn erase_securely<T>(
        &self,
        erase: impl FnOnce(&rusqlite::Transaction<'_>) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        let mut conn = self.conn();
        let secure: i64 = conn.pragma_query_value(None, "secure_delete", |r| r.get(0))?;
        conn.pragma_update(None, "secure_delete", true)?;
        let res = (|| {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let done = erase(&tx)?;
            tx.commit()?;
            anyhow::Ok(done)
        })();
        conn.pragma_update(None, "secure_delete", secure)?;
        let done = res?;
        // Best effort: no-ops for in-memory or non-WAL / non-incremental databases.
        let _ = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
        let _ = conn.execute_batch("PRAGMA incremental_vacuum;");
        drop(conn);
        self.sync_drop_backup();
        Ok(done)
    }

    /// Number of stored listen events.
    pub fn listen_event_count(&self) -> anyhow::Result<u64> {
        let n: i64 = self
            .conn()
            .query_row("SELECT COUNT(*) FROM listen_events", [], |r| r.get(0))?;
        Ok(n as u64)
    }

    /// One export page after the `(started_at, id)` cursor.
    fn event_page(&self, after: (i64, i64)) -> anyhow::Result<Vec<(i64, ListenEvent)>> {
        let conn = self.conn();
        let mut stmt = conn.prepare_cached(
            "SELECT id, provider, track_id, title, artists_json, album_id, album_name,
                    duration_ms, listened_ms, started_at, ended_reason, utc_offset_min
             FROM listen_events
             WHERE started_at > ?1 OR (started_at = ?1 AND id > ?2)
             ORDER BY started_at, id LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![after.0, after.1, EXPORT_PAGE], |r| {
            Ok((
                r.get(0)?,
                ListenEvent {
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
                },
            ))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// All events, oldest first (with row ids), read page by page so the store
    /// lock is never held while `f` writes.
    fn for_each_event(
        &self,
        mut f: impl FnMut(i64, ListenEvent) -> anyhow::Result<()>,
    ) -> anyhow::Result<usize> {
        let mut after = (i64::MIN, i64::MIN);
        let mut n = 0;
        loop {
            let page = self.event_page(after)?;
            let Some((id, ev)) = page.last() else {
                return Ok(n);
            };
            after = (ev.started_at_ms, *id);
            for (id, ev) in page {
                f(id, ev)?;
                n += 1;
            }
        }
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
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(track: &str, at: i64) -> ListenEvent {
        ListenEvent {
            provider: "p".into(),
            track_id: track.into(),
            title: "t".into(),
            artists: vec![],
            album_id: None,
            album_name: None,
            duration_ms: Some(200_000),
            listened_ms: 60_000,
            started_at_ms: at,
            ended_reason: EndedReason::Completed,
            utc_offset_min: 0,
        }
    }

    #[test]
    fn cap_prunes_oldest_started_not_oldest_inserted() {
        let store = Store::open_in_memory().unwrap();
        let mut conn = store.conn();
        let tx = conn.transaction().unwrap();
        // Inserted newest first (like an import of old history after live data).
        for (t, at) in [("d", 4), ("c", 3), ("b", 2), ("a", 1)] {
            let p = prepare(&ev(t, at * 86_400_000 + 1), i64::MAX / 2, 0).unwrap();
            insert_prepared(&tx, &p, &mut 0).unwrap();
        }
        prune(&tx, 0, 2).unwrap();
        let left: Vec<String> = tx
            .prepare("SELECT track_id FROM listen_events ORDER BY started_at")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(left, ["c", "d"]);
    }

    fn artist_ev(track: &str, artist: &str, at: i64) -> ListenEvent {
        let mut e = ev(track, at);
        e.artists = vec![ListenArtist {
            id: None,
            name: artist.into(),
        }];
        e
    }

    const DAY: i64 = 86_400_000;

    #[test]
    fn import_stops_at_the_per_import_limit_and_prunes_per_batch() {
        let store = Store::open_in_memory().unwrap();
        let now = store.now_ms_store();
        let events = (0..30i64).map(|i| artist_ev(&format!("t{i}"), "A", now - DAY + i * 60_000));
        let limits = ImportLimits {
            max_events: 12,
            max_rows: 5,
            max_artists: 100,
        };
        let mut seen_rows = Vec::new();
        let st = store
            .import_with_limits(
                events,
                0,
                |_| seen_rows.push(store_rows(&store)),
                &AtomicBool::new(false),
                limits,
            )
            .unwrap();
        assert!(st.truncated);
        assert_eq!(st.read, 12);
        assert_eq!(
            st.note.as_deref(),
            Some("Çok fazla kayıt; ilk 12 içe aktarıldı.")
        );
        // The row cap held after every committed batch.
        assert!(seen_rows.iter().all(|&n| n <= 5), "{seen_rows:?}");
        assert_eq!(count_label(2_000_000), "2 milyon");
    }

    fn store_rows(s: &Store) -> i64 {
        s.conn()
            .query_row("SELECT COUNT(*) FROM listen_events", [], |r| r.get(0))
            .unwrap()
    }

    fn artist_rows(s: &Store) -> i64 {
        s.conn()
            .query_row("SELECT COUNT(*) FROM listen_artist_first", [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn artist_first_is_capped_and_repeat_imports_do_not_grow_it() {
        let store = Store::open_in_memory().unwrap();
        let now = store.now_ms_store();
        let old = now - 6 * 365 * DAY; // beyond retention: only artists are noted
        let events: Vec<ListenEvent> = (0..10i64)
            .map(|i| artist_ev(&format!("t{i}"), &format!("Sanatçı {i}"), old + i * DAY))
            .collect();
        let limits = || ImportLimits {
            max_events: 1_000,
            max_rows: 1_000,
            max_artists: 6,
        };
        let cancel = AtomicBool::new(false);
        let st = store
            .import_with_limits(events.clone(), 0, |_| {}, &cancel, limits())
            .unwrap();
        assert_eq!(st.too_old, 10);
        assert_eq!(artist_rows(&store), 6);
        // The oldest first listens were dropped.
        let oldest: i64 = store
            .conn()
            .query_row(
                "SELECT MIN(first_counted_at) FROM listen_artist_first",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(oldest, old + 4 * DAY);
        // Importing known artists again adds nothing.
        let known: Vec<ListenEvent> = events[4..].to_vec();
        for _ in 0..3 {
            store
                .import_with_limits(known.clone(), 0, |_| {}, &cancel, limits())
                .unwrap();
        }
        assert_eq!(artist_rows(&store), 6);
    }

    #[test]
    fn clear_wipes_events_and_artists() {
        let store = Store::open_in_memory().unwrap();
        let now = store.now_ms_store();
        assert!(store.record_listen(artist_ev("a", "A", now - DAY)).unwrap());
        store.clear_listen_events().unwrap();
        assert_eq!((store_rows(&store), artist_rows(&store)), (0, 0));
        let secure: i64 = store
            .conn()
            .pragma_query_value(None, "secure_delete", |r| r.get(0))
            .unwrap();
        assert_eq!(secure, 0, "secure_delete restored");
    }

    #[test]
    fn completed_needs_half_the_track() {
        let mut e = ev("a", 1);
        e.listened_ms = 10_000;
        assert!(!e.counts(), "seeked to the end of a long track");
        e.duration_ms = Some(20_000);
        assert!(e.counts());
        e.duration_ms = None;
        assert!(e.counts());
        e.ended_reason = EndedReason::Skipped;
        assert!(!e.counts());
        e.listened_ms = 30_000;
        assert!(e.counts());
    }
    #[test]
    fn another_devices_clear_spares_what_was_played_here_after_it() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicI64, Ordering};
        let now = Arc::new(AtomicI64::new(100));
        let clock = now.clone();
        let store = Store::open_in_memory()
            .unwrap()
            .with_clock(Arc::new(move || clock.load(Ordering::SeqCst)));
        for (key, at) in [("eski", 100), ("yeni", 300)] {
            now.store(at, Ordering::SeqCst);
            store
                .touch_played_source("album", key, "Albüm", "", "")
                .unwrap();
            store.count_source_play("album", key).unwrap();
        }
        let rows = |store: &Store| -> Vec<(String, u32)> {
            store
                .played_sources()
                .unwrap()
                .into_iter()
                .map(|p| (p.key, p.plays))
                .collect()
        };
        let stats = store.source_stats().unwrap();
        {
            let mut conn = store.conn();
            let tx = conn.transaction().unwrap();
            erase_listens_in(&tx, Some(200)).unwrap();
            tx.commit().unwrap();
        }
        assert_eq!(rows(&store), [("yeni".into(), 1), ("eski".into(), 0)]);
        // Dondurulmuş sayılar da temizlemeyle birlikte düşer.
        assert_ne!(store.source_stats().unwrap(), stats);
        {
            let mut conn = store.conn();
            let tx = conn.transaction().unwrap();
            crate::history::erase_plays_in(&tx, Some(200), 200_000).unwrap();
            tx.commit().unwrap();
        }
        assert_eq!(rows(&store), [("yeni".into(), 1)]);
    }
}
