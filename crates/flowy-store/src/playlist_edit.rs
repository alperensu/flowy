//! Desktop playlist edits that address rows by their stable entry id and report the playlist as
//! it was right before and right after the write.
//!
//! Every edit here runs in ONE `BEGIN IMMEDIATE` transaction: the "before" read, the check of
//! the rows the caller saw, the write and the "after" read. The LAN server writes phone edits
//! through its own connection, so with separate reads a phone change could land between the
//! write and the "after" read and end up inside a desktop undo step (the undo would then take
//! it out again). Positions alone do not name a row either: a phone move hands the same
//! position keys out to other rows, so a position read earlier can point at another track.

use std::collections::{HashMap, HashSet};

use flowy_plugin_api::Track;
use rusqlite::params;

use crate::Store;
use crate::library::{
    PlaylistEntry, add_to_playlist_in, entries_in, preserve_next_position, record_yt_removed,
    reorder_playlist_in,
};
use crate::list_tools::{SnapshotReason, auto_snapshot_in};

/// One playlist row as the caller saw it: its position key and its stable entry id.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct EntryRef {
    pub position: i64,
    pub entry_uid: String,
}

impl PlaylistEntry {
    /// This entry's reference (`None` only for hand-built values without an entry id).
    pub fn entry_ref(&self) -> Option<EntryRef> {
        Some(EntryRef {
            position: self.position,
            entry_uid: self.entry_uid.clone()?,
        })
    }
}

/// A row an addition made: its entry id and the track it holds (provider and id). Undoing the
/// addition removes the row only while it still holds that track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddedEntry {
    pub entry_uid: String,
    pub provider: String,
    pub track_id: String,
}

/// An edit's result together with the playlist right before and right after it, both read in
/// the edit's own transaction (nothing another connection wrote is in between).
#[derive(Debug, Clone, PartialEq)]
pub struct PlaylistChange<T> {
    pub value: T,
    pub before: Vec<PlaylistEntry>,
    pub after: Vec<PlaylistEntry>,
}

/// The edit was refused without any change: the rows the caller named moved or went since it
/// read them (another device edited the list). The caller reloads the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListChanged;

impl std::fmt::Display for ListChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("liste değişti")
    }
}

impl std::error::Error for ListChanged {}

/// How [`Store::add_to_playlist_checked`] treats tracks the playlist already holds
/// (same provider and id).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddMode {
    /// Add every track, duplicates too.
    All,
    /// Add only the tracks not in the playlist yet.
    OnlyNew,
    /// Add nothing when any track is already there (the caller asks the user).
    RefuseDuplicates,
}

/// What [`Store::add_to_playlist_checked`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddOutcome {
    Added(usize),
    /// [`AddMode::RefuseDuplicates`] found tracks already in the list; `has_new`: some were not.
    Duplicates {
        has_new: bool,
    },
}

#[cfg(test)]
thread_local! {
    /// Test hook run right after the "before" read, with the write lock held.
    static AFTER_BEFORE_READ: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        std::cell::RefCell::new(None);
}

#[cfg(test)]
pub(crate) fn set_after_before_read(hook: impl FnOnce() + 'static) {
    AFTER_BEFORE_READ.with(|h| *h.borrow_mut() = Some(Box::new(hook)));
}

/// Fails with [`ListChanged`] unless every row in `rows` is still in `before` at the position
/// the caller saw (and no row is named twice).
fn check_rows(before: &[PlaylistEntry], rows: &[EntryRef]) -> anyhow::Result<()> {
    let at: HashMap<&str, i64> = before
        .iter()
        .filter_map(|e| Some((e.entry_uid.as_deref()?, e.position)))
        .collect();
    let mut seen = HashSet::with_capacity(rows.len());
    for r in rows {
        if at.get(r.entry_uid.as_str()) != Some(&r.position) || !seen.insert(r.entry_uid.as_str()) {
            return Err(ListChanged.into());
        }
    }
    Ok(())
}

/// Deletes the rows with these entry ids (ids not in the list are skipped) and returns them
/// with the position they had. A snapshot is taken first only when a row really goes.
fn remove_uids_in(
    tx: &rusqlite::Transaction<'_>,
    id: i64,
    uids: &[&str],
    reason: Option<SnapshotReason>,
    now: i64,
) -> anyhow::Result<Vec<PlaylistEntry>> {
    let present: Vec<&str> = {
        let mut stmt =
            tx.prepare("SELECT 1 FROM playlist_tracks WHERE playlist_id = ?1 AND entry_uid = ?2")?;
        let mut out = Vec::with_capacity(uids.len());
        for &u in uids {
            if stmt.exists(params![id, u])? {
                out.push(u);
            }
        }
        out
    };
    if present.is_empty() {
        return Ok(Vec::new());
    }
    let bulk = reason.or((present.len() > 1).then_some(SnapshotReason::MultiRemove));
    auto_snapshot_in(tx, id, now, bulk)?;
    preserve_next_position(tx, id)?;
    let mut removed = Vec::with_capacity(present.len());
    {
        let mut delete = tx.prepare(
            "DELETE FROM playlist_tracks WHERE playlist_id = ?1 AND entry_uid = ?2
             RETURNING position, json, added_at, entry_uid",
        )?;
        for u in present {
            let mut rows = delete.query(params![id, u])?;
            if let Some(r) = rows.next()? {
                removed.push(PlaylistEntry {
                    position: r.get(0)?,
                    track: crate::library::track_from_json(r.get(1)?)?,
                    added_at: r.get(2)?,
                    entry_uid: r.get(3)?,
                });
            }
        }
    }
    let keys: Vec<(String, String)> = removed
        .iter()
        .map(|e| (e.track.provider.clone(), e.track.id.clone()))
        .collect();
    record_yt_removed(tx, id, &keys)?;
    tx.execute(
        "UPDATE playlists SET updated_at = ?1 WHERE id = ?2",
        params![now, id],
    )?;
    Ok(removed)
}

fn track_key(t: &Track) -> (&str, &str) {
    (t.provider.as_str(), t.id.as_str())
}

impl Store {
    /// Runs `edit` with the playlist's entries before it, all inside one `BEGIN IMMEDIATE`
    /// transaction, and reads the entries after it in the same transaction. An error rolls the
    /// whole edit back. `edit` gets only the transaction (never the store: its lock is held).
    fn observed<T>(
        &self,
        id: i64,
        edit: impl FnOnce(&rusqlite::Transaction<'_>, &[PlaylistEntry], i64) -> anyhow::Result<T>,
    ) -> anyhow::Result<PlaylistChange<T>> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        // The clock is read with the write lock held.
        let now = self.now();
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM playlists WHERE id = ?1)",
            [id],
            |r| r.get(0),
        )?;
        if !exists {
            anyhow::bail!("liste bulunamadı: {id}");
        }
        let before = entries_in(&tx, id)?;
        #[cfg(test)]
        if let Some(hook) = AFTER_BEFORE_READ.with(|h| h.borrow_mut().take()) {
            hook();
        }
        let value = edit(&tx, &before, now)?;
        let after = entries_in(&tx, id)?;
        tx.commit()?;
        Ok(PlaylistChange {
            value,
            before,
            after,
        })
    }

    /// Removes exactly the rows the caller saw. Each row is found by its entry id and must still
    /// be at the position the caller saw; otherwise nothing changes and the error is
    /// [`ListChanged`]. Returns the removed entries (for [`Store::restore_playlist_entries`]).
    pub fn remove_playlist_rows(
        &self,
        id: i64,
        rows: &[EntryRef],
    ) -> anyhow::Result<PlaylistChange<Vec<PlaylistEntry>>> {
        self.observed(id, |tx, before, now| {
            check_rows(before, rows)?;
            let uids: Vec<&str> = rows.iter().map(|r| r.entry_uid.as_str()).collect();
            remove_uids_in(tx, id, &uids, None, now)
        })
    }

    /// Undoes an addition: removes the added rows wherever they are now (rows a phone moved
    /// are still found). A row already gone is skipped, and so is a row whose entry id now
    /// holds another track (an id is never trusted alone: a faulty peer could have given a
    /// removed id to a different song).
    pub fn remove_added_entries(
        &self,
        id: i64,
        added: &[AddedEntry],
    ) -> anyhow::Result<PlaylistChange<Vec<PlaylistEntry>>> {
        self.observed(id, |tx, before, now| {
            let holds: HashMap<&str, (&str, &str)> = before
                .iter()
                .filter_map(|e| Some((e.entry_uid.as_deref()?, track_key(&e.track))))
                .collect();
            let uids: Vec<&str> = added
                .iter()
                .filter(|a| {
                    holds.get(a.entry_uid.as_str())
                        == Some(&(a.provider.as_str(), a.track_id.as_str()))
                })
                .map(|a| a.entry_uid.as_str())
                .collect();
            remove_uids_in(tx, id, &uids, None, now)
        })
    }

    /// Removes the chosen duplicates (a snapshot first) when the list still holds exactly the
    /// rows of the scan (`expected`: `DuplicateScan::rows`); otherwise [`ListChanged`].
    pub fn remove_duplicate_entries(
        &self,
        id: i64,
        rows: &[EntryRef],
        expected: &[EntryRef],
    ) -> anyhow::Result<Vec<PlaylistEntry>> {
        self.observed(id, |tx, before, now| {
            let current: Vec<EntryRef> =
                before.iter().filter_map(PlaylistEntry::entry_ref).collect();
            if current.len() != before.len() || current != expected {
                return Err(ListChanged.into());
            }
            check_rows(before, rows)?;
            let uids: Vec<&str> = rows.iter().map(|r| r.entry_uid.as_str()).collect();
            remove_uids_in(tx, id, &uids, Some(SnapshotReason::Duplicates), now)
        })
        .map(|c| c.value)
    }

    /// Removes every row holding one of these tracks (same provider and id). Returns how many.
    pub fn remove_tracks_from_playlist(
        &self,
        id: i64,
        tracks: &[Track],
    ) -> anyhow::Result<PlaylistChange<usize>> {
        let keys: HashSet<(&str, &str)> = tracks.iter().map(track_key).collect();
        self.observed(id, |tx, before, now| {
            let uids: Vec<&str> = before
                .iter()
                .filter(|e| keys.contains(&track_key(&e.track)))
                .filter_map(|e| e.entry_uid.as_deref())
                .collect();
            Ok(remove_uids_in(tx, id, &uids, None, now)?.len())
        })
    }

    /// Appends `tracks`, treating those already in the playlist as `mode` says.
    pub fn add_to_playlist_checked(
        &self,
        id: i64,
        tracks: &[Track],
        mode: AddMode,
    ) -> anyhow::Result<PlaylistChange<AddOutcome>> {
        self.observed(id, |tx, before, now| {
            let existing: HashSet<(&str, &str)> =
                before.iter().map(|e| track_key(&e.track)).collect();
            let new: Vec<Track> = tracks
                .iter()
                .filter(|t| !existing.contains(&track_key(t)))
                .cloned()
                .collect();
            let add: &[Track] = match mode {
                AddMode::RefuseDuplicates if new.len() < tracks.len() => {
                    return Ok(AddOutcome::Duplicates {
                        has_new: !new.is_empty(),
                    });
                }
                AddMode::OnlyNew => &new,
                AddMode::All | AddMode::RefuseDuplicates => tracks,
            };
            if !add.is_empty() {
                add_to_playlist_in(tx, id, add, now)?;
            }
            Ok(AddOutcome::Added(add.len()))
        })
    }

    /// Moves the rows the caller saw (kept in list order) to the start (`top`) or the end of
    /// the playlist. The rows must still be where the caller saw them ([`ListChanged`]).
    pub fn move_playlist_rows(
        &self,
        id: i64,
        rows: &[EntryRef],
        top: bool,
    ) -> anyhow::Result<PlaylistChange<()>> {
        self.observed(id, |tx, before, now| {
            check_rows(before, rows)?;
            let chosen: HashSet<&str> = rows.iter().map(|r| r.entry_uid.as_str()).collect();
            let (mut selected, mut rest) = (Vec::new(), Vec::new());
            for e in before {
                if e.entry_uid.as_deref().is_some_and(|u| chosen.contains(u)) {
                    selected.push(e.position);
                } else {
                    rest.push(e.position);
                }
            }
            let order = if top {
                selected.append(&mut rest);
                selected
            } else {
                rest.append(&mut selected);
                rest
            };
            if order.iter().ne(before.iter().map(|e| &e.position)) {
                reorder_playlist_in(tx, id, &order, now)?;
            }
            Ok(())
        })
    }

    /// Puts the playlist's rows in the order of `order`, which must name every row exactly as
    /// it is now ([`ListChanged`] otherwise: a row moved, went or came since the caller read
    /// the list).
    pub fn reorder_playlist_rows(
        &self,
        id: i64,
        order: &[EntryRef],
    ) -> anyhow::Result<PlaylistChange<()>> {
        self.observed(id, |tx, before, now| {
            if order.len() != before.len() {
                return Err(ListChanged.into());
            }
            check_rows(before, order)?;
            let positions: Vec<i64> = order.iter().map(|r| r.position).collect();
            if positions.iter().ne(before.iter().map(|e| &e.position)) {
                reorder_playlist_in(tx, id, &positions, now)?;
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use serde_json::{Value, json};

    use super::*;
    use crate::{OpEnv, OpsRequest, RawOp};

    const DEV: &str = "dddddddd-dddd-4ddd-8ddd-dddddddddddd";

    fn env() -> OpEnv {
        fn valid(id: &str) -> bool {
            id.len() == 11
        }
        fn thumbs(_: &str) -> Vec<flowy_plugin_api::Thumbnail> {
            Vec::new()
        }
        OpEnv {
            valid_video_id: valid,
            video_thumbnails: thumbs,
        }
    }

    fn uid(n: u32) -> String {
        format!("00000000-0000-4000-8000-{n:012}")
    }

    fn yt(n: u32) -> Track {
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

    fn with_device(s: &Store) {
        s.lan_host_state("11111111-1111-4111-8111-111111111111")
            .unwrap();
        s.lan_add_device_with_perms(DEV, "Telefon", &[7u8; 32], true, true, None)
            .unwrap();
    }

    /// One op from the phone, applied the way the LAN server applies it.
    fn phone(s: &Store, n: u32, op: Value) {
        let ops = [RawOp {
            op_id: uid(1000 + n),
            base_revision: 0,
            client_ts_ms: 0,
            op,
        }];
        let out = s
            .apply_library_ops(
                &OpsRequest {
                    device_id: DEV,
                    client_id: None,
                    acked_through: 0,
                    ops: &ops,
                },
                &env(),
            )
            .unwrap();
        assert!(
            matches!(
                out.results[0].status,
                crate::OpStatus::Applied | crate::OpStatus::AlreadyApplied
            ),
            "{:?}",
            out.results
        );
    }

    fn public_id(s: &Store, id: i64) -> String {
        s.conn()
            .query_row("SELECT public_id FROM playlists WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .unwrap()
    }

    fn ids(entries: &[PlaylistEntry]) -> Vec<String> {
        entries.iter().map(|e| e.track.id.clone()).collect()
    }

    fn uid_of(entries: &[PlaylistEntry], n: u32) -> String {
        entries
            .iter()
            .find(|e| e.track.id == yt(n).id)
            .and_then(|e| e.entry_uid.clone())
            .unwrap()
    }

    #[test]
    fn stale_positions_after_a_phone_move_never_remove_another_row() {
        let s = Store::open_in_memory().unwrap();
        with_device(&s);
        let id = s
            .create_playlist_with_tracks("Yol", None, &[yt(1), yt(2)])
            .unwrap();
        // The desktop shows A, B.
        let seen = s.playlist_entries(id).unwrap();
        let (a, b) = (seen[0].entry_ref().unwrap(), seen[1].entry_ref().unwrap());
        // The phone moves B to the start: B takes A's old position key.
        let list = public_id(&s, id);
        phone(
            &s,
            1,
            json!({"kind":"entry_move","playlist_id":list,"entry_uid":b.entry_uid,"anchor":{"pos":"start"}}),
        );
        let now = s.playlist_entries(id).unwrap();
        assert_eq!(ids(&now), [yt(2).id, yt(1).id]);
        assert_eq!(
            now[0].position, a.position,
            "the move reuses the position keys"
        );
        // Deleting A with the stale view is refused; B is never touched.
        let err = s
            .remove_playlist_rows(id, std::slice::from_ref(&a))
            .unwrap_err();
        assert!(err.downcast_ref::<ListChanged>().is_some(), "{err:#}");
        assert_eq!(ids(&s.playlist_entries(id).unwrap()), [yt(2).id, yt(1).id]);
        // After a reload, deleting A deletes A.
        let fresh = now[1].entry_ref().unwrap();
        assert_eq!(fresh.entry_uid, a.entry_uid);
        let change = s.remove_playlist_rows(id, &[fresh]).unwrap();
        assert_eq!(ids(&change.value), [yt(1).id]);
        assert_eq!(ids(&change.before), [yt(2).id, yt(1).id]);
        assert_eq!(ids(&change.after), [yt(2).id]);
        // The undo puts A back.
        s.restore_playlist_entries(id, &change.value).unwrap();
        assert_eq!(ids(&s.playlist_entries(id).unwrap()), [yt(2).id, yt(1).id]);
    }

    #[test]
    fn undoing_an_addition_after_a_phone_move_removes_exactly_the_added_rows() {
        let s = Store::open_in_memory().unwrap();
        with_device(&s);
        let id = s
            .create_playlist_with_tracks("Yol", None, &[yt(1), yt(2)])
            .unwrap();
        let added = s.append_to_playlist(id, &[yt(3), yt(4)]).unwrap();
        let entries = s.playlist_entries(id).unwrap();
        assert_eq!(added[0].entry_uid, uid_of(&entries, 3));
        assert_eq!(added[0].track_id, yt(3).id);
        // The phone moves the added C to the start and A to the end: positions shift.
        let list = public_id(&s, id);
        phone(
            &s,
            1,
            json!({"kind":"entry_move","playlist_id":list,"entry_uid":added[0].entry_uid,"anchor":{"pos":"start"}}),
        );
        phone(
            &s,
            2,
            json!({"kind":"entry_move","playlist_id":list,"entry_uid":uid_of(&entries, 1),"anchor":{"pos":"end"}}),
        );
        let change = s.remove_added_entries(id, &added).unwrap();
        let mut gone = ids(&change.value);
        gone.sort();
        assert_eq!(gone, [yt(3).id, yt(4).id]);
        assert_eq!(ids(&s.playlist_entries(id).unwrap()), [yt(2).id, yt(1).id]);
        // A second undo finds nothing to remove.
        assert!(s.remove_added_entries(id, &added).unwrap().value.is_empty());
    }

    #[test]
    fn undoing_an_addition_never_removes_another_song_that_reuses_the_entry_id() {
        let s = Store::open_in_memory().unwrap();
        with_device(&s);
        let id = s
            .create_playlist_with_tracks("Yol", None, &[yt(1)])
            .unwrap();
        let added = s.append_to_playlist(id, &[yt(3)]).unwrap();
        // The added row goes; a faulty peer then gives its id to another song.
        let row = s
            .playlist_entries(id)
            .unwrap()
            .iter()
            .find(|e| e.track.id == yt(3).id)
            .and_then(PlaylistEntry::entry_ref)
            .unwrap();
        s.remove_playlist_rows(id, &[row]).unwrap();
        let list = public_id(&s, id);
        phone(
            &s,
            1,
            json!({"kind":"entries_add","playlist_id":list,
                   "items":[{"entry_uid":added[0].entry_uid,
                             "track":{"kind":"ytmusic","id":yt(9).id,"title":"Başka"}}],
                   "anchor":{"pos":"end"}}),
        );
        assert_eq!(ids(&s.playlist_entries(id).unwrap()), [yt(1).id, yt(9).id]);
        let change = s.remove_added_entries(id, &added).unwrap();
        assert!(change.value.is_empty());
        assert_eq!(ids(&s.playlist_entries(id).unwrap()), [yt(1).id, yt(9).id]);
    }

    #[test]
    fn duplicate_removal_and_bulk_moves_refuse_a_list_a_phone_reordered() {
        let s = Store::open_in_memory().unwrap();
        with_device(&s);
        let id = s
            .create_playlist_with_tracks("Yol", None, &[yt(1), yt(2), yt(1)])
            .unwrap();
        let scan = s.duplicate_scan(id).unwrap();
        let seen = s.playlist_entries(id).unwrap();
        let list = public_id(&s, id);
        phone(
            &s,
            1,
            json!({"kind":"entry_move","playlist_id":list,"entry_uid":uid_of(&seen, 2),"anchor":{"pos":"start"}}),
        );
        // Same position keys, other rows: the scan no longer matches.
        let drop = scan.groups[0].entries[1].entry_ref().unwrap();
        let err = s
            .remove_duplicate_entries(id, &[drop], &scan.rows)
            .unwrap_err();
        assert!(err.downcast_ref::<ListChanged>().is_some());
        let err = s
            .move_playlist_rows(id, &[seen[0].entry_ref().unwrap()], false)
            .unwrap_err();
        assert!(err.downcast_ref::<ListChanged>().is_some());
        assert_eq!(s.playlist_entries(id).unwrap().len(), 3);
        // With what is there now the bulk move works and reports both states.
        let now = s.playlist_entries(id).unwrap();
        let change = s
            .move_playlist_rows(id, &[now[0].entry_ref().unwrap()], false)
            .unwrap();
        assert_eq!(ids(&change.before), [yt(2).id, yt(1).id, yt(1).id]);
        assert_eq!(ids(&change.after), [yt(1).id, yt(1).id, yt(2).id]);
        assert_eq!(change.after, s.playlist_entries(id).unwrap());
    }

    #[test]
    fn picker_adds_and_removals_by_track_report_their_own_states() {
        let s = Store::open_in_memory().unwrap();
        let id = s
            .create_playlist_with_tracks("Yol", None, &[yt(1), yt(2), yt(1)])
            .unwrap();
        let c = s
            .add_to_playlist_checked(id, &[yt(1), yt(3)], AddMode::RefuseDuplicates)
            .unwrap();
        assert_eq!(c.value, AddOutcome::Duplicates { has_new: true });
        assert_eq!(c.before, c.after);
        let c = s
            .add_to_playlist_checked(id, &[yt(1), yt(3)], AddMode::OnlyNew)
            .unwrap();
        assert_eq!(c.value, AddOutcome::Added(1));
        assert_eq!(ids(&c.after), [yt(1).id, yt(2).id, yt(1).id, yt(3).id]);
        let c = s.remove_tracks_from_playlist(id, &[yt(1)]).unwrap();
        assert_eq!(c.value, 2);
        assert_eq!(ids(&c.after), [yt(2).id, yt(3).id]);
    }

    /// The LAN server writes through its own connection. A phone edit that arrives while a
    /// desktop edit runs must land after it and never inside the desktop's undo step.
    #[test]
    fn a_concurrent_lan_write_never_enters_the_desktop_history_step() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("flowy.db");
        let desktop = Store::open(&path).unwrap();
        with_device(&desktop);
        let id = desktop
            .create_playlist_with_tracks("Yol", None, &[yt(1)])
            .unwrap();
        let list = public_id(&desktop, id);
        // A second, independent connection: the LAN server's writer.
        let server = Store::open(&path).unwrap();
        let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
        let done = Arc::new(AtomicBool::new(false));
        let writer = {
            let done = done.clone();
            std::thread::spawn(move || {
                go_rx.recv().unwrap();
                phone(
                    &server,
                    1,
                    json!({"kind":"entries_add","playlist_id":list,
                           "items":[{"entry_uid":uid(3),"track":{"kind":"ytmusic","id":yt(3).id,"title":"C"}}],
                           "anchor":{"pos":"end"}}),
                );
                done.store(true, Ordering::SeqCst);
            })
        };
        let blocked = Arc::new(AtomicBool::new(false));
        {
            let (done, blocked) = (done.clone(), blocked.clone());
            set_after_before_read(move || {
                // The phone's write starts while the desktop holds the write lock.
                go_tx.send(()).unwrap();
                std::thread::sleep(std::time::Duration::from_millis(300));
                blocked.store(!done.load(Ordering::SeqCst), Ordering::SeqCst);
            });
        }
        let change = desktop
            .add_to_playlist_checked(id, &[yt(2)], AddMode::All)
            .unwrap();
        writer.join().unwrap();
        assert!(
            blocked.load(Ordering::SeqCst),
            "the LAN write waited for the desktop transaction"
        );
        assert_eq!(ids(&change.before), [yt(1).id]);
        assert_eq!(
            ids(&change.after),
            [yt(1).id, yt(2).id],
            "C is not in the step"
        );
        let now = desktop.playlist_entries(id).unwrap();
        assert_eq!(ids(&now), [yt(1).id, yt(2).id, yt(3).id]);
        // Undo (as the desktop history does it) is refused instead of taking C out too.
        assert!(
            desktop
                .replace_playlist_entries_checked(id, &change.after, &change.before)
                .is_err()
        );
        assert_eq!(ids(&desktop.playlist_entries(id).unwrap()), ids(&now));
    }

    /// Moves and history restores of a long list stay linear (no nested scans under the lock).
    #[test]
    fn long_list_moves_and_restores_finish_quickly() {
        let s = Store::open_in_memory().unwrap();
        with_device(&s);
        let tracks: Vec<Track> = (0..40_000).map(yt).collect();
        let id = s
            .create_playlist_with_tracks("Uzun", None, &tracks)
            .unwrap();
        let list = public_id(&s, id);
        let entries = s.playlist_entries(id).unwrap();
        let started = std::time::Instant::now();
        // End to end: every row changes its position.
        phone(
            &s,
            1,
            json!({"kind":"entry_move","playlist_id":list,"entry_uid":entries[39_999].entry_uid,"anchor":{"pos":"start"}}),
        );
        let moved = s.playlist_entries(id).unwrap();
        assert_eq!(moved[0].track.id, yt(39_999).id);
        let rows: Vec<EntryRef> = moved[..20_000]
            .iter()
            .filter_map(PlaylistEntry::entry_ref)
            .collect();
        let change = s.move_playlist_rows(id, &rows, false).unwrap();
        assert_eq!(change.after[0].track.id, moved[20_000].track.id);
        // History restore of the whole list (gone-set check and reinsert).
        s.replace_playlist_entries_checked(id, &change.after, &change.before)
            .unwrap();
        assert_eq!(ids(&s.playlist_entries(id).unwrap()), ids(&moved));
        // Measured in a debug build: about 2.5 s here, 18 s with the old nested scans.
        // GitHub's shared runners are about four times slower (10.2 s measured there).
        let limit = if std::env::var_os("CI").is_some() {
            40
        } else {
            10
        };
        let took = started.elapsed();
        assert!(
            took < std::time::Duration::from_secs(limit),
            "took {took:?}"
        );
    }
}
