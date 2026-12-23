-- sqlite_master of a database made by the released 0.5.3 build (the store code is identical in
-- 0.5.1, 0.5.2 and 0.5.3). Test fixture for the upgrade tests; never edit by hand.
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
    , sidebar_order INTEGER, public_id TEXT);
CREATE TABLE playlist_tracks (
        playlist_id INTEGER NOT NULL REFERENCES playlists(id) ON DELETE CASCADE,
        position INTEGER NOT NULL,
        provider TEXT NOT NULL,
        id TEXT NOT NULL,
        json TEXT NOT NULL, added_at INTEGER, entry_uid TEXT,
        PRIMARY KEY (playlist_id, position)
    );
CREATE TABLE pins (
        kind TEXT NOT NULL,
        key TEXT NOT NULL,
        seq INTEGER PRIMARY KEY AUTOINCREMENT, pin_order INTEGER,
        UNIQUE(kind, key)
    );
CREATE TABLE plays (
        seq INTEGER PRIMARY KEY AUTOINCREMENT,
        provider TEXT NOT NULL,
        id TEXT NOT NULL,
        json TEXT NOT NULL,
        at INTEGER NOT NULL
    , taste_off INTEGER NOT NULL DEFAULT 0);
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
    , counted INTEGER NOT NULL DEFAULT 0, taste_off INTEGER NOT NULL DEFAULT 0);
CREATE TABLE listen_artist_first (
        key TEXT PRIMARY KEY,
        first_counted_at INTEGER NOT NULL
    ) WITHOUT ROWID;
CREATE INDEX listen_artist_first_at ON listen_artist_first(first_counted_at);
CREATE UNIQUE INDEX listen_events_identity
        ON listen_events(provider, track_id, started_at);
CREATE INDEX listen_events_started_at
        ON listen_events(started_at, listened_ms, counted, ended_reason, utc_offset_min);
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
CREATE TABLE smart_shuffle (
        playlist_key TEXT PRIMARY KEY
    ) WITHOUT ROWID;
CREATE TABLE rec_blocked (
        provider TEXT NOT NULL,
        track_id TEXT NOT NULL,
        blocked_at INTEGER NOT NULL,
        PRIMARY KEY (provider, track_id)
    ) WITHOUT ROWID;
CREATE TABLE yt_playlist_map (
        yt_id TEXT PRIMARY KEY,
        playlist_id INTEGER NOT NULL REFERENCES playlists(id) ON DELETE CASCADE
    );
CREATE INDEX yt_playlist_map_playlist ON yt_playlist_map(playlist_id);
CREATE TABLE yt_imported_likes (
        provider TEXT NOT NULL,
        id TEXT NOT NULL,
        PRIMARY KEY (provider, id)
    );
CREATE TABLE yt_import_done (
        yt_id TEXT PRIMARY KEY,
        done_at INTEGER NOT NULL
    );
CREATE TABLE chord_analysis (
        provider TEXT NOT NULL,
        track_id TEXT NOT NULL,
        version INTEGER NOT NULL,
        data TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        PRIMARY KEY (provider, track_id)
    );
CREATE TABLE home_hidden_artists (
        key TEXT PRIMARY KEY,
        id TEXT,
        name TEXT NOT NULL,
        hidden_at INTEGER NOT NULL
    );
CREATE TABLE yt_playlist_removed (
        playlist_id INTEGER NOT NULL REFERENCES playlists(id) ON DELETE CASCADE,
        provider TEXT NOT NULL,
        video_id TEXT NOT NULL,
        PRIMARY KEY (playlist_id, provider, video_id)
    ) WITHOUT ROWID;
CREATE TABLE blocked_tracks (
        provider TEXT NOT NULL,
        id TEXT NOT NULL,
        json TEXT NOT NULL,
        PRIMARY KEY (provider, id)
    ) WITHOUT ROWID;
CREATE TABLE audio_cache_tracks (
        provider TEXT NOT NULL, track_id TEXT NOT NULL, json TEXT NOT NULL,
        PRIMARY KEY(provider, track_id)
    );
CREATE TABLE auto_download_skipped (
        provider TEXT NOT NULL, track_id TEXT NOT NULL, play_seq INTEGER NOT NULL,
        quota INTEGER NOT NULL, PRIMARY KEY(provider, track_id)
    );
CREATE TABLE download_removed (
        provider TEXT NOT NULL, track_id TEXT NOT NULL, removed_at INTEGER NOT NULL,
        PRIMARY KEY(provider, track_id)
    ) WITHOUT ROWID;
CREATE TABLE download_runs (id INTEGER PRIMARY KEY AUTOINCREMENT);
CREATE TABLE auto_download_sizes (
        provider TEXT NOT NULL, track_id TEXT NOT NULL, quality TEXT NOT NULL,
        bytes INTEGER NOT NULL, learned_at INTEGER NOT NULL,
        PRIMARY KEY(provider, track_id, quality)
    );
CREATE TABLE playlist_snapshots (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        playlist_id INTEGER NOT NULL REFERENCES playlists(id) ON DELETE CASCADE,
        taken_at INTEGER NOT NULL,
        reason TEXT NOT NULL,
        track_count INTEGER NOT NULL,
        tracks_json TEXT NOT NULL,
        entry_uids_json TEXT
    );
CREATE INDEX playlist_snapshots_playlist
        ON playlist_snapshots(playlist_id, id DESC);
CREATE TABLE track_personal (
        provider TEXT NOT NULL,
        id TEXT NOT NULL,
        json TEXT NOT NULL,
        rating INTEGER NOT NULL DEFAULT 0,
        note TEXT NOT NULL DEFAULT '',
        updated_at INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (provider, id)
    ) WITHOUT ROWID;
CREATE TABLE track_tags (
        provider TEXT NOT NULL,
        id TEXT NOT NULL,
        key TEXT NOT NULL,
        label TEXT NOT NULL,
        PRIMARY KEY (provider, id, key),
        FOREIGN KEY (provider, id) REFERENCES track_personal(provider, id) ON DELETE CASCADE
    ) WITHOUT ROWID;
CREATE INDEX track_tags_key ON track_tags(key);
CREATE TABLE playlist_taste_off (
        playlist_id INTEGER PRIMARY KEY REFERENCES playlists(id) ON DELETE CASCADE
    );
CREATE TABLE track_alternatives (
        provider TEXT NOT NULL,
        track_id TEXT NOT NULL,
        alt_provider TEXT NOT NULL,
        alt_id TEXT NOT NULL,
        alt_title TEXT NOT NULL DEFAULT '',
        alt_kind TEXT NOT NULL DEFAULT '',
        alt_duration_ms INTEGER,
        chosen_at INTEGER NOT NULL,
        PRIMARY KEY (provider, track_id)
    );
CREATE TABLE import_matches (
        provider TEXT NOT NULL,
        track_id TEXT NOT NULL,
        source_title TEXT NOT NULL,
        source_artists TEXT NOT NULL,
        score REAL NOT NULL,
        duration_gap_ms INTEGER,
        imported_at INTEGER NOT NULL,
        PRIMARY KEY (provider, track_id)
    );
CREATE TABLE track_peaks (
        provider TEXT NOT NULL,
        track_id TEXT NOT NULL,
        version INTEGER NOT NULL,
        peaks BLOB NOT NULL,
        created_at INTEGER NOT NULL,
        PRIMARY KEY (provider, track_id)
    ) WITHOUT ROWID;
CREATE TABLE local_roots (
        id TEXT PRIMARY KEY,
        path TEXT NOT NULL UNIQUE,
        display_name TEXT NOT NULL,
        state TEXT NOT NULL DEFAULT 'active',
        added_at INTEGER NOT NULL,
        last_complete_scan_at INTEGER,
        identity TEXT,
        scan_gen INTEGER NOT NULL DEFAULT 0
    );
CREATE TABLE local_tracks (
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
CREATE INDEX local_tracks_root ON local_tracks(root_id, availability);
CREATE TABLE local_artwork (
        cover_key TEXT PRIMARY KEY,
        width INTEGER NOT NULL,
        height INTEGER NOT NULL,
        mime TEXT NOT NULL,
        byte_count INTEGER NOT NULL
    ) WITHOUT ROWID;
CREATE VIRTUAL TABLE local_search USING fts5(
        search_text, content='local_tracks', content_rowid='rowid',
        tokenize='unicode61 remove_diacritics 2'
    );
CREATE TRIGGER local_tracks_ai AFTER INSERT ON local_tracks BEGIN
        INSERT INTO local_search(rowid, search_text) VALUES (new.rowid, new.search_text);
    END;
CREATE TRIGGER local_tracks_ad AFTER DELETE ON local_tracks BEGIN
        INSERT INTO local_search(local_search, rowid, search_text)
            VALUES ('delete', old.rowid, old.search_text);
    END;
CREATE TRIGGER local_tracks_au AFTER UPDATE OF search_text ON local_tracks BEGIN
        INSERT INTO local_search(local_search, rowid, search_text)
            VALUES ('delete', old.rowid, old.search_text);
        INSERT INTO local_search(rowid, search_text) VALUES (new.rowid, new.search_text);
    END;
CREATE TABLE lan_host_state (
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
CREATE TABLE lan_published_roots (
        root_id TEXT PRIMARY KEY REFERENCES local_roots(id) ON DELETE CASCADE
    ) WITHOUT ROWID;
CREATE TABLE lan_published_playlists (
        playlist_id INTEGER PRIMARY KEY REFERENCES playlists(id) ON DELETE CASCADE,
        public_id TEXT NOT NULL UNIQUE
    );
CREATE TABLE lan_devices (
        device_id TEXT PRIMARY KEY,
        label TEXT NOT NULL,
        token_digest BLOB,
        state TEXT NOT NULL DEFAULT 'active',
        created_at INTEGER NOT NULL,
        last_seen_at INTEGER,
        revoked_at INTEGER,
        allow_control INTEGER NOT NULL DEFAULT 0,
        allow_edit INTEGER NOT NULL DEFAULT 0,
        client_id TEXT
    ) WITHOUT ROWID;
CREATE TABLE lan_hosts (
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
            CHECK (mirror_scope IN ('published', 'account'))
    ) WITHOUT ROWID;
CREATE TABLE lan_mirror_tracks (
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
CREATE TABLE lan_mirror_playlists (
        host_id TEXT NOT NULL REFERENCES lan_hosts(host_id) ON DELETE CASCADE,
        snapshot_id INTEGER NOT NULL,
        playlist_id TEXT NOT NULL,
        name TEXT NOT NULL,
        track_count INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (host_id, snapshot_id, playlist_id)
    ) WITHOUT ROWID;
CREATE TABLE lan_mirror_entries (
        host_id TEXT NOT NULL REFERENCES lan_hosts(host_id) ON DELETE CASCADE,
        snapshot_id INTEGER NOT NULL,
        playlist_id TEXT NOT NULL,
        position INTEGER NOT NULL,
        entry_json TEXT NOT NULL,
        entry_uid TEXT,
        PRIMARY KEY (host_id, snapshot_id, playlist_id, position)
    ) WITHOUT ROWID;
CREATE TABLE lan_mirror_likes (
        host_id TEXT NOT NULL REFERENCES lan_hosts(host_id) ON DELETE CASCADE,
        snapshot_id INTEGER NOT NULL,
        position INTEGER NOT NULL,
        entry_json TEXT NOT NULL,
        PRIMARY KEY (host_id, snapshot_id, position)
    ) WITHOUT ROWID;
CREATE TABLE lan_offline (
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
    ) WITHOUT ROWID;
CREATE TABLE lan_client_state (
        client_id TEXT PRIMARY KEY,
        applied_seq INTEGER NOT NULL DEFAULT 0,
        updated_at INTEGER NOT NULL
    ) WITHOUT ROWID;
CREATE TABLE lan_client_uid_map (
        client_id TEXT NOT NULL,
        client_uid TEXT NOT NULL,
        public_id TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        PRIMARY KEY (client_id, client_uid)
    ) WITHOUT ROWID;
CREATE TABLE lan_op_log (
        seq INTEGER PRIMARY KEY AUTOINCREMENT,
        client_id TEXT NOT NULL,
        op_id TEXT NOT NULL,
        applied_at INTEGER NOT NULL,
        status_json TEXT NOT NULL,
        UNIQUE (client_id, op_id)
    );
CREATE INDEX lan_op_log_client_seq ON lan_op_log(client_id, seq);
CREATE TABLE lan_deleted_playlist_snapshots (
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
CREATE INDEX lan_deleted_pl_pub
        ON lan_deleted_playlist_snapshots(public_id, restored_at, expires_at);
CREATE TABLE lan_audit_log (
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
    );
CREATE TABLE lan_outbox (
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
        hold_until INTEGER NOT NULL DEFAULT 0
    );
CREATE INDEX lan_outbox_host_state_seq ON lan_outbox(host_id, state, seq);
CREATE TABLE lan_migration_jobs (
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
        created_at INTEGER NOT NULL
    );
CREATE INDEX lan_audit_at ON lan_audit_log(at);
CREATE INDEX lan_audit_client_at ON lan_audit_log(client_id, at);
CREATE INDEX plays_track ON plays(provider, id, at DESC, seq DESC);
CREATE INDEX local_tracks_file_key ON local_tracks(root_id, native_file_key);
CREATE INDEX playlist_tracks_track ON playlist_tracks(provider, id);
CREATE INDEX download_collection_tracks_member
        ON download_collection_tracks(kind, id, provider, track_id);
CREATE TABLE played_sources (
        kind TEXT NOT NULL,
        key TEXT NOT NULL,
        title TEXT,
        subtitle TEXT,
        art_url TEXT,
        played_at INTEGER NOT NULL,
        PRIMARY KEY (kind, key)
    ) WITHOUT ROWID;
CREATE UNIQUE INDEX playlists_public_id_uq
        ON playlists(public_id) WHERE public_id IS NOT NULL;
CREATE UNIQUE INDEX playlist_tracks_uid_uq
        ON playlist_tracks(playlist_id, entry_uid) WHERE entry_uid IS NOT NULL;
CREATE UNIQUE INDEX lan_devices_active_client_uq
        ON lan_devices(client_id) WHERE state = 'active' AND client_id IS NOT NULL;
CREATE UNIQUE INDEX lan_hosts_account_home_uq
        ON lan_hosts(account_home) WHERE account_home = 1;
CREATE TRIGGER playlists_public_id_ai_v1
         AFTER INSERT ON playlists WHEN NEW.public_id IS NULL
         BEGIN
           UPDATE playlists SET public_id = lower(
       hex(randomblob(4))||'-'||hex(randomblob(2))||'-4'||substr(hex(randomblob(2)),2)||'-'||
       substr('89ab',1+(abs(random())%4),1)||substr(hex(randomblob(2)),2)||'-'||hex(randomblob(6))
     ) WHERE id = NEW.id;
         END;
CREATE TRIGGER playlist_tracks_uid_ai_v1
         AFTER INSERT ON playlist_tracks WHEN NEW.entry_uid IS NULL
         BEGIN
           UPDATE playlist_tracks SET entry_uid = lower(
       hex(randomblob(4))||'-'||hex(randomblob(2))||'-4'||substr(hex(randomblob(2)),2)||'-'||
       substr('89ab',1+(abs(random())%4),1)||substr(hex(randomblob(2)),2)||'-'||hex(randomblob(6))
     )
           WHERE playlist_id = NEW.playlist_id AND position = NEW.position;
         END;
PRAGMA user_version = 12;
