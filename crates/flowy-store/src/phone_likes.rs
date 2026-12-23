//! A heart tap on the phone: the decision where it goes and every write it needs, in one
//! transaction.
//!
//! A phone paired with a computer writes a like only into that computer's outbox (it shows from
//! there); without one, or for a song the computer cannot take, it is the phone's own. An unlike
//! goes wherever the like is or may be. The account home is read inside the transaction that
//! writes: a pairing that changes in the same moment can neither lose the tap nor send it to the
//! wrong computer.

use flowy_plugin_api::Track;
use rusqlite::{OptionalExtension, params};

use crate::Store;
use crate::lan_outbox::{
    EnqueueError, effective_likes_in, enqueue_ops_in, hide_like_in, may_have_like_in,
    shows_like_in, song_key, yt_track,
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

/// Fills `temp.computer_likes` (private to this connection) with the songs the phone shows as
/// liked because a computer has them, or gets them: what a query about "the liked songs" has to
/// look at besides `liked`. Only YouTube Music songs (a computer's own files are kept offline in
/// their own way). Rebuilt only when something it is made from changed. On a desktop it stays
/// empty: there only the own likes count.
pub(crate) fn computer_likes_ready(conn: &rusqlite::Connection, phone: bool) -> anyhow::Result<()> {
    conn.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS computer_likes (
             provider TEXT NOT NULL, id TEXT NOT NULL, json TEXT NOT NULL, place INTEGER NOT NULL,
             PRIMARY KEY (provider, id)) WITHOUT ROWID;
         CREATE TEMP TABLE IF NOT EXISTS computer_likes_state (made_from TEXT NOT NULL);",
    )?;
    if !phone {
        return Ok(());
    }
    let made_from: String = conn.query_row(
        "SELECT COALESCE((SELECT group_concat(host_id || ' ' || COALESCE(active_snapshot, 0) || ' '
                              || account_home || ' ' || device_applied_seq) FROM lan_hosts), '')
             || '/' || COALESCE((SELECT group_concat(seq || state || op_id
                              || COALESCE(acked_host_seq, '')) FROM lan_outbox
                              WHERE kind IN ('like_set', 'like_unset')), '')
             || '/' || COALESCE((SELECT group_concat(host_id || provider || song_id)
                              FROM lan_like_notes WHERE hidden = 1), '')",
        [],
        |r| r.get(0),
    )?;
    let before: Option<String> = conn
        .query_row("SELECT made_from FROM computer_likes_state", [], |r| {
            r.get(0)
        })
        .optional()?;
    if before.as_ref() == Some(&made_from) {
        return Ok(());
    }
    let hosts: Vec<String> = conn
        .prepare("SELECT host_id FROM lan_hosts ORDER BY host_id")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    conn.execute_batch("DELETE FROM computer_likes; DELETE FROM computer_likes_state;")?;
    let mut place = 0i64;
    for host in hosts {
        for json in effective_likes_in(conn, &host, Store::MAX_MIRROR_LIKES)? {
            let Some(track) = yt_track(&json) else {
                continue;
            };
            place += 1;
            conn.prepare_cached(
                "INSERT OR IGNORE INTO computer_likes (provider, id, json, place)
                 VALUES (?1, ?2, ?3, ?4)",
            )?
            .execute(params![
                track.provider,
                track.id,
                serde_json::to_string(&track)?,
                place
            ])?;
        }
    }
    conn.execute(
        "INSERT INTO computer_likes_state (made_from) VALUES (?1)",
        [&made_from],
    )?;
    Ok(())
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
