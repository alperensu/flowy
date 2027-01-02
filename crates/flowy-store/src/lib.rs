//! Local data store (SQLite) and image cache.

mod alternatives;
mod audio_cache;
mod auto_download;
mod auto_lists;
mod beats;
mod cache;
mod chords;
mod downloads;
mod headphone_index;
mod history;
pub use history::OpenedSearch;
mod home;
mod images;
mod lan;
mod lan_account;
mod lan_migration;
mod lan_outbox;
mod library;
mod library_ops;
mod list_tools;
mod listening;
mod local_library;
mod peaks;
mod personal;
mod phone_likes;
mod playlist_edit;
mod schema;
mod scrobble_queue;
mod search_fold;
mod search_library;
mod search_rank;
mod settings;
mod smart;
mod smart_playlists;
mod stats;
mod sync;
mod taste;
mod text;
mod track_trim;
mod track_tune;
mod worker;
mod yt_sync;

pub use alternatives::{
    Alternative, DraftSave, ImportDraftInfo, ImportDraftState, ImportMatch, MAX_IMPORT_MATCHES,
};
pub use audio_cache::{
    CACHE_MAX_BYTES_DEFAULT, CACHE_MAX_BYTES_KEY, CACHE_PREFETCH_KEY, CacheRow, CacheUsage,
    DOWNLOADS_QUALITY_KEY,
};
pub use auto_download::*;
pub use auto_lists::{Excluded, ListenBatch, ListenNote, SNOOZE_SECS, SongHistory, StoredList};
pub use beats::StoredBeats;
pub use downloads::{
    Claimed, CollectionKind, CollectionSync, DownloadCollection, DownloadRow, DownloadState,
    LOCAL_COLLECTION_PREFIX,
};
pub use headphone_index::{
    FetchCondition, FetchOutcome, HttpOpraFetcher, OPRA_AUTHOR, OPRA_CONNECT_TIMEOUT, OPRA_HOST,
    OPRA_INDEX_FILE, OPRA_INDEX_VERSION, OPRA_MAX_BANDS, OPRA_MAX_UNPACKED_BYTES,
    OPRA_REFRESH_INTERVAL_SECS, OPRA_TIMEOUT, OPRA_URL, OpraBand, OpraCache, OpraFetcher,
    OpraFilterKind, OpraIndex, OpraProfile, RefreshOutcome, opra_index_path, parse_opra_jsonl,
    parse_opra_jsonl_capped,
};
pub use home::{
    HIDDEN_ARTISTS_CAP, HISTORY_CLEARED_AT_KEY, HiddenArtist, TopArtist, artist_match_name,
    hidden_artist_key,
};
pub use images::{CachedFile, ImageCache, cached_files, url_hash};
pub use lan::{
    DEVICE_ACTIVE, DEVICE_REVOKED, LAN_COVER_URL_PREFIX, LAN_PROVIDER, LAN_STREAM_HEADER,
    LanDevice, LanDevicePerms, LanEntry, LanHostPlaylist, LanHostRecord, LanHostState,
    LanOfflineRow, LanReserve, MirrorPlaylist, MirrorTrack, OFFLINE_COMPLETE, OFFLINE_PARTIAL,
    is_lan_list_id, is_uuid_like, lan_track_id, media_rev, split_lan_track_id,
};

pub use lan_account::{AccountEntry, AccountLike, AccountPlaylist};
pub use lan_migration::{
    MIG_NS, MigEnv, MigPlaylist, MigSelection, MigrationPreview, MigrationState, PACER_MAX_BYTES,
    PACER_MAX_PENDING, PumpReport, SETTING_MIGRATED, SETTING_MIGRATED_CANDS, op_track_for,
    unique_name, uuid_v5,
};
pub use lan_outbox::{
    AppliedBatch, BACKOFF_SECS, DELETE_UNDO_SECS, EffectiveEntry, EnqueueError, LanHostSync,
    MAX_ATTEMPTS, MAX_OUTBOX_BYTES, MAX_OUTBOX_OPS, OutboxOp, OutboxSummary, QUOTA_RETRY_SECS,
    backoff_secs, library_gen_valid, ops_reply_matches, ops_reply_valid,
};
pub use library::{
    Folder, LibrarySort, LocalPlaylist, MAX_FOLDER_DEPTH, MAX_PLAYED_SOURCES, PinKind,
    PlayedSource, PlaylistEntry, SourceOrder, SourceStats, folder_depth, folder_path,
};
pub use library_ops::{
    Anchor, AuditEntry, BACKUPS_MAX_BYTES, BACKUPS_PER_CLIENT, BACKUPS_TOTAL, DELETED_BACKUP_SECS,
    DeletedBackup, DeletedList, DestructiveWarning, LibraryEditSummary, LibraryOp,
    MAX_ACCOUNT_LISTS, MAX_ITEMS_PER_OP, MAX_OPS_BODY, MAX_OPS_PER_BATCH, MAX_PACK_BYTES,
    MAX_SINGLE_OP_BYTES, OpEntryAdd, OpEnv, OpResult, OpStatus, OpTrack, OpTrackKey, OpsError,
    OpsOutcome, OpsRequest, PairConflict, RawOp,
};
pub use list_tools::{
    DUPLICATE_DURATION_TOLERANCE_MS, DuplicateGroup, DuplicateScan, HISTORY_PLAYLIST_MAX,
    HistoryRange, RESUME_MIN_TRACKS, ResumePoint, SNAPSHOT_EDIT_INTERVAL_SECS, SNAPSHOTS_MAX_BYTES,
    SNAPSHOTS_PER_PLAYLIST, SNAPSHOTS_TOTAL, SetOp, SnapshotInfo, SnapshotReason,
    find_duplicate_groups, set_operation,
};
pub use listening::{
    COUNTED_LISTEN_MS, COUNTER_ASKED_KEY, COUNTER_ENABLED_KEY, EndedReason, ImportStats,
    ListenArtist, ListenEvent, MIN_LISTEN_MS, RETENTION_MS, STATS_ENABLED_KEY, UNKNOWN_OFFSET,
    local_utc_offset_min, unix_now_ms,
};
pub use local_library::{
    LOCAL_COVER_MAX_PX, LOCAL_COVER_URL_PREFIX, LOCAL_PROVIDER, LocalArtwork, LocalListRow,
    LocalRoot, LocalTrackIndex, LocalTrackLocation, LocalTrackRecord, ROOT_ACTIVE,
    local_paths_overlap, normalize_search_text,
};
pub use personal::{
    MAX_NOTE_CHARS, MAX_PERSONAL_TRACKS, MAX_RATING, MAX_TAG_CHARS, MAX_TAGS_PER_TRACK,
    PersonalEntry, TagCount, TrackPersonal, clean_note, clean_tag, clean_tags, tag_key,
};
pub use phone_likes::{LikeOutcome, PhoneHost};
pub use playlist_edit::{AddMode, AddOutcome, AddedEntry, EntryRef, ListChanged, PlaylistChange};
pub use scrobble_queue::{QueuedScrobble, SCROBBLE_QUEUE_CAP};
pub use search_library::{ChoiceKind, MAX_SEARCH_CHOICES, SearchChoice, SearchLibrary, View};
pub use search_rank::{
    Candidate, NamedItem, Place, Query, Signals, SongText, TextClass, Tier, TopKind, new_songs,
    pick_top, rank_named, rank_songs, text_class,
};
pub use settings::keys;
pub use stats::{
    ARTIST_TOP_WINDOW_DAYS, AlbumStat, ArtistListeningStats, ArtistStat, Comparison, DayStat,
    FirstListen, ListeningStats, LocalDate, MonthSummary, PersonalityDetail, PersonalityKind,
    PersonalityLabel, RangeAlign, RepeatDay, StatsPreset, StatsRange, Streak, TrackStat,
    YearSummary, format_local, month_name_tr, weekday_name_tr,
};
pub use sync::{
    BRAKE_LIMIT, ClientRequest, ClientStep, EventStatus, HubOutcome, MAX_AHEAD_SECS, MAX_SYNC_BODY,
    MAX_SYNC_EVENTS, MAX_SYNC_RECORDS, StreamAnswer, StreamAsk, SyncEvent, SyncRecord, SyncRefused,
    SyncRejected, SyncRequest, SyncResponse, SyncSince, SyncStatus,
};
pub use taste::{TasteProfile, normalize_name};
pub use text::{MAX_PLAYLIST_NAME_CHARS, clean_playlist_name, safe_text};
pub use track_trim::SongTrim;
pub use track_tune::{MAX_SONG_TUNES, SongTune, SongTuneEntry};
pub use worker::{JobError, JobResult, StoreWorker};
pub use yt_sync::{LikeMerge, PlaylistMerge};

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
    /// Search library and taste profile (see `search_library.rs`).
    search: Arc<search_library::SearchCache>,
    /// Backed by a database file (not the in-memory fallback used when the file failed).
    persistent: bool,
    was_initialized: bool,
    /// This is a phone: the likes of its computers count as the user's likes (`phone_likes`).
    phone: bool,
    /// Dinlenme sayıları ve son çalınmalar, listeler son sıralandığı andaki haliyle
    /// (bkz. `library.rs` `source_stats`).
    source_order: Arc<Mutex<Option<(i64, SourceStats)>>>,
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
        Self::init(conn, true)
    }

    pub fn open_in_memory() -> anyhow::Result<Store> {
        Self::init(Connection::open_in_memory()?, false)
    }

    /// True when the store is a database file. Disk cleanup that trusts the index (deleting
    /// files without a row) runs only then: an empty fallback index must never wipe the cache.
    pub fn is_persistent(&self) -> bool {
        self.persistent
    }

    /// Whether this open found a previously initialized database, even an empty one.
    pub fn was_initialized(&self) -> bool {
        self.was_initialized
    }

    /// File of the database; `None` in memory.
    pub fn database_path(&self) -> Option<std::path::PathBuf> {
        self.conn()
            .path()
            .filter(|p| !p.is_empty())
            .map(std::path::PathBuf::from)
    }

    fn init(mut conn: Connection, persistent: bool) -> anyhow::Result<Store> {
        let path = conn
            .path()
            .filter(|p| !p.is_empty())
            .map(std::path::PathBuf::from);
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        let was_initialized = schema::migrate(&mut conn)?;
        Ok(Store {
            conn: Arc::new(Mutex::new(conn)),
            clock: system_clock(),
            search: search_library::shared_cache(path),
            persistent,
            was_initialized,
            phone: cfg!(target_os = "android"),
            source_order: Arc::new(Mutex::new(None)),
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
        Self::init(conn, true).ok().map(|mut s| {
            // Sıralamanın dayandığı sayılar iki tutamaçta aynıdır.
            s.source_order = self.source_order.clone();
            s.with_clock(self.clock.clone()).with_phone(self.phone)
        })
    }

    /// Replaces the clock (used for TTLs and timestamps).
    pub fn with_clock(mut self, clock: Clock) -> Store {
        self.clock = clock;
        self
    }

    /// Whether this store is a phone's (tests; otherwise the platform decides).
    pub fn with_phone(mut self, phone: bool) -> Store {
        self.phone = phone;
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
