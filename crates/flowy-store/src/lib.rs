//! Local data store (SQLite) and image cache.

mod cache;
mod history;
mod images;
mod library;
mod listening;
mod schema;
mod scrobble_queue;
mod settings;
mod stats;
mod taste;
mod worker;

pub use images::ImageCache;
pub use library::{Folder, LibrarySort, LocalPlaylist, PinKind};
pub use listening::{
    COUNTED_LISTEN_MS, EndedReason, ImportStats, ListenArtist, ListenEvent, MIN_LISTEN_MS,
    RETENTION_MS, STATS_ENABLED_KEY, UNKNOWN_OFFSET, local_utc_offset_min, unix_now_ms,
};
pub use scrobble_queue::{QueuedScrobble, SCROBBLE_QUEUE_CAP};
pub use stats::{
    AlbumStat, ArtistStat, Comparison, DayStat, FirstListen, ListeningStats, LocalDate,
    MonthSummary, PersonalityKind, PersonalityLabel, RangeAlign, RepeatDay, StatsPreset,
    StatsRange, Streak, TrackStat, YearSummary, month_name_tr, weekday_name_tr,
};
pub use taste::{TasteProfile, normalize_name};
pub use worker::{JobError, JobResult, StoreWorker};

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::Context;
use rusqlite::Connection;

/// Clock source (unix seconds); injected in tests.
pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

#[derive(Clone)]
pub struct Store {
    conn: Arc<Mutex<Connection>>,
    clock: Clock,
    taste: Arc<Mutex<taste::TasteCache>>,
    /// Single-flight guard for cold taste computations.
    taste_flight: Arc<Mutex<()>>,
}

fn system_clock() -> Clock {
    Arc::new(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0)
    })
}

impl Store {
    pub fn open(path: &Path) -> anyhow::Result<Store> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).context("veri klasörü oluşturulamadı")?;
        }
        let conn = Connection::open(path).context("veritabanı açılamadı")?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        Self::init(conn)
    }

    pub fn open_in_memory() -> anyhow::Result<Store> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(mut conn: Connection) -> anyhow::Result<Store> {
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        schema::migrate(&mut conn)?;
        Ok(Store {
            conn: Arc::new(Mutex::new(conn)),
            clock: system_clock(),
            taste: Arc::default(),
            taste_flight: Arc::default(),
        })
    }

    /// Opens a second, independent connection to the same database file (same clock), so
    /// a background thread does not share this handle's mutex. `None` for in-memory
    /// databases (callers then fall back to `clone()`).
    pub fn reopen(&self) -> Option<Store> {
        let path = self.conn().path().map(str::to_string)?;
        if path.is_empty() {
            return None;
        }
        let conn = Connection::open(&path).ok()?;
        conn.pragma_update(None, "journal_mode", "WAL").ok()?;
        Self::init(conn)
            .ok()
            .map(|s| s.with_clock(self.clock.clone()))
    }

    /// Replaces the clock (used for TTLs and timestamps).
    pub fn with_clock(mut self, clock: Clock) -> Store {
        self.clock = clock;
        self
    }

    pub(crate) fn now(&self) -> i64 {
        (self.clock)()
    }

    pub(crate) fn conn(&self) -> MutexGuard<'_, Connection> {
        // Poisoned lock: the connection is still usable.
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }
}
