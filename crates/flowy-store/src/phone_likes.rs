//! A heart tap on the phone: the decision where it goes and every write it needs, in one
//! transaction.
//!
//! A phone paired with a computer writes a like only into that computer's outbox (it shows from
//! there); without one, or for a song the computer cannot take, it is the phone's own. An unlike
//! goes wherever the like is or may be. The account home is read inside the transaction that
//! writes: a pairing that changes in the same moment can neither lose the tap nor send it to the
//! wrong computer.

use std::collections::{HashMap, HashSet};

use flowy_plugin_api::Track;
use rusqlite::{OptionalExtension, params};

use crate::Store;
use crate::lan_outbox::{
    EnqueueError, LikesRead, enqueue_ops_in, hide_like_in, may_have_like_in, shows_like_in,
    song_key, told_likes_in, yt_track,
};
use crate::library_ops::{LibraryOp, OpTrack};

/// A paired computer, as far as one song is concerned.
#[derive(Debug, Clone)]
pub struct PhoneHost {
    pub host_id: String,
    /// It said it takes library ops.
    pub takes_ops: bool,
    /// The song as this computer's account would hold it; `None` when it cannot.
    pub song: Option<OpTrack>,
}

/// What a tap did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LikeOutcome {
    /// It already was that way.
    Unchanged,
    /// The phone's own like changed, nothing else.
    Local,
    /// Queued for the computer.
    Account,
    /// Both: an unlike of a song liked in both places.
    AccountAndLocal,
    /// Only a computer that is not the account has it: it can be removed there only.
    OtherComputer,
    /// Not written.
    Refused(EnqueueError),
}

impl LikeOutcome {
    /// The phone's own likes changed.
    pub fn local_changed(self) -> bool {
        matches!(self, LikeOutcome::Local | LikeOutcome::AccountAndLocal)
    }
}

impl Store {
    /// Whether the phone shows the song as liked: its own like, or any computer's.
    pub fn phone_heart(&self, track: &Track, hosts: &[PhoneHost]) -> anyhow::Result<bool> {
        let conn = self.conn();
        Ok(liked_in(&conn, track)? || shown_in(&conn, hosts)?)
    }

    /// Makes the song liked or not on this phone. `hosts`: every paired computer.
    pub fn phone_set_like(
        &self,
        track: &Track,
        want: bool,
        hosts: &[PhoneHost],
    ) -> anyhow::Result<LikeOutcome> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let local = liked_in(&tx, track)?;
        if want == (local || shown_in(&tx, hosts)?) {
            return Ok(LikeOutcome::Unchanged);
        }
        let target = target_in(&tx, hosts)?;
        let mut told: Option<&str> = None;
        let outcome = if want {
            let outcome = match target {
                Some((host, song, provisional)) => {
                    let op = LibraryOp::LikeSet {
                        track: song.clone(),
                    };
                    if let Err(e) =
                        enqueue_ops_in(&tx, &host.host_id, vec![op], now, 0, provisional)?
                    {
                        return Ok(LikeOutcome::Refused(e));
                    }
                    LikeOutcome::Account
                }
                None => {
                    crate::library::like_in(&tx, track, now)?;
                    LikeOutcome::Local
                }
            };
            // A new like may be downloaded by itself again.
            tx.execute(
                "DELETE FROM auto_download_skipped WHERE provider = ?1 AND track_id = ?2",
                params![track.provider, track.id],
            )?;
            outcome
        } else {
            if let Some((host, song, provisional)) = target
                && may_have_like_in(&tx, &host.host_id, &song_key(&song.key()))?
            {
                let op = LibraryOp::LikeUnset { track: song.key() };
                if let Err(e) = enqueue_ops_in(&tx, &host.host_id, vec![op], now, 0, provisional)? {
                    return Ok(LikeOutcome::Refused(e));
                }
                told = Some(&host.host_id);
            }
            if !local && told.is_none() {
                return Ok(LikeOutcome::OtherComputer);
            }
            if local {
                crate::library::unlike_in(&tx, &track.provider, &track.id)?;
            }
            // The song goes from this phone: what another computer shows, or shows later, of a
            // like it was once sent must not bring it back.
            for h in hosts {
                if let Some(song) = &h.song
                    && told != Some(h.host_id.as_str())
                {
                    hide_like_in(&tx, &h.host_id, &song_key(&song.key()), now)?;
                }
            }
            match (told, local) {
                (Some(_), true) => LikeOutcome::AccountAndLocal,
                (Some(_), false) => LikeOutcome::Account,
                (None, _) => LikeOutcome::Local,
            }
        };
        tx.commit()?;
        drop(conn);
        if outcome.local_changed() {
            self.invalidate_taste();
        }
        Ok(outcome)
    }
}

// ----- temp.computer_likes -----
//
// The songs the phone shows as liked because a computer has them, or gets them: what a query about
// "the liked songs" has to look at besides `liked`. Private to the connection. Only YouTube Music
// songs (a computer's own files are kept offline in their own way). `own`: liked on this phone, the
// computer only keeps it. Brought up to date only when something it is made from changed, and only
// when somebody asks; a desktop never does.

/// What the table is made of, read at one moment.
struct ComputerLikes {
    made_from: String,
    hosts: Vec<LikesRead>,
    told: HashSet<(String, String)>,
    /// The table as it is: song -> (json, own).
    old: HashMap<String, (String, bool)>,
}

/// The rows to write: most changes are about one song of a long list.
struct Changes {
    made_from: String,
    put: Vec<(Track, String, bool)>,
    gone: Vec<String>,
}

impl ComputerLikes {
    /// `None`: the table is up to date.
    fn read(conn: &rusqlite::Connection) -> anyhow::Result<Option<ComputerLikes>> {
        let made_from = made_from_in(conn)?;
        let before: Option<String> = conn
            .query_row("SELECT made_from FROM computer_likes_state", [], |r| {
                r.get(0)
            })
            .optional()?;
        if before.as_ref() == Some(&made_from) {
            return Ok(None);
        }
        let hosts: Vec<String> = conn
            .prepare("SELECT host_id FROM lan_hosts ORDER BY host_id")?
            .query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        Ok(Some(ComputerLikes {
            made_from,
            hosts: hosts
                .iter()
                .map(|h| LikesRead::of(conn, h))
                .collect::<Result<_, _>>()?,
            told: told_likes_in(conn)?,
            old: conn
                .prepare("SELECT id, json, own FROM computer_likes")?
                .query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?
                .collect::<Result<_, _>>()?,
        }))
    }

    /// The long part, without a connection.
    fn changes(mut self) -> anyhow::Result<Changes> {
        let mut seen = HashSet::new();
        let mut put = Vec::new();
        for json in self
            .hosts
            .into_iter()
            .flat_map(|h| h.fold(Store::MAX_MIRROR_LIKES))
        {
            let Some(track) = yt_track(&json) else {
                continue;
            };
            if !seen.insert(track.id.clone()) {
                continue;
            }
            let json = serde_json::to_string(&track)?;
            let own = self
                .told
                .contains(&(track.provider.clone(), track.id.clone()));
            if self.old.remove(&track.id).as_ref() != Some(&(json.clone(), own)) {
                put.push((track, json, own));
            }
        }
        Ok(Changes {
            made_from: self.made_from,
            put,
            gone: self.old.into_keys().collect(),
        })
    }
}

impl Changes {
    /// Writes at most `max` rows; true once the table is complete. Until then it has no state, so
    /// nobody takes it for up to date.
    fn write(&mut self, conn: &rusqlite::Connection, max: usize) -> anyhow::Result<bool> {
        conn.execute("DELETE FROM computer_likes_state", [])?;
        let mut gone = conn.prepare("DELETE FROM computer_likes WHERE id = ?1")?;
        for id in self.gone.drain(..self.gone.len().min(max)) {
            gone.execute([id])?;
        }
        let last: i64 = conn.query_row(
            "SELECT COALESCE(MAX(place), 0) FROM computer_likes",
            [],
            |r| r.get(0),
        )?;
        let mut put = conn.prepare(
            "INSERT INTO computer_likes (provider, id, json, own, place)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT DO UPDATE SET json = excluded.json, own = excluded.own",
        )?;
        for (place, (track, json, own)) in
            (last + 1..).zip(self.put.drain(..self.put.len().min(max)))
        {
            put.execute(params![track.provider, track.id, json, own, place])?;
        }
        if !self.gone.is_empty() || !self.put.is_empty() {
            return Ok(false);
        }
        conn.execute(
            "INSERT INTO computer_likes_state (made_from) VALUES (?1)",
            [&self.made_from],
        )?;
        Ok(true)
    }
}

/// Changes whenever one of the things the table is made from does.
fn made_from_in(conn: &rusqlite::Connection) -> anyhow::Result<String> {
    Ok(conn.query_row(
        "SELECT COALESCE((SELECT group_concat(host_id || ' ' || COALESCE(active_snapshot, 0) || ' '
                              || account_home || ' ' || device_applied_seq) FROM lan_hosts), '')
             || '/' || COALESCE((SELECT group_concat(seq || state || op_id
                              || COALESCE(acked_host_seq, '')) FROM lan_outbox
                              WHERE kind IN ('like_set', 'like_unset')), '')
             || '/' || COALESCE((SELECT group_concat(host_id || provider || song_id || hidden)
                              FROM lan_like_notes), '')
             || '/' || COALESCE((SELECT group_concat(peer) FROM sync_peer WHERE merged = 1), '')",
        [],
        |r| r.get(0),
    )?)
}

fn make_tables(conn: &rusqlite::Connection) -> anyhow::Result<()> {
    Ok(conn.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS computer_likes (
             provider TEXT NOT NULL, id TEXT NOT NULL, json TEXT NOT NULL, place INTEGER NOT NULL,
             own INTEGER NOT NULL, PRIMARY KEY (provider, id)) WITHOUT ROWID;
         CREATE TEMP TABLE IF NOT EXISTS computer_likes_state (made_from TEXT NOT NULL);",
    )?)
}

/// Brings the table up to date on a connection the caller holds. Prefer
/// [`Store::conn_with_computer_likes`]: this one keeps everybody waiting while it computes.
pub(crate) fn computer_likes_ready(conn: &rusqlite::Connection, phone: bool) -> anyhow::Result<()> {
    make_tables(conn)?;
    if phone && let Some(read) = ComputerLikes::read(conn)? {
        read.changes()?.write(conn, usize::MAX)?;
    }
    Ok(())
}

impl Store {
    /// The connection, with `temp.computer_likes` up to date if `wanted` (else the table is only
    /// there: the query must not count on it). What takes long happens while others may use the
    /// connection.
    pub(crate) fn conn_with_computer_likes(
        &self,
        wanted: bool,
    ) -> anyhow::Result<std::sync::MutexGuard<'_, rusqlite::Connection>> {
        let conn = self.conn();
        make_tables(&conn)?;
        if !self.phone || !wanted {
            return Ok(conn);
        }
        let Some(read) = ComputerLikes::read(&conn)? else {
            return Ok(conn);
        };
        drop(conn);
        let mut changes = read.changes()?;
        loop {
            let conn = self.conn();
            // (Written by somebody else meanwhile, from the same things: the same rows again.)
            if made_from_in(&conn)? != changes.made_from {
                computer_likes_ready(&conn, true)?;
                return Ok(conn);
            }
            if changes.write(&conn, 1000)? {
                return Ok(conn);
            }
            // Whoever waits for the connection gets it between two parts of a long list.
            drop(conn);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
}

fn liked_in(conn: &rusqlite::Connection, track: &Track) -> anyhow::Result<bool> {
    Ok(conn
        .query_row(
            "SELECT 1 FROM liked WHERE provider = ?1 AND id = ?2",
            params![track.provider, track.id],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

fn shown_in(conn: &rusqlite::Connection, hosts: &[PhoneHost]) -> anyhow::Result<bool> {
    for h in hosts {
        if let Some(song) = &h.song
            && shows_like_in(conn, &h.host_id, &song_key(&song.key()))?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The computer a tap goes to, and whether it only becomes the account home with it: the home
/// when it proved to be the account or said it takes ops; without a home the computer reached
/// last that said so.
fn target_in<'a>(
    conn: &rusqlite::Connection,
    hosts: &'a [PhoneHost],
) -> anyhow::Result<Option<(&'a PhoneHost, &'a OpTrack, bool)>> {
    let home: Option<(String, bool)> = conn
        .query_row(
            "SELECT host_id, mirror_scope = 'account' FROM lan_hosts WHERE account_home = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    // Record sync carries the likes of this home: a tap is the phone's own like (`sync`).
    if let Some((id, _)) = &home
        && crate::sync::like_records_in(conn, id)?
    {
        return Ok(None);
    }
    let (host, provisional) = match home {
        Some((id, proven)) => (
            hosts
                .iter()
                .find(|h| h.host_id == id && (proven || h.takes_ops)),
            false,
        ),
        None => {
            let ids: Vec<String> = conn
                .prepare(
                    "SELECT host_id FROM lan_hosts WHERE refreshed_at IS NOT NULL
                     ORDER BY refreshed_at DESC, host_id DESC",
                )?
                .query_map([], |r| r.get(0))?
                .collect::<Result<_, _>>()?;
            (
                ids.iter()
                    .find_map(|id| hosts.iter().find(|h| h.host_id == *id && h.takes_ops)),
                true,
            )
        }
    };
    Ok(host.and_then(|h| h.song.as_ref().map(|s| (h, s, provisional))))
}

#[cfg(test)]
mod tests;
