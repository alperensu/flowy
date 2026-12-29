//! 0.5.11'in gerçek Store çağrılarıyla eklemeli şema deneyi.
//! Yeni sürümün yerine yalnızca kurulum ve geri doldurma SQL'i çalışır.
mod common;

use common::track;
use flowy_store::{
    EndedReason, HISTORY_CLEARED_AT_KEY, LanHostRecord, LibraryOp, ListenEvent, OpEnv, OpStatus,
    OpTrack, OpsRequest, PinKind, RETENTION_MS, RawOp, SongTune, Store,
};
use rusqlite::Connection;
use std::path::Path;
use std::sync::{Arc, atomic::AtomicBool};
use std::time::Instant;
use tempfile::TempDir;

const NOW: i64 = 1_800_000_000;
const DEVICE: &str = "dddddddd-dddd-4ddd-8ddd-dddddddddddd";
const HOST: &str = "11111111-1111-4111-8111-111111111111";
/// Yayımlanan SQL'in kendisi: kopya değil, aynı dosya.
const TABLES: &str = include_str!("../src/sync/tables.sql");
const LIKES: &str = include_str!("../src/sync/like_triggers.sql");
/// Dinleme olayları (sonraki dilim): kendi sırası olan ayrı tablo; tetikleyici `uid` yazmaz.
const EVENTS: &str = "
CREATE TABLE sync_event(seq INTEGER PRIMARY KEY AUTOINCREMENT, stream TEXT, local_id INTEGER,
    uid TEXT UNIQUE, at_ms INTEGER, deleted INTEGER);
";
const GUARD: &str = "EXISTS (SELECT 1 FROM sync_self WHERE id = 1 AND coalesce(applying, 0) = 0)";
const KEY: &str = "NEW.provider||':'||NEW.id";

/// Sonraki dilimlerin türleri için önerilen gövde; beğenininkiyle aynı kalıp.
fn record_trigger(table: &str, kind: &str, action: &str, key: &str, deleted: &str) -> String {
    let name = action.split_whitespace().next().unwrap();
    format!(
        "
CREATE TRIGGER sync1_{kind}_{name} AFTER {action} ON {table}
WHEN {GUARD}
BEGIN
    INSERT INTO sync_record(kind,key,stamp,origin,deleted,seq,shared,held)
    SELECT '{kind}', {key}, CAST(strftime('%s','now') AS INTEGER)
        + CAST(coalesce(clock_offset_ms,0) AS INTEGER)/1000,
        coalesce(device_uid,''), {deleted}, coalesce(CAST(next_seq AS INTEGER),1), 0, NULL
    FROM sync_self WHERE id=1
    ON CONFLICT(kind,key) DO UPDATE SET
        stamp=max(excluded.stamp,coalesce(CAST(sync_record.stamp AS INTEGER),0)+1),
        origin=excluded.origin, deleted=excluded.deleted, seq=excluded.seq, shared=0, held=NULL;
    UPDATE sync_self SET next_seq=coalesce(CAST(next_seq AS INTEGER),1)+1 WHERE id=1;
END;"
    )
}

fn later_triggers() -> String {
    let mut sql = String::new();
    for (table, kind, key) in [
        ("blocked_tracks", "block", KEY),
        ("track_tune", "tune", KEY),
        (
            "track_tags",
            "tag",
            "NEW.provider||':'||NEW.id||char(31)||NEW.key",
        ),
        ("track_personal", "rating", KEY),
        ("track_personal", "note", KEY),
        ("pins", "pin", "NEW.kind||':'||NEW.key"),
        ("folders", "folder", "NEW.id"),
        ("playlists", "placement", "NEW.id"),
        ("playlist_taste_off", "taste", "NEW.playlist_id"),
        ("home_hidden_artists", "hidden", "NEW.key"),
        ("rec_blocked", "rejected", "NEW.provider||':'||NEW.track_id"),
    ] {
        let (update, deleted) = match kind {
            "rating" => ("UPDATE OF rating", "NEW.rating=0"),
            "note" => ("UPDATE OF note", "NEW.note=''"),
            "placement" => ("UPDATE OF folder", "NEW.folder IS NULL"),
            _ => ("UPDATE", "0"),
        };
        for action in ["INSERT", update] {
            sql.push_str(&record_trigger(table, kind, action, key, deleted));
        }
        // Sınırlı iki tabloda budama silme sayılmasın: silme tetikleyicisi yok.
        if !matches!(kind, "hidden" | "rejected") {
            sql.push_str(&record_trigger(
                table,
                kind,
                "DELETE",
                &key.replace("NEW.", "OLD."),
                "1",
            ));
        }
    }
    for (table, stream, id, at) in [
        ("plays", "plays", "NEW.seq", "NEW.at*1000"),
        ("listen_events", "listens", "NEW.id", "NEW.started_at"),
    ] {
        sql.push_str(&format!(
            "
CREATE TRIGGER sync1_{stream}_insert AFTER INSERT ON {table}
WHEN {GUARD}
BEGIN
    INSERT INTO sync_event(stream,local_id,uid,at_ms,deleted) VALUES('{stream}',{id},NULL,{at},0);
END;"
        ));
    }
    sql
}

fn install(db: &Connection) {
    db.execute_batch(&format!(
        "BEGIN IMMEDIATE; {TABLES} {EVENTS} {LIKES} {}
         INSERT OR REPLACE INTO sync_self(id,device_uid,next_seq,clock_offset_ms,applying) VALUES(1,'test-device',1,0,0); COMMIT;",
        later_triggers()
    ))
    .unwrap();
    if number(
        db,
        "SELECT count(*) FROM pragma_table_info('lan_devices') WHERE name='allow_sync'",
    ) == 0
    {
        db.execute_batch(
            "ALTER TABLE lan_devices ADD COLUMN allow_sync INTEGER NOT NULL DEFAULT 0;",
        )
        .unwrap();
    }
}

/// Eski ikilinin yerine geçen yazar: bu dosya 0.5.11 ile aynı depo kodundan derlendiğinde saklanan
/// test ikilisi, yeni sürümün kurduğu veritabanında çalıştırılır (`FLOWY_ESKI_YAZAR_DB`).
#[test]
#[ignore = "yalnız saklanan eski ikiliyle, elle"]
fn eski_yazar() {
    let path = std::env::var("FLOWY_ESKI_YAZAR_DB").expect("FLOWY_ESKI_YAZAR_DB");
    let s = open(Path::new(&path));
    assert!(s.is_persistent());
    s.like(&track("eski-begeni")).unwrap();
    s.unlike("ytmusic", "ortak").unwrap();
    s.like_new(&[track("eski-toplu1"), track("eski-toplu2")])
        .unwrap();
    s.record_play(&track("eski-begeni"), NOW).unwrap();
    assert!(s.record_listen(listen(1)).unwrap());
    s.clear_history().unwrap();
}

fn open(path: &Path) -> Store {
    Store::open(path).unwrap().with_clock(Arc::new(|| NOW))
}

fn fixture() -> (TempDir, Connection, Store) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("proof.sqlite");
    drop(open(&path));
    let db = Connection::open(&path).unwrap();
    install(&db);
    let store = open(&path);
    (dir, db, store)
}

fn number(db: &Connection, sql: &str) -> i64 {
    db.query_row(sql, [], |r| r.get(0)).unwrap()
}

fn listen(n: i64) -> ListenEvent {
    let mut song = track("abcdefg0001");
    song.duration_ms = Some(180_000);
    ListenEvent::from_track(&song, 90_000, NOW * 1000 - n, EndedReason::Completed, 180)
}

fn import(s: &Store, count: i64) -> u64 {
    s.import_listen_events((0..count).map(listen), 180, |_| {}, &AtomicBool::new(false))
        .unwrap()
        .inserted
}

#[test]
fn likes_and_lan_paths() {
    let (_dir, db, s) = fixture();
    let a = track("a");
    let b = track("b");
    let before = s.lan_total_changes();
    s.like(&a).unwrap();
    assert_eq!(s.lan_total_changes() - before, 4);
    s.like(&a).unwrap();
    assert_eq!(
        s.like_new(&[a.clone(), b.clone(), b.clone()])
            .unwrap()
            .as_slice(),
        std::slice::from_ref(&b)
    );
    assert_eq!(number(&db, "SELECT next_seq FROM sync_self"), 3);
    s.unlike_many(&[a.clone(), b.clone()]).unwrap();
    s.unlike(&a.provider, &a.id).unwrap();
    assert_eq!(
        number(&db, "SELECT count(*) FROM sync_record WHERE deleted=1"),
        2
    );
    assert_eq!(
        s.merge_likes(&[a.clone(), a.clone(), b.clone()])
            .unwrap()
            .added,
        2
    );
    s.unlike(&a.provider, &a.id).unwrap();
    assert_eq!(s.merge_likes(&[a.clone(), b]).unwrap().removed_locally, 1);
    assert!(s.phone_set_like(&a, true, &[]).unwrap().local_changed());
    assert!(s.phone_set_like(&a, false, &[]).unwrap().local_changed());
    assert_eq!(number(&db, "SELECT next_seq FROM sync_self"), 10);
    s.lan_host_state(HOST).unwrap();
    s.lan_add_device_with_perms(DEVICE, "Telefon", &[7; 32], true, true, None)
        .unwrap();
    assert_eq!(number(&db, "SELECT allow_sync FROM lan_devices"), 0);
    let song = |n| OpTrack::Ytmusic {
        id: format!("abcdefg{n:04}"),
        title: "Şarkı".into(),
        artists: vec![],
        album: None,
        duration_ms: None,
    };
    let ops = [
        LibraryOp::LikeSet { track: song(1) },
        LibraryOp::LikesImport {
            items: vec![song(1), song(2), song(3)],
        },
        LibraryOp::LikeUnset {
            track: song(1).key(),
        },
    ]
    .into_iter()
    .enumerate()
    .map(|(n, op)| RawOp {
        op_id: format!("00000000-0000-4000-8000-{n:012}"),
        base_revision: 0,
        client_ts_ms: 0,
        op: serde_json::to_value(op).unwrap(),
    })
    .collect::<Vec<_>>();
    let result = s
        .apply_library_ops(
            &OpsRequest {
                device_id: DEVICE,
                client_id: None,
                acked_through: 0,
                ops: &ops,
            },
            &OpEnv {
                valid_video_id: |id| id.len() == 11,
                video_thumbnails: |_| vec![],
            },
        )
        .unwrap();
    for (i, r) in result.results.iter().enumerate() {
        assert_eq!(r.status, OpStatus::Applied, "{r:?}");
        assert_eq!(r.host_seq, Some(i as i64 + 1));
    }
    assert_eq!(result.results[1].added, Some(2));
    assert_eq!(number(&db, "SELECT next_seq FROM sync_self"), 14);
    s.lan_host_put(&LanHostRecord {
        host_id: HOST.into(),
        label: "Bilgisayar".into(),
        address: "127.0.0.1".into(),
        port: 1,
        fingerprint: "f".into(),
        device_id: DEVICE.into(),
        paired_at: 1,
        active_snapshot: None,
        catalog_revision: 0,
        refreshed_at: None,
        stale: false,
    })
    .unwrap();
    s.lan_set_account_home(HOST).unwrap();
    let mirror = serde_json::to_string(&flowy_store::LanEntry::Ref {
        provider: "ytmusic".into(),
        id: "abcdefg0009".into(),
        title: "Şarkı".into(),
        artists: vec![],
        album: None,
        duration_ms: None,
    })
    .unwrap();
    s.lan_mirror_put_like(HOST, 1, 0, &mirror).unwrap();
    s.lan_mirror_put_like(HOST, 1, 0, &mirror).unwrap();
    assert_eq!(number(&db, "SELECT count(*) FROM lan_mirror_likes"), 1);
    s.lan_outbox_enqueue(HOST, vec![LibraryOp::LikeSet { track: song(4) }])
        .unwrap()
        .unwrap();
    assert_eq!(s.lan_outbox_discard_unsent(HOST).unwrap(), 1);
    s.lan_outbox_enqueue(HOST, vec![LibraryOp::LikeSet { track: song(5) }])
        .unwrap()
        .unwrap();
    s.lan_host_remove(HOST).unwrap();
    assert!(s.is_liked("ytmusic", "abcdefg0004").unwrap());
    assert!(s.is_liked("ytmusic", "abcdefg0005").unwrap());
    assert_eq!(number(&db, "SELECT next_seq FROM sync_self"), 16);
}

#[test]
fn startup_rollback_and_backup() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.db");
    let backup = dir.path().join("library.db.esitleme-oncesi");
    let db = Connection::open(&path).unwrap();
    db.execute_batch(include_str!("fixtures/schema-0.5.1-0.5.3.sql"))
        .unwrap();
    let s = open(&path);
    s.like(&track("old")).unwrap();
    assert_eq!(number(&db, "PRAGMA user_version"), 12);
    db.execute("VACUUM INTO ?1", [backup.to_str().unwrap()])
        .unwrap();
    install(&db);
    println!("{TABLES}{EVENTS}{LIKES}{}", later_triggers());
    db.execute_batch("DROP TRIGGER playlists_public_id_ai_v1;")
        .unwrap();
    drop(s);
    let old = open(&path);
    assert!(old.is_persistent());
    assert_eq!(number(&db, "PRAGMA user_version"), 12);
    assert_eq!(
        number(
            &db,
            "SELECT count(*) FROM sqlite_master WHERE name='playlists_public_id_ai_v1'"
        ),
        1
    );
    old.reopen().unwrap().like(&track("new")).unwrap();
    assert_eq!(number(&db, "SELECT count(*) FROM sync_record"), 1);
    db.execute_batch("VACUUM;").unwrap();
    assert_eq!(number(&db, "SELECT count(*) FROM sync_record"), 1);
    assert_eq!(
        number(&db, "SELECT count(*) FROM pragma_foreign_key_check"),
        0
    );
    assert_eq!(
        db.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))
            .unwrap(),
        "ok"
    );
    drop(old);
    drop(db);
    let restored = open(&backup);
    assert_eq!(restored.liked_count().unwrap(), 1);
    assert!(restored.is_liked("ytmusic", "old").unwrap());
    let db = Connection::open(&backup).unwrap();
    assert_eq!(
        number(
            &db,
            // Tablolar her açılışta kurulur; yedekte tetikleyici yoktur.
            "SELECT count(*) FROM sqlite_master WHERE type = 'trigger' AND name LIKE 'sync%'"
        ),
        0
    );
    let other = dir.path().join("ikinci.db");
    db.execute("VACUUM INTO ?1", [other.to_str().unwrap()])
        .unwrap();
    assert!(
        db.execute("VACUUM INTO ?1", [other.to_str().unwrap()])
            .is_err()
    );
    restored.like(&track("after")).unwrap();
    assert_eq!(restored.liked_count().unwrap(), 2);
}

#[test]
fn old_edits_survive_reopen_but_deletes_leave_gaps() {
    let (dir, db, s) = fixture();
    let path = dir.path().join("proof.sqlite");
    let a = track("a");
    s.like(&a).unwrap();
    s.record_play(&a, NOW - 10).unwrap();
    s.record_listen(listen(1)).unwrap();
    drop(s);
    drop(db);
    let old = open(&path);
    old.unlike(&a.provider, &a.id).unwrap();
    old.like(&track("b")).unwrap();
    old.record_play_with(&a, NOW - 1, true).unwrap();
    old.remove_play(1).unwrap();
    old.clear_history().unwrap();
    assert!(old.record_listen_with(listen(2), true).unwrap());
    assert!(!old.record_listen(listen(2)).unwrap());
    old.clear_listen_events().unwrap();
    assert!(old.record_listen(listen(3)).unwrap());
    old.record_play(&a, NOW).unwrap();
    drop(old);
    let s = open(&path);
    let db = Connection::open(&path).unwrap();
    assert_eq!(s.liked().unwrap(), [track("b")]);
    assert_eq!(
        number(
            &db,
            "SELECT count(*) FROM sync_record WHERE kind='like' AND deleted=1"
        ),
        1
    );
    assert_eq!(number(&db, "SELECT count(*) FROM sync_event"), 6);
    assert_eq!(
        number(
            &db,
            "SELECT count(*) FROM sync_event WHERE deleted=1 OR uid IS NOT NULL"
        ),
        0
    );
    assert_eq!(
        number(
            &db,
            "SELECT count(*) FROM sync_event e JOIN listen_events l ON l.id=e.local_id WHERE stream='listens'"
        ),
        1
    );
    assert_eq!(
        number(
            &db,
            "SELECT count(*) FROM sync_event e JOIN plays p ON p.seq=e.local_id WHERE stream='plays'"
        ),
        1
    );
    assert_eq!(s.get::<i64>(HISTORY_CLEARED_AT_KEY), Some(NOW * 1000));
    assert_eq!(
        number(
            &db,
            "SELECT count(*) FROM settings WHERE key LIKE '%cleared%'"
        ),
        1
    );
    assert_eq!(
        number(
            &db,
            "SELECT count(*) FROM sync_event WHERE at_ms=1800000000000"
        ),
        1
    );
    assert_eq!(
        number(
            &db,
            "SELECT count(*) FROM sync_event WHERE at_ms=1799999999997"
        ),
        1
    );
    assert_eq!(number(&db, "SELECT next_seq FROM sync_self"), 4);
    // Beğen → kaldır → beğen: dıştaki INSERT OR IGNORE silinmiş kaydı da geri açar.
    s.like(&a).unwrap();
    assert_eq!(
        number(
            &db,
            "SELECT count(*) FROM sync_record WHERE key='ytmusic:a' AND deleted=0 AND seq=4"
        ),
        1
    );
    assert_eq!(number(&db, "SELECT next_seq FROM sync_self"), 5);
}

#[test]
fn pruning_and_import_are_not_deletions() {
    let (_dir, db, s) = fixture();
    let a = track("a");
    db.execute(
        "INSERT INTO plays(provider,id,json,at) VALUES('p','old','{}',?1)",
        [NOW],
    )
    .unwrap();
    db.execute(
        "INSERT INTO plays(seq,provider,id,json,at) VALUES(10000,'p','new','{}',?1)",
        [NOW - 1],
    )
    .unwrap();
    s.record_play(&a, NOW - 200).unwrap();
    assert_eq!(number(&db, "SELECT max(at) FROM plays"), NOW - 1);
    assert_eq!(
        number(&db, "SELECT count(*) FROM sync_event WHERE stream='plays'"),
        3
    );
    let mut past = listen(0);
    past.started_at_ms -= RETENTION_MS + 1;
    assert!(!s.record_listen(past).unwrap());
    let original = open(&s.database_path().unwrap()).with_clock(Arc::new(|| NOW - 1));
    let mut soon_expired = listen(0);
    soon_expired.started_at_ms -= RETENTION_MS + 1;
    assert!(original.record_listen(soon_expired).unwrap());
    assert_eq!(import(&s, 4), 4);
    assert_eq!(import(&s, 4), 0);
    assert_eq!(s.listen_event_count().unwrap(), 4);
    assert_eq!(
        number(
            &db,
            "SELECT count(*) FROM sync_event WHERE stream='listens'"
        ),
        5
    );
    assert_eq!(
        number(&db, "SELECT count(*) FROM sync_event WHERE deleted<>0"),
        0
    );
    assert_eq!(
        number(&db, "SELECT count(*) FROM listen_events WHERE counted=1"),
        4
    );
    assert!(s.record_listen_with(listen(9), true).unwrap());
    assert_eq!(
        number(&db, "SELECT count(*) FROM listen_events WHERE taste_off=1"),
        1
    );
    assert_eq!(
        number(
            &db,
            "SELECT count(*) FROM sync_event WHERE stream='listens'"
        ),
        6
    );
    s.set(flowy_store::STATS_ENABLED_KEY, &false).unwrap();
    assert!(!s.record_listen(listen(10)).unwrap());
    assert!(
        s.import_listen_events([listen(10)], 180, |_| {}, &AtomicBool::new(false))
            .is_err()
    );
    assert_eq!(
        number(
            &db,
            "SELECT count(*) FROM sync_event WHERE stream='listens'"
        ),
        6
    );
}

#[test]
fn applying_is_transactional_and_clock_is_monotone() {
    let (_dir, mut db, s) = fixture();
    let a = track("a");
    s.like(&a).unwrap();
    let first = number(&db, "SELECT stamp FROM sync_record");
    assert!((first - number(&db, "SELECT unixepoch()")).abs() < 5);
    db.execute_batch(
        "UPDATE sync_self SET clock_offset_ms=-86400000;
        UPDATE sync_record SET held='old',origin='peer';",
    )
    .unwrap();
    s.unlike(&a.provider, &a.id).unwrap();
    s.like(&a).unwrap();
    assert_eq!(number(&db, "SELECT stamp FROM sync_record"), first + 2);
    assert_eq!(
        number(
            &db,
            "SELECT count(*) FROM sync_record WHERE origin='test-device' AND held IS NULL"
        ),
        1
    );
    assert_eq!(number(&db, "SELECT seq FROM sync_record"), 3);
    {
        let tx = db.transaction().unwrap();
        tx.execute_batch(
            "UPDATE sync_self SET applying=1;
            DELETE FROM liked; INSERT INTO plays(provider,id,json,at) VALUES('p','a','{}',1);
            UPDATE sync_self SET applying=0;",
        )
        .unwrap();
        tx.commit().unwrap();
    }
    assert_eq!(number(&db, "SELECT next_seq FROM sync_self"), 4);
    assert_eq!(number(&db, "SELECT count(*) FROM sync_event"), 0);
    {
        let tx = db.transaction().unwrap();
        tx.execute_batch("UPDATE sync_self SET applying=1; DELETE FROM plays;")
            .unwrap();
    }
    assert_eq!(number(&db, "SELECT applying FROM sync_self"), 0);
    assert_eq!(number(&db, "SELECT count(*) FROM plays"), 1);
    s.like(&a).unwrap();
    assert_eq!(number(&db, "SELECT next_seq FROM sync_self"), 5);
    assert_eq!(number(&db, "SELECT stamp FROM sync_record"), first + 3);
}

#[test]
fn replace_upsert_cascades_and_row_counts() {
    for recursive in [false, true] {
        let (_dir, db, s) = fixture();
        println!(
            "SQLite {}, recursive_triggers={}, foreign_keys={}",
            db.query_row("SELECT sqlite_version()", [], |r| r.get::<_, String>(0))
                .unwrap(),
            number(&db, "PRAGMA recursive_triggers"),
            number(&db, "PRAGMA foreign_keys")
        );
        db.pragma_update(None, "foreign_keys", true).unwrap();
        db.pragma_update(None, "recursive_triggers", recursive)
            .unwrap();
        db.execute_batch(
            "UPDATE sync_self SET next_seq=100;
             INSERT INTO sync_event(seq,stream) VALUES(100,'x'); DELETE FROM sync_event;",
        )
        .unwrap();
        let insert =
            "INSERT OR REPLACE INTO liked(provider,id,json,liked_at) VALUES('p','a','{}',1)";
        assert_eq!(db.execute(insert, []).unwrap(), 1);
        assert_eq!(db.execute(insert, []).unwrap(), 1);
        assert_eq!(
            number(&db, "SELECT next_seq FROM sync_self"),
            102 + i64::from(recursive)
        );
        assert_eq!(number(&db, "SELECT deleted FROM sync_record"), 0);
        assert_eq!(
            db.execute(
                "INSERT INTO liked(provider,id,json,liked_at) VALUES('p','a','{}',2)
            ON CONFLICT(provider,id) DO UPDATE SET liked_at=excluded.liked_at",
                []
            )
            .unwrap(),
            1
        );
        assert_eq!(number(&db, "SELECT changes()"), 1);
        assert_eq!(
            number(&db, "SELECT next_seq FROM sync_self"),
            102 + i64::from(recursive),
            "var olan beğeninin güncellenmesi yeni bir sürüm değildir"
        );
        assert_eq!(
            db.execute(
                "INSERT INTO plays(provider,id,json,at) VALUES('p','a','{}',1)",
                []
            )
            .unwrap(),
            1
        );
        assert_eq!(db.last_insert_rowid(), 1);
        assert_eq!(number(&db, "SELECT changes()"), 1);
        assert!(number(&db, "SELECT seq FROM sync_event") > 100);
        let t = track("a");
        s.block_track(&t).unwrap();
        s.block_track(&t).unwrap();
        s.unblock_track(&t.provider, &t.id).unwrap();
        for speed in [1.0, 1.5] {
            s.set_song_tune(
                &t.provider,
                &t.id,
                SongTune {
                    speed,
                    pitch_semitones: 0.,
                    preserve_pitch: true,
                },
            )
            .unwrap();
        }
        assert_eq!(s.song_tune(&t.provider, &t.id).unwrap().unwrap().speed, 1.5);
        s.set_tags(&t, &["rock"]).unwrap();
        s.set_rating(&t, 3).unwrap();
        s.set_note(&t, "not").unwrap();
        s.rename_tag("rock", "pop").unwrap();
        assert_eq!(db.execute("DELETE FROM track_personal", []).unwrap(), 1);
        assert_eq!(number(&db, "SELECT count(*) FROM track_tags"), 0);
        assert_eq!(
            number(
                &db,
                "SELECT count(*) FROM sync_record WHERE kind IN ('tag','rating','note') AND deleted=1"
            ),
            4
        );
        let folder = s.create_folder("Klasör", None).unwrap();
        let id = s
            .create_playlist_with_tracks("Liste", Some(folder), std::slice::from_ref(&t))
            .unwrap();
        assert_eq!(folder, 1);
        assert_eq!(id, 1);
        s.set_pinned(PinKind::Playlist, "1", true).unwrap();
        s.set_playlist_taste_off(id, true).unwrap();
        assert_eq!(db.execute("DELETE FROM folders", []).unwrap(), 1);
        assert_eq!(
            number(&db, "SELECT count(*) FROM playlists WHERE folder IS NULL"),
            1
        );
        s.delete_playlist(id).unwrap();
        assert_eq!(number(&db, "SELECT count(*) FROM playlist_tracks"), 0);
        assert_eq!(
            number(
                &db,
                "SELECT count(*) FROM sync_record WHERE kind IN ('taste','folder','placement','pin') AND deleted=1"
            ),
            4
        );
        assert_eq!(
            number(&db, "SELECT count(*) FROM pragma_foreign_key_check"),
            0
        );
    }
}

#[test]
fn bounded_tables_and_explicit_unhide() {
    let (_dir, db, s) = fixture();
    let artist = s.hide_artist(None, "Sanatçı").unwrap().unwrap();
    s.hide_artist(None, "Sanatçı").unwrap();
    s.unhide_artist(&artist.key).unwrap();
    assert_eq!(
        number(&db, "SELECT deleted FROM sync_record WHERE kind='hidden'"),
        0
    );
    db.execute_batch(
        "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<500)
        INSERT INTO home_hidden_artists(key,name,hidden_at) SELECT x,x,1 FROM n;
        WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<5000)
        INSERT INTO rec_blocked(provider,track_id,blocked_at) SELECT 'p',x,1 FROM n;",
    )
    .unwrap();
    s.hide_artist(None, "Yeni").unwrap();
    s.block_recommendation("p", "new").unwrap();
    assert_eq!(s.hidden_artists().unwrap().len(), 500);
    assert_eq!(s.blocked_recommendations().unwrap().len(), 5000);
    assert_eq!(
        number(&db, "SELECT count(*) FROM sync_record WHERE deleted=1"),
        0
    );
    assert_eq!(number(&db, "SELECT count(*) FROM sync_record"), 5503);
    assert_eq!(
        number(
            &db,
            "SELECT count(*) FROM sync_record r LEFT JOIN home_hidden_artists a ON a.key=r.key WHERE r.kind='hidden' AND a.key IS NULL"
        ),
        2
    );
}

/// Eşitleme satırlarındaki hiçbir değer kullanıcının kendi yazmasını düşüremez; bozuk değerde
/// değişiklik yine yakalanır.
#[test]
fn no_stored_value_can_fail_the_users_write() {
    let weird = [
        "NULL",
        "'bozuk'",
        "''",
        "x'00ff'",
        "-5",
        "1.5",
        "1e300",
        "9223372036854775807",
        "-9223372036854775807",
    ];
    for column in ["device_uid", "next_seq", "clock_offset_ms", "applying"] {
        for value in weird {
            let (_dir, db, s) = fixture();
            let a = track("a");
            s.like(&a).unwrap();
            db.execute_batch(&format!("UPDATE sync_self SET {column}={value};"))
                .unwrap();
            for _ in 0..3 {
                s.unlike(&a.provider, &a.id).unwrap();
                s.like(&a).unwrap();
            }
            s.like_new(&[track("b"), track("c")]).unwrap();
            s.record_play(&a, NOW).unwrap();
            assert!(s.record_listen(listen(1)).unwrap());
            s.block_track(&a).unwrap();
            assert_eq!(s.liked_count().unwrap(), 3, "{column}={value}");
            // `applying` sıfır ya da sayı olmayan bir değer değilse susar: açılışta sıfırlanır.
            if column != "applying" {
                assert_eq!(
                    number(
                        &db,
                        "SELECT count(*) FROM sync_record WHERE kind='like' AND deleted=0"
                    ),
                    3,
                    "{column}={value}"
                );
            }
        }
    }
    for column in ["stamp", "origin", "deleted", "seq", "shared", "held"] {
        for value in weird {
            let (_dir, db, s) = fixture();
            let a = track("a");
            s.like(&a).unwrap();
            db.execute_batch(&format!("UPDATE sync_record SET {column}={value};"))
                .unwrap();
            s.unlike(&a.provider, &a.id).unwrap();
            assert_eq!(
                number(
                    &db,
                    "SELECT deleted=1 AND origin='test-device' AND seq=2 FROM sync_record"
                ),
                1,
                "{column}={value}"
            );
        }
    }
    // Aynı `seq` başka kayıtta: sıra tekil değildir, yazma sürer.
    let (_dir, db, s) = fixture();
    db.execute_batch(
        "INSERT INTO sync_record(kind,key,seq) VALUES('like','x',1),('like','y',1);
         INSERT INTO sync_event(seq,stream) VALUES(7,'plays');",
    )
    .unwrap();
    s.like(&track("a")).unwrap();
    s.record_play(&track("a"), NOW).unwrap();
    // 100.000 mezar taşı.
    db.execute_batch(
        "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<100000)
        INSERT INTO sync_record(kind,key,stamp,origin,deleted,seq) SELECT 'like',x,1,'old',1,x FROM n;",
    )
    .unwrap();
    s.like(&track("b")).unwrap();
}

/// Kalan iki durum: satır yoksa ya da `applying` takılı kaldıysa değişiklik sessizce yakalanmaz
/// (yazma sürer; açılış onarır). Tablo yoksa yazma düşer: tetikleyici durdukça tablo silinemez.
#[test]
fn missing_row_is_silent_and_missing_table_fails() {
    let (_dir, db, s) = fixture();
    db.execute_batch("DELETE FROM sync_self;").unwrap();
    s.like(&track("c")).unwrap();
    db.execute_batch("INSERT INTO sync_self(id,device_uid,next_seq,clock_offset_ms,applying) VALUES(1,'device',1,0,1);")
        .unwrap();
    s.like(&track("stale")).unwrap();
    assert_eq!(number(&db, "SELECT count(*) FROM sync_record"), 0);
    db.execute_batch("UPDATE sync_self SET applying=0; DROP TABLE sync_record;")
        .unwrap();
    let err = s.like(&track("d")).unwrap_err();
    assert!(err.to_string().contains("sync_record"), "{err}");
    assert!(!s.is_liked("ytmusic", "d").unwrap());
}

#[test]
fn missing_function_and_ignore_cannot_isolate_trigger_errors() {
    let (_dir, db, s) = fixture();
    db.execute_batch("CREATE TRIGGER bad AFTER INSERT ON plays BEGIN SELECT sha256(NEW.id); END;")
        .unwrap();
    assert!(
        s.record_play(&track("a"), NOW)
            .unwrap_err()
            .to_string()
            .contains("sha256")
    );
    // Yeni bağlantı: SQLite "no such function" hatasında bayat şemayı yenilemez; tetikleyici başka
    // bir bağlantıdan silinse de açık bağlantı aynı hatayı vermeyi sürdürür.
    let (dir, db, s) = fixture();
    db.execute_batch(
        "DROP TRIGGER sync1_plays_insert;
        CREATE TRIGGER bad AFTER INSERT ON plays BEGIN
            INSERT OR IGNORE INTO sync_event(seq,stream) VALUES(1,'plays');
        END;
        DROP TABLE sync_event;",
    )
    .unwrap();
    assert!(s.record_play(&track("a"), NOW).is_err());
    assert_eq!(number(&db, "SELECT count(*) FROM plays"), 0);
    // Eksik tabloyu anan her tetikleyici, silecek satır olmasa da deyimi derlerken düşürür
    // (`record_play` budaması da): ancak hepsi gidince yazma yeniden çalışır.
    let naming: Vec<String> = db
        .prepare("SELECT name FROM sqlite_master WHERE type='trigger' AND sql LIKE '%sync_event%'")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(naming.len() > 1);
    db.execute_batch("DROP TRIGGER bad;").unwrap();
    assert!(s.record_play(&track("a"), NOW).is_err());
    for name in naming.iter().filter(|n| *n != "bad") {
        db.execute_batch(&format!("DROP TRIGGER {name};")).unwrap();
    }
    // Açık bağlantı bayat şemayla düşmeyi sürdürür; uygulama ancak yeniden açılınca kurtulur.
    assert!(s.record_play(&track("a"), NOW).is_err());
    drop(s);
    let s = open(&dir.path().join("proof.sqlite"));
    s.record_play(&track("a"), NOW).unwrap();
}

#[test]
fn bulk_cost_and_backfill() {
    let likes = (0..5000)
        .map(|i| track(&format!("id{i}")))
        .collect::<Vec<_>>();
    let mut samples = [Vec::new(), Vec::new()];
    let mut backfill = Vec::new();
    let mut live = [Vec::new(), Vec::new()];
    for run in 0..6 {
        let enabled = run % 2;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("proof.db");
        drop(open(&path));
        let db = Connection::open(&path).unwrap();
        if enabled == 1 {
            install(&db);
        }
        let s = open(&path);
        let start = Instant::now();
        assert_eq!(s.like_new(&likes).unwrap().len(), 5000);
        let like_us = start.elapsed().as_micros();
        let start = Instant::now();
        assert_eq!(import(&s, 50000), 50000);
        let listen_us = start.elapsed().as_micros();
        samples[enabled].push((like_us, listen_us));
        println!("run={run} triggers={enabled} likes_us={like_us} listens_us={listen_us}");
        if enabled == 0 {
            install(&db);
            let start = Instant::now();
            db.execute_batch(
                "BEGIN IMMEDIATE;
                INSERT INTO sync_record(kind,key,stamp,origin,deleted,seq,shared)
                SELECT 'like', provider||':'||liked.id, liked_at, device_uid, 0,
                    row_number() OVER (ORDER BY seq), 0
                FROM liked CROSS JOIN sync_self;
                UPDATE sync_self SET next_seq=(SELECT count(*)+1 FROM sync_record);
                INSERT INTO sync_event(stream,local_id,at_ms,deleted)
                SELECT 'listens',id,started_at,0 FROM listen_events ORDER BY id;
                COMMIT;",
            )
            .unwrap();
            let us = start.elapsed().as_micros();
            backfill.push(us);
            println!("backfill_us={us}");
        }
        assert_eq!(number(&db, "SELECT count(*) FROM sync_record"), 5000);
        assert_eq!(number(&db, "SELECT count(*) FROM sync_event"), 50000);
        assert_eq!(number(&db, "SELECT next_seq FROM sync_self"), 5001);
        assert_eq!(
            number(
                &db,
                "SELECT count(*) FROM sync_event e JOIN listen_events l ON e.local_id=l.id AND e.at_ms=l.started_at"
            ),
            50000
        );
        if enabled == 0 {
            for sql in format!("{LIKES}{}", later_triggers())
                .replace("IF NOT EXISTS ", "")
                .split("CREATE TRIGGER ")
                .skip(1)
            {
                db.execute_batch(&format!(
                    "DROP TRIGGER {}",
                    sql.split_whitespace().next().unwrap()
                ))
                .unwrap();
            }
            db.execute_batch(
                "DROP TABLE sync_event; DROP TABLE sync_record; DROP TABLE sync_self;",
            )
            .unwrap();
        }
        let start = Instant::now();
        for n in 50000..50100 {
            assert!(s.record_listen(listen(n)).unwrap());
        }
        let us = start.elapsed().as_micros();
        live[enabled].push(us);
        println!("run={run} live_100_us={us}");
    }
    for (enabled, mut values) in samples.into_iter().enumerate() {
        values.sort_by_key(|v| v.0);
        let likes = values[1].0;
        values.sort_by_key(|v| v.1);
        live[enabled].sort();
        println!(
            "median triggers={enabled} likes_us={likes} listens_us={} live_100_us={}",
            values[1].1, live[enabled][1]
        );
    }
    backfill.sort();
    println!("median backfill_us={}", backfill[1]);
}

#[test]
fn lost_payload_after_old_clear_and_backup_residue() {
    let (dir, db, s) = fixture();
    let backup = dir.path().join("before.db");
    s.record_listen(listen(1)).unwrap();
    db.execute("VACUUM INTO ?1", [backup.to_str().unwrap()])
        .unwrap();
    s.clear_listen_events().unwrap();
    assert_eq!(s.listen_event_count().unwrap(), 0);
    assert_eq!(
        number(&db, "SELECT count(*) FROM sync_event WHERE uid IS NULL"),
        1
    );
    assert_eq!(
        number(
            &db,
            "SELECT count(*) FROM settings WHERE key LIKE '%cleared%'"
        ),
        0
    );
    assert_eq!(open(&backup).listen_event_count().unwrap(), 1);
    assert!(s.record_listen(listen(2)).unwrap());
    assert_eq!(number(&db, "SELECT max(id) FROM listen_events"), 2);
    assert_eq!(
        number(
            &db,
            "SELECT count(*) FROM sync_event e JOIN listen_events l ON e.local_id=l.id"
        ),
        1
    );
}

#[test]
fn failed_capture_aborts_the_users_transaction() {
    let (_dir, db, s) = fixture();
    db.execute_batch(
        "CREATE TRIGGER reject_record BEFORE INSERT ON sync_record
        WHEN NEW.key='ytmusic:b'
        BEGIN SELECT RAISE(ABORT,'capture failed'); END;",
    )
    .unwrap();
    assert!(s.like_new(&[track("a"), track("b")]).is_err());
    assert_eq!(s.liked_count().unwrap(), 0);
    assert_eq!(number(&db, "SELECT count(*) FROM sync_record"), 0);
    assert_eq!(number(&db, "SELECT next_seq FROM sync_self"), 1);
    db.execute_batch("DROP TRIGGER reject_record;").unwrap();
    assert_eq!(s.like_new(&[track("a"), track("b")]).unwrap().len(), 2);
}

#[test]
fn clock_offset_and_late_delivery() {
    let (_dir, db, s) = fixture();
    db.execute_batch("UPDATE sync_self SET clock_offset_ms=86400500;")
        .unwrap();
    s.like(&track("a")).unwrap();
    assert!(
        (number(&db, "SELECT stamp FROM sync_record") - number(&db, "SELECT unixepoch()") - 86400)
            .abs()
            < 5
    );
    db.execute_batch(
        "UPDATE sync_record SET stamp=unixepoch()+601;
        UPDATE sync_self SET clock_offset_ms=0;",
    )
    .unwrap();
    s.unlike("ytmusic", "a").unwrap();
    assert!(number(&db, "SELECT stamp-unixepoch() FROM sync_record") > 600);
    assert_eq!(number(&db, "SELECT deleted FROM sync_record"), 1);
    assert_eq!(number(&db, "SELECT seq FROM sync_record"), 2);
}
