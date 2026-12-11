use rusqlite::Connection;

/// Each entry is one version; `PRAGMA user_version` holds the applied count.
const MIGRATIONS: &[&str] = &[
    // 0: initial schema.
    "
    CREATE TABLE liked (
        seq INTEGER PRIMARY KEY AUTOINCREMENT,
        provider TEXT NOT NULL,
        id TEXT NOT NULL,
        json TEXT NOT NULL,
        liked_at INTEGER NOT NULL,
        UNIQUE(provider, id)
    );
    CREATE TABLE folders (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        name TEXT NOT NULL,
        parent INTEGER REFERENCES folders(id) ON DELETE SET NULL
    );
    CREATE TABLE playlists (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        name TEXT NOT NULL,
        folder INTEGER REFERENCES folders(id) ON DELETE SET NULL,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL
    );
    CREATE TABLE playlist_tracks (
        playlist_id INTEGER NOT NULL REFERENCES playlists(id) ON DELETE CASCADE,
        position INTEGER NOT NULL,
        provider TEXT NOT NULL,
        id TEXT NOT NULL,
        json TEXT NOT NULL,
        PRIMARY KEY (playlist_id, position)
    );
    CREATE TABLE pins (
        kind TEXT NOT NULL,
        key TEXT NOT NULL,
        seq INTEGER PRIMARY KEY AUTOINCREMENT,
        UNIQUE(kind, key)
    );
    CREATE TABLE plays (
        seq INTEGER PRIMARY KEY AUTOINCREMENT,
        provider TEXT NOT NULL,
        id TEXT NOT NULL,
        json TEXT NOT NULL,
        at INTEGER NOT NULL
    );
    CREATE INDEX plays_at ON plays(at);
    CREATE TABLE searches (
        seq INTEGER PRIMARY KEY AUTOINCREMENT,
        q TEXT NOT NULL UNIQUE
    );
    CREATE TABLE settings (
        key TEXT PRIMARY KEY,
        value TEXT NOT NULL
    );
    CREATE TABLE response_cache (
        key TEXT PRIMARY KEY,
        value TEXT NOT NULL,
        expires_at INTEGER NOT NULL
    );
    ",
    // 1: detailed listening log for local statistics (see listening.rs).
    "
    CREATE TABLE listen_events (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        provider TEXT NOT NULL,
        track_id TEXT NOT NULL,
        title TEXT NOT NULL,
        artists_json TEXT NOT NULL,
        album_id TEXT,
        album_name TEXT,
        duration_ms INTEGER,
        listened_ms INTEGER NOT NULL,
        started_at INTEGER NOT NULL,
        ended_reason TEXT NOT NULL
            CHECK (ended_reason IN ('completed', 'skipped', 'stopped', 'error')),
        utc_offset_min INTEGER NOT NULL
    );
    -- Covering index: range totals and day lists never touch the table.
    CREATE INDEX listen_events_started_at
        ON listen_events(started_at, listened_ms, ended_reason, utc_offset_min);
    CREATE INDEX listen_events_track ON listen_events(provider, track_id);
    -- First counted listen per artist key (see stats.rs), kept across
    -- retention pruning so new-artist detection stays truthful.
    CREATE TABLE listen_artist_first (
        key TEXT PRIMARY KEY,
        first_counted_at INTEGER NOT NULL
    ) WITHOUT ROWID;
    CREATE INDEX listen_artist_first_at ON listen_artist_first(first_counted_at);
    ",
];

pub fn migrate(conn: &mut Connection) -> anyhow::Result<()> {
    let current: usize = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if current > MIGRATIONS.len() {
        anyhow::bail!("veritabanı daha yeni bir Flowy sürümüne ait");
    }
    for (i, sql) in MIGRATIONS.iter().enumerate().skip(current) {
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", i + 1)?;
        tx.commit()?;
    }
    Ok(())
}
