//! Upgrades of a database the released 0.5.1 to 0.5.3 builds left behind (same schema, dumped from
//! a real one): waiting account edits and a half-done move of the local library.

use std::collections::HashSet;
use std::path::Path;

use flowy_plugin_api::Track;
use flowy_store::{
    LibraryOp, MIG_NS, MigEnv, OpEntryAdd, OpTrack, SETTING_MIGRATED_CANDS, Store, uuid_v5,
};
use rusqlite::{Connection, params};

const HOST: &str = "11111111-1111-4111-8111-111111111111";
const LIST: &str = "22222222-2222-4222-8222-222222222222";

fn old_database(path: &Path) -> Connection {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(include_str!("fixtures/schema-0.5.1-0.5.3.sql"))
        .unwrap();
    for column in ["answer_unknown", "frozen_json"] {
        let n: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE sql LIKE '%' || ?1 || '%'",
                [column],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 0, "the old schema has no {column}");
    }
    conn.execute(
        "INSERT INTO lan_hosts (host_id, label, address, port, fingerprint, device_id, paired_at,
                                active_snapshot, account_home, mirror_scope)
         VALUES (?1, 'PC', '10.0.0.2', 1, 'f', 'dev', 1, 1, 1, 'account')",
        [HOST],
    )
    .unwrap();
    conn
}

fn song(n: u32) -> Track {
    Track {
        provider: "ytmusic".into(),
        id: format!("abcdefg{n:04}"),
        title: format!("Şarkı {n}"),
        artists: vec![],
        album: None,
        duration_ms: None,
        thumbnails: vec![],
        explicit: false,
        view_count: None,
    }
}

fn op_track(n: u32) -> OpTrack {
    OpTrack::Ytmusic {
        id: song(n).id,
        title: song(n).title,
        artists: vec![],
        album: None,
        duration_ms: None,
    }
}

/// The song as the computer's mirror stores it.
fn mirror_json(n: u32) -> String {
    serde_json::json!({
        "kind": "ref", "provider": "ytmusic", "id": song(n).id, "title": song(n).title,
        "artists": [], "album": null, "duration_ms": null
    })
    .to_string()
}

fn env() -> MigEnv {
    MigEnv {
        valid_video_id: |id| id.len() == 11,
    }
}

fn put_op(
    conn: &Connection,
    id: &str,
    op: &LibraryOp,
    state: &str,
    sent: bool,
    error: Option<&str>,
) {
    let raw = serde_json::json!({
        "op_id": id, "base_revision": 0, "client_ts_ms": 0, "op": op
    });
    conn.execute(
        "INSERT INTO lan_outbox (host_id, op_id, kind, payload_json, created_at_ms, state,
                                 sent_once, last_error)
         VALUES (?1, ?2, ?3, ?4, 0, ?5, ?6, ?7)",
        params![HOST, id, op.kind(), raw.to_string(), state, sent, error],
    )
    .unwrap();
}

fn like(n: u32) -> LibraryOp {
    LibraryOp::LikeSet { track: op_track(n) }
}

/// Which old rows may be on the computer already, and that no like is lost with the pairing.
#[test]
fn waiting_likes_of_an_older_build_keep_their_meaning() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("flowy.db");
    {
        let conn = old_database(&path);
        let rows = [
            (1, "pending", false, None),
            (2, "failed", true, Some("quota")),
            (3, "failed", true, Some("protocol")),
            (4, "paused", true, Some("edits_off")),
        ];
        for (n, state, sent, error) in rows {
            put_op(&conn, &format!("op{n}"), &like(n), state, sent, error);
        }
    }
    let s = Store::open(&path).unwrap();
    // H-04: the given-up and the paused one hold back the computer's log.
    assert!(s.lan_outbox_has_unconfirmed_sent(HOST, &[]).unwrap());
    // The computer's own refusal was an answer: it is swept after a day, the others are not.
    assert_eq!(
        s.lan_outbox_discard_stale_failed(HOST, i64::MAX, 1)
            .unwrap(),
        1
    );
    let left: Vec<String> = s
        .lan_outbox_list(HOST)
        .unwrap()
        .into_iter()
        .map(|o| o.op_id)
        .collect();
    assert_eq!(left, ["op1", "op3", "op4"]);
    s.lan_host_remove(HOST).unwrap();
    let mut kept: Vec<String> = s.liked().unwrap().into_iter().map(|t| t.title).collect();
    kept.sort();
    assert_eq!(kept, ["Şarkı 1", "Şarkı 3", "Şarkı 4"]);
}

/// M-02: a list half sent by position, then reordered.
#[test]
fn a_half_sent_list_of_an_older_build_goes_on_by_entry() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("flowy.db");
    let n = 120u32;
    drop(old_database(&path));
    let (local, client_id) = {
        // The rows an older build has too (ids and secret are made the same way).
        let s = Store::open(&path).unwrap();
        let tracks: Vec<Track> = (0..n).map(song).collect();
        let id = s
            .create_playlist_with_tracks("Liste", None, &tracks)
            .unwrap();
        (id, s.lan_client_id(HOST).unwrap())
    };
    {
        let conn = Connection::open(&path).unwrap();
        // Back to the old shape: exactly the two columns this build added.
        conn.execute_batch(
            "ALTER TABLE lan_outbox DROP COLUMN answer_unknown;
             ALTER TABLE lan_migration_jobs DROP COLUMN frozen_json;",
        )
        .unwrap();
        let uids: Vec<String> = conn
            .prepare(
                "SELECT entry_uid FROM playlist_tracks WHERE playlist_id = ?1 ORDER BY position",
            )
            .unwrap()
            .query_map([local], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let entry =
            |uid: &str| uuid_v5(&MIG_NS, &format!("{client_id}:{HOST}:entry:{local}:{uid}"));
        // The first chunk: 25 songs already on the computer, the other 25 still in the outbox.
        for (i, uid) in uids[..25].iter().enumerate() {
            let json = mirror_json(i as u32);
            conn.execute(
                "INSERT INTO lan_mirror_entries
                     (host_id, snapshot_id, playlist_id, position, entry_json, entry_uid)
                 VALUES (?1, 1, ?2, ?3, ?4, ?5)",
                params![HOST, LIST, i as i64, json, entry(uid)],
            )
            .unwrap();
        }
        let op = LibraryOp::EntriesAdd {
            playlist_id: LIST.into(),
            items: (25..50)
                .map(|i| OpEntryAdd {
                    entry_uid: entry(&uids[i]),
                    track: op_track(i as u32),
                })
                .collect(),
            anchor: Default::default(),
        };
        put_op(&conn, "chunk0", &op, "pending", true, None);
        let plan = serde_json::json!([
            { "id": local, "name": "Liste", "target": LIST, "create": true, "skip": [] }
        ]);
        conn.execute(
            "INSERT INTO lan_migration_jobs
                 (id, host_id, state, include_likes, selected_playlist_ids_json,
                  likes_cursor_seq, next_playlist_idx, next_entry_pos, entry_chunk_idx,
                  total_items, enqueued_items, created_at)
             VALUES (1, ?1, 'running', 0, ?2, 0, 0, 50, 1, ?3, 50, 7)",
            params![HOST, plan.to_string(), n],
        )
        .unwrap();
    }
    let s = Store::open(&path).unwrap();
    // Song 119 (not sent) goes to the front, song 0 (on the computer) to the end.
    let mut order: Vec<i64> = vec![i64::from(n) - 1];
    order.extend(1..i64::from(n) - 1);
    order.push(0);
    s.reorder_playlist(local, &order).unwrap();
    assert!(s.lan_migration_pump(&env()).unwrap().finished);
    let mut sent: Vec<String> = Vec::new();
    for o in s.lan_outbox_list(HOST).unwrap() {
        assert_ne!(o.kind, "playlist_create", "the list was made already");
        for item in o.raw.op["items"].as_array().unwrap() {
            sent.push(item["track"]["id"].as_str().unwrap().to_string());
        }
    }
    let unique: HashSet<&String> = sent.iter().collect();
    assert_eq!((sent.len(), unique.len()), (95, 95));
    assert!(sent.contains(&song(119).id) && !sent.contains(&song(0).id));
}

/// M-03: a hiding candidate an older build wrote names only what it sent. Song 2 was skipped as
/// "already there" and is not: the list stays.
#[test]
fn a_hiding_candidate_of_an_older_build_is_checked_in_full() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("flowy.db");
    drop(old_database(&path));
    let s = Store::open(&path).unwrap();
    let local = s
        .create_playlist_with_tracks("Liste", None, &[song(1), song(2)])
        .unwrap();
    s.set(
        SETTING_MIGRATED_CANDS,
        &serde_json::json!([{ "id": local, "target": LIST, "uids": ["u1"] }]),
    )
    .unwrap();
    // (the older build wrote the computer's id next to it)
    s.set("lan.local_migrated_host_id", &HOST).unwrap();
    let conn = Connection::open(&path).unwrap();
    conn.execute(
        "INSERT INTO lan_mirror_playlists (host_id, snapshot_id, playlist_id, name, track_count)
         VALUES (?1, 1, ?2, 'Liste', 1)",
        [HOST, LIST],
    )
    .unwrap();
    let entry = |pos: i64, n: u32, uid: &str| {
        let json = mirror_json(n);
        conn.execute(
            "INSERT INTO lan_mirror_entries
                 (host_id, snapshot_id, playlist_id, position, entry_json, entry_uid)
             VALUES (?1, 1, ?2, ?3, ?4, ?5)",
            params![HOST, LIST, pos, json, uid],
        )
        .unwrap();
    };
    entry(0, 1, "u1");
    assert_eq!(s.lan_migration_sweep(HOST).unwrap(), 0);
    entry(1, 2, "someone-elses");
    assert_eq!(s.lan_migration_sweep(HOST).unwrap(), 1);
}
