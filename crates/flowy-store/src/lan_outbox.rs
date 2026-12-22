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

use anyhow::bail;
use rusqlite::{OptionalExtension, params};

use crate::Store;
use crate::lan::{LanEntry, MirrorPlaylist};
use crate::library_ops::{LibraryOp, OpResult, OpStatus, OpTrack, OpTrackKey, RawOp};

pub const MAX_OUTBOX_OPS: usize = 2_000;
pub const MAX_OUTBOX_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_SINGLE_OP_BYTES: usize = 64 * 1024;
/// Seconds to wait before the n-th retry of a batch that did not get through.
pub const BACKOFF_SECS: [i64; 5] = [2, 5, 15, 30, 60];
/// Tries after which an op that keeps failing for a protocol reason is given up.
pub const MAX_ATTEMPTS: i64 = 8;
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

fn key_of_op_key(k: &OpTrackKey) -> (String, String) {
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
        let mut conn = self.conn();
        let tx = conn.transaction()?;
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
        Ok(())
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
        tx.execute(
            "DELETE FROM lan_outbox WHERE host_id = ?1 AND state = 'acked'
               AND acked_host_seq IS NOT NULL AND acked_host_seq <= ?2",
            params![host_id, device_applied_seq],
        )?;
        tx.commit()?;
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
        tx.execute(
            "DELETE FROM lan_outbox WHERE host_id = ?1 AND state = 'acked'
               AND acked_host_seq IS NOT NULL AND acked_host_seq <= ?2",
            params![host_id, device_applied_seq],
        )?;
        tx.commit()?;
        Ok(reset)
    }

    // ----- the outbox -----

    pub fn lan_outbox_summary(&self, host_id: &str) -> anyhow::Result<OutboxSummary> {
        let conn = self.conn();
        let mut s = OutboxSummary::default();
        let mut stmt = conn
            .prepare("SELECT state, COUNT(*) FROM lan_outbox WHERE host_id = ?1 GROUP BY state")?;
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
        Ok(s)
    }

    /// Why the paused ops stopped (the code of the oldest paused op), for the status line.
    pub fn lan_outbox_pause_reason(&self, host_id: &str) -> anyhow::Result<Option<String>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT last_error FROM lan_outbox WHERE host_id = ?1 AND state = 'paused'
                 ORDER BY seq LIMIT 1",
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
        let now_ms = self.now().saturating_mul(1000);
        let mut conn = self.conn();
        let tx = conn.transaction()?;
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
        let mut ids = Vec::new();
        for op in ops {
            let raw = RawOp {
                op_id: uuid_in(&tx)?,
                base_revision: 0,
                client_ts_ms: now_ms,
                op: serde_json::to_value(&op)?,
            };
            let payload = serde_json::to_string(&raw)?;
            if payload.len() > MAX_SINGLE_OP_BYTES {
                return Ok(Err(EnqueueError::TooLarge));
            }
            if compact_in(&tx, host_id, &op)? {
                continue;
            }
            let (n, bytes): (i64, i64) = tx.query_row(
                "SELECT COUNT(*), COALESCE(SUM(length(payload_json)), 0) FROM lan_outbox
                 WHERE host_id = ?1 AND state != 'acked'",
                [host_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            if usize::try_from(n).unwrap_or(usize::MAX) >= MAX_OUTBOX_OPS
                || usize::try_from(bytes).unwrap_or(usize::MAX) + payload.len() > MAX_OUTBOX_BYTES
            {
                return Ok(Err(EnqueueError::Full));
            }
            tx.execute(
                "INSERT INTO lan_outbox (host_id, op_id, kind, payload_json, created_at_ms, state)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'pending')",
                params![host_id, raw.op_id, op.kind(), payload, now_ms],
            )?;
            ids.push(raw.op_id);
        }
        tx.commit()?;
        Ok(Ok(ids))
    }

    /// Takes the next batch to send: pending ops whose retry time has come, in order, at most
    /// `max_ops` and about `max_bytes`; they become `sending`.
    pub fn lan_outbox_take_batch(
        &self,
        host_id: &str,
        max_ops: usize,
        max_bytes: usize,
    ) -> anyhow::Result<Vec<OutboxOp>> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let blocked: bool = tx
            .query_row(
                "SELECT 1 FROM lan_outbox WHERE host_id = ?1 AND state = 'paused' LIMIT 1",
                [host_id],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if blocked {
            return Ok(Vec::new());
        }
        let mut out: Vec<OutboxOp> = Vec::new();
        let mut used = 0usize;
        {
            let mut stmt = tx.prepare(
                "SELECT seq, op_id, kind, payload_json, state, attempts, acked_host_seq, last_error
                 FROM lan_outbox WHERE host_id = ?1 AND state = 'pending' AND next_retry_at <= ?2
                 ORDER BY seq LIMIT ?3",
            )?;
            let rows = stmt.query_map(
                params![host_id, now, i64::try_from(max_ops).unwrap_or(i64::MAX)],
                outbox_from_row,
            )?;
            for row in rows {
                let Some(op) = row? else { continue };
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
                "UPDATE lan_outbox SET state = 'sending' WHERE seq = ?1",
                [op.seq],
            )?;
        }
        tx.commit()?;
        Ok(out)
    }

    /// Ops that were being sent when the app stopped are sent again (the host's log answers
    /// `already_applied` for those that did arrive).
    pub fn lan_outbox_recover(&self) -> anyhow::Result<usize> {
        Ok(self.conn().execute(
            "UPDATE lan_outbox SET state = 'pending', next_retry_at = 0 WHERE state = 'sending'",
            [],
        )?)
    }

    /// The batch did not get through (network): back to pending with a backoff. Ops that failed
    /// for a protocol reason too many times are given up.
    pub fn lan_outbox_retry_later(
        &self,
        host_id: &str,
        op_ids: &[String],
        permanent: bool,
    ) -> anyhow::Result<()> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        for id in op_ids {
            let attempts: Option<i64> = tx
                .query_row(
                    "SELECT attempts FROM lan_outbox WHERE host_id = ?1 AND op_id = ?2
                       AND state = 'sending'",
                    params![host_id, id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(a) = attempts else { continue };
            let a = a + 1;
            if permanent && a >= MAX_ATTEMPTS {
                tx.execute(
                    "UPDATE lan_outbox SET state = 'failed', attempts = ?1,
                            last_error = 'protocol' WHERE op_id = ?2",
                    params![a, id],
                )?;
            } else {
                tx.execute(
                    "UPDATE lan_outbox SET state = 'pending', attempts = ?1, next_retry_at = ?2
                     WHERE op_id = ?3",
                    params![a, now + backoff_secs(a), id],
                )?;
            }
        }
        tx.commit()?;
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
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let row: Option<(String, i64, i64)> = tx
            .query_row(
                "SELECT library_gen, catalog_revision, device_applied_seq
                 FROM lan_hosts WHERE host_id = ?1",
                [host_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((old_gen, mirror_rev, old_applied)) = row else {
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
                    "UPDATE lan_outbox SET state = 'pending', next_retry_at = 0
                     WHERE op_id = ?1 AND state = 'sending'",
                    [id],
                )?;
            }
            tx.commit()?;
            report.gen_reset = true;
            return Ok(report);
        }
        let mut top = 0i64;
        for r in results {
            match r.status {
                OpStatus::Applied | OpStatus::AlreadyApplied | OpStatus::Dropped => {
                    let hs = r.host_seq;
                    top = top.max(hs.unwrap_or(0));
                    tx.execute(
                        "UPDATE lan_outbox SET state = 'acked', acked_host_seq = ?1,
                                last_error = ?2
                         WHERE op_id = ?3 AND host_id = ?4",
                        params![hs, r.reason, r.op_id, host_id],
                    )?;
                    report.acked += 1;
                    if r.status == OpStatus::Dropped {
                        report.dropped += 1;
                    }
                }
                OpStatus::Rejected => {
                    let code = r.code.clone().unwrap_or_else(|| "rejected".into());
                    // A refusal (also `quota`) fails only its own op: it must never hold back the
                    // ops behind it, which may be for other lists.
                    tx.execute(
                        "UPDATE lan_outbox SET state = 'failed', last_error = ?1
                         WHERE op_id = ?2 AND host_id = ?3",
                        params![code, r.op_id, host_id],
                    )?;
                    report.failed += 1;
                }
                OpStatus::NotProcessed => {
                    let code = r.code.clone().unwrap_or_default();
                    if matches!(code.as_str(), "edits_off" | "revoked") {
                        tx.execute(
                            "UPDATE lan_outbox SET state = 'paused', last_error = ?1
                             WHERE op_id = ?2 AND host_id = ?3",
                            params![code, r.op_id, host_id],
                        )?;
                        report.paused += 1;
                    } else {
                        tx.execute(
                            "UPDATE lan_outbox SET state = 'pending', next_retry_at = 0
                             WHERE op_id = ?1 AND host_id = ?2",
                            params![r.op_id, host_id],
                        )?;
                    }
                }
            }
        }
        // A sent op the answer did not mention goes back to pending.
        for id in sent {
            tx.execute(
                "UPDATE lan_outbox SET state = 'pending', next_retry_at = 0
                 WHERE op_id = ?1 AND host_id = ?2 AND state = 'sending'",
                params![id, host_id],
            )?;
        }
        // `confirmed_seq` moves only from `ops` answers (never from a catalog page).
        tx.execute(
            "UPDATE lan_hosts SET confirmed_seq = MAX(confirmed_seq, ?1), library_gen = ?2
             WHERE host_id = ?3",
            params![top, generation, host_id],
        )?;
        // Nothing changed on the host but this batch's no-ops: the mirror is already as new as
        // the answer, so the acknowledged ops can leave the overlay right away.
        if account_revision == mirror_rev {
            tx.execute(
                "UPDATE lan_hosts SET device_applied_seq = MAX(device_applied_seq, ?1)
                 WHERE host_id = ?2",
                params![device_applied_seq, host_id],
            )?;
            tx.execute(
                "DELETE FROM lan_outbox WHERE host_id = ?1 AND state = 'acked'
                   AND acked_host_seq IS NOT NULL AND acked_host_seq <= ?2",
                params![host_id, device_applied_seq],
            )?;
            report.cleaned = true;
        }
        tx.commit()?;
        Ok(report)
    }

    /// Pauses every waiting op of the host (edits were turned off, or the host said no space).
    pub fn lan_outbox_pause(&self, host_id: &str, code: &str) -> anyhow::Result<usize> {
        Ok(self.conn().execute(
            "UPDATE lan_outbox SET state = 'paused', last_error = ?1
             WHERE host_id = ?2 AND state IN ('pending', 'sending', 'paused')",
            params![code, host_id],
        )?)
    }

    /// Paused ops go back to pending (a trigger: the host says edits are on again, or the
    /// backoff for a full disk passed, or the user asked to retry).
    pub fn lan_outbox_resume(&self, host_id: &str) -> anyhow::Result<usize> {
        Ok(self.conn().execute(
            "UPDATE lan_outbox SET state = 'pending', next_retry_at = 0, attempts = 0,
                    last_error = NULL
             WHERE host_id = ?1 AND state = 'paused'",
            [host_id],
        )?)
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
               AND created_at_ms < ?2",
            params![host_id, now_ms - older_than_ms],
        )?)
    }

    /// Gives up on failed ops (they leave the overlay).
    pub fn lan_outbox_discard_failed(&self, host_id: &str) -> anyhow::Result<usize> {
        Ok(self.conn().execute(
            "DELETE FROM lan_outbox WHERE host_id = ?1 AND state = 'failed'",
            [host_id],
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

    /// Ops that still count over the mirror, oldest first.
    fn overlay_ops(&self, host_id: &str) -> Vec<LibraryOp> {
        let conn = self.conn();
        let Ok(mut stmt) = conn.prepare(
            "SELECT o.payload_json FROM lan_outbox o JOIN lan_hosts h ON h.host_id = o.host_id
             WHERE o.host_id = ?1 AND h.account_home = 1
               AND (o.state IN ('pending', 'sending', 'paused')
                    OR (o.state = 'acked'
                        AND (o.acked_host_seq IS NULL OR o.acked_host_seq > h.device_applied_seq)))
             ORDER BY o.seq",
        ) else {
            return Vec::new();
        };
        let Ok(rows) = stmt.query_map([host_id], |r| r.get::<_, String>(0)) else {
            return Vec::new();
        };
        rows.flatten()
            .filter_map(|p| serde_json::from_str::<RawOp>(&p).ok())
            .filter_map(|raw| serde_json::from_value::<LibraryOp>(raw.op).ok())
            .collect()
    }

    /// The mirrored likes with the overlay folded in (newest first).
    pub fn lan_effective_likes(&self, host_id: &str, limit: usize) -> anyhow::Result<Vec<String>> {
        let base = self.lan_mirror_likes_raw(host_id, usize::MAX)?;
        let ops = self.overlay_ops(host_id);
        if ops.is_empty() {
            return Ok(base.into_iter().take(limit).collect());
        }
        let mut list: Vec<String> = base;
        for op in &ops {
            match op {
                LibraryOp::LikeSet { track } => {
                    let key = key_of_op_key(&track.key());
                    if !list.iter().any(|j| key_of_entry(j).as_ref() == Some(&key))
                        && let Ok(j) = serde_json::to_string(&entry_of_op_track(track))
                    {
                        list.insert(0, j);
                    }
                }
                LibraryOp::LikeUnset { track } => {
                    let key = key_of_op_key(track);
                    list.retain(|j| key_of_entry(j).as_ref() != Some(&key));
                }
                _ => {}
            }
        }
        list.truncate(limit.min(Self::MAX_MIRROR_LIKES));
        Ok(list)
    }

    /// The mirrored entries of a playlist with the overlay folded in, with their ids.
    pub fn lan_effective_entries(
        &self,
        host_id: &str,
        playlist_id: &str,
        limit: usize,
    ) -> anyhow::Result<Vec<EffectiveEntry>> {
        let mut list = self.lan_mirror_entries_raw(host_id, playlist_id)?;
        let ops = self.overlay_ops(host_id);
        for op in &ops {
            match op {
                LibraryOp::EntriesAdd {
                    playlist_id: pl,
                    items,
                    ..
                } if pl == playlist_id => {
                    for i in items {
                        if list
                            .iter()
                            .any(|e| e.uid.as_deref() == Some(i.entry_uid.as_str()))
                        {
                            continue;
                        }
                        if let Ok(json) = serde_json::to_string(&entry_of_op_track(&i.track)) {
                            list.push(EffectiveEntry {
                                uid: Some(i.entry_uid.clone()),
                                json,
                                pending: true,
                            });
                        }
                    }
                }
                LibraryOp::EntryRemove {
                    playlist_id: pl,
                    entry_uid,
                    ..
                } if pl == playlist_id => {
                    list.retain(|e| e.uid.as_deref() != Some(entry_uid.as_str()));
                }
                _ => {}
            }
        }
        list.truncate(limit.min(Self::MAX_MIRROR_LIST_ENTRIES));
        Ok(list)
    }

    /// Playlist headers with their entry counts adjusted by the overlay.
    pub fn lan_effective_playlists(&self, host_id: &str) -> anyhow::Result<Vec<MirrorPlaylist>> {
        let mut out = self.lan_mirror_playlists_raw(host_id)?;
        let ops = self.overlay_ops(host_id);
        if ops.is_empty() {
            return Ok(out);
        }
        let touched: std::collections::BTreeSet<String> = ops
            .iter()
            .filter_map(|op| match op {
                LibraryOp::EntriesAdd { playlist_id, .. }
                | LibraryOp::EntryRemove { playlist_id, .. } => Some(playlist_id.clone()),
                _ => None,
            })
            .collect();
        for pl in &mut out {
            if touched.contains(&pl.playlist_id) {
                let n = self.lan_effective_entries(host_id, &pl.playlist_id, usize::MAX)?;
                pl.track_count = u32::try_from(n.len()).unwrap_or(u32::MAX);
            }
        }
        Ok(out)
    }

    /// Entry count of the effective likes (no JSON kept).
    pub fn lan_effective_likes_count(&self, host_id: &str) -> anyhow::Result<usize> {
        if self.overlay_ops(host_id).is_empty() {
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
             WHERE host_id = ?1 AND state = 'pending' AND kind = ?2 ORDER BY seq",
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
            let key = key_of_op_key(&track.key());
            for (seq, raw) in pending(tx, "like_unset")? {
                if let Ok(LibraryOp::LikeUnset { track: t }) = serde_json::from_value(raw.op)
                    && key_of_op_key(&t) == key
                {
                    tx.execute("DELETE FROM lan_outbox WHERE seq = ?1", [seq])?;
                    return Ok(true);
                }
            }
            Ok(false)
        }
        LibraryOp::LikeUnset { track } => {
            let key = key_of_op_key(track);
            for (seq, raw) in pending(tx, "like_set")? {
                if let Ok(LibraryOp::LikeSet { track: t }) = serde_json::from_value(raw.op)
                    && key_of_op_key(&t.key()) == key
                {
                    tx.execute("DELETE FROM lan_outbox WHERE seq = ?1", [seq])?;
                    return Ok(true);
                }
            }
            Ok(false)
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
        _ => Ok(false),
    }
}

/// A random version-4 UUID from SQLite's generator.
pub(crate) fn uuid_in(conn: &rusqlite::Connection) -> anyhow::Result<String> {
    Ok(
        conn.query_row(&format!("SELECT {}", crate::schema::SQL_UUID4), [], |r| {
            r.get(0)
        })?,
    )
}
