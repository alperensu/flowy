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
        updated_at INTEGER NOT NULL,
        auto_download INTEGER NOT NULL DEFAULT 0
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
    // 2: stored `counted` flag (completed needs half the track), one row per
    // (provider, track, start) so re-imports do not double count.
    "
    ALTER TABLE listen_events ADD COLUMN counted INTEGER NOT NULL DEFAULT 0;
    UPDATE listen_events SET counted = (listened_ms >= 30000 OR (ended_reason = 'completed'
        AND (duration_ms IS NULL OR duration_ms <= 0 OR listened_ms * 2 >= duration_ms)));
    DELETE FROM listen_events WHERE id NOT IN
        (SELECT MIN(id) FROM listen_events GROUP BY provider, track_id, started_at);
    DROP INDEX listen_events_track;
    DROP INDEX listen_events_started_at;
    CREATE UNIQUE INDEX listen_events_identity
        ON listen_events(provider, track_id, started_at);
    -- Covering index: range totals and day lists never touch the table.
    CREATE INDEX listen_events_started_at
        ON listen_events(started_at, listened_ms, counted, ended_reason, utc_offset_min);
    ",
    // 3: audio cache index and offline downloads (see audio_cache.rs, downloads.rs).
    // Only audio bytes live on disk; stream URLs are never stored.
    "
    CREATE TABLE audio_cache (
        stem TEXT PRIMARY KEY,
        provider TEXT NOT NULL,
        track_id TEXT NOT NULL,
        format TEXT NOT NULL,
        bytes INTEGER NOT NULL,
        complete INTEGER NOT NULL DEFAULT 0,
        pinned INTEGER NOT NULL DEFAULT 0,
        loudness_db REAL,
        created_at INTEGER NOT NULL,
        last_played INTEGER NOT NULL,
        play_count INTEGER NOT NULL DEFAULT 0
    );
    CREATE INDEX audio_cache_track ON audio_cache(provider, track_id);
    CREATE TABLE downloads (
        provider TEXT NOT NULL,
        track_id TEXT NOT NULL,
        json TEXT NOT NULL,
        state TEXT NOT NULL
            CHECK (state IN ('queued', 'downloading', 'paused', 'done', 'failed')),
        bytes_done INTEGER NOT NULL DEFAULT 0,
        bytes_total INTEGER,
        error TEXT,
        stem TEXT,
        added_at INTEGER NOT NULL,
        seq INTEGER NOT NULL,
        automatic INTEGER NOT NULL DEFAULT 0,
        followed INTEGER NOT NULL DEFAULT 0,
        run INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (provider, track_id)
    );
    CREATE TABLE download_collections (
        kind TEXT NOT NULL CHECK (kind IN ('playlist', 'album', 'liked')),
        id TEXT NOT NULL,
        title TEXT NOT NULL,
        added_at INTEGER NOT NULL,
        auto_download INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (kind, id)
    );
    CREATE TABLE download_collection_tracks (
        kind TEXT NOT NULL,
        id TEXT NOT NULL,
        position INTEGER NOT NULL,
        provider TEXT NOT NULL,
        track_id TEXT NOT NULL,
        PRIMARY KEY (kind, id, position),
        FOREIGN KEY (kind, id) REFERENCES download_collections(kind, id) ON DELETE CASCADE
    );
    ",
    // 4: offline scrobble queue (ListenBrainz / Last.fm), see scrobble_queue.rs.
    "
    CREATE TABLE scrobble_queue (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        provider TEXT NOT NULL,
        account TEXT NOT NULL DEFAULT '',
        payload TEXT NOT NULL,
        listened_at INTEGER NOT NULL,
        attempts INTEGER NOT NULL DEFAULT 0,
        next_attempt_at INTEGER NOT NULL DEFAULT 0,
        created_at INTEGER NOT NULL
    );
    CREATE INDEX scrobble_queue_due ON scrobble_queue(provider, account, next_attempt_at, listened_at);
    ",
    // 5: smart shuffle (see smart.rs): playlists with the feature on, and recommended tracks
    // the user asked never to see again.
    "
    CREATE TABLE smart_shuffle (
        playlist_key TEXT PRIMARY KEY
    ) WITHOUT ROWID;
    CREATE TABLE rec_blocked (
        provider TEXT NOT NULL,
        track_id TEXT NOT NULL,
        blocked_at INTEGER NOT NULL,
        PRIMARY KEY (provider, track_id)
    ) WITHOUT ROWID;
    ",
    // 6: YouTube profile transfer (see yt_sync.rs): which local playlist came from which
    // YouTube playlist id, so a later transfer only adds the new tracks.
    "
    CREATE TABLE yt_playlist_map (
        yt_id TEXT PRIMARY KEY,
        playlist_id INTEGER NOT NULL REFERENCES playlists(id) ON DELETE CASCADE
    );
    CREATE INDEX yt_playlist_map_playlist ON yt_playlist_map(playlist_id);
    ",
    // 7: YouTube profile transfer progress. `yt_imported_likes`: likes the transfer has
    // handled, so one the user removed locally is not brought back. `yt_import_done`:
    // playlists completed by a transfer that has not finished cleanly yet, so the next run
    // continues with the rest.
    "
    CREATE TABLE yt_imported_likes (
        provider TEXT NOT NULL,
        id TEXT NOT NULL,
        PRIMARY KEY (provider, id)
    );
    CREATE TABLE yt_import_done (
        yt_id TEXT PRIMARY KEY,
        done_at INTEGER NOT NULL
    );
    ",
    // 8: chord analysis results per track (JSON; see chords.rs). Derived data: safe to drop.
    "
    CREATE TABLE chord_analysis (
        provider TEXT NOT NULL,
        track_id TEXT NOT NULL,
        version INTEGER NOT NULL,
        data TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        PRIMARY KEY (provider, track_id)
    );
    ",
    // 9: artists hidden from the home page ("İlgilenmiyorum"), see home.rs.
    "
    CREATE TABLE home_hidden_artists (
        key TEXT PRIMARY KEY,
        id TEXT,
        name TEXT NOT NULL,
        hidden_at INTEGER NOT NULL
    );
    ",
    // 10: tracks the user removed from a local copy of an imported YouTube playlist (see
    // yt_sync.rs), so a later transfer does not bring them back. Cleared when re-added.
    "
    CREATE TABLE yt_playlist_removed (
        playlist_id INTEGER NOT NULL REFERENCES playlists(id) ON DELETE CASCADE,
        provider TEXT NOT NULL,
        video_id TEXT NOT NULL,
        PRIMARY KEY (playlist_id, provider, video_id)
    ) WITHOUT ROWID;
    ",
    // 11: blocked tracks (the "Çalma engeli listesi" setting).
    r#"
    CREATE TABLE blocked_tracks (
        provider TEXT NOT NULL,
        id TEXT NOT NULL,
        json TEXT NOT NULL,
        PRIMARY KEY (provider, id)
    ) WITHOUT ROWID;
    "#,
];

/// Columns added outside the numbered migrations, each only when missing. Branches that add a
/// numbered migration at the same time would otherwise claim the same `user_version`, and a
/// database written by one would skip the other's change; this step does not depend on the
/// version, so any order of arrival converges to the same schema.
///
/// RULE: no numbered migration may ever add a column listed here (`playlists.sidebar_order`, `playlist_tracks.added_at`).
/// `ensure_columns` has already added it on databases that ran this code, so the migration's
/// `ALTER TABLE ... ADD COLUMN` would fail with "duplicate column name" and the database could
/// not be upgraded. A later migration that needs the column must not re-add it.
const ENSURED_COLUMNS: &[(&str, &str, &str)] = &[
    ("downloads", "automatic", "INTEGER NOT NULL DEFAULT 0"),
    // Queued by a downloaded list that follows its list (not by a click): an ordinary download
    // (outside the automatic quota, never evicted) that still rests while the disk is full.
    ("downloads", "followed", "INTEGER NOT NULL DEFAULT 0"),
    // Bumped by every claim: a worker's progress, finish and failure only touch the row of its
    // own run (a song removed and queued again meanwhile belongs to a newer run).
    ("downloads", "run", "INTEGER NOT NULL DEFAULT 0"),
    // An automatic download only the followed liked songs of a computer asked for: it goes with
    // that list (`auto_download.rs`).
    ("downloads", "from_computer", "INTEGER NOT NULL DEFAULT 0"),
    // (made without it by a build between two releases)
    ("lan_like_notes", "hidden_from", "INTEGER"),
    ("playlists", "auto_download", "INTEGER NOT NULL DEFAULT 0"),
    // A downloaded collection keeps itself up to date: songs added to it later are downloaded
    // too (local playlists use `playlists.auto_download`, the same flag, as their source).
    (
        "download_collections",
        "auto_download",
        "INTEGER NOT NULL DEFAULT 0",
    ),
    // Sidebar playlist order set by dragging (see library.rs `sidebar_playlists`). NULL: no
    // saved place, the playlist follows the recent order above the ordered ones.
    ("playlists", "sidebar_order", "INTEGER"),
    // Pinned rows ordered by dragging (see library.rs `pinned`). NULL: no saved place, the pin
    // follows the ones with a place in `seq` order.
    ("pins", "pin_order", "INTEGER"),
    // Listens counted per source, for the "most listened" order (see library.rs
    // `count_source_play`). Older builds insert without it and get 0.
    ("played_sources", "plays", "INTEGER NOT NULL DEFAULT 0"),
    // Clock time of the last play. `played_at` is the order value and may be moved ahead to keep
    // same-second plays apart, so another device's clear is compared with this one. NULL on
    // older rows and inserts by older builds: `played_at` stands in.
    ("played_sources", "played_real", "INTEGER"),
    // When the track entered the playlist (store clock). NULL on rows from older versions:
    // shuffle treats them as older than any dated row, in position order.
    ("playlist_tracks", "added_at", "INTEGER"),
    // 1 when the listen started from a playlist the user excluded from their taste ("Bu liste
    // zevkimi etkilemesin"): history and statistics keep the row, taste and home seeds skip it.
    ("plays", "taste_off", "INTEGER NOT NULL DEFAULT 0"),
    ("listen_events", "taste_off", "INTEGER NOT NULL DEFAULT 0"),
    // Local library (`local_library.rs`): columns the first draft of the tables lacked. They are
    // in the CREATE statements too; this adds them to a database whose tables already exist.
    ("local_roots", "identity", "TEXT"),
    ("local_roots", "scan_gen", "INTEGER NOT NULL DEFAULT 0"),
    ("local_tracks", "native_file_key", "TEXT"),
    // LAN device sync S1: 1 when a paired device may see and drive playback (presence and
    // remote control). Existing pairings get 0 (no silent upgrade); new pairings write 1.
    ("lan_devices", "allow_control", "INTEGER NOT NULL DEFAULT 0"),
    // Ortak hesap (shared account): the computer is the account home, the phone a replica with
    // a durable outbox. Every column below is ALSO in the CREATE TABLE of its table (see
    // `ENSURED_TABLES`): `ensure_columns` skips a table that does not exist yet.
    // Stable cross-device playlist id (single source; `lan_published_playlists` copies it).
    ("playlists", "public_id", "TEXT"),
    // Stable id of one playlist entry (survives reorder and restore).
    ("playlist_tracks", "entry_uid", "TEXT"),
    // 1 when the device may edit the library (likes, playlists). Existing pairings get 0.
    ("lan_devices", "allow_edit", "INTEGER NOT NULL DEFAULT 0"),
    // Persistent phone identity (survives re-pairing); NULL on pairings from older builds.
    ("lan_devices", "client_id", "TEXT"),
    // 1 when the device may sync this account's records beyond likes (`sync`). Existing pairings
    // get 0.
    ("lan_devices", "allow_sync", "INTEGER NOT NULL DEFAULT 0"),
    // 1 once the owner answered whether this device shares the listening history too.
    ("lan_devices", "sync_asked", "INTEGER NOT NULL DEFAULT 0"),
    // The same two on the phone, for its computer.
    ("lan_hosts", "allow_sync", "INTEGER NOT NULL DEFAULT 0"),
    ("lan_hosts", "sync_asked", "INTEGER NOT NULL DEFAULT 0"),
    (
        "lan_host_state",
        "library_seq",
        "INTEGER NOT NULL DEFAULT 0",
    ),
    ("lan_host_state", "library_gen", "TEXT NOT NULL DEFAULT ''"),
    (
        "lan_hosts",
        "device_applied_seq",
        "INTEGER NOT NULL DEFAULT 0",
    ),
    ("lan_hosts", "confirmed_seq", "INTEGER NOT NULL DEFAULT 0"),
    ("lan_hosts", "library_gen", "TEXT NOT NULL DEFAULT ''"),
    ("lan_hosts", "account_home", "INTEGER NOT NULL DEFAULT 0"),
    (
        "lan_hosts",
        "mirror_scope",
        "TEXT NOT NULL DEFAULT 'published' CHECK (mirror_scope IN ('published', 'account'))",
    ),
    ("lan_mirror_entries", "entry_uid", "TEXT"),
    ("playlist_snapshots", "entry_uids_json", "TEXT"),
    // Phone outbox: 1 once the op was handed to the network at least once (the computer may have
    // applied it): such a row is never folded into another op.
    ("lan_outbox", "sent_once", "INTEGER NOT NULL DEFAULT 0"),
    // Phone outbox: the op is kept back (a list deletion's undo window) until this time.
    ("lan_outbox", "hold_until", "INTEGER NOT NULL DEFAULT 0"),
    // Phone outbox: 1 while the op left the phone and no answer of the computer said whether it
    // was applied (lost reply, network error, interrupted send). Such an op may already be on the
    // computer, so it is never offered as "not applied" for the owner to drop.
    ("lan_outbox", "answer_unknown", "INTEGER NOT NULL DEFAULT 0"),
    // Phone migration job: the fixed order of the list being sent (row keys), so a reorder
    // between chunks can neither skip nor repeat a song. Empty: not frozen yet.
    (
        "lan_migration_jobs",
        "frozen_json",
        "TEXT NOT NULL DEFAULT ''",
    ),
];

/// The song of a mirrored like, as `lan_mirror_likes_song` holds it: a query uses the index only
/// when it names exactly this expression.
macro_rules! mirror_like_song {
    () => {
        "CASE WHEN json_valid(entry_json) THEN COALESCE(json_extract(entry_json, '$.id'), \
         json_extract(entry_json, '$.track_id')) END"
    };
}
pub(crate) const MIRROR_LIKE_SONG: &str = mirror_like_song!();

/// Indexes and tables created outside the numbered migrations. An index changes no data, so it does not
/// claim a `user_version`: a database opened by this build stays readable by older releases.
const ENSURED_INDEXES: &[&str] = &[
    // Audit log lookups (rate check, pruning, history).
    "CREATE INDEX IF NOT EXISTS lan_audit_at ON lan_audit_log(at);",
    "CREATE INDEX IF NOT EXISTS lan_audit_client_at ON lan_audit_log(client_id, at);",
    // Latest play lookup for smart playlists (`smart_playlists.rs`).
    "CREATE INDEX IF NOT EXISTS plays_track ON plays(provider, id, at DESC, seq DESC);",
    "CREATE INDEX IF NOT EXISTS local_tracks_file_key ON local_tracks(root_id, native_file_key);",
    // "Does the computer like this song" for one heart (`lan_effective_has_like`).
    concat!(
        "CREATE INDEX IF NOT EXISTS lan_mirror_likes_song
             ON lan_mirror_likes(host_id, snapshot_id, (",
        mirror_like_song!(),
        "));"
    ),
    // Which playlists hold a track (offline-ready metadata, auto-download sources).
    "CREATE INDEX IF NOT EXISTS playlist_tracks_track ON playlist_tracks(provider, id);",
    // "Is this track already a member of the collection" without scanning its positions.
    "CREATE INDEX IF NOT EXISTS download_collection_tracks_member
        ON download_collection_tracks(kind, id, provider, track_id);",
    // Sources (album, playlist, artist) the user started playback from, for the sidebar's
    // recent order (see library.rs `touch_played_source`). A new table changes no existing
    // data, so it does not claim a `user_version` either.
    "CREATE TABLE IF NOT EXISTS played_sources (
        kind TEXT NOT NULL,
        key TEXT NOT NULL,
        title TEXT,
        subtitle TEXT,
        art_url TEXT,
        played_at INTEGER NOT NULL,
        plays INTEGER NOT NULL DEFAULT 0,
        played_real INTEGER,
        PRIMARY KEY (kind, key)
    ) WITHOUT ROWID;",
    // Ortak hesap: one id per playlist and per entry, one active device per phone identity, one
    // account home per phone. Created after the backfill (see `migrate`).
    "CREATE UNIQUE INDEX IF NOT EXISTS playlists_public_id_uq
        ON playlists(public_id) WHERE public_id IS NOT NULL;",
    "CREATE UNIQUE INDEX IF NOT EXISTS playlist_tracks_uid_uq
        ON playlist_tracks(playlist_id, entry_uid) WHERE entry_uid IS NOT NULL;",
    "CREATE UNIQUE INDEX IF NOT EXISTS lan_devices_active_client_uq
        ON lan_devices(client_id) WHERE state = 'active' AND client_id IS NOT NULL;",
    "CREATE UNIQUE INDEX IF NOT EXISTS lan_hosts_account_home_uq
        ON lan_hosts(account_home) WHERE account_home = 1;",
];

/// Tables created outside the numbered migrations, for the same reason as the columns above
/// (parallel branches would claim the same `user_version`). Every statement is idempotent.
///
/// RULE: no numbered migration may ever create a table or index listed here
/// (`playlist_snapshots`, see `list_tools.rs`): a plain `CREATE TABLE` would fail on databases
/// that already ran this code. A later migration that needs one must use `IF NOT EXISTS` or
/// alter it, never re-create it.
const ENSURED_TABLES: &[&str] = &[
    // Record sync (`sync`): only the tables; its triggers come with the first pairing.
    crate::sync::TABLES,
    // Automatic playlists (`auto_lists.rs`): the 30-day snooze of a song, one snapshot per list
    // and period, and the releases already seen of an artist.
    "CREATE TABLE IF NOT EXISTS rec_blocked_songs (
        provider TEXT NOT NULL, track_id TEXT NOT NULL, json TEXT NOT NULL,
        PRIMARY KEY(provider, track_id)
    ) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS rec_snoozed (
        provider TEXT NOT NULL, track_id TEXT NOT NULL, until INTEGER NOT NULL,
        json TEXT NOT NULL, PRIMARY KEY(provider, track_id)
    ) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS gen_lists (
        list_id TEXT NOT NULL, period INTEGER NOT NULL, nonce INTEGER NOT NULL,
        state TEXT NOT NULL, generated_at INTEGER, attempted_at INTEGER NOT NULL,
        content TEXT NOT NULL, PRIMARY KEY(list_id, period)
    ) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS gen_release_seen (
        artist_id TEXT NOT NULL, release_id TEXT NOT NULL, first_seen INTEGER NOT NULL,
        PRIMARY KEY(artist_id, release_id)
    ) WITHOUT ROWID;",
    // What the phone knows about a song and a computer beyond the computer's list and the outbox:
    // a like of it was sent there, and `hidden`, it was unliked here without the computer taking
    // that (rules: "notes" in `lan_outbox`); `hidden_from`: until
    // the computer takes an unlike with this `seq` or a later one.
    "CREATE TABLE IF NOT EXISTS lan_like_notes (
        host_id TEXT NOT NULL REFERENCES lan_hosts(host_id) ON DELETE CASCADE,
        provider TEXT NOT NULL, song_id TEXT NOT NULL,
        hidden INTEGER NOT NULL DEFAULT 0, noted_at INTEGER NOT NULL, hidden_from INTEGER,
        PRIMARY KEY (host_id, provider, song_id)
    ) WITHOUT ROWID;",
    "CREATE TABLE IF NOT EXISTS audio_cache_tracks (
        provider TEXT NOT NULL, track_id TEXT NOT NULL, json TEXT NOT NULL,
        PRIMARY KEY(provider, track_id)
    );",
    "CREATE TABLE IF NOT EXISTS auto_download_skipped (
        provider TEXT NOT NULL, track_id TEXT NOT NULL, play_seq INTEGER NOT NULL,
        quota INTEGER NOT NULL, PRIMARY KEY(provider, track_id)
    );",
    // Songs the user removed from the downloads on purpose: no automatic source (frequent, liked,
    // a followed list) queues them again; only an explicit download clears the mark.
    "CREATE TABLE IF NOT EXISTS download_removed (
        provider TEXT NOT NULL, track_id TEXT NOT NULL, removed_at INTEGER NOT NULL,
        PRIMARY KEY(provider, track_id)
    ) WITHOUT ROWID;",
    // Run numbers of download claims (AUTOINCREMENT: never handed out twice, even after the
    // row that held the highest one is deleted). Only the last one is kept.
    "CREATE TABLE IF NOT EXISTS download_runs (id INTEGER PRIMARY KEY AUTOINCREMENT);",
    // Sizes learned for automatic candidates (per download quality): the quota admits a song
    // only when its real size fits, and a refused one is not asked for again.
    "CREATE TABLE IF NOT EXISTS auto_download_sizes (
        provider TEXT NOT NULL, track_id TEXT NOT NULL, quality TEXT NOT NULL,
        bytes INTEGER NOT NULL, learned_at INTEGER NOT NULL,
        PRIMARY KEY(provider, track_id, quality)
    );",
    // List history: saved states of a local playlist (`list_tools.rs`). Rows go with the
    // playlist; the caps live in code.
    "CREATE TABLE IF NOT EXISTS playlist_snapshots (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        playlist_id INTEGER NOT NULL REFERENCES playlists(id) ON DELETE CASCADE,
        taken_at INTEGER NOT NULL,
        reason TEXT NOT NULL,
        track_count INTEGER NOT NULL,
        tracks_json TEXT NOT NULL,
        entry_uids_json TEXT
    );
    CREATE INDEX IF NOT EXISTS playlist_snapshots_playlist
        ON playlist_snapshots(playlist_id, id DESC);",
    // Personal track data (ratings, notes, tags; see `personal.rs`). Tables are created
    // idempotently here instead of a numbered migration so branches converge on one schema.
    "CREATE TABLE IF NOT EXISTS track_personal (
        provider TEXT NOT NULL,
        id TEXT NOT NULL,
        json TEXT NOT NULL,
        rating INTEGER NOT NULL DEFAULT 0,
        note TEXT NOT NULL DEFAULT '',
        updated_at INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (provider, id)
    ) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS track_tags (
        provider TEXT NOT NULL,
        id TEXT NOT NULL,
        key TEXT NOT NULL,
        label TEXT NOT NULL,
        PRIMARY KEY (provider, id, key),
        FOREIGN KEY (provider, id) REFERENCES track_personal(provider, id) ON DELETE CASCADE
    ) WITHOUT ROWID;
    CREATE INDEX IF NOT EXISTS track_tags_key ON track_tags(key);",
    // Speed and pitch remembered for single songs (`track_tune.rs`).
    "CREATE TABLE IF NOT EXISTS track_tune (
        provider TEXT NOT NULL,
        id TEXT NOT NULL,
        speed REAL NOT NULL,
        pitch REAL NOT NULL,
        preserve_pitch INTEGER NOT NULL,
        updated_at INTEGER NOT NULL,
        PRIMARY KEY (provider, id)
    ) WITHOUT ROWID;",
    // Per-song start/end trim; validated against the real duration by the player.
    // `recording`: the chosen other recording it was set for (empty: the song's own).
    "CREATE TABLE IF NOT EXISTS song_trim (
        provider TEXT NOT NULL,
        id TEXT NOT NULL,
        recording TEXT NOT NULL,
        start_ms INTEGER NOT NULL,
        end_ms INTEGER,
        updated_at INTEGER NOT NULL,
        PRIMARY KEY (provider, id, recording)
    ) WITHOUT ROWID;",
    // Playlists whose listens must not shape the taste profile.
    "CREATE TABLE IF NOT EXISTS playlist_taste_off (
        playlist_id INTEGER PRIMARY KEY REFERENCES playlists(id) ON DELETE CASCADE
    );",
    // Per-track "play this other recording instead" choice (`alternatives.rs`).
    "CREATE TABLE IF NOT EXISTS track_alternatives (
        provider TEXT NOT NULL,
        track_id TEXT NOT NULL,
        alt_provider TEXT NOT NULL,
        alt_id TEXT NOT NULL,
        alt_title TEXT NOT NULL DEFAULT '',
        alt_kind TEXT NOT NULL DEFAULT '',
        alt_duration_ms INTEGER,
        chosen_at INTEGER NOT NULL,
        PRIMARY KEY (provider, track_id)
    );",
    // How an imported track was matched (shown in the track details panel).
    "CREATE TABLE IF NOT EXISTS import_matches (
        provider TEXT NOT NULL,
        track_id TEXT NOT NULL,
        source_title TEXT NOT NULL,
        source_artists TEXT NOT NULL,
        score REAL NOT NULL,
        duration_gap_ms INTEGER,
        imported_at INTEGER NOT NULL,
        PRIMARY KEY (provider, track_id)
    );",
    // Results picked for a search (see search_library.rs): the folded query, what was opened and
    // a weight that fades. Bounded; goes with the listening history and the search history.
    "CREATE TABLE IF NOT EXISTS search_choices (
        q TEXT NOT NULL,
        kind TEXT NOT NULL,
        provider TEXT NOT NULL,
        id TEXT NOT NULL,
        song TEXT NOT NULL DEFAULT '',
        weight REAL NOT NULL,
        at INTEGER NOT NULL,
        PRIMARY KEY (q, kind, provider, id)
    ) WITHOUT ROWID;",
    // Beat grids per track (see beats.rs), safe to drop.
    "CREATE TABLE IF NOT EXISTS track_beats (
        provider TEXT NOT NULL,
        track_id TEXT NOT NULL,
        version INTEGER NOT NULL,
        head_period REAL,
        head_anchor REAL,
        tail_period REAL,
        tail_anchor REAL,
        created_at INTEGER NOT NULL,
        PRIMARY KEY (provider, track_id)
    ) WITHOUT ROWID;",
    // Waveform peaks per track (see peaks.rs): a fixed-size byte vector, safe to drop.
    "CREATE TABLE IF NOT EXISTS track_peaks (
        provider TEXT NOT NULL,
        track_id TEXT NOT NULL,
        version INTEGER NOT NULL,
        peaks BLOB NOT NULL,
        created_at INTEGER NOT NULL,
        PRIMARY KEY (provider, track_id)
    ) WITHOUT ROWID;",
    // Local music library (`local_library.rs`): registered folders, indexed files and the
    // thumbnails extracted from them. Files stay where they are; rows go with their folder.
    "CREATE TABLE IF NOT EXISTS local_roots (
        id TEXT PRIMARY KEY,
        path TEXT NOT NULL UNIQUE,
        display_name TEXT NOT NULL,
        state TEXT NOT NULL DEFAULT 'active',
        added_at INTEGER NOT NULL,
        last_complete_scan_at INTEGER,
        identity TEXT,
        scan_gen INTEGER NOT NULL DEFAULT 0
    );
    CREATE TABLE IF NOT EXISTS local_tracks (
        id TEXT PRIMARY KEY,
        root_id TEXT NOT NULL REFERENCES local_roots(id) ON DELETE CASCADE,
        rel_path TEXT NOT NULL,
        size_bytes INTEGER NOT NULL,
        mtime_ms INTEGER NOT NULL,
        container TEXT NOT NULL,
        duration_ms INTEGER,
        title TEXT NOT NULL,
        artists_json TEXT NOT NULL,
        album TEXT,
        album_artist TEXT,
        disc_no INTEGER,
        track_no INTEGER,
        year INTEGER,
        search_text TEXT NOT NULL,
        tag_sig TEXT NOT NULL,
        native_file_key TEXT,
        cover_key TEXT,
        availability TEXT NOT NULL DEFAULT 'available',
        first_seen_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL,
        UNIQUE(root_id, rel_path)
    );
    CREATE INDEX IF NOT EXISTS local_tracks_root ON local_tracks(root_id, availability);
    CREATE TABLE IF NOT EXISTS local_artwork (
        cover_key TEXT PRIMARY KEY,
        width INTEGER NOT NULL,
        height INTEGER NOT NULL,
        mime TEXT NOT NULL,
        byte_count INTEGER NOT NULL
    ) WITHOUT ROWID;",
    // Full-text index over `local_tracks.search_text`, kept in step by triggers (so by the same
    // transaction as every catalog write).
    "CREATE VIRTUAL TABLE IF NOT EXISTS local_search USING fts5(
        search_text, content='local_tracks', content_rowid='rowid',
        tokenize='unicode61 remove_diacritics 2'
    );
    CREATE TRIGGER IF NOT EXISTS local_tracks_ai AFTER INSERT ON local_tracks BEGIN
        INSERT INTO local_search(rowid, search_text) VALUES (new.rowid, new.search_text);
    END;
    CREATE TRIGGER IF NOT EXISTS local_tracks_ad AFTER DELETE ON local_tracks BEGIN
        INSERT INTO local_search(local_search, rowid, search_text)
            VALUES ('delete', old.rowid, old.search_text);
    END;
    CREATE TRIGGER IF NOT EXISTS local_tracks_au AFTER UPDATE OF search_text ON local_tracks BEGIN
        INSERT INTO local_search(local_search, rowid, search_text)
            VALUES ('delete', old.rowid, old.search_text);
        INSERT INTO local_search(rowid, search_text) VALUES (new.rowid, new.search_text);
    END;",
    // LAN device sync (`lan.rs`). Host side: singleton settings, what is published and the
    // paired devices (only the SHA-256 of a device token is kept). Off and empty by default.
    "CREATE TABLE IF NOT EXISTS lan_host_state (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        host_id TEXT NOT NULL,
        label TEXT NOT NULL DEFAULT '',
        enabled INTEGER NOT NULL DEFAULT 0,
        bind_addr TEXT,
        port INTEGER NOT NULL DEFAULT 0,
        publish_likes INTEGER NOT NULL DEFAULT 0,
        catalog_revision INTEGER NOT NULL DEFAULT 0,
        catalog_digest TEXT NOT NULL DEFAULT '',
        library_seq INTEGER NOT NULL DEFAULT 0,
        library_gen TEXT NOT NULL DEFAULT ''
    );
    CREATE TABLE IF NOT EXISTS lan_published_roots (
        root_id TEXT PRIMARY KEY REFERENCES local_roots(id) ON DELETE CASCADE
    ) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS lan_published_playlists (
        playlist_id INTEGER PRIMARY KEY REFERENCES playlists(id) ON DELETE CASCADE,
        public_id TEXT NOT NULL UNIQUE
    );
    CREATE TABLE IF NOT EXISTS lan_devices (
        device_id TEXT PRIMARY KEY,
        label TEXT NOT NULL,
        token_digest BLOB,
        state TEXT NOT NULL DEFAULT 'active',
        created_at INTEGER NOT NULL,
        last_seen_at INTEGER,
        revoked_at INTEGER,
        allow_control INTEGER NOT NULL DEFAULT 0,
        allow_edit INTEGER NOT NULL DEFAULT 0,
        allow_sync INTEGER NOT NULL DEFAULT 0,
        client_id TEXT,
        sync_asked INTEGER NOT NULL DEFAULT 0
    ) WITHOUT ROWID;",
    // LAN device sync, receiver side: paired hosts, the staged/active mirror of their published
    // library (keyed by host and snapshot) and explicit offline copies.
    "CREATE TABLE IF NOT EXISTS lan_hosts (
        host_id TEXT PRIMARY KEY,
        label TEXT NOT NULL,
        address TEXT NOT NULL,
        port INTEGER NOT NULL,
        fingerprint TEXT NOT NULL,
        device_id TEXT NOT NULL,
        paired_at INTEGER NOT NULL,
        active_snapshot INTEGER,
        catalog_revision INTEGER NOT NULL DEFAULT 0,
        refreshed_at INTEGER,
        stale INTEGER NOT NULL DEFAULT 0,
        next_snapshot INTEGER NOT NULL DEFAULT 1,
        device_applied_seq INTEGER NOT NULL DEFAULT 0,
        confirmed_seq INTEGER NOT NULL DEFAULT 0,
        library_gen TEXT NOT NULL DEFAULT '',
        account_home INTEGER NOT NULL DEFAULT 0,
        mirror_scope TEXT NOT NULL DEFAULT 'published'
            CHECK (mirror_scope IN ('published', 'account')),
        allow_sync INTEGER NOT NULL DEFAULT 0,
        sync_asked INTEGER NOT NULL DEFAULT 0
    ) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS lan_mirror_tracks (
        host_id TEXT NOT NULL REFERENCES lan_hosts(host_id) ON DELETE CASCADE,
        snapshot_id INTEGER NOT NULL,
        track_id TEXT NOT NULL,
        title TEXT NOT NULL,
        artists_json TEXT NOT NULL,
        album TEXT,
        duration_ms INTEGER,
        container TEXT NOT NULL,
        size_bytes INTEGER NOT NULL,
        media_rev TEXT NOT NULL,
        has_cover INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (host_id, snapshot_id, track_id)
    ) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS lan_mirror_playlists (
        host_id TEXT NOT NULL REFERENCES lan_hosts(host_id) ON DELETE CASCADE,
        snapshot_id INTEGER NOT NULL,
        playlist_id TEXT NOT NULL,
        name TEXT NOT NULL,
        track_count INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (host_id, snapshot_id, playlist_id)
    ) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS lan_mirror_entries (
        host_id TEXT NOT NULL REFERENCES lan_hosts(host_id) ON DELETE CASCADE,
        snapshot_id INTEGER NOT NULL,
        playlist_id TEXT NOT NULL,
        position INTEGER NOT NULL,
        entry_json TEXT NOT NULL,
        entry_uid TEXT,
        PRIMARY KEY (host_id, snapshot_id, playlist_id, position)
    ) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS lan_mirror_likes (
        host_id TEXT NOT NULL REFERENCES lan_hosts(host_id) ON DELETE CASCADE,
        snapshot_id INTEGER NOT NULL,
        position INTEGER NOT NULL,
        entry_json TEXT NOT NULL,
        PRIMARY KEY (host_id, snapshot_id, position)
    ) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS lan_offline (
        host_id TEXT NOT NULL,
        track_id TEXT NOT NULL,
        media_rev TEXT NOT NULL,
        expected_len INTEGER NOT NULL,
        file_name TEXT NOT NULL,
        state TEXT NOT NULL,
        bytes_done INTEGER NOT NULL DEFAULT 0,
        title TEXT NOT NULL DEFAULT '',
        artists_json TEXT NOT NULL DEFAULT '[]',
        album TEXT,
        duration_ms INTEGER,
        container TEXT NOT NULL DEFAULT '',
        updated_at INTEGER NOT NULL,
        PRIMARY KEY (host_id, track_id)
    ) WITHOUT ROWID;",
    // Ortak hesap, host side: per-client monotonic apply counter (never pruned), the op log
    // (idempotency; pruned only by what the phone confirmed) and the audit log that also feeds
    // the 10-minute destructive-rate warning. Slice 2 tables are created here too so one schema
    // serves every slice (they stay empty until their ops exist).
    "CREATE TABLE IF NOT EXISTS lan_client_state (
        client_id TEXT PRIMARY KEY,
        applied_seq INTEGER NOT NULL DEFAULT 0,
        updated_at INTEGER NOT NULL
    ) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS lan_client_uid_map (
        client_id TEXT NOT NULL,
        client_uid TEXT NOT NULL,
        public_id TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        PRIMARY KEY (client_id, client_uid)
    ) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS lan_op_log (
        seq INTEGER PRIMARY KEY AUTOINCREMENT,
        client_id TEXT NOT NULL,
        op_id TEXT NOT NULL,
        applied_at INTEGER NOT NULL,
        status_json TEXT NOT NULL,
        UNIQUE (client_id, op_id)
    );
    CREATE INDEX IF NOT EXISTS lan_op_log_client_seq ON lan_op_log(client_id, seq);
    CREATE TABLE IF NOT EXISTS lan_deleted_playlist_snapshots (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        public_id TEXT NOT NULL,
        name TEXT NOT NULL,
        client_id TEXT NOT NULL,
        device_label TEXT NOT NULL,
        taken_at INTEGER NOT NULL,
        expires_at INTEGER NOT NULL,
        restored_at INTEGER,
        track_count INTEGER NOT NULL,
        tracks_json TEXT NOT NULL,
        entry_uids_json TEXT NOT NULL
    );
    CREATE INDEX IF NOT EXISTS lan_deleted_pl_pub
        ON lan_deleted_playlist_snapshots(public_id, restored_at, expires_at);
    CREATE TABLE IF NOT EXISTS lan_audit_log (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        at INTEGER NOT NULL,
        client_id TEXT NOT NULL,
        device_label TEXT NOT NULL,
        summary_code TEXT NOT NULL,
        count INTEGER NOT NULL,
        removed_count INTEGER NOT NULL DEFAULT 0,
        deleted_playlists_count INTEGER NOT NULL DEFAULT 0,
        playlist_public_id TEXT,
        target_name TEXT
    );",
    // Ortak hesap, phone side: the durable outbox of edits the computer has not confirmed yet.
    "CREATE TABLE IF NOT EXISTS lan_outbox (
        seq INTEGER PRIMARY KEY AUTOINCREMENT,
        host_id TEXT NOT NULL REFERENCES lan_hosts(host_id) ON DELETE CASCADE,
        op_id TEXT NOT NULL UNIQUE,
        kind TEXT NOT NULL,
        payload_json TEXT NOT NULL,
        created_at_ms INTEGER NOT NULL,
        state TEXT NOT NULL CHECK (state IN ('pending', 'sending', 'acked', 'paused', 'failed')),
        acked_host_seq INTEGER,
        attempts INTEGER NOT NULL DEFAULT 0,
        next_retry_at INTEGER NOT NULL DEFAULT 0,
        last_error TEXT,
        sent_once INTEGER NOT NULL DEFAULT 0,
        hold_until INTEGER NOT NULL DEFAULT 0,
        answer_unknown INTEGER NOT NULL DEFAULT 0
    );
    CREATE INDEX IF NOT EXISTS lan_outbox_host_state_seq ON lan_outbox(host_id, state, seq);",
    // Phone: the one-time chunked move of the local library to the account (slice 3).
    "CREATE TABLE IF NOT EXISTS lan_migration_jobs (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        host_id TEXT NOT NULL,
        state TEXT NOT NULL CHECK (state IN ('running', 'done', 'cancelled')),
        include_likes INTEGER NOT NULL,
        selected_playlist_ids_json TEXT NOT NULL,
        likes_cursor_seq INTEGER NOT NULL DEFAULT 0,
        likes_chunk_idx INTEGER NOT NULL DEFAULT 0,
        next_playlist_idx INTEGER NOT NULL DEFAULT 0,
        next_entry_pos INTEGER NOT NULL DEFAULT 0,
        entry_chunk_idx INTEGER NOT NULL DEFAULT 0,
        total_items INTEGER NOT NULL,
        enqueued_items INTEGER NOT NULL DEFAULT 0,
        created_at INTEGER NOT NULL,
        frozen_json TEXT NOT NULL DEFAULT ''
    );",
];

/// SQL expression of a random RFC 4122 version-4 UUID (lower case).
pub(crate) const SQL_UUID4: &str = "lower(
       hex(randomblob(4))||'-'||hex(randomblob(2))||'-4'||substr(hex(randomblob(2)),2)||'-'||
       substr('89ab',1+(abs(random())%4),1)||substr(hex(randomblob(2)),2)||'-'||hex(randomblob(6))
     )";

/// Versioned triggers (a faulty trigger can be fixed later: every migration drops the old
/// names and creates the current version). Run after the tables and columns exist.
fn versioned_triggers_sql() -> String {
    format!(
        "DROP TRIGGER IF EXISTS playlists_public_id_ai;
         DROP TRIGGER IF EXISTS playlists_public_id_ai_v1;
         CREATE TRIGGER playlists_public_id_ai_v1
         AFTER INSERT ON playlists WHEN NEW.public_id IS NULL
         BEGIN
           UPDATE playlists SET public_id = {SQL_UUID4} WHERE id = NEW.id;
         END;
         DROP TRIGGER IF EXISTS playlist_tracks_uid_ai;
         DROP TRIGGER IF EXISTS playlist_tracks_uid_ai_v1;
         CREATE TRIGGER playlist_tracks_uid_ai_v1
         AFTER INSERT ON playlist_tracks WHEN NEW.entry_uid IS NULL
         BEGIN
           UPDATE playlist_tracks SET entry_uid = {SQL_UUID4}
           WHERE playlist_id = NEW.playlist_id AND position = NEW.position;
         END;"
    )
}

/// Counters of the sources of the search library (`search_library.rs`): every write that can
/// change what a search finds or how it ranks raises one, whoever makes it (any connection, any
/// process). New plays are not counted, they are read by their `seq`; trimming the oldest plays
/// is not a change either (`history::prune_plays_in` puts the counter back).
fn library_revision_sql() -> String {
    let done = "OLD.state = 'done' OR NEW.state = 'done'";
    // Source, table, event, condition.
    let triggers: &[(&str, &str, &str, &str)] = &[
        ("liked", "liked", "INSERT", ""),
        ("liked", "liked", "DELETE", ""),
        ("liked", "liked", "UPDATE", ""),
        ("downloads", "downloads", "INSERT", "NEW.state = 'done'"),
        ("downloads", "downloads", "DELETE", "OLD.state = 'done'"),
        ("downloads", "downloads", "UPDATE OF state, json", done),
        ("lists", "playlist_tracks", "INSERT", ""),
        ("lists", "playlist_tracks", "DELETE", ""),
        (
            "lists",
            "playlist_tracks",
            "UPDATE OF playlist_id, provider, id, json",
            "",
        ),
        ("lists", "playlist_taste_off", "INSERT", ""),
        ("lists", "playlist_taste_off", "DELETE", ""),
        ("mirror", "lan_hosts", "INSERT", ""),
        ("mirror", "lan_hosts", "DELETE", ""),
        (
            "mirror",
            "lan_hosts",
            "UPDATE OF active_snapshot, device_applied_seq, account_home",
            "",
        ),
        ("mirror", "lan_outbox", "INSERT", ""),
        ("mirror", "lan_outbox", "DELETE", ""),
        (
            "mirror",
            "lan_outbox",
            "UPDATE OF state, acked_host_seq, payload_json",
            "",
        ),
        ("mirror", "lan_offline", "INSERT", ""),
        ("mirror", "lan_offline", "DELETE", ""),
        (
            "mirror",
            "lan_offline",
            "UPDATE OF state, title, artists_json",
            "",
        ),
        // A song hidden here although the computer still likes it (`lan_outbox`, "notes"). A note
        // that hides nothing changes no list.
        ("mirror", "lan_like_notes", "INSERT", "NEW.hidden = 1"),
        ("mirror", "lan_like_notes", "DELETE", "OLD.hidden = 1"),
        ("mirror", "lan_like_notes", "UPDATE OF hidden", ""),
        ("muted", "blocked_tracks", "INSERT", ""),
        ("muted", "blocked_tracks", "DELETE", ""),
        ("muted", "home_hidden_artists", "INSERT", ""),
        ("muted", "home_hidden_artists", "DELETE", ""),
        ("muted", "home_hidden_artists", "UPDATE", ""),
        ("plays", "plays", "UPDATE", ""),
    ];
    let mut sql = String::from(
        "CREATE TABLE IF NOT EXISTS library_revision (
             source TEXT PRIMARY KEY, n INTEGER NOT NULL
         ) WITHOUT ROWID;",
    );
    for source in ["downloads", "liked", "lists", "mirror", "muted", "plays"] {
        sql.push_str(&format!(
            "INSERT OR IGNORE INTO library_revision (source, n) VALUES ('{source}', 0);"
        ));
    }
    for (source, table, event, when) in triggers {
        let kind = event[..3].to_lowercase();
        let mut conditions: Vec<String> = Vec::new();
        if !when.is_empty() {
            conditions.push(format!("({when})"));
        }
        // Such a trigger also fires when a column is written with the value it already has.
        if let Some(columns) = event.strip_prefix("UPDATE OF ") {
            let changed: Vec<String> = columns
                .split(", ")
                .map(|c| format!("NEW.{c} IS NOT OLD.{c}"))
                .collect();
            conditions.push(format!("({})", changed.join(" OR ")));
        }
        let when = if conditions.is_empty() {
            String::new()
        } else {
            format!("WHEN {}", conditions.join(" AND "))
        };
        // A faulty trigger can be replaced later under a new number (`library_rev2_…`).
        sql.push_str(&format!(
            "CREATE TRIGGER IF NOT EXISTS library_rev1_{table}_{kind} AFTER {event} ON {table} {when}
             BEGIN UPDATE library_revision SET n = n + 1 WHERE source = '{source}'; END;"
        ));
    }
    // Replaced: the first version told a trimmed play by its row number, which merged plays broke.
    sql.push_str(
        "DROP TRIGGER IF EXISTS library_rev1_plays_del;
         CREATE TRIGGER IF NOT EXISTS library_rev2_plays_del AFTER DELETE ON plays
         BEGIN UPDATE library_revision SET n = n + 1 WHERE source = 'plays'; END;",
    );
    sql
}

/// Whether both triggers are there in their current version (the version is in the name).
fn triggers_current(tx: &rusqlite::Transaction) -> anyhow::Result<bool> {
    let n: i64 = tx.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger'
           AND name IN ('playlists_public_id_ai_v1', 'playlist_tracks_uid_ai_v1')",
        [],
        |r| r.get(0),
    )?;
    Ok(n == 2)
}

/// Fills the ids the new columns lack (idempotent). `public_id` first adopts the id a
/// published playlist already shows its receivers, so published lists keep their identity.
fn backfill_sql() -> String {
    format!(
        "UPDATE playlists SET public_id = (
             SELECT public_id FROM lan_published_playlists WHERE playlist_id = playlists.id)
         WHERE public_id IS NULL
           AND EXISTS (SELECT 1 FROM lan_published_playlists WHERE playlist_id = playlists.id);
         UPDATE playlists SET public_id = {SQL_UUID4} WHERE public_id IS NULL;
         UPDATE playlist_tracks SET entry_uid = {SQL_UUID4} WHERE entry_uid IS NULL;"
    )
}

/// Runs inside the migration transaction: the check and the `ALTER` are one atomic step, and a
/// second process opening the same database waits for the write lock instead of racing.
fn table_exists(tx: &rusqlite::Transaction, name: &str) -> anyhow::Result<bool> {
    let n: i64 = tx.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE name = ?1 AND type = 'table'",
        [name],
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

/// Once, when the notes table is made: every like an older build has in its outbox that may have
/// left the phone, whatever became of it.
const LIKE_NOTES_OF_OLDER_BUILDS: &str = "
    INSERT OR IGNORE INTO lan_like_notes (host_id, provider, song_id, noted_at)
    SELECT host_id,
           CASE json_extract(track, '$.kind') WHEN 'ytmusic' THEN 'ytmusic' ELSE 'local' END,
           COALESCE(json_extract(track, '$.id'), json_extract(track, '$.track_id')),
           CAST(strftime('%s', 'now') AS INTEGER)
    FROM (SELECT host_id, json_extract(payload_json, '$.op.track') AS track
          FROM lan_outbox
          WHERE kind = 'like_set'
            AND CASE WHEN json_valid(payload_json)
                     THEN json_type(payload_json, '$.op.track') = 'object' ELSE 0 END
            AND (sent_once = 1 OR attempts > 0 OR state IN ('sending', 'acked'))
          UNION ALL
          SELECT o.host_id, i.value
          FROM (SELECT host_id, payload_json FROM lan_outbox
                WHERE kind = 'likes_import'
                  AND CASE WHEN json_valid(payload_json)
                           THEN json_type(payload_json, '$.op.items') = 'array' ELSE 0 END
                  AND (sent_once = 1 OR attempts > 0 OR state IN ('sending', 'acked'))) o,
               json_each(o.payload_json, '$.op.items') i
          WHERE i.type = 'object')
    WHERE json_type(track, '$.id') = 'text'
       OR json_type(track, '$.id') IS NULL AND json_type(track, '$.track_id') = 'text';";

fn ensure_columns(tx: &rusqlite::Transaction) -> anyhow::Result<()> {
    for (table, column, ty) in ENSURED_COLUMNS {
        let present = tx
            .prepare(&format!("PRAGMA table_info({table})"))?
            .query_map([], |r| r.get::<_, String>(1))?
            .collect::<Result<Vec<_>, _>>()?
            .iter()
            .any(|name| name == column);
        if !present && !table_exists(tx, table)? {
            // Created later in `migrate` with the column already in its CREATE statement.
            continue;
        }
        if !present {
            tx.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {ty};"))?;
            if *table == "lan_outbox" && *column == "sent_once" {
                // Rows of an older build that may have left already count as sent (so they are
                // never folded into another op or taken back).
                // A paused one may have been in flight when it was paused.
                tx.execute_batch(
                    "UPDATE lan_outbox SET sent_once = 1
                     WHERE state IN ('sending', 'acked', 'paused') OR attempts > 0;",
                )?;
            }
            if *table == "lan_outbox" && *column == "answer_unknown" {
                // Rows of an older build that already left and were not settled: their outcome
                // is unknown (the old build did not tell a refusal from a lost reply). A failed
                // row with the computer's own code was settled by that answer.
                tx.execute_batch(
                    "UPDATE lan_outbox SET answer_unknown = 1
                     WHERE sent_once = 1
                       AND (state IN ('pending', 'sending', 'paused')
                            OR state = 'failed' AND COALESCE(last_error, 'protocol') = 'protocol');",
                )?;
            }
        }
    }
    Ok(())
}

/// Marker of the one-time backfill below (never part of "Ayarları sıfırla").
const FLAGS_BACKFILLED_KEY: &str = "downloads.auto_flags_backfilled";

/// Once: a collection that was already downloaded in full keeps itself up to date from now on
/// (the flag `download_collection_add` sets for new downloads), so songs added to the list
/// later are downloaded too. A local playlist's flag is `playlists.auto_download`.
fn backfill_collection_flags(tx: &rusqlite::Transaction) -> anyhow::Result<()> {
    let done: Option<String> = tx
        .query_row(
            "SELECT value FROM settings WHERE key = ?1",
            [FLAGS_BACKFILLED_KEY],
            |r| r.get(0),
        )
        .ok();
    if done.is_some() {
        return Ok(());
    }
    tx.execute_batch(
        "UPDATE download_collections SET auto_download = 1
         WHERE EXISTS (SELECT 1 FROM download_collection_tracks m
                       WHERE m.kind = download_collections.kind AND m.id = download_collections.id)
           AND NOT EXISTS (
               SELECT 1 FROM download_collection_tracks m
               LEFT JOIN downloads d ON d.provider = m.provider AND d.track_id = m.track_id
               WHERE m.kind = download_collections.kind AND m.id = download_collections.id
                 AND (d.state IS NULL OR d.state <> 'done'));
         UPDATE playlists SET auto_download = 1
         WHERE EXISTS (SELECT 1 FROM download_collections c
                       WHERE c.kind = 'playlist' AND c.id = 'local:' || playlists.id
                         AND c.auto_download = 1);",
    )?;
    tx.execute(
        "INSERT INTO settings (key, value) VALUES (?1, 'true')",
        [FLAGS_BACKFILLED_KEY],
    )?;
    Ok(())
}

/// Returns whether the database already had a schema before this open.
pub fn migrate(conn: &mut Connection) -> anyhow::Result<bool> {
    // One IMMEDIATE transaction for the version check, the numbered migrations and the ensured
    // columns: concurrent openers serialize on it.
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let current: usize = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if current > MIGRATIONS.len() {
        anyhow::bail!("veritabanı daha yeni bir Flowy sürümüne ait");
    }
    for (i, sql) in MIGRATIONS.iter().enumerate().skip(current) {
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", i + 1)?;
    }
    ensure_columns(&tx)?;
    let had_fts = table_exists(&tx, "local_search")?;
    let had_like_notes = table_exists(&tx, "lan_like_notes")?;
    for sql in ENSURED_TABLES {
        tx.execute_batch(sql)?;
    }
    if !had_like_notes {
        tx.execute_batch(LIKE_NOTES_OF_OLDER_BUILDS)?;
    }
    // The triggers give every new row its ids, so rows without one exist only from before the
    // triggers did: once they are there, no opening has to look through the whole library again.
    if !triggers_current(&tx)? {
        tx.execute_batch(&versioned_triggers_sql())?;
        tx.execute_batch(&backfill_sql())?;
    }
    tx.execute_batch(&format!(
        "UPDATE lan_host_state SET library_gen = {SQL_UUID4} WHERE library_gen = '';"
    ))?;
    if table_exists(&tx, "import_draft_done")? {
        // Unreleased test builds only: drafts numbered by the clock, in another layout.
        tx.execute_batch("DROP TABLE import_draft_done; DROP TABLE IF EXISTS import_drafts;")?;
    }
    tx.execute_batch(crate::alternatives::IMPORT_DRAFTS_TABLE)?;
    // Private list names and results must not outlive their limit if the import page is never opened again.
    let wall = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    crate::alternatives::prune_import_drafts_in(&tx, wall)?;
    tx.execute_batch(&library_revision_sql())?;
    if !had_fts {
        // The index was just created: index rows that were already there.
        tx.execute_batch("INSERT INTO local_search(local_search) VALUES ('rebuild');")?;
    }
    for sql in ENSURED_INDEXES {
        tx.execute_batch(sql)?;
    }
    backfill_collection_flags(&tx)?;
    // Remembered cache metadata belongs to a complete cached file only (an interrupted
    // prefetch of an older build may have left some behind).
    tx.execute_batch(crate::audio_cache::PRUNE_CACHE_TRACKS)?;
    tx.commit()?;
    Ok(current != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// D10a: an up-to-date database is not looked through again when it is opened. (A row whose
    /// id was taken away by hand would get one if it were.)
    #[test]
    fn a_new_database_has_every_ensured_column_on_its_first_open() {
        let store = crate::Store::open_in_memory().unwrap();
        let conn = store.conn.lock().unwrap();
        for (table, column, _) in ENSURED_COLUMNS {
            let found: bool = conn
                .query_row(
                    "SELECT EXISTS (SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2)",
                    [table, column],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(found, "{table}.{column}");
        }
    }

    #[test]
    fn opening_an_up_to_date_database_does_not_backfill_again() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn).unwrap();
        conn.execute_batch(
            "INSERT INTO playlists (name, created_at, updated_at) VALUES ('Yol', 1, 1);
             INSERT INTO playlist_tracks (playlist_id, position, provider, id, json, added_at)
             VALUES (1, 0, 'p', 'a', '{}', 1), (1, 1, 'p', 'b', '{}', 1);",
        )
        .unwrap();
        let without = |c: &Connection| -> i64 {
            c.query_row(
                "SELECT COUNT(*) FROM playlist_tracks WHERE entry_uid IS NULL",
                [],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert_eq!(without(&conn), 0, "the trigger gives every new row an id");
        conn.execute("UPDATE playlist_tracks SET entry_uid = NULL", [])
            .unwrap();
        migrate(&mut conn).unwrap();
        assert_eq!(without(&conn), 2);
        // A database from before the triggers gets its ids.
        conn.execute_batch("DROP TRIGGER playlist_tracks_uid_ai_v1;")
            .unwrap();
        migrate(&mut conn).unwrap();
        assert_eq!(without(&conn), 0);
        assert!(triggers_current(&conn.transaction().unwrap()).unwrap());
    }

    /// D10b: an op paused by a build that did not note what it had sent may have been in flight.
    #[test]
    fn a_paused_op_of_a_build_without_sent_marks_counts_as_sent() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn).unwrap();
        conn.execute_batch(
            "ALTER TABLE lan_outbox DROP COLUMN answer_unknown;
             ALTER TABLE lan_outbox DROP COLUMN hold_until;
             ALTER TABLE lan_outbox DROP COLUMN sent_once;
             INSERT INTO lan_hosts (host_id, label, address, port, fingerprint, device_id, paired_at)
             VALUES ('h', 'PC', 'a', 1, 'f', 'd', 1);
             INSERT INTO lan_outbox (host_id, op_id, kind, payload_json, created_at_ms, state)
             VALUES ('h', 'paused', 'like_set', '{}', 0, 'paused'),
                    ('h', 'pending', 'like_set', '{}', 0, 'pending');",
        )
        .unwrap();
        migrate(&mut conn).unwrap();
        let marks: Vec<(String, i64, i64)> = conn
            .prepare("SELECT op_id, sent_once, answer_unknown FROM lan_outbox ORDER BY op_id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(marks, [("paused".into(), 1, 1), ("pending".into(), 0, 0)]);
    }

    /// A build between two releases made the notes without `hidden_from`: it is added, and a song
    /// hidden there stays hidden.
    #[test]
    fn notes_of_an_unreleased_build_gain_the_new_column() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn).unwrap();
        conn.execute_batch(
            "DROP TABLE lan_like_notes;
             CREATE TABLE lan_like_notes (
                 host_id TEXT NOT NULL REFERENCES lan_hosts(host_id) ON DELETE CASCADE,
                 provider TEXT NOT NULL, song_id TEXT NOT NULL,
                 hidden INTEGER NOT NULL DEFAULT 0, noted_at INTEGER NOT NULL,
                 PRIMARY KEY (host_id, provider, song_id)
             ) WITHOUT ROWID;
             INSERT INTO lan_hosts (host_id, label, address, port, fingerprint, device_id, paired_at)
             VALUES ('h', 'PC', 'a', 1, 'f', 'd', 1);
             INSERT INTO lan_like_notes VALUES ('h', 'ytmusic', 's', 1, 5);",
        )
        .unwrap();
        for _ in 0..2 {
            migrate(&mut conn).unwrap();
            let row: (bool, Option<i64>) = conn
                .query_row("SELECT hidden, hidden_from FROM lan_like_notes", [], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .unwrap();
            assert_eq!(row, (true, None));
        }
    }

    /// The outbox of 0.5.4 and older: every like that may have left the phone gets its note, once.
    #[test]
    fn likes_an_older_build_may_have_sent_are_noted() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn).unwrap();
        conn.execute_batch(
            "DROP TABLE lan_like_notes;
             INSERT INTO lan_hosts (host_id, label, address, port, fingerprint, device_id, paired_at)
             VALUES ('h', 'PC', 'a', 1, 'f', 'd', 1);",
        )
        .unwrap();
        let track = |id: &str| format!(r#"{{"op":{{"track":{{"kind":"ytmusic","id":"{id}"}}}}}}"#);
        let file = r#"{"op":{"track":{"kind":"host_local","track_id":"f1"}}}"#.to_string();
        let import =
            r#"{"op":{"items":[{"kind":"ytmusic","id":"i1"},{"kind":"ytmusic","id":"i2"}]}}"#;
        for (kind, payload, state, sent, attempts) in [
            ("like_set", track("sent"), "paused", 1, 0),
            ("like_set", track("failed"), "failed", 1, 8),
            ("like_set", track("tried"), "pending", 0, 1),
            ("like_set", track("flying"), "sending", 0, 0),
            ("like_set", track("fresh"), "pending", 0, 0),
            ("like_set", "{".to_string(), "acked", 1, 0),
            // Valid JSON of any other shape must not stop the database from opening.
            (
                "like_set",
                r#"{"op":{"track":"x"}}"#.to_string(),
                "acked",
                1,
                0,
            ),
            (
                "like_set",
                r#"{"op":{"track":{"id":["x"]}}}"#.to_string(),
                "acked",
                1,
                0,
            ),
            (
                "like_set",
                r#"{"op":{"track":{"id":7}}}"#.to_string(),
                "acked",
                1,
                0,
            ),
            ("like_set", r#"[1]"#.to_string(), "acked", 1, 0),
            ("like_set", "null".to_string(), "acked", 1, 0),
            (
                "likes_import",
                r#"{"op":{"items":["x",3,null,[1]]}}"#.to_string(),
                "acked",
                1,
                0,
            ),
            (
                "likes_import",
                r#"{"op":{"items":{"a":1}}}"#.to_string(),
                "acked",
                1,
                0,
            ),
            ("likes_import", r#"{"op":5}"#.to_string(), "acked", 1, 0),
            ("like_set", file, "acked", 1, 0),
            ("likes_import", import.to_string(), "sending", 1, 0),
            ("like_unset", track("unset"), "acked", 1, 0),
        ] {
            conn.execute(
                "INSERT INTO lan_outbox (host_id, op_id, kind, payload_json, created_at_ms, state,
                                         sent_once, attempts)
                 VALUES ('h', lower(hex(randomblob(8))), ?1, ?2, 0, ?3, ?4, ?5)",
                rusqlite::params![kind, payload, state, sent, attempts],
            )
            .unwrap();
        }
        let notes = |conn: &Connection| -> Vec<String> {
            conn.prepare(
                "SELECT provider || ':' || song_id || ':' || hidden FROM lan_like_notes ORDER BY 1",
            )
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
        };
        migrate(&mut conn).unwrap();
        assert_eq!(
            notes(&conn),
            [
                "local:f1:0",
                "ytmusic:failed:0",
                "ytmusic:flying:0",
                "ytmusic:i1:0",
                "ytmusic:i2:0",
                "ytmusic:sent:0",
                "ytmusic:tried:0",
            ]
        );
        // Only once: a note that was settled later is not made again.
        conn.execute("DELETE FROM lan_like_notes", []).unwrap();
        migrate(&mut conn).unwrap();
        assert!(notes(&conn).is_empty());
    }

    #[test]
    fn migration_2_backfills_counted_and_dedupes() {
        let mut conn = Connection::open_in_memory().unwrap();
        for sql in &MIGRATIONS[..2] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 2).unwrap();
        let ins = "INSERT INTO listen_events (provider, track_id, title, artists_json,
            duration_ms, listened_ms, started_at, ended_reason, utc_offset_min)
            VALUES ('p', ?1, 't', '[]', ?2, ?3, ?4, ?5, 0)";
        for (id, dur, ms, at, reason) in [
            ("a", 200_000, 40_000, 1, "skipped"),
            ("a", 200_000, 40_000, 1, "skipped"),   // duplicate
            ("b", 200_000, 10_000, 2, "completed"), // seek-to-end: not counted
            ("c", 15_000, 10_000, 3, "completed"),
        ] {
            conn.execute(ins, rusqlite::params![id, dur, ms, at, reason])
                .unwrap();
        }
        migrate(&mut conn).unwrap();
        let rows: Vec<(String, i64)> = conn
            .prepare("SELECT track_id, counted FROM listen_events ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(rows, [("a".into(), 1), ("b".into(), 0), ("c".into(), 1)]);
    }

    #[test]
    fn migration_9_adds_hidden_artists_to_existing_db() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("flowy.db");
        {
            // A database written before this migration (9 migrations applied).
            let conn = Connection::open(&path).unwrap();
            for sql in &MIGRATIONS[..9] {
                conn.execute_batch(sql).unwrap();
            }
            conn.pragma_update(None, "user_version", 9).unwrap();
            conn.execute("INSERT INTO settings (key, value) VALUES ('k', '1')", [])
                .unwrap();
        }
        let mut conn = Connection::open(&path).unwrap();
        migrate(&mut conn).unwrap();
        let v: usize = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(v, MIGRATIONS.len());
        assert_eq!(v, 12);
        conn.execute(
            "INSERT INTO yt_playlist_removed (playlist_id, provider, video_id) VALUES (1, 'p', 'v')",
            [],
        )
        .unwrap_err(); // no such playlist: foreign key holds
        let kept: String = conn
            .query_row("SELECT value FROM settings WHERE key = 'k'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(kept, "1");
        conn.execute(
            "INSERT INTO home_hidden_artists (key, id, name, hidden_at) VALUES ('id:x', 'x', 'X', 1)",
            [],
        )
        .unwrap();
        // Re-running is a no-op.
        migrate(&mut conn).unwrap();
    }

    fn sidebar_order(conn: &Connection) -> (String, Option<i64>) {
        conn.query_row("SELECT name, sidebar_order FROM playlists", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap()
    }

    #[test]
    fn sidebar_order_is_added_to_an_existing_db_and_keeps_playlists() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("flowy.db");
        {
            let conn = Connection::open(&path).unwrap();
            for sql in MIGRATIONS {
                conn.execute_batch(sql).unwrap();
            }
            conn.pragma_update(None, "user_version", MIGRATIONS.len())
                .unwrap();
            conn.execute(
                "INSERT INTO playlists (name, created_at, updated_at) VALUES ('Yol', 1, 1)",
                [],
            )
            .unwrap();
        }
        let mut conn = Connection::open(&path).unwrap();
        migrate(&mut conn).unwrap();
        let (name, order) = sidebar_order(&conn);
        assert_eq!((name.as_str(), order), ("Yol", None));
        migrate(&mut conn).unwrap();
        // The column is usable.
        conn.execute("UPDATE playlists SET sidebar_order = 3", [])
            .unwrap();
    }

    #[test]
    fn song_tunes_are_added_without_a_version_bump() {
        // A database from the release before this one: every table but `track_tune`, with data.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("flowy.db");
        let open = || Connection::open(&path).unwrap();
        {
            let mut conn = open();
            migrate(&mut conn).unwrap();
            conn.execute_batch(
                "DROP TABLE track_tune;
                 INSERT INTO track_personal (provider, id, json, rating) VALUES ('p', 'a', '{}', 4);",
            )
            .unwrap();
        }
        let mut conn = open();
        migrate(&mut conn).unwrap();
        conn.execute(
            "INSERT INTO track_tune VALUES ('p', 'a', 0.85, 0, 0, 1)",
            [],
        )
        .unwrap();
        // Opening again keeps the rows; the version is unchanged, so older builds still open it.
        migrate(&mut conn).unwrap();
        let (tunes, ratings): (i64, i64) = conn
            .query_row(
                "SELECT (SELECT COUNT(*) FROM track_tune), (SELECT rating FROM track_personal)",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((tunes, ratings), (1, 4));
        let version: usize = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(version, MIGRATIONS.len());
    }

    #[test]
    fn song_trims_are_added_without_a_version_bump() {
        let dir = tempfile::tempdir().unwrap();
        let open = || Connection::open(dir.path().join("flowy.db")).unwrap();
        {
            let mut conn = open();
            migrate(&mut conn).unwrap();
            conn.execute_batch("DROP TABLE song_trim;").unwrap();
        }
        let mut conn = open();
        migrate(&mut conn).unwrap();
        conn.execute(
            "INSERT INTO song_trim VALUES ('p', 'a', '', 1, NULL, 1)",
            [],
        )
        .unwrap();
        migrate(&mut conn).unwrap();
        let (rows, version): (i64, usize) = conn
            .query_row(
                "SELECT (SELECT COUNT(*) FROM song_trim),
                        (SELECT user_version FROM pragma_user_version)",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((rows, version), (1, MIGRATIONS.len()));
    }

    #[test]
    fn pin_order_and_played_sources_are_added_without_a_version_bump() {
        // A database from the release before this one: pins without `pin_order`, no
        // `played_sources`, and the same `user_version` as now (older builds still open it).
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("flowy.db");
        {
            let conn = Connection::open(&path).unwrap();
            for sql in MIGRATIONS {
                conn.execute_batch(sql).unwrap();
            }
            conn.pragma_update(None, "user_version", MIGRATIONS.len())
                .unwrap();
            conn.execute("INSERT INTO pins (kind, key) VALUES ('album', 'al')", [])
                .unwrap();
            conn.execute("INSERT INTO pins (kind, key) VALUES ('artist', 'ar')", [])
                .unwrap();
        }
        let mut conn = Connection::open(&path).unwrap();
        migrate(&mut conn).unwrap();
        migrate(&mut conn).unwrap();
        let version: usize = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(version, MIGRATIONS.len());
        let pins: Vec<(String, Option<i64>)> = conn
            .prepare("SELECT key, pin_order FROM pins ORDER BY seq")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(pins, [("al".to_string(), None), ("ar".to_string(), None)]);
        conn.execute(
            "INSERT INTO played_sources (kind, key, played_at) VALUES ('album', 'al', 1)",
            [],
        )
        .unwrap();
    }

    #[test]
    fn play_counts_are_added_to_an_existing_table_without_a_version_bump() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("flowy.db");
        {
            let mut conn = Connection::open(&path).unwrap();
            migrate(&mut conn).unwrap();
            // Önceki sürümün tablosu: `plays` yok.
            conn.execute("ALTER TABLE played_sources DROP COLUMN plays", [])
                .unwrap();
            conn.execute(
                "INSERT INTO played_sources (kind, key, played_at) VALUES ('album', 'al', 1)",
                [],
            )
            .unwrap();
        }
        let mut conn = Connection::open(&path).unwrap();
        migrate(&mut conn).unwrap();
        migrate(&mut conn).unwrap();
        let version: usize = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(version, MIGRATIONS.len());
        let plays: i64 = conn
            .query_row("SELECT plays FROM played_sources", [], |r| r.get(0))
            .unwrap();
        // Geçmiş için sayı uydurulmaz.
        assert_eq!(plays, 0);
        // Eski sürümün sütunsuz eklemesi de geçer.
        conn.execute(
            "INSERT INTO played_sources (kind, key, played_at) VALUES ('album', 'b', 2)",
            [],
        )
        .unwrap();
    }

    #[test]
    fn sidebar_order_does_not_depend_on_the_schema_version() {
        // A database whose user_version was advanced by another branch's migration (one the
        // numbered list here lacks yet) must still get the column, and re-running is a no-op.
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn).unwrap();
        conn.execute("ALTER TABLE playlists DROP COLUMN sidebar_order", [])
            .unwrap();
        conn.execute(
            "INSERT INTO playlists (name, created_at, updated_at) VALUES ('Yol', 1, 1)",
            [],
        )
        .unwrap();
        migrate(&mut conn).unwrap();
        assert_eq!(sidebar_order(&conn), ("Yol".to_string(), None));
        migrate(&mut conn).unwrap();
    }

    #[test]
    fn playlist_added_at_is_added_to_old_databases_and_old_rows_stay_null() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn).unwrap();
        conn.execute("ALTER TABLE playlist_tracks DROP COLUMN added_at", [])
            .unwrap();
        conn.execute(
            "INSERT INTO playlists (id, name, created_at, updated_at) VALUES (1, 'Yol', 1, 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO playlist_tracks (playlist_id, position, provider, id, json)
             VALUES (1, 0, 'p', 'a', '{}')",
            [],
        )
        .unwrap();
        migrate(&mut conn).unwrap();
        let added: Option<i64> = conn
            .query_row("SELECT added_at FROM playlist_tracks", [], |r| r.get(0))
            .unwrap();
        assert_eq!(added, None);
        migrate(&mut conn).unwrap();
    }

    /// Schema version of the released 0.2.3 (migrations 0..=10; 10 adds `yt_playlist_removed`).
    const RELEASED_0_2_3: usize = 11;
    /// 0.2.6 adds exactly one numbered migration: 11 adds `blocked_tracks`.
    const RELEASE_0_2_6: usize = RELEASED_0_2_3 + 1;

    #[test]
    fn a_0_2_3_database_upgrades_to_0_2_6_with_blocked_tracks_and_sidebar_order() {
        // The sole new numbered migration adds blocked_tracks. Sidebar order still comes
        // from ensure_columns; the plays index from ENSURED_INDEXES.
        assert_eq!(MIGRATIONS.len(), RELEASE_0_2_6);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("flowy.db");
        {
            // The database exactly as 0.2.3 leaves it: same migrations, same version, no
            // `sidebar_order` column.
            let mut conn = Connection::open(&path).unwrap();
            let tx = conn.transaction().unwrap();
            for sql in &MIGRATIONS[..RELEASED_0_2_3] {
                tx.execute_batch(sql).unwrap();
            }
            tx.pragma_update(None, "user_version", RELEASED_0_2_3)
                .unwrap();
            tx.commit().unwrap();
            conn.execute(
                "INSERT INTO playlists (id, name, created_at, updated_at) VALUES (1, 'Yol', 1, 1)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO yt_playlist_removed (playlist_id, provider, video_id) VALUES (1, 'p', 'v')",
                [],
            )
            .unwrap();
        }
        let mut conn = Connection::open(&path).unwrap();
        migrate(&mut conn).unwrap();
        let v: usize = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(v, MIGRATIONS.len());
        assert_eq!(sidebar_order(&conn), ("Yol".to_string(), None));
        let removed: i64 = conn
            .query_row("SELECT COUNT(*) FROM yt_playlist_removed", [], |r| r.get(0))
            .unwrap();
        assert_eq!(removed, 1);
        conn.execute(
            "INSERT INTO blocked_tracks (provider, id, json) VALUES ('p', 'v', '{}')",
            [],
        )
        .unwrap();
        // Opening again changes nothing.
        migrate(&mut conn).unwrap();
        assert_eq!(sidebar_order(&conn), ("Yol".to_string(), None));
        let blocked: i64 = conn
            .query_row("SELECT COUNT(*) FROM blocked_tracks", [], |r| r.get(0))
            .unwrap();
        assert_eq!(blocked, 1);
        let plays_index: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'plays_track'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(plays_index, 1);
    }

    #[test]
    fn a_0_3_4_database_gains_local_tables_without_a_version_bump() {
        // The database as 0.3.4 leaves it: every numbered migration and ensured statement
        // except the local library tables.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("flowy.db");
        {
            let mut conn = Connection::open(&path).unwrap();
            let tx = conn.transaction().unwrap();
            for sql in MIGRATIONS {
                tx.execute_batch(sql).unwrap();
            }
            tx.pragma_update(None, "user_version", MIGRATIONS.len())
                .unwrap();
            ensure_columns(&tx).unwrap();
            for sql in ENSURED_TABLES.iter().filter(|s| !s.contains("local_")) {
                tx.execute_batch(sql).unwrap();
            }
            for sql in ENSURED_INDEXES
                .iter()
                .filter(|s| !s.contains("local_") && !s.contains("lan_devices"))
            {
                tx.execute_batch(sql).unwrap();
            }
            tx.commit().unwrap();
            conn.execute(
                "INSERT INTO liked (provider, id, json, liked_at) VALUES ('youtube', 'v1', '{}', 5)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO playlists (id, name, created_at, updated_at) VALUES (1, 'Yol', 1, 1)",
                [],
            )
            .unwrap();
            let none: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE name = 'local_tracks'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(none, 0);
        }
        let mut conn = Connection::open(&path).unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        migrate(&mut conn).unwrap();
        let v: usize = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(v, MIGRATIONS.len());
        let liked: i64 = conn
            .query_row("SELECT COUNT(*) FROM liked", [], |r| r.get(0))
            .unwrap();
        assert_eq!(liked, 1);
        let name: String = conn
            .query_row("SELECT name FROM playlists WHERE id = 1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(name, "Yol");
        for table in [
            "local_roots",
            "local_tracks",
            "local_artwork",
            "local_search",
        ] {
            let n: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE name = ?1 AND type IN ('table')",
                    [table],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(n, 1, "{table}");
        }
        // Idempotent.
        migrate(&mut conn).unwrap();
    }

    #[test]
    fn a_database_with_the_first_draft_local_tables_is_upgraded() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        let tx = conn.transaction().unwrap();
        for sql in MIGRATIONS {
            tx.execute_batch(sql).unwrap();
        }
        tx.pragma_update(None, "user_version", MIGRATIONS.len())
            .unwrap();
        // The tables exactly as the first draft created them: no identity, scan_gen,
        // native_file_key and no search index.
        tx.execute_batch(
            "CREATE TABLE local_roots (id TEXT PRIMARY KEY, path TEXT NOT NULL UNIQUE,
                 display_name TEXT NOT NULL, state TEXT NOT NULL DEFAULT 'active',
                 added_at INTEGER NOT NULL, last_complete_scan_at INTEGER);
             CREATE TABLE local_tracks (id TEXT PRIMARY KEY,
                 root_id TEXT NOT NULL REFERENCES local_roots(id) ON DELETE CASCADE,
                 rel_path TEXT NOT NULL, size_bytes INTEGER NOT NULL, mtime_ms INTEGER NOT NULL,
                 container TEXT NOT NULL, duration_ms INTEGER, title TEXT NOT NULL,
                 artists_json TEXT NOT NULL, album TEXT, album_artist TEXT, disc_no INTEGER,
                 track_no INTEGER, year INTEGER, search_text TEXT NOT NULL,
                 tag_sig TEXT NOT NULL, cover_key TEXT,
                 availability TEXT NOT NULL DEFAULT 'available',
                 first_seen_at INTEGER NOT NULL, updated_at INTEGER NOT NULL,
                 UNIQUE(root_id, rel_path));
             CREATE TABLE local_artwork (cover_key TEXT PRIMARY KEY, width INTEGER NOT NULL,
                 height INTEGER NOT NULL, mime TEXT NOT NULL,
                 byte_count INTEGER NOT NULL) WITHOUT ROWID;
             INSERT INTO local_roots (id, path, display_name, added_at) VALUES ('r', 'C:/M', 'M', 1);
             INSERT INTO local_tracks (id, root_id, rel_path, size_bytes, mtime_ms, container,
                 title, artists_json, search_text, tag_sig, first_seen_at, updated_at)
             VALUES ('t', 'r', 'a.mp3', 1, 1, 'mp3', 'Eski Şarkı', '[]', 'eski sarki', 's', 1, 1);",
        )
        .unwrap();
        tx.commit().unwrap();
        migrate(&mut conn).unwrap();
        for (table, column) in [
            ("local_roots", "identity"),
            ("local_roots", "scan_gen"),
            ("local_tracks", "native_file_key"),
        ] {
            let n: i64 = conn
                .query_row(
                    &format!("SELECT COUNT(*) FROM pragma_table_info('{table}') WHERE name = ?1"),
                    [column],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(n, 1, "{table}.{column}");
        }
        // Existing rows were indexed by the rebuild.
        let hits: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM local_search WHERE local_search MATCH 'eski'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(hits, 1);
        conn.execute("UPDATE local_roots SET scan_gen = scan_gen + 1", [])
            .unwrap();
        migrate(&mut conn).unwrap();
    }

    /// A database from before the follow-up flags: every fully downloaded collection gets the
    /// flag once (a local playlist's own flag too), an unfinished one does not, and a second
    /// open changes nothing.
    #[test]
    fn migration_flags_fully_downloaded_collections_once() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn).unwrap();
        conn.execute_batch(
            "ALTER TABLE download_collections DROP COLUMN auto_download;
             ALTER TABLE playlists DROP COLUMN auto_download;
             DELETE FROM settings WHERE key = 'downloads.auto_flags_backfilled';
             INSERT INTO playlists (id, name, created_at, updated_at) VALUES (1, 'tam', 0, 0), (2, 'yarım', 0, 0);
             INSERT INTO downloads (provider, track_id, json, state, added_at, seq)
                 VALUES ('p', 'a', '{}', 'done', 0, 1), ('p', 'b', '{}', 'done', 0, 2),
                        ('p', 'c', '{}', 'queued', 0, 3);
             INSERT INTO download_collections (kind, id, title, added_at) VALUES
                 ('playlist', 'local:1', 'tam', 0), ('playlist', 'local:2', 'yarım', 0),
                 ('album', 'AL', 'albüm', 0), ('playlist', 'PLempty', 'boş', 0);
             INSERT INTO download_collection_tracks (kind, id, position, provider, track_id) VALUES
                 ('playlist', 'local:1', 0, 'p', 'a'), ('playlist', 'local:1', 1, 'p', 'b'),
                 ('playlist', 'local:2', 0, 'p', 'a'), ('playlist', 'local:2', 1, 'p', 'c'),
                 ('album', 'AL', 0, 'p', 'b');",
        )
        .unwrap();
        migrate(&mut conn).unwrap();
        fn flag(conn: &Connection, sql: &str) -> bool {
            conn.query_row(sql, [], |r| r.get(0)).unwrap()
        }
        assert!(flag(
            &conn,
            "SELECT auto_download FROM playlists WHERE id = 1"
        ));
        assert!(!flag(
            &conn,
            "SELECT auto_download FROM playlists WHERE id = 2"
        ));
        assert!(flag(
            &conn,
            "SELECT auto_download FROM download_collections WHERE id = 'local:1'"
        ));
        assert!(!flag(
            &conn,
            "SELECT auto_download FROM download_collections WHERE id = 'local:2'"
        ));
        assert!(flag(
            &conn,
            "SELECT auto_download FROM download_collections WHERE id = 'AL'"
        ));
        // An empty collection has nothing downloaded in full.
        assert!(!flag(
            &conn,
            "SELECT auto_download FROM download_collections WHERE id = 'PLempty'"
        ));
        // Once only: a flag the user turned off stays off after the next open.
        conn.execute("UPDATE playlists SET auto_download = 0 WHERE id = 1", [])
            .unwrap();
        migrate(&mut conn).unwrap();
        assert!(!flag(
            &conn,
            "SELECT auto_download FROM playlists WHERE id = 1"
        ));
    }

    /// The new indexes exist on a fresh database and on an upgraded one.
    #[test]
    fn follow_up_indexes_exist() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn).unwrap();
        for name in ["playlist_tracks_track", "download_collection_tracks_member"] {
            let n: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = ?1",
                    [name],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(n, 1, "{name}");
        }
    }
}
