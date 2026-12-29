//! Shared account ("ortak hesap"), phone side: the durable outbox of edits the computer has not
//! confirmed yet, and the optimistic overlay that makes them visible meanwhile.
//!
//! The phone's copy of the account (the mirror) is only ever replaced by what the computer
//! says. What the user did meanwhile lives in `lan_outbox` and is folded over the mirror when it
//! is read ("effective view"): a like, a removed entry or an added entry shows at once, stays
//! while the op is waiting, sending, paused or acknowledged but not yet part of a mirror the
//! host reported as containing it (`acked_host_seq > device_applied_seq`), and disappears the
//! moment a mirror that includes it arrives, so nothing flickers.
//!
//! State machine of one op: `pending -> sending -> acked` (then deleted once the mirror
//! includes it), `sending -> pending` (network trouble, with backoff), `pending/sending ->
//! paused` (the computer refused for a reason the user can fix: edits turned off, no space; a
//! paused op stays visible in the overlay and resumes by itself when the reason is gone),
//! `-> failed` (permanently rejected, or too many tries).

use std::collections::HashSet;

use anyhow::bail;
use flowy_plugin_api::{AlbumRef, ArtistRef, Thumbnail, Track};
use rusqlite::{OptionalExtension, params};

use crate::Store;
use crate::lan::{LanEntry, MirrorPlaylist};

/// True when `results` answers exactly the ops of `sent`: one result per sent op, every op id
/// once, and no id that was not sent. Anything else is a broken or forged reply.
pub fn ops_reply_matches(sent: &[String], results: &[OpResult]) -> bool {
    let wanted: std::collections::HashSet<&str> = sent.iter().map(String::as_str).collect();
    if wanted.len() != sent.len() || results.len() != sent.len() {
        return false;
    }
    let mut seen = std::collections::HashSet::with_capacity(results.len());
    results
        .iter()
        .all(|r| wanted.contains(r.op_id.as_str()) && seen.insert(r.op_id.as_str()))
}

/// [`ops_reply_matches`], and the numbers make sense: no negative counter, and an op the host
/// says it holds carries the place it has in the host's log (without one the op could never
/// leave the overlay; one past the host's own counter would stay in it for good).
pub fn ops_reply_valid(
    sent: &[String],
    results: &[OpResult],
    device_applied_seq: i64,
    account_revision: i64,
) -> bool {
    ops_reply_matches(sent, results)
        && device_applied_seq >= 0
        && account_revision >= 0
        && results.iter().all(|r| match r.status {
            OpStatus::Applied | OpStatus::AlreadyApplied => {
                r.host_seq.is_some_and(|s| s > 0 && s <= device_applied_seq)
            }
            _ => r.host_seq.is_none_or(|s| s >= 0 && s <= device_applied_seq),
        })
}

/// Whether a library generation the host sent may be stored: short, printable, or empty (a host
/// that has none).
pub fn library_gen_valid(generation: &str) -> bool {
    generation.len() <= 64 && generation.bytes().all(|b| b.is_ascii_graphic())
}

fn require_gen(generation: &str) -> anyhow::Result<()> {
    if !library_gen_valid(generation) {
        bail!("kitaplık kuşağı geçersiz");
    }
    Ok(())
}

/// A code or reason the host sent, as it is stored: short and without control characters.
fn stored_code(s: &str) -> String {
    crate::text::safe_text(s, 64)
}
use crate::library_ops::{LibraryOp, OpResult, OpStatus, OpTrack, OpTrackKey, RawOp};

pub const MAX_OUTBOX_OPS: usize = 2_000;
pub const MAX_OUTBOX_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_SINGLE_OP_BYTES: usize = 64 * 1024;
/// Seconds before ops the computer held back (its backup space is full) are tried again.
pub const QUOTA_RETRY_SECS: i64 = 60;
/// Seconds a list deletion waits on the phone before it is sent (the undo window).
pub const DELETE_UNDO_SECS: i64 = 10;
/// Seconds to wait before the n-th retry of a batch that did not get through.
pub const BACKOFF_SECS: [i64; 5] = [2, 5, 15, 30, 60];
/// Tries after which an op that keeps failing for a protocol reason is given up.
pub const MAX_ATTEMPTS: i64 = 8;
/// How long a given-up op may still be tried again. Until then the computer keeps its log for it
/// ([`Store::lan_outbox_has_unconfirmed_sent`]); afterwards it is a plain failure.
pub const GIVEN_UP_KEEP_MS: i64 = 7 * 86_400_000;
/// `last_error` of the ops a computer had waiting when it stopped being the account home: they
/// are never sent to it any more, and count as failed until the computer is forgotten.
const HOME_CHANGED: &str = "home_changed";
/// The rows that count over a mirror (`o` the row, `h` its host): what still goes to the account
/// home, or went and is not in its list yet.
const OVERLAY: &str = "h.account_home = 1
      AND (o.state IN ('pending', 'sending', 'paused')
           OR (o.state = 'acked'
               AND (o.acked_host_seq IS NULL OR o.acked_host_seq > h.device_applied_seq)))";
/// Seconds after which the computer's list is believed over the note that a like was sent to it.
const NOTE_KEEP_SECS: i64 = 86_400;
/// Notes kept per computer.
const MAX_NOTES: i64 = 20_000;
const ACCOUNT_SETTING_CLIENT_SECRET: &str = "lan.client_secret";

/// How this phone relates to one host's account.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LanHostSync {
    /// This host is the account home: likes and list edits go to it.
    pub account_home: bool,
    /// `"published"` (read-only view of what the host shares) or `"account"`.
    pub mirror_scope: String,
    /// Highest op sequence the host reported as applied, as of the active mirror.
    pub device_applied_seq: i64,
    /// Highest host sequence an `ops` answer confirmed.
    pub confirmed_seq: i64,
    pub library_gen: String,
}

/// One row of the outbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboxOp {
    pub seq: i64,
    pub op_id: String,
    pub kind: String,
    pub raw: RawOp,
    pub state: String,
    pub attempts: i64,
    pub acked_host_seq: Option<i64>,
    pub last_error: Option<String>,
}

/// Why an op could not be queued.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnqueueError {
    /// The outbox holds as many ops (or bytes) as it may.
    Full,
    /// One op is bigger than the limit.
    TooLarge,
    /// This host is not the account home.
    NotAccountHome,
}

impl std::fmt::Display for EnqueueError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            EnqueueError::Full => "bekleyen değişiklik kuyruğu dolu",
            EnqueueError::TooLarge => "değişiklik çok büyük",
            EnqueueError::NotAccountHome => "bu bilgisayar ortak hesap değil",
        })
    }
}

impl std::error::Error for EnqueueError {}

/// Counts for the "waiting / failed" indicator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct OutboxSummary {
    pub waiting: usize,
    pub paused: usize,
    pub failed: usize,
    /// At least one failed op was refused because the computer's list is full.
    pub failed_quota: bool,
    /// At least one list deletion was refused because the list is too big for the computer's
    /// backup of deleted lists.
    pub failed_too_large: bool,
}

/// An entry of the effective view of a mirrored playlist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveEntry {
    pub uid: Option<String>,
    pub json: String,
    /// Still only on this phone (the computer has not confirmed it yet).
    pub pending: bool,
}

fn key_of_entry(json: &str) -> Option<(String, String)> {
    match serde_json::from_str::<LanEntry>(json).ok()? {
        LanEntry::Local { track_id } => Some(("local".into(), track_id)),
        LanEntry::Ref { provider, id, .. } => Some((provider, id)),
    }
}

pub(crate) fn song_key(k: &OpTrackKey) -> SongKey {
    match k {
        OpTrackKey::Ytmusic { id } => ("ytmusic".into(), id.clone()),
        OpTrackKey::HostLocal { track_id } => ("local".into(), track_id.clone()),
    }
}

fn entry_of_op_track(t: &OpTrack) -> LanEntry {
    match t {
        OpTrack::Ytmusic {
            id,
            title,
            artists,
            album,
            duration_ms,
        } => LanEntry::Ref {
            provider: "ytmusic".into(),
            id: id.clone(),
            title: title.clone(),
            artists: artists.clone(),
            album: album.clone(),
            duration_ms: *duration_ms,
        },
        OpTrack::HostLocal { track_id } => LanEntry::Local {
            track_id: track_id.clone(),
        },
    }
}

/// Backoff before the next try after `attempts` failures.
pub fn backoff_secs(attempts: i64) -> i64 {
    let i = usize::try_from(attempts.max(1) - 1).unwrap_or(0);
    BACKOFF_SECS[i.min(BACKOFF_SECS.len() - 1)]
}

impl Store {
    // ----- identity and per-host sync state -----

    /// This phone's secret (random, created on first use, kept in its own setting). It never
    /// leaves the phone; hosts only see [`Store::lan_client_id`], derived per host. It is NOT
    /// derived from, or equal to, any identity an older version sent to hosts.
    fn lan_client_secret(&self) -> anyhow::Result<String> {
        let valid = |s: &str| s.len() >= 64 && s.bytes().all(|b| b.is_ascii_hexdigit());
        if let Some(s) = self.get::<String>(ACCOUNT_SETTING_CLIENT_SECRET)
            && valid(&s)
        {
            return Ok(s);
        }
        let fresh: String = {
            let conn = self.conn();
            let a: String =
                conn.query_row("SELECT lower(hex(randomblob(32)))", [], |r| r.get(0))?;
            a
        };
        // First writer wins (two threads never end with different secrets).
        self.conn().execute(
            "INSERT OR IGNORE INTO settings (key, value) VALUES (?1, ?2)",
            params![
                ACCOUNT_SETTING_CLIENT_SECRET,
                serde_json::to_string(&fresh)?
            ],
        )?;
        self.get::<String>(ACCOUNT_SETTING_CLIENT_SECRET)
            .filter(|s| valid(s))
            .ok_or_else(|| anyhow::anyhow!("telefon kimliği yazılamadı"))
    }

    /// This phone's identity toward one host: a different, unguessable value per host, so a
    /// host (or a device it knows) can neither learn the identity used elsewhere nor bind it
    /// ahead of time.
    pub fn lan_client_id(&self, host_id: &str) -> anyhow::Result<String> {
        use sha2::{Digest, Sha256};
        let secret = self.lan_client_secret()?;
        let mut h = Sha256::new();
        h.update(b"flowy-client-id-v2");
        h.update(secret.as_bytes());
        h.update([0u8]);
        h.update(host_id.as_bytes());
        let d = h.finalize();
        let hex: String = d.iter().take(16).map(|b| format!("{b:02x}")).collect();
        Ok(format!(
            "{}-{}-4{}-8{}-{}",
            &hex[0..8],
            &hex[8..12],
            &hex[13..16],
            &hex[17..20],
            &hex[20..32]
        ))
    }

    /// What the host said it can do (`hello.caps`), as of the last hello. Empty before the
    /// first hello: nothing newer than the first account ops is assumed.
    pub fn lan_host_caps(&self, host_id: &str) -> Vec<String> {
        self.get::<Vec<String>>(&format!("lan.caps.{host_id}"))
            .unwrap_or_default()
    }

    pub fn lan_host_caps_put(&self, host_id: &str, caps: &[String]) {
        let key = format!("lan.caps.{host_id}");
        if self.get::<Vec<String>>(&key).as_deref() != Some(caps) {
            let _ = self.set(&key, &caps.to_vec());
        }
    }

    pub fn lan_host_sync(&self, host_id: &str) -> anyhow::Result<Option<LanHostSync>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT account_home, mirror_scope, device_applied_seq, confirmed_seq, library_gen
                 FROM lan_hosts WHERE host_id = ?1",
                [host_id],
                |r| {
                    Ok(LanHostSync {
                        account_home: r.get::<_, i64>(0)? != 0,
                        mirror_scope: r.get(1)?,
                        device_applied_seq: r.get(2)?,
                        confirmed_seq: r.get(3)?,
                        library_gen: r.get(4)?,
                    })
                },
            )
            .optional()?)
    }

    /// The host that is this phone's account home, if any.
    pub fn lan_account_home(&self) -> anyhow::Result<Option<String>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT host_id FROM lan_hosts WHERE account_home = 1 LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Makes `host_id` the account home (the previous one, if any, stops being it) and its
    /// mirror an account mirror. Nothing of the existing mirror is deleted: the next refresh
    /// replaces it.
    pub fn lan_set_account_home(&self, host_id: &str) -> anyhow::Result<()> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let old: Option<String> = tx
            .query_row(
                "SELECT host_id FROM lan_hosts WHERE account_home = 1 AND host_id != ?1",
                [host_id],
                |r| r.get(0),
            )
            .optional()?;
        let kept = match &old {
            Some(old) => {
                crate::sync::leave_in(&tx, old)?;
                retire_home_ops_in(&tx, old, now)?
            }
            None => 0,
        };
        tx.execute(
            "UPDATE lan_hosts SET account_home = 0 WHERE account_home = 1 AND host_id != ?1",
            [host_id],
        )?;
        let n = tx.execute(
            "UPDATE lan_hosts SET account_home = 1 WHERE host_id = ?1",
            [host_id],
        )?;
        if n == 0 {
            bail!("eşleşmiş cihaz bulunamadı");
        }
        tx.commit()?;
        drop(conn);
        if kept > 0 {
            self.invalidate_taste();
        }
        Ok(())
    }

    /// Hands the account home from `old` to `new` only while `old` is still unproven (its mirror
    /// never became an account mirror) and has no active ops: check and write happen in one
    /// transaction, so an op queued meanwhile can never be stranded. False when nothing moved.
    pub fn lan_set_account_home_if_unproven(&self, new: &str, old: &str) -> anyhow::Result<bool> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let free: bool = tx
            .query_row(
                "SELECT 1 FROM lan_hosts h WHERE h.host_id = ?1 AND h.account_home = 1
                   AND h.mirror_scope != 'account'
                   AND NOT EXISTS (SELECT 1 FROM lan_outbox o WHERE o.host_id = h.host_id
                                   AND o.state IN ('pending', 'sending', 'paused'))",
                [old],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if !free {
            return Ok(false);
        }
        tx.execute(
            "UPDATE lan_hosts SET account_home = 0 WHERE host_id = ?1",
            [old],
        )?;
        let n = tx.execute(
            "UPDATE lan_hosts SET account_home = 1 WHERE host_id = ?1",
            [new],
        )?;
        if n == 0 {
            return Ok(false);
        }
        // Ops the old home gave up on after too many tries could still be tried again: not there.
        crate::sync::leave_in(&tx, old)?;
        let kept = retire_home_ops_in(&tx, old, now)?;
        tx.commit()?;
        drop(conn);
        if kept > 0 {
            self.invalidate_taste();
        }
        Ok(true)
    }

    /// How many ops the owner may drop for `host_id` (0 unless it is an unproven account home).
    pub fn lan_outbox_discardable(&self, host_id: &str) -> usize {
        discardable_in(&self.conn(), host_id).map_or(0, |v| v.len())
    }

    /// True while `host_id` is an account home that never proved it and ops wait for it that the
    /// owner may drop to let another computer take over.
    pub fn lan_outbox_stranded(&self, host_id: &str) -> bool {
        self.lan_outbox_discardable(host_id) > 0
    }

    /// Drops [`Store::lan_outbox_discardable`] ops (explicit owner action); returns how many.
    /// A like among them becomes an ordinary like of this phone in the same transaction: the
    /// user liked the song, only the computer will not hear of it.
    pub fn lan_outbox_discard_unsent(&self, host_id: &str) -> anyhow::Result<usize> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let leaving = discardable_in(&tx, host_id)?;
        let rows = like_rows_in(&tx, host_id)?;
        let kept = keep_last_likes_in(&tx, host_id, &rows, &leaving, now)?.len();
        for seq in &leaving {
            if let Some(r) = rows
                .iter()
                .find(|r| r.seq == *seq && r.set.is_none() && is_last_word(&rows, r))
            {
                hide_in(&tx, host_id, &r.key, now)?;
            }
            delete_in(&tx, *seq)?;
        }
        drop_superseded_in(&tx, host_id)?;
        tx.commit()?;
        drop(conn);
        if kept > 0 {
            self.invalidate_taste();
        }
        Ok(leaving.len())
    }

    /// Makes `host_id` the account home only while none exists: one conditional statement, so
    /// two paths racing to set the first home cannot drop each other's. False when another
    /// home already exists (the caller re-reads it).
    pub fn lan_set_account_home_if_none(&self, host_id: &str) -> anyhow::Result<bool> {
        Ok(self.conn().execute(
            "UPDATE lan_hosts SET account_home = 1 WHERE host_id = ?1
               AND NOT EXISTS (SELECT 1 FROM lan_hosts WHERE account_home = 1)",
            [host_id],
        )? > 0)
    }

    /// Back to the read-only view (the host no longer lets this phone edit). The account
    /// mirror stays readable; pending ops are paused by the caller.
    pub fn lan_set_mirror_scope(&self, host_id: &str, scope: &str) -> anyhow::Result<()> {
        if !matches!(scope, "published" | "account") {
            bail!("geçersiz kapsam");
        }
        self.conn().execute(
            "UPDATE lan_hosts SET mirror_scope = ?1 WHERE host_id = ?2",
            params![scope, host_id],
        )?;
        Ok(())
    }

    /// Activates a staged account snapshot: the mirror is replaced, the host's applied sequence
    /// and generation are recorded, and everything of the outbox the new mirror already includes
    /// is dropped, all in one transaction (readers see the old effective view or the new one).
    /// A different generation (or an applied sequence that went backwards) means the host's
    /// account was reset: acknowledged ops go back to pending and are sent again.
    pub fn lan_account_activate(
        &self,
        host_id: &str,
        snapshot: i64,
        revision: i64,
        device_id: &str,
        device_applied_seq: i64,
        generation: &str,
    ) -> anyhow::Result<bool> {
        require_gen(generation)?;
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let row: Option<(i64, String, i64, String)> = tx
            .query_row(
                "SELECT next_snapshot, device_id, device_applied_seq, library_gen
                 FROM lan_hosts WHERE host_id = ?1",
                [host_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((next, current_device, old_applied, old_gen)) = row else {
            bail!("eşleşmiş cihaz bulunamadı");
        };
        if next != snapshot + 1 {
            bail!("yenileme başka bir yenilemeyle değiştirildi");
        }
        if current_device != device_id {
            bail!("eşleşme değişti; yenileme geçersiz");
        }
        let reset = (!old_gen.is_empty() && old_gen != generation)
            || (!old_gen.is_empty() && device_applied_seq < old_applied);
        if reset {
            reset_outbox_in(&tx, host_id)?;
        }
        tx.execute(
            "UPDATE lan_hosts SET active_snapshot = ?1, catalog_revision = ?2, refreshed_at = ?3,
                    stale = 0, device_applied_seq = ?4, library_gen = ?5,
                    confirmed_seq = CASE WHEN ?6 THEN 0 ELSE confirmed_seq END
             WHERE host_id = ?7",
            params![
                snapshot,
                revision,
                now,
                device_applied_seq,
                generation,
                reset,
                host_id
            ],
        )?;
        for table in crate::lan::MIRROR_TABLES {
            tx.execute(
                &format!("DELETE FROM {table} WHERE host_id = ?1 AND snapshot_id != ?2"),
                params![host_id, snapshot],
            )?;
        }
        // What the new mirror already contains leaves the overlay in this very transaction.
        let kept = drop_covered_in(&tx, host_id, device_applied_seq, now)?;
        forget_notes_in(&tx, host_id, true, now)?;
        crate::sync::drop_mirror_likes_in(&tx, host_id)?;
        tx.commit()?;
        drop(conn);
        if kept > 0 {
            self.invalidate_taste();
        }
        Ok(reset)
    }

    /// The host's `unchanged` answer still carries the applied sequence: record it and let what
    /// it covers leave the overlay. Returns true when the generation changed (acknowledged ops
    /// were sent back to pending).
    pub fn lan_account_rebase(
        &self,
        host_id: &str,
        device_applied_seq: i64,
        generation: &str,
    ) -> anyhow::Result<bool> {
        require_gen(generation)?;
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let row: Option<(i64, String)> = tx
            .query_row(
                "SELECT device_applied_seq, library_gen FROM lan_hosts WHERE host_id = ?1",
                [host_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((old_applied, old_gen)) = row else {
            bail!("eşleşmiş cihaz bulunamadı");
        };
        let reset =
            !old_gen.is_empty() && (old_gen != generation || device_applied_seq < old_applied);
        if reset {
            reset_outbox_in(&tx, host_id)?;
        }
        tx.execute(
            "UPDATE lan_hosts SET device_applied_seq = ?1, library_gen = ?2, stale = 0,
                    confirmed_seq = CASE WHEN ?3 THEN 0 ELSE confirmed_seq END
             WHERE host_id = ?4",
            params![device_applied_seq, generation, reset, host_id],
        )?;
        let kept = drop_covered_in(&tx, host_id, device_applied_seq, now)?;
        // The list the phone holds is confirmed as the computer's own.
        forget_notes_in(&tx, host_id, true, now)?;
        tx.commit()?;
        drop(conn);
        if kept > 0 {
            self.invalidate_taste();
        }
        Ok(reset)
    }

    // ----- the outbox -----

    pub fn lan_outbox_summary(&self, host_id: &str) -> anyhow::Result<OutboxSummary> {
        let conn = self.conn();
        let mut s = OutboxSummary::default();
        let mut stmt = conn.prepare(
            "SELECT state, COUNT(*) FROM lan_outbox
                 WHERE host_id = ?1 GROUP BY state",
        )?;
        let rows = stmt.query_map([host_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })?;
        for row in rows {
            let (state, n) = row?;
            let n = usize::try_from(n).unwrap_or(0);
            match state.as_str() {
                "pending" | "sending" => s.waiting += n,
                "paused" => s.paused += n,
                "failed" => s.failed += n,
                _ => {}
            }
        }
        s.failed_quota = s.failed > 0
            && conn
                .query_row(
                    "SELECT 1 FROM lan_outbox WHERE host_id = ?1 AND state = 'failed'
                       AND last_error = 'quota' LIMIT 1",
                    [host_id],
                    |_| Ok(()),
                )
                .optional()?
                .is_some();
        s.failed_too_large = s.failed > 0
            && conn
                .query_row(
                    "SELECT 1 FROM lan_outbox WHERE host_id = ?1 AND state = 'failed'
                       AND last_error = 'backup_too_large' LIMIT 1",
                    [host_id],
                    |_| Ok(()),
                )
                .optional()?
                .is_some();
        Ok(s)
    }

    /// Why the paused ops stopped (a reason that holds everything comes before a held backup quota), for the status line.
    pub fn lan_outbox_pause_reason(&self, host_id: &str) -> anyhow::Result<Option<String>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT last_error FROM lan_outbox WHERE host_id = ?1 AND state = 'paused'
                 ORDER BY (COALESCE(last_error, '') = 'backup_quota_full'), seq LIMIT 1",
                [host_id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten())
    }

    /// Every op of the host's outbox, oldest first (tests and the failed-ops list).
    pub fn lan_outbox_list(&self, host_id: &str) -> anyhow::Result<Vec<OutboxOp>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT seq, op_id, kind, payload_json, state, attempts, acked_host_seq, last_error
             FROM lan_outbox WHERE host_id = ?1 ORDER BY seq",
        )?;
        let rows = stmt
            .query_map([host_id], outbox_from_row)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows.into_iter().flatten().collect())
    }

    /// Queues ops for the account home. Opposite pending ops cancel each other out (a like and
    /// its unlike that never left the phone leave no trace; removing an entry that is still only
    /// an unsent add just takes it out of the add).
    pub fn lan_outbox_enqueue(
        &self,
        host_id: &str,
        ops: Vec<LibraryOp>,
    ) -> anyhow::Result<Result<Vec<String>, EnqueueError>> {
        self.lan_outbox_enqueue_after(host_id, ops, 0)
    }

    /// [`Store::lan_outbox_enqueue`] with the first send held back by `delay_secs` (the window
    /// in which a list deletion can still be taken back on the phone: after it left, only the
    /// computer's own backup can bring the list back).
    pub fn lan_outbox_enqueue_after(
        &self,
        host_id: &str,
        ops: Vec<LibraryOp>,
        delay_secs: i64,
    ) -> anyhow::Result<Result<Vec<String>, EnqueueError>> {
        self.enqueue_impl(host_id, ops, delay_secs, false)
    }

    /// [`Store::lan_outbox_enqueue`] that first makes `host_id` the (unproven) account home if
    /// none exists yet and the phone has reached it before: the conditional write and the first
    /// queue write are ONE transaction, so a refused or failed queue write leaves no home behind.
    pub fn lan_outbox_enqueue_provisional(
        &self,
        host_id: &str,
        ops: Vec<LibraryOp>,
    ) -> anyhow::Result<Result<Vec<String>, EnqueueError>> {
        self.enqueue_impl(host_id, ops, 0, true)
    }

    fn enqueue_impl(
        &self,
        host_id: &str,
        ops: Vec<LibraryOp>,
        delay_secs: i64,
        provisional: bool,
    ) -> anyhow::Result<Result<Vec<String>, EnqueueError>> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let done = enqueue_ops_in(&tx, host_id, ops, now, delay_secs, provisional)?;
        if done.is_ok() {
            tx.commit()?;
        }
        Ok(done)
    }

    /// Takes the next batch to send, strictly in order PER LIST: an op goes only when every
    /// earlier op of the same list (or, for likes, of the likes) has already left, so a create
    /// is never overtaken by its adds, a remove never by the add it removes. An earlier op that is
    /// not ready (backoff, undo window, paused for a full backup space) holds back only the ops
    /// of its own list; other lists and likes go on. Edits off / revoked / identity trouble hold
    /// everything. The ops taken become `sending` and are marked as sent once (from then on they
    /// are never folded into another op).
    pub fn lan_outbox_take_batch(
        &self,
        host_id: &str,
        max_ops: usize,
        max_bytes: usize,
    ) -> anyhow::Result<Vec<OutboxOp>> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        // Checked with the read of every batch: the home can change while an answer is on its way.
        let home: bool = tx
            .query_row(
                "SELECT account_home = 1 FROM lan_hosts WHERE host_id = ?1",
                [host_id],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(false);
        if !home {
            return Ok(Vec::new());
        }
        release_held_in(&tx, host_id, now)?;
        let blocked: bool = tx
            .query_row(
                "SELECT 1 FROM lan_outbox WHERE host_id = ?1 AND state = 'paused'
                   AND COALESCE(last_error, '') != 'backup_quota_full' LIMIT 1",
                [host_id],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if blocked {
            tx.commit()?;
            return Ok(Vec::new());
        }
        let mut out: Vec<OutboxOp> = Vec::new();
        let mut used = 0usize;
        {
            let mut stmt = tx.prepare(
                "SELECT seq, op_id, kind, payload_json, state, attempts, acked_host_seq, last_error,
                        next_retry_at, hold_until
                 FROM lan_outbox WHERE host_id = ?1 AND state IN ('pending', 'sending', 'paused')
                 ORDER BY seq",
            )?;
            let rows = stmt
                .query_map(params![host_id], |r| {
                    Ok((
                        outbox_from_row(r)?,
                        r.get::<_, i64>(8)?,
                        r.get::<_, i64>(9)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            let mut held_back: std::collections::HashSet<String> = std::collections::HashSet::new();
            for (op, retry_at, hold) in rows {
                let Some(op) = op else { continue };
                let key = chain_key(&op.raw.op);
                let ready = op.state == "pending" && retry_at <= now && hold <= now;
                if !ready || held_back.contains(&key) {
                    held_back.insert(key);
                    continue;
                }
                if out.len() >= max_ops {
                    break;
                }
                let len = serde_json::to_string(&op.raw).map_or(0, |s| s.len());
                if !out.is_empty() && used + len > max_bytes {
                    break;
                }
                used += len;
                out.push(op);
            }
        }
        for op in &out {
            tx.execute(
                "UPDATE lan_outbox SET state = 'sending', sent_once = 1 WHERE seq = ?1",
                [op.seq],
            )?;
            // From here on the computer may have the song, whatever becomes of the op.
            match serde_json::from_value(op.raw.op.clone()) {
                Ok(LibraryOp::LikeSet { track }) => {
                    note_in(&tx, host_id, &song_key(&track.key()), None, now)?;
                }
                Ok(LibraryOp::LikesImport { items }) => {
                    for track in items {
                        note_in(&tx, host_id, &song_key(&track.key()), None, now)?;
                    }
                }
                _ => {}
            }
        }
        tx.commit()?;
        Ok(out)
    }

    /// True while the outcome of an op that already left is unknown: the host may have applied
    /// it, so its log entry must not be pruned and `acked_through` is not raised. That is every
    /// op with a lost answer whatever its state now (also paused, given up, or in the batch
    /// being sent again: if this answer is lost too the log must still know it), and every other
    /// op that left and waits, except the first send in flight (`except`).
    pub fn lan_outbox_has_unconfirmed_sent(
        &self,
        host_id: &str,
        except: &[String],
    ) -> anyhow::Result<bool> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT op_id, answer_unknown FROM lan_outbox
             WHERE host_id = ?1 AND sent_once = 1
               AND (state IN ('pending', 'sending')
                    OR state IN ('paused', 'failed') AND answer_unknown = 1)",
        )?;
        let rows = stmt
            .query_map([host_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows
            .iter()
            .any(|(id, unknown)| *unknown || !except.contains(id)))
    }

    /// Test hook: the op is in flight again (skips the backoff).
    #[doc(hidden)]
    pub fn lan_outbox_mark_sending_for_test(&self, op_id: &str) {
        let _ = self.conn().execute(
            "UPDATE lan_outbox SET state = 'sending' WHERE op_id = ?1 AND state = 'pending'",
            [op_id],
        );
    }

    /// Ops that were being sent when the app stopped are sent again (the host's log answers
    /// `already_applied` for those that did arrive).
    pub fn lan_outbox_recover(&self) -> anyhow::Result<usize> {
        Ok(self.conn().execute(
            "UPDATE lan_outbox SET state = 'pending', next_retry_at = 0, answer_unknown = 1
             WHERE state = 'sending'",
            [],
        )?)
    }

    /// The batch did not get through (network): back to pending with a backoff. Ops that failed
    /// for a protocol reason too many times are given up.
    ///
    /// `outcome_unknown`: the request may have reached the computer (a lost reply, a 5xx, an
    /// unreadable answer): the ops become "answer unknown". A failure that is certain to have
    /// happened before anything was sent (no connection) or an answer that says "not processed"
    /// (busy, rate limited) leaves the flag as it was: an earlier unknown outcome is kept, a
    /// clean op stays clean. The flag is never cleared here: a `NotProcessed` or a 403 on a
    /// resend does not look into the computer's log, so it cannot settle an earlier send.
    pub fn lan_outbox_retry_later(
        &self,
        host_id: &str,
        op_ids: &[String],
        permanent: bool,
        outcome_unknown: bool,
    ) -> anyhow::Result<()> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let mut until = 0i64;
        let mut given_up: HashSet<i64> = HashSet::new();
        for id in op_ids {
            let row: Option<(i64, i64)> = tx
                .query_row(
                    "SELECT seq, attempts FROM lan_outbox WHERE host_id = ?1 AND op_id = ?2
                       AND state = 'sending'",
                    params![host_id, id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((seq, a)) = row else { continue };
            let a = a + 1;
            let retry_at = if permanent && a >= MAX_ATTEMPTS {
                given_up.insert(seq);
                0
            } else {
                now + backoff_secs(a)
            };
            until = until.max(retry_at);
            tx.execute(
                "UPDATE lan_outbox SET state = 'pending', attempts = ?1, next_retry_at = ?2,
                        answer_unknown = answer_unknown OR ?4
                 WHERE seq = ?3",
                params![a, retry_at, seq, outcome_unknown],
            )?;
        }
        let kept = give_up_in(&tx, host_id, &given_up, now)?;
        if until > 0 {
            // One backoff for the whole host: when it cannot be reached nothing else is tried
            // sooner than the batch that failed (the order of the ops stays the order sent).
            tx.execute(
                "UPDATE lan_outbox SET next_retry_at = MAX(next_retry_at, ?1)
                 WHERE host_id = ?2 AND state = 'pending'",
                params![until, host_id],
            )?;
        }
        tx.commit()?;
        drop(conn);
        if kept > 0 {
            self.invalidate_taste();
        }
        Ok(())
    }

    /// Applies the answer of an `ops` request. `account_revision` is the host's counter after
    /// the batch; `mirror_revision_same` tells that the active mirror is as new as that counter
    /// (nothing changed on the host except what this batch did, and it did nothing).
    pub fn lan_outbox_apply_response(
        &self,
        host_id: &str,
        sent: &[String],
        results: &[OpResult],
        device_applied_seq: i64,
        generation: &str,
        account_revision: i64,
    ) -> anyhow::Result<AppliedBatch> {
        // A reply that does not answer exactly the sent ops is not trusted with anything: it
        // could name another pending op of this host (and delete or settle it) or move the
        // counters. Nothing is written; the caller sends the batch again.
        if !ops_reply_valid(sent, results, device_applied_seq, account_revision) {
            bail!("işlem yanıtı gönderilen işlemlerle eşleşmiyor");
        }
        require_gen(generation)?;
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        // Only what is still being sent is settled by the answer: an op that was paused, retired
        // or taken over meanwhile has a state of its own (sent again, the log knows it).
        let in_flight: std::collections::HashMap<String, i64> = tx
            .prepare("SELECT op_id, seq FROM lan_outbox WHERE host_id = ?1 AND state = 'sending'")?
            .query_map([host_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        let known: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM lan_hosts WHERE host_id = ?1)",
            [host_id],
            |r| r.get(0),
        )?;
        if known && !sent.iter().any(|id| in_flight.contains_key(id)) {
            // Nobody waits for this answer any more (the home moved on, edits went off): nothing
            // of it is written down, not even the counters.
            return Ok(AppliedBatch::default());
        }
        let row: Option<(String, i64, i64, bool)> = tx
            .query_row(
                "SELECT library_gen, catalog_revision, device_applied_seq,
                        mirror_scope = 'account' AND active_snapshot IS NOT NULL
                 FROM lan_hosts WHERE host_id = ?1",
                [host_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((old_gen, mirror_rev, old_applied, account_mirror)) = row else {
            bail!("eşleşmiş cihaz bulunamadı");
        };
        let mut report = AppliedBatch::default();
        // The host's apply counter only ever grows: a lower one under the same generation means
        // the host went back in time (restored from a backup), exactly like a new generation.
        let regressed = device_applied_seq < old_applied;
        if (!old_gen.is_empty() && old_gen != generation) || regressed {
            // The host's account was reset: nothing in this answer belongs to our history.
            reset_outbox_in(&tx, host_id)?;
            tx.execute(
                "UPDATE lan_hosts SET library_gen = ?1, confirmed_seq = 0, device_applied_seq = 0
                 WHERE host_id = ?2",
                params![generation, host_id],
            )?;
            for id in sent {
                tx.execute(
                    "UPDATE lan_outbox SET state = 'pending', next_retry_at = 0,
                            answer_unknown = 1
                     WHERE op_id = ?1 AND state = 'sending'",
                    [id],
                )?;
            }
            tx.commit()?;
            report.gen_reset = true;
            return Ok(report);
        }
        let mut top = 0i64;
        let mut refused_lists: Vec<String> = Vec::new();
        let mut defer_until = 0i64;
        // Which likes stay with the phone is decided once, from every row as it was before this
        // answer: the order of the results says nothing.
        let rows = like_rows_in(&tx, host_id)?;
        let leaving: HashSet<i64> = results
            .iter()
            .filter(|r| matches!(r.status, OpStatus::Dropped | OpStatus::Rejected))
            .filter_map(|r| in_flight.get(&r.op_id).copied())
            .collect();
        let mut kept = keep_last_likes_in(&tx, host_id, &rows, &leaving, now)?.len();
        for r in results {
            top = top.max(r.host_seq.unwrap_or(0));
            let Some(&seq) = in_flight.get(&r.op_id) else {
                continue;
            };
            match r.status {
                OpStatus::Applied | OpStatus::AlreadyApplied | OpStatus::Dropped => {
                    if r.status == OpStatus::Dropped {
                        // Nothing was applied: it must not keep showing in the overlay (a
                        // like stays with the phone, a song unliked here stays unliked here).
                        delete_in(&tx, seq)?;
                    } else {
                        tx.execute(
                            "UPDATE lan_outbox SET state = 'acked', acked_host_seq = ?1,
                                    last_error = ?2, answer_unknown = 0
                             WHERE seq = ?3",
                            params![r.host_seq, r.reason.as_deref().map(stored_code), seq],
                        )?;
                    }
                    report.acked += 1;
                    if r.status == OpStatus::Dropped {
                        report.dropped += 1;
                    }
                }
                OpStatus::Rejected => {
                    let code = stored_code(r.code.as_deref().unwrap_or("rejected"));
                    // A refusal (also `quota`) fails only its own op: it must never hold back the
                    // ops behind it, which may be for other lists. The one exception: a list the
                    // computer refused to make takes the ops that name it along.
                    let refused: Option<(String, String)> = tx
                        .query_row(
                            "SELECT kind, payload_json FROM lan_outbox
                             WHERE seq = ?1",
                            [seq],
                            |row| Ok((row.get(0)?, row.get(1)?)),
                        )
                        .optional()?;
                    // The computer will never take it (a like stays with the phone).
                    fail_in(&tx, seq, &code)?;
                    report.failed += 1;
                    if let Some((kind, payload)) = refused
                        && kind == "playlist_create"
                        && let Some(LibraryOp::PlaylistCreate { client_uid, .. }) =
                            serde_json::from_str::<RawOp>(&payload)
                                .ok()
                                .and_then(|raw| serde_json::from_value(raw.op).ok())
                    {
                        refused_lists.push(client_uid);
                    }
                }
                OpStatus::NotProcessed => {
                    let code = stored_code(r.code.as_deref().unwrap_or_default());
                    if matches!(code.as_str(), "edits_off" | "revoked" | "backup_quota_full") {
                        // A full backup space is retried by itself after a minute; the
                        // owner can also free space (or the user asks again).
                        let retry_at = if code == "backup_quota_full" {
                            self.now() + QUOTA_RETRY_SECS
                        } else {
                            0
                        };
                        tx.execute(
                            "UPDATE lan_outbox SET state = 'paused', last_error = ?1,
                                    next_retry_at = ?3
                             WHERE seq = ?2",
                            params![code, seq, retry_at],
                        )?;
                        report.paused += 1;
                    } else {
                        // Any other reason passes by itself, but not at once: the same batch
                        // would only be turned away again.
                        let a: i64 = tx
                            .query_row(
                                "UPDATE lan_outbox SET state = 'pending', attempts = attempts + 1,
                                        next_retry_at = 0
                                 WHERE seq = ?1 RETURNING attempts",
                                [seq],
                                |row| row.get(0),
                            )
                            .optional()?
                            .unwrap_or(1);
                        defer_until = defer_until.max(now.saturating_add(backoff_secs(a)));
                        report.deferred += 1;
                    }
                }
            }
        }
        if defer_until > 0 {
            tx.execute(
                "UPDATE lan_outbox SET next_retry_at = MAX(next_retry_at, ?1)
                 WHERE host_id = ?2 AND state = 'pending'",
                params![defer_until, host_id],
            )?;
        }
        // A sent op the answer did not mention goes back to pending.
        for id in sent {
            tx.execute(
                "UPDATE lan_outbox SET state = 'pending', next_retry_at = 0, answer_unknown = 1
                 WHERE op_id = ?1 AND host_id = ?2 AND state = 'sending'",
                params![id, host_id],
            )?;
        }
        for list in &refused_lists {
            fail_dependents_in(&tx, host_id, list)?;
        }
        // What the answer means for the songs whose last word it settles: a like that was taken,
        // the computer's list counts; an unlike not taken, what the computer shows does not. An
        // unlike that was taken ends what hid the song before it, or for giving it up; not a
        // later unlike this computer was not told of. "Taken before" is no proof (a like sent
        // twice may have gone in after it).
        for r in results {
            let Some(row) = in_flight
                .get(&r.op_id)
                .and_then(|seq| rows.iter().find(|x| x.seq == *seq))
                .filter(|x| is_last_word(&rows, x))
            else {
                continue;
            };
            match r.status {
                OpStatus::Applied | OpStatus::AlreadyApplied => {
                    let hidden = row.set.is_some().then_some(false);
                    note_in(&tx, host_id, &row.key, hidden, now)?;
                    if row.set.is_none() && r.status == OpStatus::Applied {
                        tx.execute(
                            "UPDATE lan_like_notes SET hidden = 0
                             WHERE host_id = ?1 AND provider = ?2 AND song_id = ?3
                               AND hidden_from <= ?4",
                            params![host_id, row.key.0, row.key.1, row.seq],
                        )?;
                    }
                }
                OpStatus::Dropped | OpStatus::Rejected if row.set.is_none() => {
                    hide_in(&tx, host_id, &row.key, now)?;
                }
                _ => {}
            }
        }
        drop_superseded_in(&tx, host_id)?;
        repeat_overtaken_in(&tx, host_id, now)?;
        // `confirmed_seq` moves only from `ops` answers (never from a catalog page).
        tx.execute(
            "UPDATE lan_hosts SET confirmed_seq = MAX(confirmed_seq, ?1), library_gen = ?2
             WHERE host_id = ?3",
            params![top, generation, host_id],
        )?;
        // Nothing changed on the host but this batch's no-ops: the mirror is already as new as
        // the answer, so the acknowledged ops can leave the overlay right away. Only an account
        // mirror counts (the published view has no counter of the account), and an op that was
        // really applied moved the counter: then the next mirror has to show it.
        let applied_any = results.iter().any(|r| r.status == OpStatus::Applied);
        if account_mirror && !applied_any && account_revision == mirror_rev {
            tx.execute(
                "UPDATE lan_hosts SET device_applied_seq = MAX(device_applied_seq, ?1)
                 WHERE host_id = ?2",
                params![device_applied_seq, host_id],
            )?;
            kept += drop_covered_in(&tx, host_id, device_applied_seq, now)?;
            report.cleaned = true;
        }
        tx.commit()?;
        drop(conn);
        if kept > 0 {
            self.invalidate_taste();
        }
        Ok(report)
    }

    /// Pauses every waiting op of the host (edits were turned off, or the host said no space).
    /// An op that was in flight (`sending`) is paused with an unknown outcome: nobody told us
    /// whether it was applied. Ops already marked unknown stay so.
    pub fn lan_outbox_pause(&self, host_id: &str, code: &str) -> anyhow::Result<usize> {
        self.lan_outbox_pause_refused(host_id, code, &[])
    }

    /// [`Store::lan_outbox_pause`] after the computer itself refused the request that carried
    /// `refused` (a 403 answer): those ops were turned away at the door, so if they had never
    /// been sent before they were not applied. Any other op in flight is paused as unknown.
    pub fn lan_outbox_pause_refused(
        &self,
        host_id: &str,
        code: &str,
        refused: &[String],
    ) -> anyhow::Result<usize> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let in_flight: Vec<String> = {
            let mut stmt = tx
                .prepare("SELECT op_id FROM lan_outbox WHERE host_id = ?1 AND state = 'sending'")?;
            stmt.query_map([host_id], |r| r.get(0))?
                .collect::<Result<_, _>>()?
        };
        for id in in_flight.iter().filter(|id| !refused.contains(id)) {
            tx.execute(
                "UPDATE lan_outbox SET answer_unknown = 1 WHERE op_id = ?1",
                [id],
            )?;
        }
        let n = tx.execute(
            "UPDATE lan_outbox SET state = 'paused', last_error = ?1
             WHERE host_id = ?2 AND state IN ('pending', 'sending', 'paused')",
            params![code, host_id],
        )?;
        tx.commit()?;
        Ok(n)
    }

    /// Paused ops go back to pending (a trigger: the host says edits are on again, or the
    /// backoff for a full disk passed, or the user asked to retry).
    pub fn lan_outbox_resume(&self, host_id: &str) -> anyhow::Result<usize> {
        // A full backup space on the computer is not what "edits are on again" fixes: those ops
        // wait for their own retry time (or the user asking again).
        Ok(self.conn().execute(
            "UPDATE lan_outbox SET state = 'pending', next_retry_at = 0, attempts = 0,
                    last_error = NULL
             WHERE host_id = ?1 AND state = 'paused'
               AND COALESCE(last_error, '') != 'backup_quota_full'",
            [host_id],
        )?)
    }

    /// Ops held back for a full backup space whose retry time has come go back to pending (the
    /// sender calls this every cycle); `force` is the user's "Tekrar dene".
    pub fn lan_outbox_resume_quota(&self, host_id: &str, force: bool) -> anyhow::Result<usize> {
        Ok(self.conn().execute(
            "UPDATE lan_outbox SET state = 'pending', next_retry_at = 0, attempts = 0,
                    last_error = NULL
             WHERE host_id = ?1 AND state = 'paused' AND last_error = 'backup_quota_full'
               AND (?2 OR next_retry_at <= ?3)",
            params![host_id, force, self.now()],
        )?)
    }

    /// Takes back an op that never left the phone (the undo of a list deletion): waiting, held
    /// back or paused. False when it was already sent (or is gone).
    pub fn lan_outbox_cancel(&self, host_id: &str, op_id: &str) -> anyhow::Result<bool> {
        Ok(self.conn().execute(
            "DELETE FROM lan_outbox WHERE host_id = ?1 AND op_id = ?2
               AND state IN ('pending', 'paused') AND sent_once = 0",
            params![host_id, op_id],
        )? > 0)
    }

    /// "Tekrar dene" for failed ops. Only the ones that failed for a transient (protocol)
    /// reason are tried again: a refusal the computer gave on purpose (`bad_op`, `quota`, a
    /// foreign track ...) would only be refused again.
    pub fn lan_outbox_retry_failed(&self, host_id: &str) -> anyhow::Result<usize> {
        Ok(self.conn().execute(
            "UPDATE lan_outbox SET state = 'pending', next_retry_at = 0, attempts = 0,
                    last_error = NULL
             WHERE host_id = ?1 AND state = 'failed'
               AND (last_error IS NULL OR last_error = 'protocol')",
            [host_id],
        )?)
    }

    /// A given-up op is not tried again for ever: after [`GIVEN_UP_KEEP_MS`] it is a plain
    /// failure, and the computer may forget what it knew about it. Returns how many.
    pub fn lan_outbox_expire_given_up(&self, host_id: &str) -> anyhow::Result<usize> {
        let now = self.now();
        let before = now.saturating_mul(1000).saturating_sub(GIVEN_UP_KEEP_MS);
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let old: HashSet<i64> = tx
            .prepare(
                "SELECT seq FROM lan_outbox WHERE host_id = ?1 AND state = 'failed'
                   AND COALESCE(last_error, 'protocol') = 'protocol' AND created_at_ms < ?2",
            )?
            .query_map(params![host_id, before], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        if old.is_empty() {
            return Ok(0);
        }
        // (a given-up like is a row only in a database of an older build)
        let rows = like_rows_in(&tx, host_id)?;
        let kept = keep_last_likes_in(&tx, host_id, &rows, &old, now)?;
        for seq in &old {
            if rows.iter().any(|r| r.seq == *seq && kept.contains(&r.key)) {
                delete_in(&tx, *seq)?;
            } else {
                fail_in(&tx, *seq, "expired")?;
            }
        }
        tx.commit()?;
        drop(conn);
        if !kept.is_empty() {
            self.invalidate_taste();
        }
        Ok(old.len())
    }

    /// Gives up on refused ops that stayed failed for more than `older_than_ms` (they were not
    /// in the overlay anyway; this only clears the "failed" count).
    pub fn lan_outbox_discard_stale_failed(
        &self,
        host_id: &str,
        now_ms: i64,
        older_than_ms: i64,
    ) -> anyhow::Result<usize> {
        Ok(self.conn().execute(
            "DELETE FROM lan_outbox WHERE host_id = ?1 AND state = 'failed'
               AND answer_unknown = 0 AND COALESCE(last_error, '') != 'protocol'
               AND created_at_ms < ?2",
            params![host_id, now_ms - older_than_ms],
        )?)
    }

    /// Removes the pending (not yet sent) ops that undo-able UI actions cancel: the dual unlike
    /// of a track removes a waiting like for it.
    pub fn lan_outbox_has_active(&self, host_id: &str) -> bool {
        self.conn()
            .query_row(
                "SELECT 1 FROM lan_outbox WHERE host_id = ?1
                   AND state IN ('pending', 'sending', 'paused') LIMIT 1",
                [host_id],
                |_| Ok(()),
            )
            .optional()
            .ok()
            .flatten()
            .is_some()
    }

    // ----- the effective view -----

    fn overlay_ops(&self, host_id: &str) -> Vec<LibraryOp> {
        overlay_ops_in(&self.conn(), host_id)
    }

    /// Whether the song is among the host's likes with the overlay folded in: one indexed lookup
    /// and the waiting likes, never the whole list.
    pub fn lan_effective_has_like(&self, host_id: &str, key: &OpTrackKey) -> bool {
        shows_like_in(&self.conn(), host_id, &song_key(key)).unwrap_or(false)
    }

    /// The mirrored likes with the overlay folded in (newest first).
    pub fn lan_effective_likes(&self, host_id: &str, limit: usize) -> anyhow::Result<Vec<String>> {
        // Folded after the connection is free again: a long list takes a while.
        let read = LikesRead::of(&self.conn(), host_id)?;
        Ok(read.fold(limit))
    }

    /// The mirrored entries of a playlist with the overlay folded in, with their ids.
    pub fn lan_effective_entries(
        &self,
        host_id: &str,
        playlist_id: &str,
        limit: usize,
    ) -> anyhow::Result<Vec<EffectiveEntry>> {
        let ops = self.overlay_ops(host_id);
        self.lan_effective_entries_with(host_id, playlist_id, limit, &ops)
    }

    /// The first `limit` effective entries of each of `playlist_ids` (cover generation): the
    /// device's pending operations are read and parsed once for all lists, and a list no
    /// operation touches is read with a SQL `LIMIT` only.
    pub fn lan_effective_heads(
        &self,
        host_id: &str,
        playlist_ids: &[String],
        limit: usize,
    ) -> anyhow::Result<std::collections::HashMap<String, Vec<String>>> {
        let ops = self.overlay_ops(host_id);
        let limit = limit.min(Self::MAX_MIRROR_LIST_ENTRIES);
        let touches = |id: &str| {
            ops.iter().any(|op| {
                matches!(
                    op,
                    LibraryOp::EntriesAdd { playlist_id: pl, .. }
                        | LibraryOp::EntryRemove { playlist_id: pl, .. }
                        | LibraryOp::EntryMove { playlist_id: pl, .. }
                        | LibraryOp::PlaylistDelete { playlist_id: pl }
                        if pl == id
                )
            })
        };
        // Lists no pending operation changes: the first rows of all of them in ONE query.
        let plain: Vec<String> = playlist_ids
            .iter()
            .filter(|id| !touches(id))
            .cloned()
            .collect();
        let mut batch = self.lan_mirror_entries_batch(host_id, &plain, limit)?;
        let mut out = std::collections::HashMap::new();
        for id in playlist_ids {
            let heads = if touches(id) {
                self.lan_effective_entries_with(host_id, id, limit, &ops)?
            } else {
                batch.remove(id).unwrap_or_default()
            };
            out.insert(id.clone(), heads.into_iter().map(|e| e.json).collect());
        }
        Ok(out)
    }

    fn lan_effective_entries_with(
        &self,
        host_id: &str,
        playlist_id: &str,
        limit: usize,
        ops: &[LibraryOp],
    ) -> anyhow::Result<Vec<EffectiveEntry>> {
        let limit = limit.min(Self::MAX_MIRROR_LIST_ENTRIES);
        let touched = ops.iter().any(|op| {
            matches!(
                op,
                LibraryOp::EntriesAdd { playlist_id: pl, .. }
                    | LibraryOp::EntryRemove { playlist_id: pl, .. }
                    | LibraryOp::EntryMove { playlist_id: pl, .. }
                    | LibraryOp::PlaylistDelete { playlist_id: pl }
                    if pl == playlist_id
            )
        });
        // No pending operation changes this list: the first rows are all that is read.
        let mut list = self.lan_mirror_entries_limited(
            host_id,
            playlist_id,
            if touched {
                Self::MAX_MIRROR_LIST_ENTRIES
            } else {
                limit
            },
        )?;
        for op in ops {
            match op {
                LibraryOp::EntriesAdd {
                    playlist_id: pl,
                    items,
                    anchor,
                } if pl == playlist_id => {
                    let mut fresh = Vec::new();
                    for i in items {
                        if list
                            .iter()
                            .any(|e| e.uid.as_deref() == Some(i.entry_uid.as_str()))
                        {
                            continue;
                        }
                        if let Ok(json) = serde_json::to_string(&entry_of_op_track(&i.track)) {
                            fresh.push(EffectiveEntry {
                                uid: Some(i.entry_uid.clone()),
                                json,
                                pending: true,
                            });
                        }
                    }
                    let at = anchor_index(&list, anchor);
                    list.splice(at..at, fresh);
                }
                LibraryOp::EntryRemove {
                    playlist_id: pl,
                    entry_uid,
                    ..
                } if pl == playlist_id => {
                    list.retain(|e| e.uid.as_deref() != Some(entry_uid.as_str()));
                }
                LibraryOp::EntryMove {
                    playlist_id: pl,
                    entry_uid,
                    anchor,
                } if pl == playlist_id => {
                    if let Some(from) = list
                        .iter()
                        .position(|e| e.uid.as_deref() == Some(entry_uid.as_str()))
                    {
                        let moving = list.remove(from);
                        // An anchor that is the entry itself leaves it where it was.
                        let at = match anchor {
                            crate::library_ops::Anchor::After { entry_uid: a }
                                if a == entry_uid =>
                            {
                                from.min(list.len())
                            }
                            _ => anchor_index(&list, anchor),
                        };
                        list.insert(at, moving);
                    }
                }
                LibraryOp::PlaylistDelete { playlist_id: pl } if pl == playlist_id => {
                    list.clear();
                }
                _ => {}
            }
        }
        list.truncate(limit.min(Self::MAX_MIRROR_LIST_ENTRIES));
        Ok(list)
    }

    /// Playlist headers with the overlay folded in: made, renamed and deleted lists, and entry
    /// counts adjusted.
    pub fn lan_effective_playlists(&self, host_id: &str) -> anyhow::Result<Vec<MirrorPlaylist>> {
        let (mut out, touched) = self.lan_effective_playlists_uncounted(host_id)?;
        for pl in &mut out {
            if touched.contains(&pl.playlist_id) {
                // The mirror's own count plus what the pending operations change: the stored
                // rows of a list can be fewer than the host's count (not all fetched yet), and
                // counting the folded rows alone showed such a list too short.
                let folded = self.lan_effective_entries(host_id, &pl.playlist_id, usize::MAX)?;
                let stored = self
                    .lan_mirror_entries_limited(
                        host_id,
                        &pl.playlist_id,
                        Self::MAX_MIRROR_LIST_ENTRIES,
                    )?
                    .len();
                let delta = i64::try_from(folded.len()).unwrap_or(i64::MAX)
                    - i64::try_from(stored).unwrap_or(i64::MAX);
                pl.track_count = u32::try_from(
                    (i64::from(pl.track_count) + delta).clamp(0, i64::from(u32::MAX)),
                )
                .unwrap_or(0);
            }
        }
        Ok(out)
    }

    /// [`Store::lan_effective_playlists`] without reading any list: the shape (made, renamed,
    /// deleted lists) is folded in, but the member count of a list with pending adds or
    /// removes is the mirror's, and such lists are returned in the second value (their count is
    /// not exact). For surfaces that must not read every edited list in full (the car).
    pub fn lan_effective_playlists_uncounted(
        &self,
        host_id: &str,
    ) -> anyhow::Result<(Vec<MirrorPlaylist>, std::collections::BTreeSet<String>)> {
        let mut out = self.lan_mirror_playlists_raw(host_id)?;
        let ops = self.overlay_ops(host_id);
        if ops.is_empty() {
            return Ok((out, Default::default()));
        }
        let mut shape_changed = false;
        for op in &ops {
            match op {
                LibraryOp::PlaylistCreate { client_uid, name } => {
                    // The mirror may already hold it (acknowledged, mirror newer).
                    if !out.iter().any(|p| &p.playlist_id == client_uid) {
                        out.push(MirrorPlaylist {
                            playlist_id: client_uid.clone(),
                            name: name.clone(),
                            track_count: 0,
                        });
                        shape_changed = true;
                    }
                }
                LibraryOp::PlaylistRename { playlist_id, name } => {
                    if let Some(p) = out.iter_mut().find(|p| &p.playlist_id == playlist_id) {
                        p.name = name.clone();
                        shape_changed = true;
                    }
                }
                LibraryOp::PlaylistDelete { playlist_id } => {
                    out.retain(|p| &p.playlist_id != playlist_id);
                }
                _ => {}
            }
        }
        if shape_changed {
            out.sort_by(|a, b| {
                a.name
                    .cmp(&b.name)
                    .then_with(|| a.playlist_id.cmp(&b.playlist_id))
            });
        }
        let touched: std::collections::BTreeSet<String> = ops
            .iter()
            .filter_map(|op| match op {
                LibraryOp::EntriesAdd { playlist_id, .. }
                | LibraryOp::EntryRemove { playlist_id, .. } => Some(playlist_id.clone()),
                _ => None,
            })
            .collect();
        Ok((out, touched))
    }

    /// Entry count of the effective likes (no JSON kept).
    pub fn lan_effective_likes_count(&self, host_id: &str) -> anyhow::Result<usize> {
        if self.overlay_ops(host_id).is_empty()
            && hidden_songs_in(&self.conn(), host_id)?.is_empty()
        {
            return self.lan_mirror_likes_count_raw(host_id);
        }
        Ok(self
            .lan_effective_likes(host_id, Self::MAX_MIRROR_LIKES)?
            .len())
    }
}

/// What `lan_outbox_apply_response` did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppliedBatch {
    pub acked: usize,
    pub dropped: usize,
    pub failed: usize,
    pub paused: usize,
    /// Ops the computer did not get to for a passing reason: tried again after a backoff.
    pub deferred: usize,
    /// The host's generation differed: the outbox was reset, a full refresh must follow.
    pub gen_reset: bool,
    /// The acknowledged ops left the overlay at once.
    pub cleaned: bool,
}

fn outbox_from_row(r: &rusqlite::Row) -> rusqlite::Result<Option<OutboxOp>> {
    let payload: String = r.get(3)?;
    let Ok(raw) = serde_json::from_str::<RawOp>(&payload) else {
        return Ok(None);
    };
    Ok(Some(OutboxOp {
        seq: r.get(0)?,
        op_id: r.get(1)?,
        kind: r.get(2)?,
        raw,
        state: r.get(4)?,
        attempts: r.get(5)?,
        acked_host_seq: r.get(6)?,
        last_error: r.get(7)?,
    }))
}

/// Acknowledged ops go back to pending (their sequence belonged to the old generation).
fn reset_outbox_in(tx: &rusqlite::Transaction<'_>, host_id: &str) -> anyhow::Result<()> {
    tx.execute(
        "UPDATE lan_outbox SET state = 'pending', acked_host_seq = NULL, next_retry_at = 0,
                attempts = 0
         WHERE host_id = ?1 AND state = 'acked'",
        [host_id],
    )?;
    drop_superseded_in(tx, host_id)
}

/// Where a like op stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum At {
    /// Still to be sent (or sent again).
    Waiting,
    Sending,
    Acked,
    Failed,
}

/// The song of a like: `(provider, id)`.
pub(crate) type SongKey = (String, String);

/// A like or unlike in the outbox, whatever its state.
struct LikeRow {
    seq: i64,
    key: SongKey,
    /// The song of a like; `None` for an unlike.
    set: Option<OpTrack>,
    at: At,
    sent: bool,
    code: String,
    /// Where the computer's log has it (acknowledged ops).
    host_seq: Option<i64>,
}

impl LikeRow {
    /// Failed, but tried again by itself.
    fn given_up(&self) -> bool {
        self.at == At::Failed && matches!(self.code.as_str(), "" | "protocol")
    }
}

/// Every like op of a host, oldest first: the last one of a song is the user's last word on it.
fn like_rows_in(conn: &rusqlite::Connection, host_id: &str) -> anyhow::Result<Vec<LikeRow>> {
    type Raw = (i64, String, String, bool, String, Option<i64>);
    let rows: Vec<Raw> = conn
        .prepare(
            "SELECT seq, payload_json, state, sent_once != 0, COALESCE(last_error, ''),
                    acked_host_seq
             FROM lan_outbox
             WHERE host_id = ?1 AND kind IN ('like_set', 'like_unset') ORDER BY seq",
        )?
        .query_map([host_id], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })?
        .collect::<Result<_, _>>()?;
    Ok(rows
        .into_iter()
        .filter_map(|(seq, payload, state, sent, code, host_seq)| {
            let (key, set) = match op_of_payload(&payload)? {
                LibraryOp::LikeSet { track } => (song_key(&track.key()), Some(track)),
                LibraryOp::LikeUnset { track } => (song_key(&track), None),
                _ => return None,
            };
            Some(LikeRow {
                seq,
                key,
                set,
                at: match state.as_str() {
                    "sending" => At::Sending,
                    "acked" => At::Acked,
                    "failed" => At::Failed,
                    _ => At::Waiting,
                },
                sent,
                code,
                host_seq,
            })
        })
        .collect())
}

/// Ops that still count over the mirror, oldest first.
fn overlay_ops_in(conn: &rusqlite::Connection, host_id: &str) -> Vec<LibraryOp> {
    let Ok(mut stmt) = conn.prepare(&format!(
        "SELECT o.payload_json FROM lan_outbox o JOIN lan_hosts h ON h.host_id = o.host_id
         WHERE o.host_id = ?1 AND {OVERLAY} ORDER BY o.seq"
    )) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([host_id], |r| r.get::<_, String>(0)) else {
        return Vec::new();
    };
    rows.flatten().filter_map(|p| op_of_payload(&p)).collect()
}

/// Everything a host's likes are made of, read at one moment.
pub(crate) struct LikesRead {
    /// The mirrored list, newest first.
    list: Vec<String>,
    ops: Vec<LibraryOp>,
    hidden: HashSet<SongKey>,
}

impl LikesRead {
    pub(crate) fn of(conn: &rusqlite::Connection, host_id: &str) -> anyhow::Result<LikesRead> {
        // The likes of such a home are the phone's own rows (`sync`).
        if crate::sync::like_records_in(conn, host_id)? {
            return Ok(LikesRead {
                list: Vec::new(),
                ops: Vec::new(),
                hidden: HashSet::new(),
            });
        }
        Ok(LikesRead {
            list: conn
                .prepare_cached(
                    "SELECT entry_json FROM lan_mirror_likes
                     WHERE host_id = ?1
                       AND snapshot_id IS (SELECT active_snapshot FROM lan_hosts
                                           WHERE host_id = ?1)
                     ORDER BY position LIMIT ?2",
                )?
                .query_map(
                    params![host_id, i64::try_from(Store::MAX_MIRROR_LIKES)?],
                    |r| r.get(0),
                )?
                .collect::<Result<_, _>>()?,
            ops: overlay_ops_in(conn, host_id)
                .into_iter()
                .filter(|op| matches!(op, LibraryOp::LikeSet { .. } | LibraryOp::LikeUnset { .. }))
                .collect(),
            hidden: hidden_songs_in(conn, host_id)?,
        })
    }

    /// The list with the waiting likes and unlikes folded in and the hidden songs left out,
    /// newest first. Every entry of the list is looked into once, however many ops wait.
    pub(crate) fn fold(self, limit: usize) -> Vec<String> {
        let limit = limit.min(Store::MAX_MIRROR_LIKES);
        let mut list = self.list;
        if self.ops.is_empty() && self.hidden.is_empty() {
            list.truncate(limit);
            return list;
        }
        let keys: Vec<Option<SongKey>> = list.iter().map(|j| key_of_entry(j)).collect();
        // Songs in the list whose entry still counts, and the likes made on top of it.
        let mut listed: HashSet<&SongKey> = keys.iter().flatten().collect();
        let mut added: std::collections::HashMap<SongKey, (usize, String)> = Default::default();
        for (i, op) in self.ops.iter().enumerate() {
            match op {
                LibraryOp::LikeSet { track } => {
                    let key = song_key(&track.key());
                    if !listed.contains(&key)
                        && !added.contains_key(&key)
                        && let Ok(j) = serde_json::to_string(&entry_of_op_track(track))
                    {
                        added.insert(key, (i, j));
                    }
                }
                LibraryOp::LikeUnset { track } => {
                    let key = song_key(track);
                    listed.remove(&key);
                    added.remove(&key);
                }
                _ => {}
            }
        }
        let mut added: Vec<(usize, String)> = added
            .into_iter()
            .filter(|(key, _)| !self.hidden.contains(key))
            .map(|(_, a)| a)
            .collect();
        added.sort_unstable_by_key(|(i, _)| std::cmp::Reverse(*i));
        let kept = list.into_iter().zip(&keys).filter(|(_, key)| {
            key.as_ref()
                .is_none_or(|k| listed.contains(k) && !self.hidden.contains(k))
        });
        added
            .into_iter()
            .map(|(_, j)| j)
            .chain(kept.map(|(j, _)| j))
            .take(limit)
            .collect()
    }
}

/// The songs liked on this phone that a computer was, or will be, told of: a like of them is in
/// the outbox, or was sent lately. What else a computer's list holds comes from the computer.
pub(crate) fn told_likes_in(conn: &rusqlite::Connection) -> anyhow::Result<HashSet<SongKey>> {
    let mut songs: HashSet<SongKey> = conn
        .prepare_cached("SELECT provider, song_id FROM lan_like_notes WHERE hidden = 0")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let payloads: Vec<String> = conn
        .prepare_cached("SELECT payload_json FROM lan_outbox WHERE kind = 'like_set'")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for op in payloads.iter().filter_map(|p| op_of_payload(p)) {
        if let LibraryOp::LikeSet { track } = op {
            songs.insert(song_key(&track.key()));
        }
    }
    Ok(songs)
}

/// A YouTube Music song of a computer's list as the phone holds its own songs.
pub(crate) fn yt_track(entry_json: &str) -> Option<Track> {
    match serde_json::from_str(entry_json).ok()? {
        LanEntry::Ref {
            provider,
            id,
            title,
            artists,
            album,
            duration_ms,
        } if provider == "ytmusic" => Some(phone_track(id, title, artists, album, duration_ms)),
        _ => None,
    }
}

fn phone_track(
    id: String,
    title: String,
    artists: Vec<String>,
    album: Option<String>,
    duration_ms: Option<u64>,
) -> Track {
    Track {
        provider: "ytmusic".into(),
        // The cover the phone also shows for the computer's songs.
        thumbnails: vec![Thumbnail {
            url: format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg"),
            width: 480,
            height: 360,
        }],
        id,
        title,
        artists: artists
            .into_iter()
            .map(|name| ArtistRef { id: None, name })
            .collect(),
        album: album.map(|name| AlbumRef {
            id: String::new(),
            name,
        }),
        duration_ms,
        explicit: false,
        view_count: None,
    }
}

/// Whether no later op of the outbox is about the same song.
fn is_last_word(rows: &[LikeRow], row: &LikeRow) -> bool {
    !rows.iter().any(|r| r.key == row.key && r.seq > row.seq)
}

// ----- notes: what the phone knows about a song and a computer beyond list and outbox -----
//
// A row of the outbox goes when its op is settled; a note does not depend on it:
// - a like that is sent leaves one, in the transaction that marks it as sent: from then on the
//   computer may have the song, whatever becomes of the op;
// - an unlike that ends without the computer taking it hides the song: what the computer shows of
//   it, now or later, does not count on this phone, until the user likes it again;
// - a note is deleted in one place, `forget_notes_in`, when the computer's own list has settled
//   the matter (and with the computer).

/// Writes the note on a song that is not hidden any more; `hidden`: `None` leaves it as it is.
fn note_in(
    tx: &rusqlite::Transaction<'_>,
    host_id: &str,
    key: &SongKey,
    hidden: Option<bool>,
    now: i64,
) -> anyhow::Result<()> {
    tx.prepare_cached(
        "INSERT INTO lan_like_notes (host_id, provider, song_id, hidden, noted_at)
         VALUES (?1, ?2, ?3, COALESCE(?4, 0), ?5)
         ON CONFLICT DO UPDATE SET hidden = COALESCE(?4, hidden), noted_at = ?5",
    )?
    .execute(params![host_id, key.0, key.1, hidden, now])?;
    Ok(())
}

/// The user's last word is an unlike the computer does not take: the song is hidden, and every
/// like of it still in the outbox is from before that word and goes (left alone it would pass for
/// the last word once the unlike's own row is gone).
fn hide_in(
    tx: &rusqlite::Transaction<'_>,
    host_id: &str,
    key: &SongKey,
    now: i64,
) -> anyhow::Result<()> {
    let next: i64 = tx.query_row(
        "SELECT COALESCE(MAX(seq), 0) + 1 FROM sqlite_sequence WHERE name = 'lan_outbox'",
        [],
        |r| r.get(0),
    )?;
    hide_from_in(tx, host_id, key, now, next)
}

/// [`hide_in`] until the computer takes an unlike whose `seq` is `from` or higher: one the user
/// makes later, or the very one that was given up and is tried again.
fn hide_from_in(
    tx: &rusqlite::Transaction<'_>,
    host_id: &str,
    key: &SongKey,
    now: i64,
    from: i64,
) -> anyhow::Result<()> {
    for row in like_rows_in(tx, host_id)? {
        if row.key == *key && row.set.is_some() {
            delete_in(tx, row.seq)?;
        }
    }
    tx.execute(
        "INSERT INTO lan_like_notes (host_id, provider, song_id, hidden, noted_at, hidden_from)
         VALUES (?1, ?2, ?3, 1, ?4, ?5)
         ON CONFLICT DO UPDATE SET hidden = 1, noted_at = ?4,
             hidden_from = CASE hidden WHEN 1 THEN MAX(COALESCE(hidden_from, ?5), ?5) ELSE ?5 END",
        params![host_id, key.0, key.1, now, from],
    )?;
    Ok(())
}

/// The note on a song: `Some(hidden)`.
fn note_of_in(
    conn: &rusqlite::Connection,
    host_id: &str,
    key: &SongKey,
) -> anyhow::Result<Option<bool>> {
    Ok(conn
        .prepare_cached(
            "SELECT hidden != 0 FROM lan_like_notes
             WHERE host_id = ?1 AND provider = ?2 AND song_id = ?3",
        )?
        .query_row(params![host_id, key.0, key.1], |r| r.get(0))
        .optional()?)
}

fn hidden_songs_in(conn: &rusqlite::Connection, host_id: &str) -> anyhow::Result<HashSet<SongKey>> {
    Ok(conn
        .prepare_cached(
            "SELECT provider, song_id FROM lan_like_notes WHERE host_id = ?1 AND hidden = 1",
        )?
        .query_map([host_id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?)
}

/// THE place where notes are deleted. `list_read`: the computer's list was just read whole. For
/// a song nothing waits for, and that no like left for lately, that list says all there is to
/// know; one it still shows stays hidden if it is. In any case only the newest [`MAX_NOTES`] stay
/// (hidden songs before others).
pub(crate) fn forget_notes_in(
    tx: &rusqlite::Transaction<'_>,
    host_id: &str,
    list_read: bool,
    now: i64,
) -> anyhow::Result<()> {
    let notes: Vec<(SongKey, bool, i64)> = tx
        .prepare(
            "SELECT provider, song_id, hidden != 0, noted_at FROM lan_like_notes
             WHERE host_id = ?1 ORDER BY hidden DESC, noted_at DESC",
        )?
        .query_map([host_id], |r| {
            Ok(((r.get(0)?, r.get(1)?), r.get(2)?, r.get(3)?))
        })?
        .collect::<Result<_, _>>()?;
    if notes.is_empty() {
        return Ok(());
    }
    let mut waiting: HashSet<SongKey> = HashSet::new();
    for row in like_rows_in(tx, host_id)? {
        waiting.insert(row.key);
    }
    for (i, (key, hidden, at)) in notes.into_iter().enumerate() {
        let settled = list_read
            && at < now - NOTE_KEEP_SECS
            && !waiting.contains(&key)
            && imports_with_in(tx, host_id, &key)?.is_empty()
            && !(hidden && mirror_has_like_in(tx, host_id, &key)?);
        if settled || i64::try_from(i).unwrap_or(i64::MAX) >= MAX_NOTES {
            tx.execute(
                "DELETE FROM lan_like_notes
                 WHERE host_id = ?1 AND provider = ?2 AND song_id = ?3",
                params![host_id, key.0, key.1],
            )?;
        }
    }
    Ok(())
}

/// A waiting `LikesImport` (a chunk of the library move) that names the song.
struct ImportRow {
    seq: i64,
    at_rest: bool,
    sent: bool,
    host_seq: Option<i64>,
    raw: RawOp,
    items: Vec<OpTrack>,
}

fn imports_with_in(
    conn: &rusqlite::Connection,
    host_id: &str,
    key: &SongKey,
) -> anyhow::Result<Vec<ImportRow>> {
    let rows: Vec<(i64, bool, bool, String, Option<i64>)> = conn
        .prepare_cached(
            "SELECT seq, state IN ('pending', 'paused', 'failed'), sent_once != 0, payload_json,
                    acked_host_seq
             FROM lan_outbox
             WHERE host_id = ?1 AND kind = 'likes_import' AND instr(payload_json, ?2) > 0
             ORDER BY seq",
        )?
        .query_map([host_id, &key.1], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })?
        .collect::<Result<_, _>>()?;
    Ok(rows
        .into_iter()
        .filter_map(|(seq, at_rest, sent, payload, host_seq)| {
            let raw: RawOp = serde_json::from_str(&payload).ok()?;
            let Ok(LibraryOp::LikesImport { items }) = serde_json::from_value(raw.op.clone())
            else {
                return None;
            };
            items
                .iter()
                .any(|t| song_key(&t.key()) == *key)
                .then_some(ImportRow {
                    seq,
                    at_rest,
                    sent,
                    host_seq,
                    raw,
                    items,
                })
        })
        .collect())
}

/// Takes an unliked song out of a chunk that is not on its way: the chunk must not like it again.
fn take_from_import_in(
    tx: &rusqlite::Transaction<'_>,
    row: ImportRow,
    key: &SongKey,
) -> anyhow::Result<()> {
    let mut raw = row.raw;
    let items: Vec<OpTrack> = row
        .items
        .into_iter()
        .filter(|t| song_key(&t.key()) != *key)
        .collect();
    if items.is_empty() {
        return delete_in(tx, row.seq);
    }
    raw.op = serde_json::to_value(LibraryOp::LikesImport { items })?;
    tx.execute(
        "UPDATE lan_outbox SET payload_json = ?1 WHERE seq = ?2",
        params![serde_json::to_string(&raw)?, row.seq],
    )?;
    Ok(())
}

/// Whether the host's likes show the song: not when it is hidden; else as the last op that counts
/// over the mirror says, else the mirror. One indexed lookup and the like ops, never the whole list.
pub(crate) fn shows_like_in(
    conn: &rusqlite::Connection,
    host_id: &str,
    key: &SongKey,
) -> anyhow::Result<bool> {
    if note_of_in(conn, host_id, key)? == Some(true) || crate::sync::like_records_in(conn, host_id)?
    {
        return Ok(false);
    }
    let payloads: Vec<String> = conn
        .prepare_cached(&format!(
            "SELECT o.payload_json FROM lan_outbox o JOIN lan_hosts h ON h.host_id = o.host_id
             WHERE o.host_id = ?1 AND o.kind IN ('like_set', 'like_unset') AND {OVERLAY}
             ORDER BY o.seq DESC"
        ))?
        .query_map([host_id], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let word = payloads
        .iter()
        .filter_map(|p| op_of_payload(p))
        .find_map(|op| match op {
            LibraryOp::LikeSet { track } if song_key(&track.key()) == *key => Some(true),
            LibraryOp::LikeUnset { track } if song_key(&track) == *key => Some(false),
            _ => None,
        });
    match word {
        Some(w) => Ok(w),
        None => mirror_has_like_in(conn, host_id, key),
    }
}

/// Whether the host has the song as a like, or may get it: it shows it, a like of it was sent
/// there, or a chunk of the library move carries it.
pub(crate) fn may_have_like_in(
    conn: &rusqlite::Connection,
    host_id: &str,
    key: &SongKey,
) -> anyhow::Result<bool> {
    Ok(shows_like_in(conn, host_id, key)?
        || note_of_in(conn, host_id, key)?.is_some()
        || !imports_with_in(conn, host_id, key)?.is_empty())
}

/// The user unliked the song on this phone and `host_id` is not told: what it shows (or may show
/// later) of that like no longer counts here, and a like of it that failed is never tried again.
pub(crate) fn hide_like_in(
    tx: &rusqlite::Transaction<'_>,
    host_id: &str,
    key: &SongKey,
    now: i64,
) -> anyhow::Result<()> {
    drop_failed_likes_in(tx, host_id, key)?;
    for import in imports_with_in(tx, host_id, key)? {
        if import.at_rest && !import.sent {
            take_from_import_in(tx, import, key)?;
        }
    }
    if note_of_in(tx, host_id, key)?.is_some()
        || mirror_has_like_in(tx, host_id, key)?
        || shows_like_in(tx, host_id, key)?
    {
        hide_in(tx, host_id, key, now)?;
    }
    Ok(())
}

/// The op in a row's payload.
fn op_of_payload(payload: &str) -> Option<LibraryOp> {
    serde_json::from_value(serde_json::from_str::<RawOp>(payload).ok()?.op).ok()
}

/// Whether the host's active mirror holds a like of the song. The index is named because the
/// planner would read all likes of the snapshot instead.
fn mirror_has_like_in(
    conn: &rusqlite::Connection,
    host_id: &str,
    key: &SongKey,
) -> anyhow::Result<bool> {
    let found: Vec<String> = conn
        .prepare_cached(&format!(
            "SELECT entry_json FROM lan_mirror_likes INDEXED BY lan_mirror_likes_song
             WHERE host_id = ?1
               AND snapshot_id = (SELECT active_snapshot FROM lan_hosts WHERE host_id = ?1)
               AND ({}) = ?2",
            crate::schema::MIRROR_LIKE_SONG
        ))?
        .query_map(params![host_id, key.1], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    Ok(found.iter().any(|j| key_of_entry(j).as_ref() == Some(key)))
}

fn delete_in(tx: &rusqlite::Transaction<'_>, seq: i64) -> anyhow::Result<()> {
    tx.execute("DELETE FROM lan_outbox WHERE seq = ?1", [seq])?;
    Ok(())
}

/// The op stays as a row that is not sent again.
fn fail_in(tx: &rusqlite::Transaction<'_>, seq: i64, code: &str) -> anyhow::Result<()> {
    tx.execute(
        "UPDATE lan_outbox SET state = 'failed', last_error = ?1, answer_unknown = 0
         WHERE seq = ?2",
        params![code, seq],
    )?;
    Ok(())
}

/// THE decision which likes stay with the phone when ops leave the queue without the computer
/// having them (refused, dropped, given up, discarded, or their computer is gone). `rows` are all
/// like ops of the host BEFORE anything of the step is written, `leaving` the ones that go: a
/// step asks once, so neither the order of its writes nor of the computer's answers can matter.
///
/// A song whose last word is a like among `leaving` becomes an ordinary like of this phone; one
/// that is already liked here is left as it is, and one the computer took over when it was
/// refused earlier is not taken again. A like the computer says it has is kept too unless its
/// mirror shows it: the phone cannot tell a removal made there in that same moment from a
/// computer that never kept it, and a like must not vanish by itself. Returns the songs kept.
fn keep_last_likes_in(
    tx: &rusqlite::Transaction<'_>,
    host_id: &str,
    rows: &[LikeRow],
    leaving: &HashSet<i64>,
    now: i64,
) -> anyhow::Result<HashSet<SongKey>> {
    let mut last: std::collections::HashMap<&SongKey, &LikeRow> = Default::default();
    for row in rows {
        last.insert(&row.key, row);
    }
    let mut last: Vec<&LikeRow> = last
        .into_values()
        .filter(|r| leaving.contains(&r.seq) && (r.at != At::Failed || r.given_up()))
        .collect();
    last.sort_by_key(|r| r.seq);
    let mut kept = HashSet::new();
    for row in last {
        let Some(song) = row.set.clone() else {
            continue;
        };
        if row.at == At::Acked && mirror_has_like_in(tx, host_id, &row.key)? {
            continue;
        }
        let Some(track) = track_of_op_in(tx, host_id, song)? else {
            continue;
        };
        if crate::library::like_in(tx, &track, now)? {
            tx.execute(
                "DELETE FROM auto_download_skipped WHERE provider = ?1 AND track_id = ?2",
                params![track.provider, track.id],
            )?;
        }
        kept.insert(row.key.clone());
    }
    Ok(kept)
}

/// Once a like or unlike of a song is settled (the computer has it, or it will never be sent),
/// what was asked about that song BEFORE it must not go out any more: an answer can settle the
/// newer op and leave the older one waiting, and sent later it would undo the newer.
fn drop_superseded_in(tx: &rusqlite::Transaction<'_>, host_id: &str) -> anyhow::Result<()> {
    let rows = like_rows_in(tx, host_id)?;
    let mut settled: std::collections::HashMap<&SongKey, &LikeRow> = Default::default();
    for row in rows
        .iter()
        .filter(|r| matches!(r.at, At::Acked | At::Failed))
    {
        settled.insert(&row.key, row);
    }
    for row in &rows {
        if matches!(row.at, At::Waiting | At::Failed)
            && settled.get(&row.key).is_some_and(|s| s.seq > row.seq)
        {
            delete_in(tx, row.seq)?;
        }
    }
    for row in settled.into_values().filter(|r| r.set.is_none()) {
        for import in imports_with_in(tx, host_id, &row.key)? {
            if import.at_rest && import.seq < row.seq {
                take_from_import_in(tx, import, &row.key)?;
            }
        }
    }
    Ok(())
}

/// The computer may take a song's ops in another order than they were made: it refuses a like (its
/// list is full), takes the unlike behind it, the answer is lost, and when both are sent again the
/// like goes in while the log answers for the unlike. The places in its log tell: the user's last
/// word is then said once more, as a new op. (A computer whose numbers never come right is not
/// asked for ever.)
fn repeat_overtaken_in(
    tx: &rusqlite::Transaction<'_>,
    host_id: &str,
    now: i64,
) -> anyhow::Result<()> {
    let rows = like_rows_in(tx, host_id)?;
    for last in rows
        .iter()
        .filter(|r| !rows.iter().any(|n| n.key == r.key && n.seq > r.seq))
    {
        let Some(place) = last.host_seq.filter(|_| last.at == At::Acked) else {
            continue;
        };
        let after = |seq: i64, other: Option<i64>| seq < last.seq && other > Some(place);
        let overtaken = rows.iter().any(|r| {
            r.key == last.key
                && r.at == At::Acked
                && r.set.is_some() != last.set.is_some()
                && after(r.seq, r.host_seq)
        }) || last.set.is_none()
            && imports_with_in(tx, host_id, &last.key)?
                .iter()
                .any(|i| after(i.seq, i.host_seq));
        if !overtaken {
            continue;
        }
        let (payload, tries): (String, i64) = tx.query_row(
            "SELECT payload_json, attempts FROM lan_outbox WHERE seq = ?1",
            [last.seq],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if tries >= MAX_ATTEMPTS {
            // Not asked again. An unlike still counts here (a like stays by itself, see
            // `keep_last_likes_in`).
            if last.set.is_none() {
                hide_in(tx, host_id, &last.key, now)?;
            }
            continue;
        }
        let retry_at = if tries == 0 {
            0
        } else {
            now + backoff_secs(tries)
        };
        let mut raw: RawOp = serde_json::from_str(&payload)?;
        raw.op_id = uuid_in(tx)?;
        tx.execute(
            "UPDATE lan_outbox SET op_id = ?1, payload_json = ?2, state = 'pending',
                    sent_once = 0, answer_unknown = 0, attempts = attempts + 1,
                    next_retry_at = ?4, acked_host_seq = NULL, last_error = NULL
             WHERE seq = ?3",
            params![raw.op_id, serde_json::to_string(&raw)?, last.seq, retry_at],
        )?;
    }
    Ok(())
}

/// Acknowledged ops the active mirror covers leave the overlay. One that a newer op of the same
/// song still waits behind stays until that one is settled ([`repeat_overtaken_in`] needs both).
fn drop_covered_in(
    tx: &rusqlite::Transaction<'_>,
    host_id: &str,
    device_applied_seq: i64,
    now: i64,
) -> anyhow::Result<usize> {
    // Without a place in the host's log (rows of an older build) an op is covered too: nothing
    // later could ever tell.
    let mut covered: HashSet<i64> = tx
        .prepare(
            "SELECT seq FROM lan_outbox WHERE host_id = ?1 AND state = 'acked'
               AND (acked_host_seq IS NULL OR acked_host_seq <= ?2)",
        )?
        .query_map(params![host_id, device_applied_seq], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    if covered.is_empty() {
        return Ok(0);
    }
    let rows = like_rows_in(tx, host_id)?;
    for open in rows
        .iter()
        .filter(|r| matches!(r.at, At::Waiting | At::Sending))
    {
        for r in rows
            .iter()
            .filter(|r| r.key == open.key && r.seq < open.seq)
        {
            covered.remove(&r.seq);
        }
        if open.set.is_none() {
            for i in imports_with_in(tx, host_id, &open.key)? {
                if i.seq < open.seq {
                    covered.remove(&i.seq);
                }
            }
        }
    }
    let kept = keep_last_likes_in(tx, host_id, &rows, &covered, now)?;
    for seq in &covered {
        delete_in(tx, *seq)?;
    }
    Ok(kept.len())
}

/// Too many tries for the ops `seqs` (no longer in flight). A like becomes the phone's own and is
/// not tried again.
/// Anything else stays failed and can be tried again ([`Store::lan_outbox_retry_failed`]), with
/// what is known about its outcome; an unlike hides its song until it is taken after all. Returns how many likes were kept.
fn give_up_in(
    tx: &rusqlite::Transaction<'_>,
    host_id: &str,
    seqs: &HashSet<i64>,
    now: i64,
) -> anyhow::Result<usize> {
    if seqs.is_empty() {
        return Ok(0);
    }
    let rows = like_rows_in(tx, host_id)?;
    let kept = keep_last_likes_in(tx, host_id, &rows, seqs, now)?;
    // A given-up like the computer may have all the same, with an unlike behind it that was sent,
    // too: the computer may have taken them the other way round and nobody would hear of it. The
    // unlike goes out as a new op.
    for last in rows
        .iter()
        .filter(|r| r.set.is_none() && r.sent && !seqs.contains(&r.seq) && is_last_word(&rows, r))
    {
        if last.at == At::Waiting
            && rows
                .iter()
                .any(|r| r.key == last.key && r.set.is_some() && r.sent && seqs.contains(&r.seq))
        {
            let payload: String = tx.query_row(
                "SELECT payload_json FROM lan_outbox WHERE seq = ?1",
                [last.seq],
                |r| r.get(0),
            )?;
            let mut raw: RawOp = serde_json::from_str(&payload)?;
            raw.op_id = uuid_in(tx)?;
            tx.execute(
                "UPDATE lan_outbox SET op_id = ?1, payload_json = ?2, sent_once = 0,
                        answer_unknown = 0
                 WHERE seq = ?3",
                params![raw.op_id, serde_json::to_string(&raw)?, last.seq],
            )?;
        }
    }
    let mut never_made: Vec<String> = Vec::new();
    for seq in seqs {
        let row = rows.iter().find(|r| r.seq == *seq);
        if let Some(r) = row.filter(|r| r.set.is_none() && is_last_word(&rows, r)) {
            hide_from_in(tx, host_id, &r.key, now, r.seq)?;
        }
        match row.filter(|r| kept.contains(&r.key)) {
            Some(_) => delete_in(tx, *seq)?,
            None => {
                let payload: Option<String> = tx
                    .query_row(
                        "UPDATE lan_outbox SET state = 'failed', last_error = 'protocol'
                     WHERE seq = ?1 RETURNING payload_json",
                        [seq],
                        |r| r.get(0),
                    )
                    .optional()?;
                // (gone already: a like that the given-up unlike behind it took back)
                let Some(payload) = payload else { continue };
                // A list whose create was given up is never made: what names it fails with it
                // (otherwise the adds would go on alone and be refused by the computer).
                if let Some(LibraryOp::PlaylistCreate { client_uid, .. }) = op_of_payload(&payload)
                {
                    never_made.push(client_uid);
                }
            }
        }
    }
    for list in &never_made {
        fail_dependents_in(tx, host_id, list)?;
    }
    drop_superseded_in(tx, host_id)?;
    Ok(kept.len())
}

/// What an op is about: the songs of a like, or the list. Ops that share one belong together.
fn chains_of(op: &LibraryOp) -> Vec<String> {
    let song = |k: OpTrackKey| {
        let (provider, id) = song_key(&k);
        format!("song:{provider}:{id}")
    };
    match op {
        LibraryOp::LikeSet { track } => vec![song(track.key())],
        LibraryOp::LikeUnset { track } => vec![song(track.clone())],
        LibraryOp::LikesImport { items } => items.iter().map(|t| song(t.key())).collect(),
        op => op_list(op)
            .map(|l| format!("list:{l}"))
            .into_iter()
            .collect(),
    }
}

/// Ops of an unproven home the owner may drop: never sent, or refused by the computer without
/// being applied (paused for `edits_off`, `revoked` or a client-id problem, whether or not they
/// left the phone once). Ops in flight (`sending`) or whose outcome is unknown
/// (`answer_unknown`: a lost reply, a network error, an interrupted send) stay: the computer may
/// have applied them, and a later refusal of the whole request says nothing about that. What the
/// user did after ANY op that stays, to the same song or list, stays with it: dropping only the
/// correction would bring back what was corrected. (An op that failed for good is no such op: it
/// is never sent.)
fn discardable_in(conn: &rusqlite::Connection, host_id: &str) -> anyhow::Result<HashSet<i64>> {
    let rows: Vec<(i64, String, bool, bool)> = conn
        .prepare(
            "SELECT o.seq, o.payload_json,
                    o.state IN ('pending', 'paused') AND o.sent_once = 0
                    OR o.state = 'paused' AND o.answer_unknown = 0
                       AND COALESCE(o.last_error, '') IN
                           ('edits_off', 'revoked', 'client_id_conflict', 'client_id_mismatch'),
                    o.state != 'failed' OR COALESCE(o.last_error, 'protocol') = 'protocol'
             FROM lan_outbox o JOIN lan_hosts h ON h.host_id = o.host_id
             WHERE o.host_id = ?1 AND h.account_home = 1 AND h.mirror_scope != 'account'
             ORDER BY o.seq",
        )?
        .query_map([host_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<Result<_, _>>()?;
    let mut unsettled: HashSet<String> = HashSet::new();
    let mut out = HashSet::new();
    for (seq, payload, may_drop, counts) in rows {
        let chains = op_of_payload(&payload)
            .map(|op| chains_of(&op))
            .unwrap_or_default();
        if may_drop && !chains.iter().any(|c| unsettled.contains(c)) {
            out.insert(seq);
        } else if counts {
            unsettled.extend(chains);
        }
    }
    Ok(out)
}

/// `host_id` stops being the account home. Its unconfirmed likes become the phone's own; every
/// other op it had waiting (list edits, removed likes) is failed for good: it must not be applied
/// there later, when the user has long moved on, and it does not vanish unseen either (it counts
/// as failed on that computer's page and in the question before it is forgotten). A song unliked
/// here stays hidden in what that computer shows.
fn retire_home_ops_in(
    tx: &rusqlite::Transaction<'_>,
    host_id: &str,
    now: i64,
) -> anyhow::Result<usize> {
    let open: Vec<(i64, bool)> = tx
        .prepare(
            "SELECT seq, state = 'acked' FROM lan_outbox WHERE host_id = ?1
               AND (state != 'failed' OR COALESCE(last_error, 'protocol') = 'protocol')",
        )?
        .query_map([host_id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let rows = like_rows_in(tx, host_id)?;
    let leaving: HashSet<i64> = open.iter().map(|(seq, _)| *seq).collect();
    let kept = keep_last_likes_in(tx, host_id, &rows, &leaving, now)?;
    for (seq, acked) in open {
        let row = rows.iter().find(|r| r.seq == seq);
        let last = row.filter(|r| is_last_word(&rows, r));
        if let Some(r) = last.filter(|r| r.set.is_none()) {
            // (also one the computer confirmed: its list is not read at once any more)
            hide_in(tx, host_id, &r.key, now)?;
        }
        // Done: what the computer confirmed, a like that is the phone's own now, and what a later
        // op of the same song replaced.
        if acked || row.is_some() && last.is_none_or(|r| kept.contains(&r.key)) {
            delete_in(tx, seq)?;
        } else {
            fail_in(tx, seq, HOME_CHANGED)?;
        }
    }
    forget_notes_in(tx, host_id, false, now)?;
    Ok(kept.len())
}

/// The computer is being forgotten: the likes it had waiting stay with the phone. (Its rows go
/// with it.)
pub(crate) fn keep_likes_of_forgotten_host_in(
    tx: &rusqlite::Transaction<'_>,
    host_id: &str,
    now: i64,
) -> anyhow::Result<usize> {
    let rows = like_rows_in(tx, host_id)?;
    let all: HashSet<i64> = rows.iter().map(|r| r.seq).collect();
    let kept = keep_last_likes_in(tx, host_id, &rows, &all, now)?;
    tx.execute("DELETE FROM lan_outbox WHERE host_id = ?1", [host_id])?;
    Ok(kept.len())
}

/// What the like ops and notes of a computer said when its likes moved to record sync.
#[derive(Debug, Default)]
pub(crate) struct SettledLikes {
    /// Songs this phone liked and the computer was told of.
    pub told: HashSet<SongKey>,
    /// Songs whose like was still to be sent: the user's word, not a leftover.
    pub fresh: HashSet<SongKey>,
    /// The phone's own likes changed.
    pub changed: bool,
}

/// The first merge with `host_id` read all its likes into the phone's own: what the outbox and the
/// notes still say about likes is applied there too and goes. Songs are named as ops name them
/// (`local`: a file of that computer).
pub(crate) fn settle_likes_for_records_in(
    tx: &rusqlite::Transaction<'_>,
    host_id: &str,
    now: i64,
) -> anyhow::Result<SettledLikes> {
    let mut out = SettledLikes::default();
    let own = |key: &SongKey| {
        if key.0 == crate::LOCAL_PROVIDER {
            let id = crate::lan::lan_track_id(host_id, &key.1);
            (crate::LAN_PROVIDER.to_string(), id)
        } else {
            key.clone()
        }
    };
    let notes: Vec<(SongKey, bool, i64)> = tx
        .prepare(
            "SELECT provider, song_id, hidden != 0, noted_at FROM lan_like_notes
             WHERE host_id = ?1",
        )?
        .query_map([host_id], |r| {
            Ok(((r.get(0)?, r.get(1)?), r.get(2)?, r.get(3)?))
        })?
        .collect::<Result<_, _>>()?;
    for (key, hidden, at) in notes {
        if !hidden {
            out.told.insert(key);
            continue;
        }
        // Removed on this phone, the computer was not told: the later word counts.
        let (provider, id) = own(&key);
        let row = crate::sync::row_in(tx, "like", &format!("{provider}:{id}"))?;
        if row.is_none_or(|r| r.stamp <= at) {
            out.changed |= crate::library::unlike_in(tx, &provider, &id)?;
        }
    }
    let imports: Vec<(String, bool)> = tx
        .prepare(
            "SELECT payload_json, sent_once != 0 FROM lan_outbox
             WHERE host_id = ?1 AND kind = 'likes_import'",
        )?
        .query_map([host_id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    for (payload, sent) in imports {
        if let Some(LibraryOp::LikesImport { items }) = op_of_payload(&payload) {
            let to = if sent { &mut out.told } else { &mut out.fresh };
            to.extend(items.iter().map(|t| song_key(&t.key())));
        }
    }
    // Likes the running move has not looked at yet.
    let ahead: Vec<SongKey> = tx
        .prepare(
            "SELECT l.provider, l.id FROM liked l JOIN lan_migration_jobs j ON j.id = 1
             WHERE j.host_id = ?1 AND j.state = 'running' AND j.include_likes = 1
               AND j.likes_cursor_seq >= 0 AND l.seq > j.likes_cursor_seq",
        )?
        .query_map([host_id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    out.fresh.extend(ahead);
    let mut last: std::collections::HashMap<SongKey, LikeRow> = Default::default();
    for row in like_rows_in(tx, host_id)? {
        if row.set.is_some() && row.sent {
            out.told.insert(row.key.clone());
        }
        last.insert(row.key.clone(), row);
    }
    let mut last: Vec<LikeRow> = last.into_values().collect();
    last.sort_by_key(|r| r.seq);
    for row in last {
        // The computer has it (its list says what became of it), or refused it.
        if row.at == At::Acked || row.at == At::Failed && !row.given_up() {
            continue;
        }
        match row.set {
            Some(song) => {
                if let Some(track) = track_of_op_in(tx, host_id, song)?
                    && crate::library::like_in(tx, &track, now)?
                {
                    tx.execute(
                        "DELETE FROM auto_download_skipped WHERE provider = ?1 AND track_id = ?2",
                        params![track.provider, track.id],
                    )?;
                    out.changed = true;
                }
                out.fresh.insert(row.key);
            }
            None => {
                let (provider, id) = own(&row.key);
                out.changed |= crate::library::unlike_in(tx, &provider, &id)?;
            }
        }
    }
    tx.execute(
        "DELETE FROM lan_outbox WHERE host_id = ?1
           AND kind IN ('like_set', 'like_unset', 'likes_import')",
        [host_id],
    )?;
    tx.execute("DELETE FROM lan_like_notes WHERE host_id = ?1", [host_id])?;
    Ok(out)
}

/// The song an op names as the phone's own likes hold it. A file of the computer takes its tags
/// from the mirror; `None` when the mirror does not know it.
fn track_of_op_in(
    tx: &rusqlite::Transaction<'_>,
    host_id: &str,
    song: OpTrack,
) -> anyhow::Result<Option<Track>> {
    Ok(match song {
        OpTrack::Ytmusic {
            id,
            title,
            artists,
            album,
            duration_ms,
        } => Some(phone_track(id, title, artists, album, duration_ms)),
        OpTrack::HostLocal { track_id } => {
            crate::lan::mirror_track_in(tx, host_id, &track_id)?.map(|t| t.to_track(host_id))
        }
    })
}

/// [`Store::lan_outbox_enqueue_after`] inside a caller's write transaction. On `Err` the caller
/// must not commit.
pub(crate) fn enqueue_ops_in(
    tx: &rusqlite::Transaction<'_>,
    host_id: &str,
    ops: Vec<LibraryOp>,
    now: i64,
    delay_secs: i64,
    provisional: bool,
) -> anyhow::Result<Result<Vec<String>, EnqueueError>> {
    let now_ms = now.saturating_mul(1000);
    let hold_until = if delay_secs > 0 {
        now.saturating_add(delay_secs)
    } else {
        0
    };
    if provisional {
        tx.execute(
            "UPDATE lan_hosts SET account_home = 1 WHERE host_id = ?1
               AND refreshed_at IS NOT NULL
               AND NOT EXISTS (SELECT 1 FROM lan_hosts WHERE account_home = 1)",
            [host_id],
        )?;
    }
    let home: i64 = tx
        .query_row(
            "SELECT account_home FROM lan_hosts WHERE host_id = ?1",
            [host_id],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0);
    if home == 0 {
        return Ok(Err(EnqueueError::NotAccountHome));
    }
    // A row written while an earlier, already sent op still waits out its backoff inherits
    // that backoff: it must not go (and be confirmed) before the op whose answer was lost.
    let inherited: i64 = tx.query_row(
        "SELECT COALESCE(MAX(next_retry_at), 0) FROM lan_outbox
         WHERE host_id = ?1 AND state = 'pending' AND sent_once = 1",
        [host_id],
        |r| r.get(0),
    )?;
    let mut ids = Vec::new();
    for op in ops {
        let raw = RawOp {
            op_id: uuid_in(tx)?,
            base_revision: 0,
            client_ts_ms: now_ms,
            op: serde_json::to_value(&op)?,
        };
        let payload = serde_json::to_string(&raw)?;
        if payload.len() > MAX_SINGLE_OP_BYTES {
            return Ok(Err(EnqueueError::TooLarge));
        }
        // A held list deletion is not folded away now: it must stay a row the user can take
        // back. When its undo window ends it joins the queue and is compacted then.
        let held_delete = hold_until > 0 && matches!(op, LibraryOp::PlaylistDelete { .. });
        if !held_delete && compact_in(tx, host_id, &op)? {
            continue;
        }
        let (n, bytes): (i64, i64) = tx.query_row(
            "SELECT COUNT(*), COALESCE(SUM(length(payload_json)), 0) FROM lan_outbox
             WHERE host_id = ?1 AND state != 'acked'",
            [host_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if usize::try_from(n).unwrap_or(usize::MAX) >= MAX_OUTBOX_OPS
            || usize::try_from(bytes)
                .unwrap_or(usize::MAX)
                .saturating_add(payload.len())
                > MAX_OUTBOX_BYTES
        {
            return Ok(Err(EnqueueError::Full));
        }
        tx.execute(
            "INSERT INTO lan_outbox
                 (host_id, op_id, kind, payload_json, created_at_ms, state, next_retry_at,
                  hold_until)
             VALUES (?1, ?2, ?3, ?4, ?5, 'pending', ?7, ?6)",
            params![
                host_id,
                raw.op_id,
                op.kind(),
                payload,
                now_ms,
                hold_until,
                inherited
            ],
        )?;
        ids.push(raw.op_id);
    }
    Ok(Ok(ids))
}

/// A new like or unlike of a song replaces one that failed earlier: sent again later ("Tekrar
/// dene") the old one would undo the newer choice.
fn drop_failed_likes_in(
    tx: &rusqlite::Transaction<'_>,
    host_id: &str,
    key: &SongKey,
) -> anyhow::Result<()> {
    for row in like_rows_in(tx, host_id)? {
        if row.key == *key && row.at == At::Failed {
            delete_in(tx, row.seq)?;
        }
    }
    Ok(())
}

/// Folds an op into what is already waiting. True when the op is absorbed (nothing to queue).
fn compact_in(
    tx: &rusqlite::Transaction<'_>,
    host_id: &str,
    op: &LibraryOp,
) -> anyhow::Result<bool> {
    let pending =
        |tx: &rusqlite::Transaction<'_>, kind: &str| -> anyhow::Result<Vec<(i64, RawOp)>> {
            let mut stmt = tx.prepare(
                "SELECT seq, payload_json FROM lan_outbox
             WHERE host_id = ?1 AND state IN ('pending', 'paused') AND sent_once = 0
               AND kind = ?2
             ORDER BY seq",
            )?;
            let rows = stmt
                .query_map(params![host_id, kind], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows
                .into_iter()
                .filter_map(|(s, p)| serde_json::from_str::<RawOp>(&p).ok().map(|r| (s, r)))
                .collect())
        };
    match op {
        LibraryOp::LikeSet { track } => {
            // An unlike that never left goes; the like is still sent. Folding both into nothing
            // would trust an earlier like (already sent, or in the mirror) that may have been
            // taken back on the computer meanwhile. For the computer a second like is a no-op.
            let key = song_key(&track.key());
            drop_failed_likes_in(tx, host_id, &key)?;
            tx.execute(
                "UPDATE lan_like_notes SET hidden = 0
                 WHERE host_id = ?1 AND provider = ?2 AND song_id = ?3",
                params![host_id, key.0, key.1],
            )?;
            for (seq, raw) in pending(tx, "like_unset")? {
                if let Ok(LibraryOp::LikeUnset { track: t }) = serde_json::from_value(raw.op)
                    && song_key(&t) == key
                {
                    tx.execute("DELETE FROM lan_outbox WHERE seq = ?1", [seq])?;
                }
            }
            // Absorbed only when the very same like already waits as the last word.
            Ok(like_rows_in(tx, host_id)?
                .into_iter()
                .rfind(|r| r.key == key)
                .is_some_and(|r| r.set.is_some() && r.at == At::Waiting && !r.sent))
        }
        LibraryOp::LikeUnset { track } => {
            let key = song_key(track);
            drop_failed_likes_in(tx, host_id, &key)?;
            let mut folded = false;
            for import in imports_with_in(tx, host_id, &key)? {
                if import.at_rest && !import.sent {
                    take_from_import_in(tx, import, &key)?;
                    folded = true;
                }
            }
            for (seq, raw) in pending(tx, "like_set")? {
                if let Ok(LibraryOp::LikeSet { track: t }) = serde_json::from_value(raw.op)
                    && song_key(&t.key()) == key
                {
                    tx.execute("DELETE FROM lan_outbox WHERE seq = ?1", [seq])?;
                    folded = true;
                }
            }
            // Nothing the computer ever heard of: no trace is left.
            Ok(folded
                && note_of_in(tx, host_id, &key)?.is_none()
                && imports_with_in(tx, host_id, &key)?.is_empty()
                && !like_rows_in(tx, host_id)?.iter().any(|r| r.key == key)
                && !mirror_has_like_in(tx, host_id, &key)?)
        }
        LibraryOp::EntryRemove {
            playlist_id,
            entry_uid,
            ..
        } => {
            for (seq, raw) in pending(tx, "entries_add")? {
                let Ok(LibraryOp::EntriesAdd {
                    playlist_id: pl,
                    mut items,
                    anchor,
                }) = serde_json::from_value::<LibraryOp>(raw.op.clone())
                else {
                    continue;
                };
                if &pl != playlist_id || !items.iter().any(|i| &i.entry_uid == entry_uid) {
                    continue;
                }
                items.retain(|i| &i.entry_uid != entry_uid);
                if items.is_empty() {
                    tx.execute("DELETE FROM lan_outbox WHERE seq = ?1", [seq])?;
                } else {
                    let mut raw = raw;
                    raw.op = serde_json::to_value(LibraryOp::EntriesAdd {
                        playlist_id: pl,
                        items,
                        anchor,
                    })?;
                    tx.execute(
                        "UPDATE lan_outbox SET payload_json = ?1 WHERE seq = ?2",
                        params![serde_json::to_string(&raw)?, seq],
                    )?;
                }
                return Ok(true);
            }
            Ok(false)
        }
        LibraryOp::PlaylistRename { playlist_id, name } => {
            // A rename of a list that was not even made yet changes the create; a rename
            // that follows an unsent rename replaces it.
            for kind in ["playlist_create", "playlist_rename"] {
                for (seq, raw) in pending(tx, kind)? {
                    let Ok(existing) = serde_json::from_value::<LibraryOp>(raw.op.clone()) else {
                        continue;
                    };
                    let rewritten = match existing {
                        LibraryOp::PlaylistCreate { client_uid, .. }
                            if &client_uid == playlist_id =>
                        {
                            LibraryOp::PlaylistCreate {
                                client_uid,
                                name: name.clone(),
                            }
                        }
                        LibraryOp::PlaylistRename { playlist_id: p, .. } if &p == playlist_id => {
                            LibraryOp::PlaylistRename {
                                playlist_id: p,
                                name: name.clone(),
                            }
                        }
                        _ => continue,
                    };
                    let mut raw = raw;
                    raw.op = serde_json::to_value(rewritten)?;
                    tx.execute(
                        "UPDATE lan_outbox SET payload_json = ?1 WHERE seq = ?2",
                        params![serde_json::to_string(&raw)?, seq],
                    )?;
                    return Ok(true);
                }
            }
            Ok(false)
        }
        LibraryOp::PlaylistDelete { playlist_id } => {
            // A list made and deleted before anything was sent leaves no trace, and neither do
            // the unsent ops in between.
            let made = pending(tx, "playlist_create")?.into_iter().any(|(_, raw)| {
                matches!(
                    serde_json::from_value::<LibraryOp>(raw.op),
                    Ok(LibraryOp::PlaylistCreate { client_uid, .. }) if &client_uid == playlist_id
                )
            });
            if !made {
                return Ok(false);
            }
            let rows: Vec<(i64, String)> = {
                let mut stmt = tx.prepare(
                    "SELECT seq, payload_json FROM lan_outbox
                     WHERE host_id = ?1 AND state IN ('pending', 'paused') AND sent_once = 0",
                )?;
                stmt.query_map([host_id], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<Result<_, _>>()?
            };
            for (seq, payload) in rows {
                let names_it = serde_json::from_str::<RawOp>(&payload)
                    .ok()
                    .and_then(|raw| serde_json::from_value::<LibraryOp>(raw.op).ok())
                    .is_some_and(|op| op_list(&op) == Some(playlist_id.as_str()));
                if names_it {
                    tx.execute("DELETE FROM lan_outbox WHERE seq = ?1", [seq])?;
                }
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// Where an anchor puts new entries in `list`: the start, the end, or right after an entry (the
/// end when that entry is not there, like the computer does).
fn anchor_index(list: &[EffectiveEntry], anchor: &crate::library_ops::Anchor) -> usize {
    use crate::library_ops::Anchor;
    match anchor {
        Anchor::Start => 0,
        Anchor::End => list.len(),
        Anchor::After { entry_uid } => list
            .iter()
            .position(|e| e.uid.as_deref() == Some(entry_uid.as_str()))
            .map_or(list.len(), |i| i + 1),
    }
}

/// The list an op is about (its id on the host, or the phone-made id of a create).
pub(crate) fn op_list(op: &LibraryOp) -> Option<&str> {
    match op {
        LibraryOp::EntriesAdd { playlist_id, .. }
        | LibraryOp::EntryRemove { playlist_id, .. }
        | LibraryOp::PlaylistDelete { playlist_id }
        | LibraryOp::PlaylistRename { playlist_id, .. }
        | LibraryOp::EntryMove { playlist_id, .. } => Some(playlist_id),
        LibraryOp::PlaylistCreate { client_uid, .. } => Some(client_uid),
        _ => None,
    }
}

/// The ordering chain of an op: the list it is about, or "likes" for the account's likes. Ops of
/// one chain are sent strictly in the order they were made.
fn chain_key(op: &serde_json::Value) -> String {
    match serde_json::from_value::<LibraryOp>(op.clone()) {
        Ok(op) => op_list(&op).map_or_else(|| "likes".to_string(), |l| format!("list:{l}")),
        Err(_) => "likes".to_string(),
    }
}

/// Held ops whose undo window ended join the queue. A deletion of a list the computer never saw
/// (nothing about it was ever sent) leaves no trace: the list's ops and the deletion are dropped.
fn release_held_in(tx: &rusqlite::Transaction<'_>, host_id: &str, now: i64) -> anyhow::Result<()> {
    let due: Vec<(i64, String)> = {
        let mut stmt = tx.prepare(
            "SELECT seq, payload_json FROM lan_outbox
             WHERE host_id = ?1 AND state = 'pending' AND hold_until > 0 AND hold_until <= ?2
             ORDER BY seq",
        )?;
        stmt.query_map(params![host_id, now], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?
    };
    for (seq, payload) in due {
        tx.execute("UPDATE lan_outbox SET hold_until = 0 WHERE seq = ?1", [seq])?;
        let Some(LibraryOp::PlaylistDelete { playlist_id }) =
            serde_json::from_str::<RawOp>(&payload)
                .ok()
                .and_then(|raw| serde_json::from_value::<LibraryOp>(raw.op).ok())
        else {
            continue;
        };
        let rows: Vec<(i64, String, i64)> = {
            let mut stmt = tx.prepare(
                "SELECT seq, payload_json, sent_once FROM lan_outbox
                 WHERE host_id = ?1 AND state IN ('pending', 'paused')",
            )?;
            stmt.query_map([host_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<Result<_, _>>()?
        };
        let mut made = false;
        let mut all_unsent = true;
        let mut mine: Vec<i64> = Vec::new();
        for (s, p, sent) in rows {
            let Some(op) = serde_json::from_str::<RawOp>(&p)
                .ok()
                .and_then(|raw| serde_json::from_value::<LibraryOp>(raw.op).ok())
            else {
                continue;
            };
            if op_list(&op) != Some(playlist_id.as_str()) {
                continue;
            }
            if matches!(op, LibraryOp::PlaylistCreate { .. }) {
                made = true;
            }
            if sent != 0 {
                all_unsent = false;
            }
            mine.push(s);
        }
        if made && all_unsent {
            for s in mine {
                tx.execute("DELETE FROM lan_outbox WHERE seq = ?1", [s])?;
            }
        }
    }
    Ok(())
}

/// The computer refused to make a list: every op of the phone that names it fails with it.
fn fail_dependents_in(
    tx: &rusqlite::Transaction<'_>,
    host_id: &str,
    list: &str,
) -> anyhow::Result<()> {
    let rows: Vec<(i64, String)> = {
        let mut stmt = tx.prepare(
            "SELECT seq, payload_json FROM lan_outbox
             WHERE host_id = ?1 AND state IN ('pending', 'paused')",
        )?;
        stmt.query_map([host_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?
    };
    for (seq, payload) in rows {
        let names_it = serde_json::from_str::<RawOp>(&payload)
            .ok()
            .and_then(|raw| serde_json::from_value::<LibraryOp>(raw.op).ok())
            .is_some_and(|op| op_list(&op) == Some(list));
        if names_it {
            tx.execute(
                "UPDATE lan_outbox SET state = 'failed', last_error = 'dependency',
                        answer_unknown = 0 WHERE seq = ?1",
                [seq],
            )?;
        }
    }
    Ok(())
}

/// A random version-4 UUID from SQLite's generator.
pub(crate) fn uuid_in(conn: &rusqlite::Connection) -> anyhow::Result<String> {
    Ok(
        conn.query_row(&format!("SELECT {}", crate::schema::SQL_UUID4), [], |r| {
            r.get(0)
        })?,
    )
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicI64, Ordering};

    use super::*;
    use crate::LanHostRecord;
    use crate::library_ops::{Anchor, OpEntryAdd};

    const HOST: &str = "11111111-1111-4111-8111-111111111111";

    fn uid(n: u32) -> String {
        format!("00000000-0000-4000-8000-{n:012}")
    }

    fn song(n: u32) -> OpTrack {
        OpTrack::Ytmusic {
            id: format!("vid{n:08}"),
            title: format!("Şarkı {n}"),
            artists: Vec::new(),
            album: None,
            duration_ms: None,
        }
    }

    fn add(list: &str, n: u32) -> LibraryOp {
        LibraryOp::EntriesAdd {
            playlist_id: list.to_string(),
            items: vec![OpEntryAdd {
                entry_uid: uid(1000 + n),
                track: song(n),
            }],
            anchor: Anchor::End,
        }
    }

    fn create(list: &str) -> LibraryOp {
        LibraryOp::PlaylistCreate {
            client_uid: list.to_string(),
            name: "Liste".into(),
        }
    }

    /// A store with one account-home host and a clock the test moves.
    fn setup() -> (Store, Arc<AtomicI64>) {
        let now = Arc::new(AtomicI64::new(1_700_000_000));
        let c = now.clone();
        let s = Store::open_in_memory()
            .unwrap()
            .with_clock(Arc::new(move || c.load(Ordering::SeqCst)));
        s.lan_host_put(&LanHostRecord {
            host_id: HOST.into(),
            label: "Bilgisayar".into(),
            address: "127.0.0.1".into(),
            port: 1,
            fingerprint: "f".into(),
            device_id: uid(7),
            paired_at: 1,
            active_snapshot: None,
            catalog_revision: 0,
            refreshed_at: None,
            stale: false,
        })
        .unwrap();
        s.lan_set_account_home(HOST).unwrap();
        (s, now)
    }

    fn put(s: &Store, op: LibraryOp) -> String {
        s.lan_outbox_enqueue(HOST, vec![op])
            .unwrap()
            .unwrap()
            .into_iter()
            .next()
            .unwrap_or_default()
    }

    fn kinds(s: &Store) -> Vec<String> {
        s.lan_outbox_list(HOST)
            .unwrap()
            .into_iter()
            .map(|o| o.kind)
            .collect()
    }

    fn result(id: &str, status: OpStatus, code: Option<&str>) -> OpResult {
        let host_seq = matches!(status, OpStatus::Applied | OpStatus::AlreadyApplied).then_some(1);
        OpResult {
            op_id: id.to_string(),
            status,
            host_seq,
            added: None,
            skipped: None,
            reason: None,
            code: code.map(str::to_string),
            mapped_playlist_id: None,
        }
    }

    #[test]
    fn order_per_list_a_create_is_never_overtaken_by_its_adds() {
        let (s, now) = setup();
        let list = uid(1);
        let c = put(&s, create(&list));
        let taken = s.lan_outbox_take_batch(HOST, 50, 1 << 20).unwrap();
        assert_eq!(taken.len(), 1);
        // The network failed: the create waits (backoff) ...
        s.lan_outbox_retry_later(HOST, &[c], false, true).unwrap();
        // ... and what is queued meanwhile, for the same list or any other, inherits that
        // backoff: nothing goes before the op whose answer may have been lost.
        put(&s, add(&list, 1));
        put(&s, LibraryOp::LikeSet { track: song(9) });
        assert!(
            s.lan_outbox_take_batch(HOST, 50, 1 << 20)
                .unwrap()
                .is_empty()
        );
        // Once the backoff is over everything goes together, in the order it was made.
        now.fetch_add(120, Ordering::SeqCst);
        let taken = s.lan_outbox_take_batch(HOST, 50, 1 << 20).unwrap();
        let ks: Vec<&str> = taken.iter().map(|o| o.kind.as_str()).collect();
        assert_eq!(ks, ["playlist_create", "entries_add", "like_set"]);
    }

    #[test]
    fn a_new_op_never_goes_before_a_sent_op_whose_answer_was_lost() {
        let (s, now) = setup();
        let list = uid(1);
        let rename = put(
            &s,
            LibraryOp::PlaylistRename {
                playlist_id: list.clone(),
                name: "B".into(),
            },
        );
        let taken = s.lan_outbox_take_batch(HOST, 50, 1 << 20).unwrap();
        assert_eq!(taken[0].op_id, rename);
        // Answer lost: the rename is unconfirmed, the host may have applied it.
        s.lan_outbox_retry_later(HOST, std::slice::from_ref(&rename), false, true)
            .unwrap();
        assert!(s.lan_outbox_has_unconfirmed_sent(HOST, &[]).unwrap());
        // Another chain's op written meanwhile waits too, so the confirmed counter cannot pass
        // the rename and let the host prune the log entry that would answer a resend.
        put(&s, LibraryOp::LikeSet { track: song(9) });
        assert!(
            s.lan_outbox_take_batch(HOST, 50, 1 << 20)
                .unwrap()
                .is_empty()
        );
        now.fetch_add(120, Ordering::SeqCst);
        let taken = s.lan_outbox_take_batch(HOST, 50, 1 << 20).unwrap();
        assert_eq!(taken[0].op_id, rename, "the older op goes first");
        assert_eq!(taken.len(), 2);
        let ids: Vec<String> = taken.iter().map(|o| o.op_id.clone()).collect();
        // The rename is being sent AGAIN: if this answer is lost too, the host's log must still
        // know it, so its own request holds the log back as well. A first send does not.
        assert!(s.lan_outbox_has_unconfirmed_sent(HOST, &ids).unwrap());
        let results: Vec<OpResult> = ids
            .iter()
            .map(|id| result(id, OpStatus::Applied, None))
            .collect();
        s.lan_outbox_apply_response(HOST, &ids, &results, 1, "g", 1)
            .unwrap();
        assert!(!s.lan_outbox_has_unconfirmed_sent(HOST, &[]).unwrap());
    }

    #[test]
    fn a_create_given_up_for_good_takes_the_adds_of_its_list_with_it() {
        let (s, now) = setup();
        let list = uid(7);
        let c = put(&s, create(&list));
        put(&s, add(&list, 1));
        let other = put(&s, LibraryOp::LikeSet { track: song(5) });
        for _ in 0..MAX_ATTEMPTS {
            now.fetch_add(1000, Ordering::SeqCst);
            let taken = s.lan_outbox_take_batch(HOST, 1, 1 << 20).unwrap();
            assert_eq!(taken[0].op_id, c);
            s.lan_outbox_retry_later(HOST, std::slice::from_ref(&c), true, true)
                .unwrap();
        }
        let rows = s.lan_outbox_list(HOST).unwrap();
        let state = |kind: &str| {
            rows.iter()
                .find(|o| o.kind == kind)
                .map(|o| (o.state.clone(), o.last_error.clone()))
                .unwrap()
        };
        assert_eq!(state("playlist_create").0, "failed");
        assert_eq!(
            state("entries_add"),
            ("failed".to_string(), Some("dependency".to_string()))
        );
        assert_eq!(state("like_set").0, "pending");
        let _ = other;
    }

    #[test]
    fn backoff_is_one_per_host() {
        let (s, now) = setup();
        let a = put(&s, LibraryOp::LikeSet { track: song(1) });
        let b = put(&s, LibraryOp::LikeSet { track: song(2) });
        let taken = s.lan_outbox_take_batch(HOST, 1, 1 << 20).unwrap();
        assert_eq!(taken[0].op_id, a);
        s.lan_outbox_retry_later(HOST, &[a], false, true).unwrap();
        // The other waiting op does not jump the queue while the host is unreachable.
        assert!(
            s.lan_outbox_take_batch(HOST, 50, 1 << 20)
                .unwrap()
                .is_empty()
        );
        now.fetch_add(10, Ordering::SeqCst);
        let taken = s.lan_outbox_take_batch(HOST, 50, 1 << 20).unwrap();
        assert_eq!(taken.len(), 2);
        assert!(taken.iter().any(|o| o.op_id == b));
    }

    #[test]
    fn only_never_sent_rows_are_folded() {
        let (s, now) = setup();
        // Never sent: a like and its unlike leave no trace.
        put(&s, LibraryOp::LikeSet { track: song(1) });
        put(
            &s,
            LibraryOp::LikeUnset {
                track: song(1).key(),
            },
        );
        assert!(kinds(&s).is_empty());
        // Sent once (the answer may have been lost): the unlike is a new op, nothing is folded.
        put(&s, LibraryOp::LikeSet { track: song(2) });
        let taken = s.lan_outbox_take_batch(HOST, 50, 1 << 20).unwrap();
        s.lan_outbox_retry_later(HOST, &[taken[0].op_id.clone()], false, true)
            .unwrap();
        put(
            &s,
            LibraryOp::LikeUnset {
                track: song(2).key(),
            },
        );
        assert_eq!(kinds(&s), ["like_set", "like_unset"]);
        // A rename of an unsent create rewrites it; after the create was sent it is its own op.
        let list = uid(2);
        put(&s, create(&list));
        put(
            &s,
            LibraryOp::PlaylistRename {
                playlist_id: list.clone(),
                name: "Yeni".into(),
            },
        );
        assert_eq!(
            kinds(&s).iter().filter(|k| *k == "playlist_rename").count(),
            0
        );
        now.fetch_add(120, Ordering::SeqCst);
        let taken = s.lan_outbox_take_batch(HOST, 50, 1 << 20).unwrap();
        let ids: Vec<String> = taken.iter().map(|o| o.op_id.clone()).collect();
        s.lan_outbox_retry_later(HOST, &ids, false, true).unwrap();
        put(
            &s,
            LibraryOp::PlaylistRename {
                playlist_id: list,
                name: "Başka".into(),
            },
        );
        assert_eq!(
            kinds(&s).iter().filter(|k| *k == "playlist_rename").count(),
            1
        );
    }

    #[test]
    fn deleting_a_never_sent_list_stays_undoable_then_leaves_no_trace() {
        let (s, now) = setup();
        let list = uid(3);
        put(&s, create(&list));
        put(&s, add(&list, 1));
        // Offline / edits off: nothing about the list ever left the phone.
        s.lan_outbox_pause(HOST, "edits_off").unwrap();
        let del = s
            .lan_outbox_enqueue_after(
                HOST,
                vec![LibraryOp::PlaylistDelete {
                    playlist_id: list.clone(),
                }],
                DELETE_UNDO_SECS,
            )
            .unwrap()
            .unwrap()
            .remove(0);
        // The deletion is a real row (no id-less absorption), and nothing goes meanwhile.
        assert_eq!(
            kinds(&s),
            ["playlist_create", "entries_add", "playlist_delete"]
        );
        assert!(
            s.lan_outbox_take_batch(HOST, 50, 1 << 20)
                .unwrap()
                .is_empty()
        );
        // Undo: only the deletion goes; the list and its song are still queued.
        assert!(s.lan_outbox_cancel(HOST, &del).unwrap());
        assert_eq!(kinds(&s), ["playlist_create", "entries_add"]);
        // Delete again and let the window pass: the whole never-sent list leaves no trace.
        s.lan_outbox_enqueue_after(
            HOST,
            vec![LibraryOp::PlaylistDelete { playlist_id: list }],
            DELETE_UNDO_SECS,
        )
        .unwrap()
        .unwrap();
        now.fetch_add(DELETE_UNDO_SECS + 1, Ordering::SeqCst);
        assert!(
            s.lan_outbox_take_batch(HOST, 50, 1 << 20)
                .unwrap()
                .is_empty()
        );
        assert!(kinds(&s).is_empty());
    }

    #[test]
    fn deleting_a_sent_list_goes_after_the_window_and_cannot_be_taken_back_then() {
        let (s, now) = setup();
        let list = uid(4);
        let c = put(&s, create(&list));
        let taken = s.lan_outbox_take_batch(HOST, 50, 1 << 20).unwrap();
        assert_eq!(taken.len(), 1);
        s.lan_outbox_retry_later(HOST, &[c], false, true).unwrap();
        let del = s
            .lan_outbox_enqueue_after(
                HOST,
                vec![LibraryOp::PlaylistDelete { playlist_id: list }],
                DELETE_UNDO_SECS,
            )
            .unwrap()
            .unwrap()
            .remove(0);
        now.fetch_add(DELETE_UNDO_SECS + 70, Ordering::SeqCst);
        let taken = s.lan_outbox_take_batch(HOST, 50, 1 << 20).unwrap();
        let ks: Vec<&str> = taken.iter().map(|o| o.kind.as_str()).collect();
        assert_eq!(ks, ["playlist_create", "playlist_delete"]);
        assert!(!s.lan_outbox_cancel(HOST, &del).unwrap());
    }

    #[test]
    fn a_full_backup_space_holds_back_only_its_own_list() {
        let (s, now) = setup();
        let (a, b) = (uid(5), uid(6));
        let add_a = put(&s, add(&a, 1));
        let add_b = put(&s, add(&b, 2));
        let like = put(&s, LibraryOp::LikeSet { track: song(3) });
        let taken = s.lan_outbox_take_batch(HOST, 50, 1 << 20).unwrap();
        assert_eq!(taken.len(), 3);
        let ids: Vec<String> = taken.iter().map(|o| o.op_id.clone()).collect();
        let results = vec![
            result(&add_a, OpStatus::NotProcessed, Some("backup_quota_full")),
            result(&add_b, OpStatus::Applied, None),
            result(&like, OpStatus::Applied, None),
        ];
        let r = s
            .lan_outbox_apply_response(HOST, &ids, &results, 3, "g", 1)
            .unwrap();
        assert_eq!((r.acked, r.paused), (2, 1));
        // New ops for both lists: list A's waits behind its paused op, B's goes.
        put(&s, add(&a, 4));
        put(&s, add(&b, 5));
        let taken = s.lan_outbox_take_batch(HOST, 50, 1 << 20).unwrap();
        assert_eq!(taken.len(), 1);
        assert!(matches!(&taken[0].raw.op["playlist_id"], serde_json::Value::String(p) if *p == b));
        // After the retry time the held list's ops go again, in order.
        assert_eq!(s.lan_outbox_resume_quota(HOST, false).unwrap(), 0);
        now.fetch_add(QUOTA_RETRY_SECS + 1, Ordering::SeqCst);
        assert_eq!(s.lan_outbox_resume_quota(HOST, false).unwrap(), 1);
        let taken = s.lan_outbox_take_batch(HOST, 50, 1 << 20).unwrap();
        assert_eq!(taken.len(), 2);
        assert_eq!(taken[0].op_id, add_a);
    }

    /// D1 of the 0.5.1 review: an op whose answer was lost (it may be on the computer) is never
    /// offered as "not applied" for the owner to drop, whichever way it gets paused afterwards;
    /// an op the computer itself turned away at the door, or that never left, is.
    #[test]
    fn an_op_with_a_lost_answer_is_never_discardable_but_a_refused_one_is() {
        let (s, _now) = setup();
        // Lost answer: sent, the network failed, then edits went off (hello or events).
        let lost = put(&s, LibraryOp::LikeSet { track: song(1) });
        assert_eq!(s.lan_outbox_take_batch(HOST, 50, 1 << 20).unwrap().len(), 1);
        s.lan_outbox_retry_later(HOST, std::slice::from_ref(&lost), false, true)
            .unwrap();
        s.lan_outbox_pause(HOST, "edits_off").unwrap();
        // Also an op that was in flight when the pause came is unknown.
        let flying = put(&s, LibraryOp::LikeSet { track: song(2) });
        s.lan_outbox_resume(HOST).unwrap();
        let taken = s.lan_outbox_take_batch(HOST, 50, 1 << 20).unwrap();
        assert_eq!(taken.len(), 2, "{taken:?}");
        s.lan_outbox_pause(HOST, "edits_off").unwrap();
        // Never sent: discardable.
        let fresh = put(&s, LibraryOp::LikeSet { track: song(3) });
        s.lan_outbox_pause(HOST, "edits_off").unwrap();
        assert_eq!(s.lan_outbox_discardable(HOST), 1, "only the never-sent op");
        assert_eq!(s.lan_outbox_discard_unsent(HOST).unwrap(), 1);
        let left: Vec<String> = s
            .lan_outbox_list(HOST)
            .unwrap()
            .into_iter()
            .map(|o| o.op_id)
            .collect();
        assert!(left.contains(&lost) && left.contains(&flying) && !left.contains(&fresh));
        assert!(!s.lan_outbox_stranded(HOST));
        // The resent lost op refused by a 403 stays unknown (the first send may have landed).
        s.lan_outbox_resume(HOST).unwrap();
        let again = s.lan_outbox_take_batch(HOST, 50, 1 << 20).unwrap();
        let ids: Vec<String> = again.iter().map(|o| o.op_id.clone()).collect();
        s.lan_outbox_pause_refused(HOST, "edits_off", &ids).unwrap();
        assert_eq!(s.lan_outbox_discardable(HOST), 0);
        // A first send refused with a 403 was not applied: discardable.
        let (s2, _n) = setup();
        let first = put(&s2, LibraryOp::LikeSet { track: song(4) });
        let ids = vec![
            s2.lan_outbox_take_batch(HOST, 50, 1 << 20).unwrap()[0]
                .op_id
                .clone(),
        ];
        assert_eq!(ids[0], first);
        s2.lan_outbox_pause_refused(HOST, "edits_off", &ids)
            .unwrap();
        assert_eq!(s2.lan_outbox_discardable(HOST), 1);
        // A resumed refused op that is lost afterwards becomes unknown for good.
        s2.lan_outbox_resume(HOST).unwrap();
        let again = s2.lan_outbox_take_batch(HOST, 50, 1 << 20).unwrap();
        s2.lan_outbox_retry_later(HOST, &[again[0].op_id.clone()], false, true)
            .unwrap();
        s2.lan_outbox_pause(HOST, "edits_off").unwrap();
        assert_eq!(s2.lan_outbox_discardable(HOST), 0);
    }

    /// 0.5.2 review H1: a `NotProcessed` answer on a resend does not look into the computer's
    /// log, so it cannot settle the unknown outcome of an earlier send.
    #[test]
    fn a_not_processed_answer_on_a_resend_keeps_the_earlier_unknown_outcome() {
        let (s, _now) = setup();
        let a = put(&s, LibraryOp::LikeSet { track: song(1) });
        let b = put(&s, LibraryOp::LikeSet { track: song(2) });
        let taken = s.lan_outbox_take_batch(HOST, 50, 1 << 20).unwrap();
        assert_eq!(taken.len(), 2);
        // Both reached the computer, the reply was lost.
        s.lan_outbox_retry_later(HOST, &[a.clone(), b.clone()], false, true)
            .unwrap();
        s.lan_outbox_resume(HOST).unwrap();
        s.lan_outbox_pause(HOST, "edits_off").unwrap();
        s.lan_outbox_resume(HOST).unwrap();
        let again = s.lan_outbox_take_batch(HOST, 50, 1 << 20).unwrap();
        let ids: Vec<String> = again.iter().map(|o| o.op_id.clone()).collect();
        assert_eq!(ids, [a.clone(), b.clone()]);
        // A is found in the log, then edits go off before B: the computer says `edits_off`.
        let results = vec![
            result(&a, OpStatus::AlreadyApplied, None),
            result(&b, OpStatus::NotProcessed, Some("edits_off")),
        ];
        s.lan_outbox_apply_response(HOST, &ids, &results, 1, "g", 1)
            .unwrap();
        let left = s.lan_outbox_list(HOST).unwrap();
        assert!(left.iter().any(|o| o.op_id == b && o.state == "paused"));
        assert_eq!(
            s.lan_outbox_discardable(HOST),
            0,
            "B may be on the computer"
        );
        assert_eq!(s.lan_outbox_discard_unsent(HOST).unwrap(), 0);
    }

    /// 0.5.2 review M1: a send that certainly never left (no connection) is no unknown outcome,
    /// and an earlier unknown outcome survives a later connection failure.
    #[test]
    fn a_failed_connection_is_not_an_unknown_outcome_but_keeps_an_earlier_one() {
        let (s, now) = setup();
        let clean = put(&s, LibraryOp::LikeSet { track: song(1) });
        assert_eq!(s.lan_outbox_take_batch(HOST, 50, 1 << 20).unwrap().len(), 1);
        s.lan_outbox_retry_later(HOST, std::slice::from_ref(&clean), false, false)
            .unwrap();
        s.lan_outbox_pause(HOST, "edits_off").unwrap();
        assert_eq!(
            s.lan_outbox_discardable(HOST),
            1,
            "nothing ever left the phone"
        );
        // An op that really was lost, then a connection failure on its resend: still unknown.
        let (s2, now2) = setup();
        let lost = put(&s2, LibraryOp::LikeSet { track: song(2) });
        s2.lan_outbox_take_batch(HOST, 50, 1 << 20).unwrap();
        s2.lan_outbox_retry_later(HOST, std::slice::from_ref(&lost), false, true)
            .unwrap();
        now2.fetch_add(120, Ordering::SeqCst);
        s2.lan_outbox_take_batch(HOST, 50, 1 << 20).unwrap();
        s2.lan_outbox_retry_later(HOST, std::slice::from_ref(&lost), false, false)
            .unwrap();
        s2.lan_outbox_pause(HOST, "edits_off").unwrap();
        assert_eq!(s2.lan_outbox_discardable(HOST), 0);
        let _ = now;
    }

    /// 0.5.2 review M4: ops that failed with an unreadable reply (they may be on the computer)
    /// are unknown when retried, and the one-day clean-up leaves them alone.
    #[test]
    fn protocol_failures_stay_unknown_and_are_not_swept() {
        let (s, _now) = setup();
        let id = put(&s, LibraryOp::LikeSet { track: song(1) });
        s.lan_outbox_take_batch(HOST, 50, 1 << 20).unwrap();
        // (a row of an older build gets the flag when the database is upgraded)
        s.conn()
            .execute(
                "UPDATE lan_outbox SET state = 'failed', last_error = 'protocol',
                        answer_unknown = 1, created_at_ms = 0 WHERE op_id = ?1",
                [&id],
            )
            .unwrap();
        assert_eq!(
            s.lan_outbox_discard_stale_failed(HOST, 10_000_000_000, 86_400_000)
                .unwrap(),
            0
        );
        assert_eq!(s.lan_outbox_retry_failed(HOST).unwrap(), 1);
        s.lan_outbox_take_batch(HOST, 50, 1 << 20).unwrap();
        s.lan_outbox_pause_refused(HOST, "edits_off", std::slice::from_ref(&id))
            .unwrap();
        assert_eq!(s.lan_outbox_discardable(HOST), 0);
    }

    fn like(n: u32) -> LibraryOp {
        LibraryOp::LikeSet { track: song(n) }
    }

    fn unlike(n: u32) -> LibraryOp {
        LibraryOp::LikeUnset {
            track: song(n).key(),
        }
    }

    fn own(s: &Store) -> Vec<String> {
        s.liked().unwrap().into_iter().map(|t| t.title).collect()
    }

    /// Discarded likes become the phone's own in the same step; an unliked one does not, and a
    /// like the user already had keeps its place.
    #[test]
    fn discarding_waiting_likes_keeps_them_on_the_phone() {
        let (s, _now) = setup();
        let mine = track_of_op_in(&s.conn().unchecked_transaction().unwrap(), HOST, song(1))
            .unwrap()
            .unwrap();
        s.like(&mine).unwrap();
        put(&s, like(1));
        put(&s, like(2));
        // Liked, sent with a lost answer, then unliked: the last word is the unlike.
        let lost = put(&s, like(3));
        let sent = s.lan_outbox_take_batch(HOST, 50, 1 << 20).unwrap();
        assert_eq!(sent.len(), 3);
        let ids: Vec<String> = sent.iter().map(|o| o.op_id.clone()).collect();
        s.lan_outbox_pause_refused(HOST, "edits_off", &ids).unwrap();
        s.conn()
            .execute(
                "UPDATE lan_outbox SET answer_unknown = 1 WHERE op_id = ?1",
                [&lost],
            )
            .unwrap();
        put(&s, unlike(3));
        put(&s, add(&uid(5), 9));
        // D1: the unlike corrects a like that may be on the computer: it stays with it, or the
        // like the user took back would come back.
        assert_eq!(s.lan_outbox_discardable(HOST), 3);
        assert_eq!(s.lan_outbox_discard_unsent(HOST).unwrap(), 3);
        assert_eq!(own(&s), ["Şarkı 2", "Şarkı 1"]);
        assert_eq!(kinds(&s), ["like_set", "like_unset"]);
        assert!(!s.lan_effective_has_like(HOST, &song(3).key()));
        assert_eq!(s.lan_outbox_discard_unsent(HOST).unwrap(), 0);
        assert_eq!(own(&s).len(), 2);
    }

    /// Forgetting the computer keeps every like it never confirmed: waiting, lost, given up, and
    /// a file of the computer itself, and one it confirmed but never showed.
    #[test]
    fn forgetting_the_computer_keeps_unconfirmed_likes() {
        let (s, _now) = setup();
        let snap = s.lan_mirror_begin(HOST).unwrap();
        s.lan_mirror_put_tracks(
            HOST,
            snap,
            &[crate::MirrorTrack {
                track_id: uid(70),
                title: "Dosya".into(),
                artists: vec!["A".into()],
                album: None,
                duration_ms: Some(1000),
                container: "mp3".into(),
                size_bytes: 1,
                media_rev: "1".into(),
                has_cover: false,
            }],
        )
        .unwrap();
        s.lan_mirror_activate(HOST, snap, 1, &uid(7)).unwrap();
        let acked = put(&s, like(1));
        s.lan_outbox_take_batch(HOST, 50, 1 << 20).unwrap();
        s.lan_outbox_apply_response(
            HOST,
            std::slice::from_ref(&acked),
            &[result(&acked, OpStatus::Applied, None)],
            1,
            "g",
            9,
        )
        .unwrap();
        let lost = put(&s, like(2));
        s.lan_outbox_take_batch(HOST, 50, 1 << 20).unwrap();
        s.lan_outbox_retry_later(HOST, &[lost], false, true)
            .unwrap();
        let given_up = put(&s, like(3));
        s.conn()
            .execute(
                "UPDATE lan_outbox SET state = 'failed', last_error = 'protocol', sent_once = 1,
                        answer_unknown = 1 WHERE op_id = ?1",
                [&given_up],
            )
            .unwrap();
        put(
            &s,
            LibraryOp::LikeSet {
                track: OpTrack::HostLocal { track_id: uid(70) },
            },
        );
        put(&s, like(4));
        put(&s, unlike(2));
        s.lan_host_remove(HOST).unwrap();
        // Song 1 too: the computer said it has it but never showed it.
        assert_eq!(own(&s), ["Şarkı 4", "Dosya", "Şarkı 3", "Şarkı 1"]);
        let t = s.liked().unwrap().remove(1);
        assert_eq!(
            (t.provider.as_str(), t.id),
            ("lan", format!("{HOST}_{}", uid(70)))
        );
    }

    /// Losing the home role: the unconfirmed likes become the phone's own and never reach the
    /// old computer later.
    #[test]
    fn a_lost_home_role_keeps_unconfirmed_likes_and_drops_their_ops() {
        let other = uid(99);
        let two = || {
            let (s, _now) = setup();
            let mut h = s.lan_host(HOST).unwrap().unwrap();
            h.host_id = other.clone();
            s.lan_host_put(&h).unwrap();
            s
        };
        let s = two();
        put(&s, like(1));
        put(&s, unlike(2));
        s.lan_set_account_home(&other).unwrap();
        assert_eq!(own(&s), ["Şarkı 1"]);
        assert_eq!(kinds(&s), ["like_unset"]);
        // G8: what is left does not vanish (it counts as failed) and is never sent there, not even
        // when the computer becomes the home again and failed ops are tried again.
        assert_eq!(s.lan_outbox_summary(HOST).unwrap().failed, 1);
        s.lan_set_account_home(HOST).unwrap();
        assert_eq!(s.lan_outbox_retry_failed(HOST).unwrap(), 0);
        assert!(
            s.lan_outbox_take_batch(HOST, 50, 1 << 20)
                .unwrap()
                .is_empty()
        );
        // The unproven hand-over only happens with nothing active, but a given-up like counts.
        let s = two();
        put(&s, like(3));
        assert!(!s.lan_set_account_home_if_unproven(&other, HOST).unwrap());
        assert!(own(&s).is_empty());
        s.conn()
            .execute(
                "UPDATE lan_outbox SET state = 'failed', last_error = 'protocol', sent_once = 1,
                        answer_unknown = 1",
                [],
            )
            .unwrap();
        assert!(s.lan_set_account_home_if_unproven(&other, HOST).unwrap());
        assert_eq!(own(&s), ["Şarkı 3"]);
        assert!(kinds(&s).is_empty());
    }

    /// A like the computer refuses for good stays with the user; once removed it stays removed.
    #[test]
    fn a_refused_like_becomes_the_phones_own_once() {
        let (s, _now) = setup();
        let a = put(&s, like(1));
        let b = put(&s, like(2));
        s.lan_outbox_take_batch(HOST, 50, 1 << 20).unwrap();
        put(&s, unlike(2));
        s.lan_outbox_apply_response(
            HOST,
            &[a.clone(), b.clone()],
            &[
                result(&a, OpStatus::Rejected, Some("quota")),
                result(&b, OpStatus::Rejected, Some("quota")),
            ],
            1,
            "g",
            1,
        )
        .unwrap();
        assert_eq!(own(&s), ["Şarkı 1"]);
        assert!(!s.lan_outbox_has_unconfirmed_sent(HOST, &[]).unwrap());
        s.unlike("ytmusic", "vid00000001").unwrap();
        s.lan_host_remove(HOST).unwrap();
        assert!(own(&s).is_empty());
    }

    fn mirror_likes(s: &Store, songs: &[u32], applied: i64) {
        let snap = s.lan_mirror_begin(HOST).unwrap();
        for (i, n) in songs.iter().enumerate() {
            let json = serde_json::to_string(&entry_of_op_track(&song(*n))).unwrap();
            s.lan_mirror_put_like(HOST, snap, i as i64, &json).unwrap();
        }
        s.lan_account_activate(HOST, snap, 1, &uid(7), applied, "g")
            .unwrap();
    }

    fn send(s: &Store) -> Vec<String> {
        s.lan_outbox_take_batch(HOST, 50, 1 << 20)
            .unwrap()
            .into_iter()
            .map(|o| o.op_id)
            .collect()
    }

    /// D1 for lists: a removal made after an add of unknown outcome stays with the add.
    #[test]
    fn discarding_never_drops_the_correction_of_an_op_that_may_have_landed() {
        let (s, _now) = setup();
        let (a, b) = (uid(1), uid(2));
        let add_a = put(&s, add(&a, 1));
        s.lan_outbox_take_batch(HOST, 50, 1 << 20).unwrap();
        s.lan_outbox_retry_later(HOST, &[add_a], false, true)
            .unwrap();
        put(
            &s,
            LibraryOp::EntryRemove {
                playlist_id: a.clone(),
                entry_uid: uid(1001),
                track_hint: Some(song(1).key()),
            },
        );
        put(&s, add(&b, 2));
        assert_eq!(s.lan_outbox_discard_unsent(HOST).unwrap(), 1);
        assert_eq!(kinds(&s), ["entries_add", "entry_remove"]);
        // In flight counts the same.
        let (s, _now) = setup();
        put(&s, like(1));
        s.lan_outbox_take_batch(HOST, 50, 1 << 20).unwrap();
        put(&s, unlike(1));
        assert_eq!(s.lan_outbox_discard_unsent(HOST).unwrap(), 0);
        assert_eq!(kinds(&s), ["like_set", "like_unset"]);
    }

    /// Y-2: an op that merely could not be delivered (no connection) stays, so what was done after
    /// it to the same song or list stays too; other songs and lists go.
    #[test]
    fn discarding_keeps_the_correction_of_any_op_that_stays() {
        let (s, _now) = setup();
        put(&s, like(1));
        let ids = send(&s);
        s.lan_outbox_retry_later(HOST, &ids, false, false).unwrap();
        put(&s, unlike(1));
        put(&s, like(2));
        assert_eq!(s.lan_outbox_discard_unsent(HOST).unwrap(), 1);
        assert_eq!(kinds(&s), ["like_set", "like_unset"]);
        assert_eq!(own(&s), ["Şarkı 2"]);
        // An acknowledged like that no list shows yet, taken back.
        let (s, _now) = setup();
        let a = put(&s, like(1));
        let ids = send(&s);
        s.lan_outbox_apply_response(
            HOST,
            &ids,
            &[result(&a, OpStatus::Applied, None)],
            1,
            "g",
            9,
        )
        .unwrap();
        put(&s, unlike(1));
        assert_eq!(s.lan_outbox_discard_unsent(HOST).unwrap(), 0);
        assert!(!s.lan_effective_has_like(HOST, &song(1).key()));
        // An op that failed for good is never sent: it holds nothing back.
        let (s, _now) = setup();
        let list = uid(1);
        let a = put(&s, add(&list, 1));
        let ids = send(&s);
        let r = result(&a, OpStatus::Rejected, Some("quota"));
        s.lan_outbox_apply_response(HOST, &ids, &[r], 1, "g", 1)
            .unwrap();
        put(&s, add(&list, 2));
        assert_eq!(s.lan_outbox_discard_unsent(HOST).unwrap(), 1);
    }

    /// Y-3: the answer comes after the computer stopped being the home, or after the op was
    /// paused: nothing of it is taken over, and nothing more is sent there.
    #[test]
    fn a_late_answer_only_settles_what_is_still_in_flight() {
        let other = uid(99);
        for (status, code) in [
            (OpStatus::NotProcessed, Some("busy")),
            (OpStatus::NotProcessed, Some("edits_off")),
            (OpStatus::NotProcessed, Some("backup_quota_full")),
            (OpStatus::Rejected, Some("bad_op")),
            (OpStatus::Dropped, None),
            (OpStatus::Applied, None),
        ] {
            let (s, now) = setup();
            let mut h = s.lan_host(HOST).unwrap().unwrap();
            h.host_id = other.clone();
            s.lan_host_put(&h).unwrap();
            let a = put(&s, add(&uid(1), 1));
            let ids = send(&s);
            s.lan_set_account_home(&other).unwrap();
            s.lan_outbox_apply_response(HOST, &ids, &[result(&a, status, code)], 1, "g", 1)
                .unwrap();
            let row = &s.lan_outbox_list(HOST).unwrap()[0];
            assert_eq!(
                (row.state.as_str(), row.last_error.as_deref()),
                ("failed", Some(HOME_CHANGED)),
                "{status:?} {code:?}"
            );
            now.fetch_add(1_000, Ordering::SeqCst);
            assert!(send(&s).is_empty());
            s.lan_set_account_home(HOST).unwrap();
            s.lan_outbox_resume(HOST).unwrap();
            assert!(send(&s).is_empty(), "never sent there again");
        }
        // Paused while in flight (edits went off): it stays paused with an unknown outcome.
        let (s, _now) = setup();
        let a = put(&s, like(1));
        let ids = send(&s);
        s.lan_outbox_pause(HOST, "edits_off").unwrap();
        s.lan_outbox_apply_response(
            HOST,
            &ids,
            &[result(&a, OpStatus::Rejected, Some("quota"))],
            1,
            "g",
            1,
        )
        .unwrap();
        assert_eq!(s.lan_outbox_list(HOST).unwrap()[0].state, "paused");
        assert!(own(&s).is_empty());
        // A batch is only taken for the home.
        let (s, _now) = setup();
        put(&s, like(1));
        s.conn()
            .execute("UPDATE lan_hosts SET account_home = 0", [])
            .unwrap();
        assert!(send(&s).is_empty());
    }

    /// Y-4: which like stays is decided from all rows at once: neither the order of the results
    /// nor of the clean-up brings back a like the user removed.
    #[test]
    fn a_removed_like_does_not_come_back_whatever_order_things_are_settled_in() {
        for flip in [false, true] {
            for (first, second) in [
                (OpStatus::Rejected, OpStatus::Rejected),
                (OpStatus::Dropped, OpStatus::Rejected),
                (OpStatus::Rejected, OpStatus::Dropped),
                (OpStatus::Dropped, OpStatus::Dropped),
                (OpStatus::NotProcessed, OpStatus::Applied),
                (OpStatus::NotProcessed, OpStatus::Rejected),
            ] {
                let (s, now) = setup();
                let a = put(&s, like(1));
                send(&s);
                s.lan_outbox_recover().unwrap();
                let b = put(&s, unlike(1));
                now.fetch_add(100, Ordering::SeqCst);
                let ids = send(&s);
                assert_eq!(ids.len(), 2);
                let mut results = vec![
                    result(&a, first, Some("busy")),
                    result(&b, second, Some("busy")),
                ];
                if flip {
                    results.reverse();
                }
                s.lan_outbox_apply_response(HOST, &ids, &results, 1, "g", 1)
                    .unwrap();
                assert!(own(&s).is_empty(), "{first:?} {second:?} {flip}");
                assert!(!s.lan_effective_has_like(HOST, &song(1).key()));
                now.fetch_add(1_000, Ordering::SeqCst);
                assert!(send(&s).is_empty(), "the older like is not sent any more");
            }
        }
        // The home changes: a given-up like of an older build, then its confirmed unlike.
        let (s, _now) = setup();
        let mut h = s.lan_host(HOST).unwrap().unwrap();
        h.host_id = uid(99);
        s.lan_host_put(&h).unwrap();
        put(&s, like(1));
        send(&s);
        s.lan_outbox_recover().unwrap();
        put(&s, unlike(1));
        s.conn()
            .execute_batch(
                "UPDATE lan_outbox SET state = 'failed', last_error = 'protocol'
                 WHERE kind = 'like_set';
                 UPDATE lan_outbox SET state = 'acked', acked_host_seq = 5
                 WHERE kind = 'like_unset';",
            )
            .unwrap();
        s.lan_set_account_home(&uid(99)).unwrap();
        assert!(own(&s).is_empty());
    }

    /// The computer refused the like, took the unlike, the answer got lost; sent again, the like
    /// goes in behind the unlike. The unlike is said again.
    #[test]
    fn an_unlike_the_computer_took_too_early_is_sent_again() {
        let (s, now) = setup();
        let a = put(&s, like(1));
        send(&s);
        s.lan_outbox_recover().unwrap();
        let b = put(&s, unlike(1));
        now.fetch_add(100, Ordering::SeqCst);
        let ids = send(&s);
        let mut set = result(&a, OpStatus::Applied, None);
        set.host_seq = Some(8);
        let mut unset = result(&b, OpStatus::AlreadyApplied, None);
        unset.host_seq = Some(5);
        s.lan_outbox_apply_response(HOST, &ids, &[set, unset], 8, "g", 3)
            .unwrap();
        let again = s.lan_outbox_take_batch(HOST, 50, 1 << 20).unwrap();
        assert_eq!(again.len(), 1);
        assert_eq!(again[0].kind, "like_unset");
        assert!(again[0].op_id != b && again[0].raw.op_id == again[0].op_id);
        assert!(!s.lan_effective_has_like(HOST, &song(1).key()));
        let mut r = result(&again[0].op_id, OpStatus::Applied, None);
        r.host_seq = Some(9);
        s.lan_outbox_apply_response(HOST, &[again[0].op_id.clone()], &[r], 9, "g", 4)
            .unwrap();
        assert!(send(&s).is_empty(), "once is enough");
    }

    /// The notes: written with the send, kept whatever becomes of the op, ended by the computer's
    /// list a day later, bounded, and gone with the computer.
    #[test]
    fn a_note_outlives_the_op_and_ends_with_the_computers_list() {
        let note =
            |s: &Store, n: u32| note_of_in(&s.conn(), HOST, &song_key(&song(n).key())).unwrap();
        let count = |s: &Store| -> i64 {
            s.conn()
                .query_row("SELECT COUNT(*) FROM lan_like_notes", [], |r| r.get(0))
                .unwrap()
        };
        let (s, now) = setup();
        put(&s, like(1));
        assert_eq!(note(&s, 1), None, "nothing left yet");
        let ids = send(&s);
        assert_eq!(note(&s, 1), Some(false));
        s.lan_outbox_apply_response(
            HOST,
            &ids,
            &[result(&ids[0], OpStatus::Rejected, Some("quota"))],
            1,
            "g",
            1,
        )
        .unwrap();
        assert_eq!(note(&s, 1), Some(false));
        // An unlike that is discarded hides what the computer shows, across later lists.
        mirror_likes(&s, &[2], 1);
        put(&s, unlike(2));
        assert_eq!(s.lan_outbox_discard_unsent(HOST).unwrap(), 1);
        assert_eq!(note(&s, 2), Some(true));
        assert_eq!(s.lan_effective_likes_count(HOST).unwrap(), 0);
        assert!(s.lan_effective_likes(HOST, 9).unwrap().is_empty());
        now.fetch_add(NOTE_KEEP_SECS + 1, Ordering::SeqCst);
        s.lan_outbox_discard_stale_failed(HOST, i64::MAX, 1)
            .unwrap();
        mirror_likes(&s, &[2], 1);
        assert_eq!((note(&s, 1), note(&s, 2)), (None, Some(true)));
        mirror_likes(&s, &[], 1);
        assert_eq!(count(&s), 0);
        // Bounded: the oldest go, hidden ones last.
        {
            let mut conn = s.conn();
            let tx = conn.transaction().unwrap();
            for i in 0..MAX_NOTES + 5 {
                let key = ("ytmusic".to_string(), format!("n{i}"));
                note_in(&tx, HOST, &key, Some(i == 0), i).unwrap();
            }
            forget_notes_in(&tx, HOST, false, 0).unwrap();
            tx.commit().unwrap();
        }
        assert_eq!(count(&s), MAX_NOTES);
        let first = ("ytmusic".to_string(), "n0".to_string());
        assert_eq!(note_of_in(&s.conn(), HOST, &first).unwrap(), Some(true));
        s.lan_host_remove(HOST).unwrap();
        assert_eq!(count(&s), 0);
    }

    /// D-3: a generation that is no short plain word is not stored.
    #[test]
    fn an_oversized_library_generation_is_refused() {
        let (s, _now) = setup();
        let a = put(&s, like(1));
        let ids = send(&s);
        for bad in ["x".repeat(65), "a\nb".to_string(), "ş".to_string()] {
            assert!(!library_gen_valid(&bad));
            let r = [result(&a, OpStatus::Applied, None)];
            assert!(
                s.lan_outbox_apply_response(HOST, &ids, &r, 1, &bad, 1)
                    .is_err()
            );
            assert!(s.lan_account_rebase(HOST, 1, &bad).is_err());
        }
        assert!(library_gen_valid("") && library_gen_valid(&uid(1)));
        assert_eq!(s.lan_host_sync(HOST).unwrap().unwrap().library_gen, "");
    }

    /// D2/G3: too many tries. A like stays with the phone; a failure known to have changed nothing
    /// (404 ...) does not hold back the computer's log, an unknown one does, but not for ever.
    #[test]
    fn giving_up_keeps_the_like_and_never_locks_the_log_for_good() {
        let give_up = |s: &Store, id: &str, unknown: bool| {
            for _ in 0..MAX_ATTEMPTS {
                s.lan_outbox_mark_sending_for_test(id);
                s.lan_outbox_retry_later(HOST, &[id.to_string()], true, unknown)
                    .unwrap();
            }
        };
        let (s, now) = setup();
        let l = put(&s, like(1));
        let e = put(&s, add(&uid(1), 2));
        send(&s);
        give_up(&s, &l, false);
        give_up(&s, &e, false);
        assert_eq!(own(&s), ["Şarkı 1"]);
        assert_eq!(kinds(&s), ["entries_add"]);
        assert!(!s.lan_outbox_has_unconfirmed_sent(HOST, &[]).unwrap());
        // The same with an unreadable answer: held, until the op is not tried again any more.
        let (s, now2) = setup();
        let e = put(&s, add(&uid(1), 2));
        send(&s);
        give_up(&s, &e, true);
        assert!(s.lan_outbox_has_unconfirmed_sent(HOST, &[]).unwrap());
        assert_eq!(s.lan_outbox_expire_given_up(HOST).unwrap(), 0);
        now2.fetch_add(GIVEN_UP_KEEP_MS / 1000 + 1, Ordering::SeqCst);
        assert_eq!(s.lan_outbox_expire_given_up(HOST).unwrap(), 1);
        assert!(!s.lan_outbox_has_unconfirmed_sent(HOST, &[]).unwrap());
        assert_eq!(s.lan_outbox_retry_failed(HOST).unwrap(), 0);
        assert_eq!(s.lan_outbox_summary(HOST).unwrap().failed, 1);
        let _ = now;
    }

    /// The fold before it looked into each entry only once: the meaning of the list.
    fn fold_one_by_one(read: &LikesRead, limit: usize) -> Vec<String> {
        let mut list = read.list.clone();
        for op in &read.ops {
            match op {
                LibraryOp::LikeSet { track } => {
                    let key = song_key(&track.key());
                    if !list.iter().any(|j| key_of_entry(j).as_ref() == Some(&key)) {
                        let j = serde_json::to_string(&entry_of_op_track(track)).unwrap();
                        list.insert(0, j);
                    }
                }
                LibraryOp::LikeUnset { track } => {
                    let key = song_key(track);
                    list.retain(|j| key_of_entry(j).as_ref() != Some(&key));
                }
                _ => {}
            }
        }
        list.retain(|j| key_of_entry(j).is_none_or(|k| !read.hidden.contains(&k)));
        list.truncate(limit);
        list
    }

    #[test]
    fn the_folded_likes_are_the_same_as_one_op_at_a_time() {
        let mut x = 88_172_645_463_325_252u64;
        let mut below = |n: usize| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 11) as usize % n
        };
        for round in 0..4000 {
            let songs = 1 + below(9);
            let mut track = |marker: &str| {
                let n = below(songs);
                if below(4) == 0 {
                    OpTrack::HostLocal {
                        track_id: format!("yerel{n}"),
                    }
                } else {
                    OpTrack::Ytmusic {
                        id: format!("vid{n:08}"),
                        title: format!("{marker} {n}"),
                        artists: vec![],
                        album: None,
                        duration_ms: None,
                    }
                }
            };
            let list = (0..round % 11)
                .map(|i| match i {
                    7 => "okunamaz".to_string(), // stays, whatever it is
                    _ => serde_json::to_string(&entry_of_op_track(&track("liste"))).unwrap(),
                })
                .collect();
            let songs: Vec<OpTrack> = (0..round % 13).map(|i| track(&format!("{i}"))).collect();
            let hidden = (0..round % 4).map(|_| song_key(&track("").key())).collect();
            let ops = songs
                .into_iter()
                .map(|track| match below(2) {
                    0 => LibraryOp::LikeSet { track },
                    _ => LibraryOp::LikeUnset { track: track.key() },
                })
                .collect();
            let read = LikesRead { list, ops, hidden };
            let limit = if below(3) == 0 { below(5) } else { 100 };
            let before = fold_one_by_one(&read, limit);
            assert_eq!(read.fold(limit), before, "tur {round}");
        }
    }

    /// G1: `dropped` means the computer did not take the like: it stays with the phone.
    #[test]
    fn a_dropped_like_becomes_the_phones_own() {
        let (s, _now) = setup();
        let a = put(&s, like(1));
        send(&s);
        s.lan_outbox_apply_response(
            HOST,
            std::slice::from_ref(&a),
            &[result(&a, OpStatus::Dropped, None)],
            1,
            "g",
            1,
        )
        .unwrap();
        assert!(kinds(&s).is_empty());
        assert_eq!(own(&s), ["Şarkı 1"]);
    }

    /// Tried again after it was given up: only an unlike the computer takes now, and that is the
    /// user's last one, ends the hiding. And a like and its unlike given up together do not fail.
    #[test]
    fn only_the_last_unlike_taken_now_ends_the_hiding() {
        for (status, unliked_later, hidden) in [
            (OpStatus::Applied, false, false),
            (OpStatus::AlreadyApplied, false, true),
            (OpStatus::Applied, true, true),
        ] {
            let (s, now) = setup();
            let key = song_key(&song(1).key());
            put(&s, like(1));
            assert_eq!(send(&s).len(), 1);
            let id = put(&s, unlike(1));
            s.lan_outbox_recover().unwrap();
            now.fetch_add(600, Ordering::SeqCst);
            let ids = send(&s);
            assert_eq!(ids.len(), 2);
            s.conn()
                .execute("UPDATE lan_outbox SET attempts = ?1", [MAX_ATTEMPTS])
                .unwrap();
            s.lan_outbox_retry_later(HOST, &ids, true, false).unwrap();
            assert_eq!(kinds(&s), ["like_unset"]);
            assert_eq!(note_of_in(&s.conn(), HOST, &key).unwrap(), Some(true));
            assert_eq!(s.lan_outbox_retry_failed(HOST).unwrap(), 1);
            assert_eq!(send(&s), [id.as_str()]);
            if unliked_later {
                let mut conn = s.conn();
                let tx = conn.transaction().unwrap();
                hide_like_in(&tx, HOST, &key, 5).unwrap();
                tx.commit().unwrap();
            }
            let answer = [result(&id, status, None)];
            s.lan_outbox_apply_response(HOST, std::slice::from_ref(&id), &answer, 1, "g", 1)
                .unwrap();
            assert_eq!(note_of_in(&s.conn(), HOST, &key).unwrap(), Some(hidden));
        }
    }

    /// G2a: the computer says it applied the like and that nothing changed. The like stays in
    /// sight, and when the next mirror does not show it either it becomes the phone's own.
    #[test]
    fn a_like_the_computer_claims_but_never_shows_is_not_lost() {
        let (s, _now) = setup();
        s.lan_set_mirror_scope(HOST, "account").unwrap();
        mirror_likes(&s, &[], 0);
        let a = put(&s, like(1));
        let b = put(&s, like(2));
        send(&s);
        let r = s
            .lan_outbox_apply_response(
                HOST,
                &[a.clone(), b.clone()],
                &[
                    result(&a, OpStatus::Applied, None),
                    result(&b, OpStatus::Applied, None),
                ],
                1,
                "g",
                1,
            )
            .unwrap();
        assert!(!r.cleaned, "a refresh has to follow");
        assert!(s.lan_effective_has_like(HOST, &song(1).key()));
        mirror_likes(&s, &[2], 1);
        assert!(kinds(&s).is_empty());
        assert_eq!(own(&s), ["Şarkı 1"], "2 is in the computer's list");
        assert!(s.lan_effective_has_like(HOST, &song(2).key()));
        // The same through an `unchanged` answer.
        let c = put(&s, like(3));
        send(&s);
        s.lan_outbox_apply_response(
            HOST,
            std::slice::from_ref(&c),
            &[result(&c, OpStatus::Applied, None)],
            1,
            "g",
            1,
        )
        .unwrap();
        s.lan_account_rebase(HOST, 1, "g").unwrap();
        assert_eq!(own(&s), ["Şarkı 3", "Şarkı 1"]);
    }

    /// D6: before the first account mirror the revision says nothing about the likes.
    #[test]
    fn an_acknowledged_like_stays_in_sight_until_an_account_mirror_shows_it() {
        let (s, _now) = setup();
        let snap = s.lan_mirror_begin(HOST).unwrap();
        s.lan_mirror_activate(HOST, snap, 1, &uid(7)).unwrap();
        let a = put(&s, like(1));
        send(&s);
        let r = s
            .lan_outbox_apply_response(
                HOST,
                std::slice::from_ref(&a),
                &[result(&a, OpStatus::AlreadyApplied, None)],
                1,
                "g",
                1,
            )
            .unwrap();
        assert!(!r.cleaned);
        assert!(s.lan_effective_has_like(HOST, &song(1).key()));
    }

    /// G2b, c: an answer whose numbers cannot be true settles nothing.
    #[test]
    fn an_answer_with_impossible_numbers_is_not_trusted() {
        let ids = vec![uid(1)];
        let ok = result(&ids[0], OpStatus::Applied, None);
        assert!(ops_reply_valid(&ids, std::slice::from_ref(&ok), 1, 0));
        assert!(!ops_reply_valid(&ids, std::slice::from_ref(&ok), -1, 0));
        assert!(!ops_reply_valid(&ids, std::slice::from_ref(&ok), 1, -1));
        for seq in [None, Some(0), Some(-3), Some(2)] {
            let mut r = ok.clone();
            r.host_seq = seq;
            assert!(!ops_reply_valid(&ids, &[r], 1, 0), "{seq:?}");
        }
        let (s, _now) = setup();
        let a = put(&s, like(1));
        let sent = send(&s);
        let mut r = result(&a, OpStatus::Applied, None);
        r.host_seq = None;
        assert!(
            s.lan_outbox_apply_response(HOST, &sent, &[r], 1, "g", 1)
                .is_err()
        );
        assert_eq!(s.lan_outbox_list(HOST).unwrap()[0].state, "sending");
    }

    /// G2d: an unknown "not processed" waits like any other trouble, and what the computer sends
    /// as a code is stored short.
    #[test]
    fn an_unknown_not_processed_answer_backs_off() {
        let (s, now) = setup();
        let a = put(&s, like(1));
        let sent = send(&s);
        let r = s
            .lan_outbox_apply_response(
                HOST,
                &sent,
                &[result(&a, OpStatus::NotProcessed, Some("x"))],
                0,
                "g",
                1,
            )
            .unwrap();
        assert_eq!(r.deferred, 1);
        assert!(send(&s).is_empty());
        now.fetch_add(BACKOFF_SECS[0] + 1, Ordering::SeqCst);
        let sent = send(&s);
        assert_eq!(sent.as_slice(), std::slice::from_ref(&a));
        let long = "y".repeat(10_000);
        s.lan_outbox_apply_response(
            HOST,
            &sent,
            &[result(&a, OpStatus::Rejected, Some(&long))],
            0,
            "g",
            1,
        )
        .unwrap();
        let e = s.lan_outbox_list(HOST).unwrap()[0].last_error.clone();
        assert!(e.unwrap().chars().count() <= 64);
    }

    /// D5: liked (sent, answer lost), taken back, liked again. The first op may be long undone on
    /// the computer: the last word goes out as an op of its own.
    #[test]
    fn the_last_of_three_changes_of_mind_is_sent() {
        let (s, _now) = setup();
        let first = put(&s, like(1));
        send(&s);
        s.lan_outbox_recover().unwrap();
        put(&s, unlike(1));
        let last = put(&s, like(1));
        assert!(!last.is_empty() && last != first);
        assert_eq!(kinds(&s), ["like_set", "like_set"]);
        // The other way round.
        let (s, _now) = setup();
        put(&s, unlike(1));
        send(&s);
        s.lan_outbox_recover().unwrap();
        put(&s, like(1));
        assert!(!put(&s, unlike(1)).is_empty());
        assert_eq!(kinds(&s), ["like_unset", "like_unset"]);
        // The computer's own like, taken back and liked again here: its owner may have removed it
        // meanwhile, so the like is said again.
        let (s, _now) = setup();
        mirror_likes(&s, &[1], 0);
        put(&s, unlike(1));
        put(&s, like(1));
        assert_eq!(kinds(&s), ["like_set"]);
        put(&s, unlike(1));
        assert_eq!(kinds(&s), ["like_unset"], "the computer still has it");
    }

    /// D9: changes of mind while edits are off leave no trace either.
    #[test]
    fn paused_unsent_likes_are_folded_too() {
        let (s, _now) = setup();
        put(&s, like(1));
        s.lan_outbox_pause(HOST, "edits_off").unwrap();
        put(&s, unlike(1));
        assert!(kinds(&s).is_empty());
    }

    /// D3: one heart is one indexed lookup.
    #[test]
    fn a_heart_lookup_uses_the_index_and_agrees_with_the_list() {
        let (s, _now) = setup();
        mirror_likes(&s, &[1, 2, 3], 0);
        put(&s, unlike(2));
        put(&s, like(4));
        let all: Vec<_> = s
            .lan_effective_likes(HOST, 100)
            .unwrap()
            .iter()
            .filter_map(|j| key_of_entry(j))
            .collect();
        for n in 1..6 {
            assert_eq!(
                s.lan_effective_has_like(HOST, &song(n).key()),
                all.contains(&song_key(&song(n).key())),
                "{n}"
            );
        }
        let plan: String = s
            .conn()
            .query_row(
                &format!(
                    "EXPLAIN QUERY PLAN SELECT entry_json FROM lan_mirror_likes
                     INDEXED BY lan_mirror_likes_song
                     WHERE host_id = 'h' AND snapshot_id = 1 AND ({}) = 'x'",
                    crate::schema::MIRROR_LIKE_SONG
                ),
                [],
                |r| r.get(3),
            )
            .unwrap();
        assert!(plan.contains("lan_mirror_likes_song"), "{plan}");
        assert!(plan.contains("<expr>=?"), "{plan}");
    }

    /// A given-up like sent again later must not undo what the user chose since.
    #[test]
    fn a_new_choice_replaces_a_given_up_like() {
        let (s, _now) = setup();
        put(&s, like(1));
        s.conn()
            .execute(
                "UPDATE lan_outbox SET state = 'failed', last_error = 'protocol', sent_once = 1,
                        answer_unknown = 1",
                [],
            )
            .unwrap();
        put(&s, unlike(1));
        assert_eq!(kinds(&s), ["like_unset"]);
        assert_eq!(s.lan_outbox_retry_failed(HOST).unwrap(), 0);
        let sent = s.lan_outbox_take_batch(HOST, 50, 1 << 20).unwrap();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].kind, "like_unset");
    }

    /// H-04: which ops hold back `acked_through`.
    #[test]
    fn every_unknown_outcome_holds_back_the_log() {
        let (s, _now) = setup();
        let id = put(&s, like(1));
        let ids = std::slice::from_ref(&id);
        assert!(!s.lan_outbox_has_unconfirmed_sent(HOST, &[]).unwrap());
        s.lan_outbox_take_batch(HOST, 50, 1 << 20).unwrap();
        assert!(!s.lan_outbox_has_unconfirmed_sent(HOST, ids).unwrap());
        // Turned away at the door on its first send: certainly not applied.
        s.lan_outbox_pause_refused(HOST, "edits_off", ids).unwrap();
        assert!(!s.lan_outbox_has_unconfirmed_sent(HOST, &[]).unwrap());
        s.lan_outbox_resume(HOST).unwrap();
        s.lan_outbox_take_batch(HOST, 50, 1 << 20).unwrap();
        s.lan_outbox_retry_later(HOST, ids, false, true).unwrap();
        for state in ["pending", "sending", "paused", "failed"] {
            s.conn()
                .execute("UPDATE lan_outbox SET state = ?1", [state])
                .unwrap();
            assert!(
                s.lan_outbox_has_unconfirmed_sent(HOST, &[]).unwrap(),
                "{state}"
            );
            assert!(
                s.lan_outbox_has_unconfirmed_sent(HOST, ids).unwrap(),
                "{state}"
            );
        }
    }

    #[test]
    fn edits_off_and_revoked_hold_everything() {
        let (s, _now) = setup();
        put(&s, LibraryOp::LikeSet { track: song(1) });
        s.lan_outbox_pause(HOST, "edits_off").unwrap();
        put(&s, add(&uid(8), 1));
        assert!(
            s.lan_outbox_take_batch(HOST, 50, 1 << 20)
                .unwrap()
                .is_empty()
        );
        assert_eq!(s.lan_outbox_resume(HOST).unwrap(), 1);
        assert_eq!(s.lan_outbox_take_batch(HOST, 50, 1 << 20).unwrap().len(), 2);
    }

    #[test]
    fn a_dropped_op_leaves_the_overlay_and_a_refused_create_fails_its_list() {
        let (s, _now) = setup();
        let list = uid(9);
        let c = put(&s, create(&list));
        let a = put(&s, add(&list, 1));
        let l = put(&s, LibraryOp::LikeSet { track: song(7) });
        let taken = s.lan_outbox_take_batch(HOST, 50, 1 << 20).unwrap();
        let ids: Vec<String> = taken.iter().map(|o| o.op_id.clone()).collect();
        let results = vec![
            result(&c, OpStatus::Rejected, Some("quota")),
            result(&a, OpStatus::NotProcessed, Some("other")),
            result(&l, OpStatus::Dropped, None),
        ];
        s.lan_outbox_apply_response(HOST, &ids, &results, 1, "g", 1)
            .unwrap();
        let rows = s.lan_outbox_list(HOST).unwrap();
        // The dropped like is gone; the create failed with its code and took its add along.
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| r.state == "failed"));
        assert_eq!(s.lan_outbox_summary(HOST).unwrap().failed, 2);
    }

    #[test]
    fn a_sent_row_survives_recover_and_is_never_folded_after() {
        let (s, _now) = setup();
        put(&s, LibraryOp::LikeSet { track: song(1) });
        let taken = s.lan_outbox_take_batch(HOST, 50, 1 << 20).unwrap();
        assert_eq!(taken.len(), 1);
        assert_eq!(s.lan_outbox_recover().unwrap(), 1);
        put(
            &s,
            LibraryOp::LikeUnset {
                track: song(1).key(),
            },
        );
        assert_eq!(kinds(&s), ["like_set", "like_unset"]);
    }

    #[test]
    fn a_forged_reply_changes_nothing_and_the_batch_is_sent_again() {
        let (s, _now) = setup();
        let sent_id = put(&s, LibraryOp::LikeSet { track: song(1) });
        let other = put(&s, LibraryOp::LikeSet { track: song(2) });
        let taken = s.lan_outbox_take_batch(HOST, 1, 1 << 20).unwrap();
        assert_eq!(taken.len(), 1);
        let ids = vec![sent_id.clone()];
        let counters = |s: &Store| -> (i64, i64, String) {
            s.conn()
                .query_row(
                    "SELECT confirmed_seq, device_applied_seq, library_gen FROM lan_hosts
                     WHERE host_id = ?1",
                    [HOST],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .unwrap()
        };
        let states = |s: &Store| -> Vec<(String, String)> {
            let mut rows: Vec<(String, String)> = s
                .lan_outbox_list(HOST)
                .unwrap()
                .into_iter()
                .map(|r| (r.op_id, r.state))
                .collect();
            rows.sort();
            rows
        };
        let (c0, st0) = (counters(&s), states(&s));
        let forged = [
            // Names another pending op of the same host instead of the sent one.
            vec![result(&other, OpStatus::Dropped, None)],
            // The sent op twice in place of one answer per op.
            vec![
                result(&sent_id, OpStatus::Applied, None),
                result(&sent_id, OpStatus::Applied, None),
            ],
            // Too few answers.
            vec![],
        ];
        for results in &forged {
            let mut with_seq = results.clone();
            for r in &mut with_seq {
                r.host_seq = Some(99);
            }
            assert!(!ops_reply_matches(&ids, &with_seq));
            assert!(
                s.lan_outbox_apply_response(HOST, &ids, &with_seq, 99, "g2", 7)
                    .is_err()
            );
            assert_eq!(counters(&s), c0, "no counter moved");
            assert_eq!(states(&s), st0, "no row settled or deleted");
        }
        // The receiver sends the batch again: the sent op goes back to waiting.
        s.lan_outbox_retry_later(HOST, &ids, true, true).unwrap();
        assert_eq!(s.lan_outbox_list(HOST).unwrap().len(), 2);
        // A matching reply is applied as before.
        let ok = vec![result(&sent_id, OpStatus::Applied, None)];
        assert!(ops_reply_matches(&ids, &ok));
        assert!(!ops_reply_matches(
            &[sent_id.clone(), sent_id.clone()],
            &[
                result(&sent_id, OpStatus::Applied, None),
                result(&sent_id, OpStatus::Applied, None),
            ]
        ));
    }

    /// Z8: cover heads of many lists come from one batched read and equal what each list
    /// reads alone; a list with a pending edit is still folded with the edit, and the
    /// uncounted headers skip the full read of edited lists.
    #[test]
    fn heads_are_batched_equal_the_single_reads_and_edited_lists_are_not_counted() {
        let (s, _) = setup();
        let snap = s.lan_mirror_begin(HOST).unwrap();
        let ids: Vec<String> = (1..=5).map(|i| uid(500 + i)).collect();
        for id in &ids {
            s.lan_mirror_put_playlist(
                HOST,
                snap,
                &crate::MirrorPlaylist {
                    playlist_id: id.clone(),
                    name: id.clone(),
                    track_count: 4,
                },
            )
            .unwrap();
            for pos in 0..4 {
                let json = format!(
                    r#"{{"kind":"ref","provider":"ytmusic","id":"vid{pos:08}","title":"t","artists":[],"album":null,"duration_ms":null}}"#
                );
                s.lan_mirror_put_entry_uid(HOST, snap, id, pos, &json, Some(&uid(pos as u32 + 1)))
                    .unwrap();
            }
        }
        s.lan_mirror_activate(HOST, snap, 1, &uid(7)).unwrap();
        // One list has a pending add at its front.
        put(&s, add(&ids[2], 77));
        let heads = s.lan_effective_heads(HOST, &ids, 2).unwrap();
        assert_eq!(heads.len(), 5);
        for id in &ids {
            let alone: Vec<String> = s
                .lan_effective_entries(HOST, id, 2)
                .unwrap()
                .into_iter()
                .map(|e| e.json)
                .collect();
            assert_eq!(heads[id], alone, "{id}");
            assert_eq!(heads[id].len(), 2);
        }
        let (lists, edited) = s.lan_effective_playlists_uncounted(HOST).unwrap();
        assert_eq!(lists.len(), 5);
        assert_eq!(edited.iter().collect::<Vec<_>>(), vec![&ids[2]]);
        // The counted view still folds the edit in.
        let counted = s.lan_effective_playlists(HOST).unwrap();
        let n = |ls: &[crate::MirrorPlaylist]| {
            ls.iter()
                .find(|p| p.playlist_id == ids[2])
                .map(|p| p.track_count)
        };
        assert_eq!(n(&counted), Some(5));
        assert_eq!(n(&lists), Some(4));
    }

    /// 0.5.2 emulator note: the count next to a list the host reports with MORE songs than the
    /// phone stored rows for is the host's count plus the pending change, never the stored rows.
    #[test]
    fn a_pending_add_counts_on_top_of_the_hosts_count_not_the_stored_rows() {
        let (s, _) = setup();
        let snap = s.lan_mirror_begin(HOST).unwrap();
        s.lan_mirror_put_playlist(
            HOST,
            snap,
            &crate::MirrorPlaylist {
                playlist_id: "pl".into(),
                name: "Liste".into(),
                track_count: 4,
            },
        )
        .unwrap();
        s.lan_mirror_put_entry_uid(
            HOST,
            snap,
            "pl",
            0,
            r#"{"kind":"ref","provider":"ytmusic","id":"ytvideo0001","title":"a","artists":["A"],"album":null,"duration_ms":null}"#,
            Some("u0"),
        )
        .unwrap();
        s.lan_mirror_put_entry_uid(
            HOST,
            snap,
            "pl",
            1,
            r#"{"kind":"ref","provider":"ytmusic","id":"ytvideo0002","title":"b","artists":["A"],"album":null,"duration_ms":null}"#,
            Some("u1"),
        )
        .unwrap();
        s.lan_mirror_activate(HOST, snap, 1, &uid(7)).unwrap();
        let before = s.lan_effective_playlists(HOST).unwrap();
        assert_eq!(before[0].track_count, 4);
        put(&s, add("pl", 9));
        let after = s.lan_effective_playlists(HOST).unwrap();
        assert_eq!(
            after[0].track_count, 5,
            "4 reported + 1 pending, not 2 stored + 1"
        );
    }
}
