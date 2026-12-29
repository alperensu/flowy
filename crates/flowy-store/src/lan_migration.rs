//! Slice 3: the one-time, chunked move of the phone's own library to the shared account.
//!
//! The wizard shows a preview ([`Store::lan_migration_preview`]); a confirmed choice opens one
//! job row ([`Store::lan_migration_start`]). A pacer ([`Store::lan_migration_pump`]) then feeds
//! 50-item `likes_import` and `entries_add` ops into the outbox, only while the outbox is
//! nearly empty (`pending < 100` and `< 512 KiB`), so live edits are never blocked and the
//! outbox caps are never reached. Every id is derived from a fixed namespace plus this phone's
//! client id and the host id, so a restart, a re-run or a retry produces the same ids: the host
//! sees duplicates as `already_applied` and nothing is made twice.

use std::collections::{HashMap, HashSet};

use anyhow::{Context as _, bail};
use flowy_plugin_api::Track;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};

use crate::Store;
use crate::lan::split_lan_track_id;
use crate::lan_outbox::{MAX_OUTBOX_BYTES, MAX_OUTBOX_OPS, MAX_SINGLE_OP_BYTES};
use crate::library_ops::{Anchor, LibraryOp, MAX_ITEMS_PER_OP, OpEntryAdd, OpTrack, RawOp};
use crate::text::clean_playlist_name;

/// The fixed namespace of every migration id (random, never changes).
pub const MIG_NS: [u8; 16] = [
    0x5c, 0x0e, 0x7f, 0x42, 0x9a, 0x31, 0x4b, 0x6d, 0x8e, 0x15, 0xd2, 0x73, 0x0a, 0xb8, 0x44, 0xf1,
];

/// The pacer feeds the outbox only while it holds fewer than this many unfinished ops...
pub const PACER_MAX_PENDING: i64 = 100;
/// ...and fewer than this many bytes of them.
pub const PACER_MAX_BYTES: i64 = 512 * 1024;

/// Settings: the phone-wide "already migrated or declined" flag and the host it was for.
const SETTING_DISMISSED: &str = "lan.migration_dismissed_hosts";
pub const SETTING_MIGRATED: &str = "lan.local_migrated";
pub const SETTING_MIGRATED_HOST: &str = "lan.local_migrated_host_id";
/// Settings: local playlists whose every song moved to the account; they are hidden afterwards
/// (no double lists). JSON array of ids.
pub const SETTING_MIGRATED_LISTS: &str = "lan.migrated_lists";
/// Settings: lists that were sent whole and wait for the computer's acknowledgement before they
/// are hidden (JSON array of `{id, target, uids}`).
pub const SETTING_MIGRATED_CANDS: &str = "lan.migration_cands";

/// RFC 4122 version-5 UUID (SHA-1) of `name` in the namespace `ns`.
pub fn uuid_v5(ns: &[u8; 16], name: &str) -> String {
    let mut h = Sha1::new();
    h.update(ns);
    h.update(name.as_bytes());
    let d = h.finalize();
    let mut b = [0u8; 16];
    b.copy_from_slice(&d[..16]);
    b[6] = (b[6] & 0x0f) | 0x50;
    b[8] = (b[8] & 0x3f) | 0x80;
    let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

/// Facts the store cannot know itself.
#[derive(Clone, Copy)]
pub struct MigEnv {
    /// Whether a string is a well-formed YouTube video id.
    pub valid_video_id: fn(&str) -> bool,
}

fn clip(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// A song as the account can take it: a YouTube Music song with a valid id, or a file of the
/// account-home computer itself. The phone's own audio files and another computer's files stay
/// on the phone.
pub fn op_track_for(home: &str, t: &Track, env: &MigEnv) -> Option<OpTrack> {
    if t.provider == "ytmusic" {
        if !(env.valid_video_id)(&t.id) {
            return None;
        }
        return Some(OpTrack::Ytmusic {
            id: t.id.clone(),
            title: clip(&t.title, 200),
            // The computer takes at most 8 artists of a song.
            artists: t
                .artists
                .iter()
                .take(8)
                .map(|a| clip(&a.name, 120))
                .collect(),
            album: t.album.as_ref().map(|a| clip(&a.name, 200)),
            duration_ms: t.duration_ms,
        });
    }
    if t.provider == crate::LAN_PROVIDER {
        let (host, track) = split_lan_track_id(&t.id)?;
        if host == home {
            return Some(OpTrack::HostLocal {
                track_id: track.to_string(),
            });
        }
    }
    None
}

/// One local playlist in the preview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigPlaylist {
    pub local_id: i64,
    pub name: String,
    pub total: usize,
    /// Songs the account can take.
    pub transferable: usize,
    /// The name it will get on the computer (unique there).
    pub target_name: String,
    /// The computer already has a list of this name (its id): the wizard can offer adding the
    /// missing songs to it instead.
    pub existing: Option<String>,
}

/// What the wizard shows before anything is sent.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MigrationPreview {
    pub host_id: String,
    pub likes_total: usize,
    pub likes_transferable: usize,
    /// Lists with something to move.
    pub playlists: Vec<MigPlaylist>,
    /// Lists with nothing the account can take (no empty list is made on the computer).
    pub skipped: Vec<String>,
}

impl MigrationPreview {
    /// Songs that will be sent (likes and list entries).
    pub fn transfer_total(&self) -> usize {
        self.likes_transferable + self.playlists.iter().map(|p| p.transferable).sum::<usize>()
    }

    /// Songs that stay only on the phone.
    pub fn stays_on_phone(&self) -> usize {
        let lists: usize = self
            .playlists
            .iter()
            .map(|p| p.total - p.transferable)
            .sum();
        self.likes_total - self.likes_transferable + lists
    }

    pub fn is_empty(&self) -> bool {
        self.likes_total == 0 && self.playlists.is_empty() && self.skipped.is_empty()
    }
}

/// The user's choice in the wizard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigSelection {
    pub include_likes: bool,
    /// `(local playlist id, add to the same-named list on the computer instead of making one)`.
    pub playlists: Vec<(i64, bool)>,
}

/// Where a job is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationState {
    pub host_id: String,
    pub state: String,
    pub total_items: i64,
    pub enqueued_items: i64,
}

/// What one pump call did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PumpReport {
    /// Ops put into the outbox in this call.
    pub ops: usize,
    /// The job finished in this call.
    pub finished: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PlanList {
    id: i64,
    name: String,
    /// The list's id on the computer: the made-up `client_uid` or an existing list.
    target: String,
    create: bool,
    /// Original positions that are not sent (jobs planned by 0.5.1 and older; positions move
    /// when the local list is reordered while the job runs).
    #[serde(default)]
    skip: Vec<i64>,
    /// Local entry ids ([`row_key`]) that are not sent because the computer's list already holds
    /// the song. Bound to the row, not to its place, so a reorder cannot swap a sent song in.
    #[serde(default)]
    skip_keys: Vec<String>,
}

/// The stable key of a local list row: its entry id (a row from before entry ids is named by
/// its position, as the sender does).
fn row_key(uid: Option<&str>, position: i64) -> String {
    uid.map_or_else(|| format!("p{position}"), str::to_string)
}

fn norm_name(s: &str) -> String {
    s.trim().to_lowercase()
}

/// `base` made unique among `taken`: `<base> (Telefon)`, `<base> (Telefon 2)` ... cut so the
/// whole name fits the 100-character limit.
pub fn unique_name(base: &str, taken: &HashSet<String>) -> String {
    let base = clean_playlist_name(base).unwrap_or_else(|| "Liste".to_string());
    if !taken.contains(&norm_name(&base)) {
        return base;
    }
    for n in 1u32.. {
        let suffix = if n == 1 {
            " (Telefon)".to_string()
        } else {
            format!(" (Telefon {n})")
        };
        let room = crate::text::MAX_PLAYLIST_NAME_CHARS.saturating_sub(suffix.chars().count());
        let cut: String = base.chars().take(room).collect();
        let cand = format!("{}{suffix}", cut.trim_end());
        if !taken.contains(&norm_name(&cand)) {
            return cand;
        }
    }
    unreachable!("an unused suffix always exists")
}

impl Store {
    /// Whether the wizard should open by itself: the local library holds something and the
    /// phone never migrated (or declined).
    pub fn lan_migration_due(&self) -> bool {
        if self.get::<String>(SETTING_MIGRATED).as_deref() == Some("1") {
            return false;
        }
        if self
            .lan_migration_state()
            .ok()
            .flatten()
            .is_some_and(|s| s.state == "running")
        {
            return false;
        }
        // (likes need no move where record sync carries them)
        self.conn()
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM liked)
                        AND NOT EXISTS(SELECT 1 FROM sync_peer p JOIN lan_hosts h ON h.host_id = p.peer
                                       WHERE p.merged = 1 AND h.account_home = 1)
                     OR EXISTS(SELECT 1 FROM playlists)",
                [],
                |r| r.get(0),
            )
            .unwrap_or(false)
    }

    /// Like [`Store::lan_migration_due`], but a host the user answered "not now" for stays quiet
    /// across restarts (the wizard is still one tap away in Settings).
    pub fn lan_migration_due_for(&self, host_id: &str) -> bool {
        self.lan_migration_due() && !self.lan_migration_dismissed().iter().any(|h| h == host_id)
    }

    fn lan_migration_dismissed(&self) -> Vec<String> {
        self.get::<Vec<String>>(SETTING_DISMISSED)
            .unwrap_or_default()
    }

    /// "Not now": remembered per host; manual starts are unaffected.
    pub fn lan_migration_dismiss(&self, host_id: &str) -> anyhow::Result<()> {
        let mut hosts = self.lan_migration_dismissed();
        if !hosts.iter().any(|h| h == host_id) {
            hosts.push(host_id.to_string());
            hosts.truncate(64);
        }
        self.set_settings(&[(SETTING_DISMISSED, serde_json::json!(hosts))])
    }

    /// "Not again by itself": the user declined, or it is done.
    pub fn lan_migration_mark(&self, host_id: &str) -> anyhow::Result<()> {
        self.set_settings(&[
            (SETTING_MIGRATED, serde_json::json!("1")),
            (SETTING_MIGRATED_HOST, serde_json::json!(host_id)),
        ])
    }

    /// The user starts it by hand again (Settings, with a warning): the flag is cleared.
    pub fn lan_migration_reset_flag(&self) -> anyhow::Result<()> {
        self.set_settings(&[(SETTING_MIGRATED, serde_json::json!("0"))])
    }

    /// Classifies the phone's own likes and playlists against the account home.
    pub fn lan_migration_preview(
        &self,
        host_id: &str,
        env: &MigEnv,
    ) -> anyhow::Result<MigrationPreview> {
        if self.lan_account_home()?.as_deref() != Some(host_id) {
            bail!("bu bilgisayar ortak hesap bilgisayarı değil");
        }
        let mut out = MigrationPreview {
            host_id: host_id.to_string(),
            ..Default::default()
        };
        // Record sync carries the likes of this home: the move is about lists only.
        let likes = if self.sync_likes_by_records(host_id) {
            Vec::new()
        } else {
            self.liked()?
        };
        out.likes_total = likes.len();
        out.likes_transferable = likes
            .iter()
            .filter(|t| op_track_for(host_id, t, env).is_some())
            .count();
        let mirror = self.lan_mirror_playlists(host_id)?;
        let mut taken: HashSet<String> = mirror.iter().map(|p| norm_name(&p.name)).collect();
        for p in self.playlists_sorted(crate::LibrarySort::Created)? {
            let entries = self.playlist_entries(p.id)?;
            let transferable = entries
                .iter()
                .filter(|e| op_track_for(host_id, &e.track, env).is_some())
                .count();
            if transferable == 0 {
                out.skipped.push(p.name);
                continue;
            }
            let existing = mirror
                .iter()
                .find(|m| norm_name(&m.name) == norm_name(&p.name))
                .map(|m| m.playlist_id.clone());
            let target_name = unique_name(&p.name, &taken);
            taken.insert(norm_name(&target_name));
            out.playlists.push(MigPlaylist {
                local_id: p.id,
                name: p.name,
                total: entries.len(),
                transferable,
                target_name,
                existing,
            });
        }
        Ok(out)
    }

    /// The job, if one exists.
    pub fn lan_migration_state(&self) -> anyhow::Result<Option<MigrationState>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT host_id, state, total_items, enqueued_items FROM lan_migration_jobs
                 WHERE id = 1",
                [],
                |r| {
                    Ok(MigrationState {
                        host_id: r.get(0)?,
                        state: r.get(1)?,
                        total_items: r.get(2)?,
                        enqueued_items: r.get(3)?,
                    })
                },
            )
            .optional()?)
    }

    /// Opens the job (one transaction) from the wizard's choice.
    pub fn lan_migration_start(
        &self,
        host_id: &str,
        choice: &MigSelection,
        env: &MigEnv,
    ) -> anyhow::Result<MigrationState> {
        let preview = self.lan_migration_preview(host_id, env)?;
        let client_id = self.lan_client_id(host_id)?;
        let mirror = self.lan_mirror_playlists(host_id)?;
        let mut plan: Vec<PlanList> = Vec::new();
        let mut total = if choice.include_likes {
            i64::try_from(preview.likes_transferable)?
        } else {
            0
        };
        for (local_id, merge) in &choice.playlists {
            let Some(p) = preview.playlists.iter().find(|p| p.local_id == *local_id) else {
                continue;
            };
            let mut skip = Vec::new();
            let (target, create, name) = match (&p.existing, merge) {
                (Some(existing), true) => {
                    // Only songs the computer's list does not hold yet.
                    skip = rows_already_there(
                        &self.playlist_entries(*local_id)?,
                        &self.lan_mirror_playlist_entries_effective(host_id, existing)?,
                        &|key| entry_id(&client_id, host_id, *local_id, key),
                        &|t| op_track_for(host_id, t, env),
                    );
                    (existing.clone(), false, mirror_name(&mirror, existing))
                }
                _ => (
                    uuid_v5(&MIG_NS, &format!("{client_id}:{host_id}:pl:{local_id}")),
                    true,
                    p.target_name.clone(),
                ),
            };
            let sent = i64::try_from(p.transferable)? - i64::try_from(skip.len())?;
            if sent <= 0 {
                continue;
            }
            total += sent;
            plan.push(PlanList {
                id: *local_id,
                name,
                target,
                create,
                skip: Vec::new(),
                skip_keys: skip,
            });
        }
        if total == 0 {
            bail!("taşınacak bir şey seçilmedi");
        }
        {
            let mut conn = self.conn();
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            // `created_at` names the run in its op ids: two runs never share one, also when the
            // second starts within the same second (or the clock went back).
            let before: Option<i64> = tx
                .query_row(
                    "SELECT created_at FROM lan_migration_jobs WHERE id = 1",
                    [],
                    |r| r.get(0),
                )
                .optional()?;
            let run = before.map_or(self.now(), |b| self.now().max(b.saturating_add(1)));
            let running: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM lan_migration_jobs WHERE id = 1 AND state = 'running')",
                [],
                |r| r.get(0),
            )?;
            if running {
                bail!("bir taşıma zaten sürüyor");
            }
            tx.execute("DELETE FROM lan_migration_jobs WHERE id = 1", [])?;
            tx.execute(
                "INSERT INTO lan_migration_jobs
                     (id, host_id, state, include_likes, selected_playlist_ids_json, total_items,
                      created_at)
                 VALUES (1, ?1, 'running', ?2, ?3, ?4, ?5)",
                params![
                    host_id,
                    choice.include_likes && preview.likes_transferable > 0,
                    serde_json::to_string(&plan)?,
                    total,
                    run
                ],
            )?;
            tx.commit()?;
        }
        self.lan_migration_state()?
            .context("taşıma kaydı yazılamadı")
    }

    /// Stops a running job; what was already queued stays queued.
    pub fn lan_migration_cancel(&self) -> anyhow::Result<()> {
        self.conn().execute(
            "UPDATE lan_migration_jobs SET state = 'cancelled' WHERE id = 1 AND state = 'running'",
            [],
        )?;
        Ok(())
    }

    /// Feeds the outbox: as many chunks as fit while the outbox stays under the pacer limits.
    /// Each chunk is queued together with the job's new position in ONE transaction, so a
    /// crash never loses or repeats one. Call it regularly (the sender loop does).
    pub fn lan_migration_pump(&self, env: &MigEnv) -> anyhow::Result<PumpReport> {
        let mut report = PumpReport::default();
        let Some(state) = self.lan_migration_state()? else {
            return Ok(report);
        };
        if state.state != "running" {
            return Ok(report);
        }
        // Derived outside the connection lock (it reads the secret through the same lock).
        let client_id = self.lan_client_id(&state.host_id)?;
        // A job planned by 0.5.1 or older names the songs the computer has by POSITION: those
        // are re-derived from what the computer holds now (by entry id) before anything is sent.
        if !self.migrate_legacy_plan(&state.host_id, env)? {
            return Ok(report);
        }
        loop {
            match self.pump_step(env, &client_id)? {
                Step::Queued => report.ops += 1,
                Step::Finished => {
                    report.finished = true;
                    break;
                }
                Step::Wait | Step::Idle => break,
            }
            if report.ops >= 64 {
                break;
            }
        }
        Ok(report)
    }

    /// Test hook: rewrites the running job's plan the way 0.5.1 stored it (skipped songs by
    /// POSITION, no frozen order), to check the upgrade path.
    #[doc(hidden)]
    pub fn lan_migration_rewrite_as_legacy(&self) -> anyhow::Result<()> {
        let json: String = self.conn().query_row(
            "SELECT selected_playlist_ids_json FROM lan_migration_jobs WHERE id = 1",
            [],
            |r| r.get(0),
        )?;
        let mut plan: Vec<PlanList> = serde_json::from_str(&json)?;
        for p in &mut plan {
            let keys = std::mem::take(&mut p.skip_keys);
            for e in self.playlist_entries(p.id)? {
                if keys.contains(&row_key(e.entry_uid.as_deref(), e.position)) {
                    p.skip.push(e.position);
                }
            }
        }
        self.conn().execute(
            "UPDATE lan_migration_jobs SET selected_playlist_ids_json = ?1, frozen_json = ''
             WHERE id = 1",
            [serde_json::to_string(&plan)?],
        )?;
        Ok(())
    }

    /// Turns positional `skip` lists of a running job's plan into entry-id keys by comparing
    /// the local list with what the computer's list holds now (queued ops included). False when
    /// that cannot be done yet (the computer's list is not readable): nothing is sent then.
    fn migrate_legacy_plan(&self, host_id: &str, env: &MigEnv) -> anyhow::Result<bool> {
        let client_id = self.lan_client_id(host_id)?;
        let json: Option<String> = self
            .conn()
            .query_row(
                "SELECT selected_playlist_ids_json FROM lan_migration_jobs
                 WHERE id = 1 AND state = 'running'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        let Some(json) = json else { return Ok(true) };
        let mut plan: Vec<PlanList> = serde_json::from_str(&json)?;
        if plan.iter().all(|p| p.skip.is_empty()) {
            return Ok(true);
        }
        for p in plan.iter_mut().filter(|p| !p.skip.is_empty()) {
            let Ok(entries) = self.lan_mirror_playlist_entries_effective(host_id, &p.target) else {
                return Ok(false);
            };
            p.skip_keys = rows_already_there(
                &self.playlist_entries(p.id)?,
                &entries,
                &|key| entry_id(&client_id, host_id, p.id, key),
                &|t| op_track_for(host_id, t, env),
            );
            p.skip.clear();
        }
        self.conn().execute(
            "UPDATE lan_migration_jobs SET selected_playlist_ids_json = ?1
             WHERE id = 1 AND state = 'running' AND selected_playlist_ids_json = ?2",
            params![serde_json::to_string(&plan)?, json],
        )?;
        Ok(true)
    }

    fn pump_step(&self, env: &MigEnv, client_id: &str) -> anyhow::Result<Step> {
        let now_ms = self.now().saturating_mul(1000);
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let job = tx
            .query_row(
                "SELECT host_id, state, include_likes, selected_playlist_ids_json,
                        likes_cursor_seq, likes_chunk_idx, next_playlist_idx, next_entry_pos,
                        entry_chunk_idx, created_at, frozen_json
                 FROM lan_migration_jobs WHERE id = 1",
                [],
                |r| {
                    Ok(Job {
                        host_id: r.get(0)?,
                        state: r.get(1)?,
                        include_likes: r.get(2)?,
                        plan_json: r.get(3)?,
                        likes_cursor: r.get(4)?,
                        likes_chunk: r.get(5)?,
                        list_idx: r.get(6)?,
                        entry_pos: r.get(7)?,
                        entry_chunk: r.get(8)?,
                        created_at: r.get(9)?,
                        frozen: r.get(10)?,
                    })
                },
            )
            .optional()?;
        let Some(job) = job else {
            return Ok(Step::Idle);
        };
        if job.state != "running" {
            return Ok(Step::Idle);
        }
        let home: Option<i64> = tx
            .query_row(
                "SELECT account_home FROM lan_hosts WHERE host_id = ?1",
                [&job.host_id],
                |r| r.get(0),
            )
            .optional()?;
        if home != Some(1) {
            // The account moved to another computer or this one was forgotten: the job ends
            // (a new one can be started for the new home).
            tx.execute(
                "UPDATE lan_migration_jobs SET state = 'cancelled' WHERE id = 1",
                [],
            )?;
            tx.commit()?;
            return Ok(Step::Idle);
        }
        let (n, bytes): (i64, i64) = tx.query_row(
            "SELECT COUNT(*), COALESCE(SUM(length(payload_json)), 0) FROM lan_outbox
             WHERE host_id = ?1 AND state IN ('pending', 'sending', 'paused')",
            [&job.host_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if n >= PACER_MAX_PENDING || bytes >= PACER_MAX_BYTES {
            return Ok(Step::Wait);
        }
        let host = job.host_id.clone();
        let id = |kind: &str| uuid_v5(&MIG_NS, &format!("{client_id}:{host}:{kind}"));
        // Op ids belong to one run of the job (a new run never meets rows of an older run);
        // list and entry ids do not: they are what makes a repeat harmless on the computer.
        let run = job.created_at;
        let plan: Vec<PlanList> = serde_json::from_str(&job.plan_json)?;

        // 1. Likes, oldest first, in chunks of 50 (not where record sync carries them).
        if job.include_likes && job.likes_cursor >= 0 && !crate::sync::like_records_in(&tx, &host)?
        {
            let rows: Vec<(i64, String)> = {
                let mut stmt = tx.prepare(
                    "SELECT seq, json FROM liked WHERE seq > ?1 ORDER BY seq ASC LIMIT ?2",
                )?;
                stmt.query_map(
                    params![job.likes_cursor, i64::try_from(MAX_ITEMS_PER_OP)?],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?
                .collect::<Result<_, _>>()?
            };
            if rows.is_empty() {
                tx.execute(
                    "UPDATE lan_migration_jobs SET likes_cursor_seq = -1 WHERE id = 1",
                    [],
                )?;
                tx.commit()?;
                return Ok(Step::Queued);
            }
            // A chunk that is too big for one op is halved; one song too big alone is skipped.
            let mut n = rows.len();
            let (items, last) = loop {
                let mut items = Vec::new();
                for (_, json) in &rows[..n] {
                    if let Ok(t) = crate::library::track_from_json(json.clone())
                        && let Some(op) = op_track_for(&host, &t, env)
                    {
                        items.push(op);
                    }
                }
                let last = rows[n - 1].0;
                if items.is_empty() {
                    break (items, last);
                }
                let size = serde_json::to_string(&LibraryOp::LikesImport {
                    items: items.clone(),
                })
                .map_or(usize::MAX, |s| s.len());
                if size + 256 <= MAX_SINGLE_OP_BYTES {
                    break (items, last);
                }
                if n == 1 {
                    break (Vec::new(), last);
                }
                n = n.div_ceil(2);
            };
            let mut queued = 0i64;
            if !items.is_empty() {
                queued = i64::try_from(items.len())?;
                let op = LibraryOp::LikesImport { items };
                let op_id = id(&format!("run{run}:op:likes:{}", job.likes_chunk));
                if !enqueue_in(&tx, &host, &op_id, &op, now_ms)? {
                    return Ok(Step::Wait);
                }
            }
            tx.execute(
                "UPDATE lan_migration_jobs SET likes_cursor_seq = ?1, likes_chunk_idx = ?2,
                        enqueued_items = enqueued_items + ?3 WHERE id = 1",
                params![last, job.likes_chunk + i64::from(queued > 0), queued],
            )?;
            tx.commit()?;
            return Ok(Step::Queued);
        }

        // 2. Playlists, one after the other.
        let Some(list) = usize::try_from(job.list_idx).ok().and_then(|i| plan.get(i)) else {
            // Everything queued: finish atomically with the flag.
            tx.execute(
                "UPDATE lan_migration_jobs SET state = 'done' WHERE id = 1",
                [],
            )?;
            finish_in(&tx, &host, &plan, client_id, env)?;
            tx.commit()?;
            return Ok(Step::Finished);
        };
        let skip_keys: HashSet<&str> = list.skip_keys.iter().map(String::as_str).collect();
        // The rows of the list now, by key. The order to send in is FROZEN when the list is
        // first looked at (and the cursor is an index into it): songs moved, removed or added
        // in the local list while the job runs can neither be skipped nor sent twice.
        let mut rows: HashMap<String, (i64, String)> = HashMap::new();
        let mut order: Vec<(i64, String)> = Vec::new();
        {
            let mut stmt = tx.prepare(
                "SELECT position, json, entry_uid FROM playlist_tracks
                 WHERE playlist_id = ?1 ORDER BY position ASC",
            )?;
            let it = stmt.query_map(params![list.id], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            })?;
            for row in it {
                let (pos, json, uid) = row?;
                let key = row_key(uid.as_deref(), pos);
                order.push((pos, key.clone()));
                rows.insert(key, (pos, json));
            }
        }
        let mut entry_pos = job.entry_pos;
        let frozen: Vec<String> = if job.frozen.is_empty() {
            // A job from an older build is mid-list by POSITION, which says nothing once the
            // list was reordered: what already left is told by its entry id instead (still in
            // the outbox, or on the computer).
            let left = if entry_pos > 0 || job.entry_chunk > 0 {
                sent_entry_uids_in(&tx, &host, &list.target)?
            } else {
                HashSet::new()
            };
            let keys: Vec<String> = order
                .iter()
                .filter(|(_, key)| {
                    !skip_keys.contains(key.as_str())
                        && !left.contains(&entry_id(client_id, &host, list.id, key))
                })
                .filter(|(_, key)| {
                    rows.get(key)
                        .and_then(|(_, json)| crate::library::track_from_json(json.clone()).ok())
                        .is_some_and(|t| op_track_for(&host, &t, env).is_some())
                })
                .map(|(_, key)| key.clone())
                .collect();
            entry_pos = 0;
            tx.execute(
                "UPDATE lan_migration_jobs SET frozen_json = ?1, next_entry_pos = 0 WHERE id = 1",
                params![serde_json::to_string(&keys)?],
            )?;
            keys
        } else {
            serde_json::from_str(&job.frozen)?
        };
        let start = usize::try_from(entry_pos).unwrap_or(0);
        let sendable: Vec<(i64, String, OpTrack)> = frozen
            .iter()
            .enumerate()
            .skip(start)
            .filter_map(|(idx, key)| {
                let (_, json) = rows.get(key)?;
                let t = crate::library::track_from_json(json.clone()).ok()?;
                let op = op_track_for(&host, &t, env)?;
                // A song too big for an op of its own is left out (the list then stays on the
                // phone: it is hidden only when all of it is on the computer).
                if !fits_alone(&list.target, &op) {
                    return None;
                }
                Some((i64::try_from(idx).ok()?, key.clone(), op))
            })
            .collect();
        let mut take = MAX_ITEMS_PER_OP.min(sendable.len());
        let mut ops: Vec<(String, LibraryOp)> = Vec::new();
        // (a list none of whose songs can be sent is not made on the computer)
        if job.entry_pos == 0 && job.entry_chunk == 0 && list.create && !sendable.is_empty() {
            ops.push((
                id(&format!("run{run}:op:pl_create:{}", list.id)),
                LibraryOp::PlaylistCreate {
                    client_uid: list.target.clone(),
                    name: list.name.clone(),
                },
            ));
        }
        let add = loop {
            if take == 0 {
                break None;
            }
            let items: Vec<OpEntryAdd> = sendable[..take]
                .iter()
                .map(|(_, uid, track)| OpEntryAdd {
                    entry_uid: entry_id(client_id, &host, list.id, uid),
                    track: track.clone(),
                })
                .collect();
            let op = LibraryOp::EntriesAdd {
                playlist_id: list.target.clone(),
                items,
                anchor: Anchor::End,
            };
            if op_size(&op) <= MAX_SINGLE_OP_BYTES || take == 1 {
                break Some(op);
            }
            take = take.div_ceil(2);
        };
        let sent = take;
        if let Some(op) = add {
            ops.push((
                id(&format!(
                    "run{run}:op:pl_add:{}:{}",
                    list.id, job.entry_chunk
                )),
                op,
            ));
        }
        for (op_id, op) in &ops {
            if !enqueue_in(&tx, &host, op_id, op, now_ms)? {
                return Ok(Step::Wait);
            }
        }
        let (next_list, next_pos, next_chunk) = if sent >= sendable.len() {
            (job.list_idx + 1, 0, 0)
        } else {
            (job.list_idx, sendable[sent - 1].0 + 1, job.entry_chunk + 1)
        };
        tx.execute(
            "UPDATE lan_migration_jobs SET next_playlist_idx = ?1, next_entry_pos = ?2,
                    entry_chunk_idx = ?3, enqueued_items = enqueued_items + ?4,
                    frozen_json = CASE WHEN ?1 != ?5 THEN '' ELSE frozen_json END WHERE id = 1",
            params![
                next_list,
                next_pos,
                next_chunk,
                i64::try_from(sent)?,
                job.list_idx
            ],
        )?;
        tx.commit()?;
        Ok(Step::Queued)
    }
}

/// Whether the library move ever ran for this computer: likes of this phone may have gone there
/// (also with a later run that left the likes out, so this only ever leads to a question).
pub(crate) fn likes_were_moved_in(
    conn: &rusqlite::Connection,
    host_id: &str,
) -> anyhow::Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM lan_migration_jobs WHERE host_id = ?1)",
        [host_id],
        |r| r.get(0),
    )?)
}

enum Step {
    Queued,
    Finished,
    /// The outbox is busy; try again later.
    Wait,
    /// No running job.
    Idle,
}

struct Job {
    host_id: String,
    state: String,
    include_likes: bool,
    plan_json: String,
    likes_cursor: i64,
    likes_chunk: i64,
    list_idx: i64,
    entry_pos: i64,
    entry_chunk: i64,
    created_at: i64,
    /// JSON array of the current list's row keys in sending order; empty until frozen.
    frozen: String,
}

/// Queues one op with a fixed id, bypassing compaction (a chunk is never folded away). `false`
/// when the outbox has no room (the pacer waits). An op that is already there (same id) is
/// left alone.
fn enqueue_in(
    tx: &rusqlite::Transaction<'_>,
    host_id: &str,
    op_id: &str,
    op: &LibraryOp,
    now_ms: i64,
) -> anyhow::Result<bool> {
    let raw = RawOp {
        op_id: op_id.to_string(),
        base_revision: 0,
        client_ts_ms: now_ms,
        op: serde_json::to_value(op)?,
    };
    let payload = serde_json::to_string(&raw)?;
    if payload.len() > MAX_SINGLE_OP_BYTES {
        bail!("taşıma parçası çok büyük");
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
        return Ok(false);
    }
    tx.execute(
        "INSERT OR IGNORE INTO lan_outbox
             (host_id, op_id, kind, payload_json, created_at_ms, state, next_retry_at)
         VALUES (?1, ?2, ?3, ?4, ?5, 'pending', 0)",
        params![host_id, op_id, op.kind(), payload, now_ms],
    )?;
    Ok(true)
}

/// The ids of the entries of `list` that already left the phone: named by an add still in the
/// outbox (whatever its state), or held by the computer's list.
fn sent_entry_uids_in(
    tx: &rusqlite::Transaction<'_>,
    host_id: &str,
    list: &str,
) -> anyhow::Result<HashSet<String>> {
    let mut out: HashSet<String> = tx
        .prepare(
            "SELECT entry_uid FROM lan_mirror_entries
             WHERE host_id = ?1 AND playlist_id = ?2
               AND snapshot_id IS (SELECT active_snapshot FROM lan_hosts WHERE host_id = ?1)
               AND entry_uid IS NOT NULL",
        )?
        .query_map(params![host_id, list], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let payloads: Vec<String> = tx
        .prepare("SELECT payload_json FROM lan_outbox WHERE host_id = ?1 AND kind = 'entries_add'")?
        .query_map([host_id], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for p in payloads {
        let op = serde_json::from_str::<RawOp>(&p)
            .ok()
            .and_then(|raw| serde_json::from_value::<LibraryOp>(raw.op).ok());
        if let Some(LibraryOp::EntriesAdd {
            playlist_id, items, ..
        }) = op
            && playlist_id == list
        {
            out.extend(items.into_iter().map(|i| i.entry_uid));
        }
    }
    Ok(out)
}

/// A list that was sent whole and waits for the computer to show it before it is hidden.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Cand {
    id: i64,
    target: String,
    uids: Vec<String>,
    /// The computer the list was sent to: only its mirror can say the list arrived. `None` in a
    /// candidate of an older build: the computer [`SETTING_MIGRATED_HOST`] names.
    #[serde(default)]
    host_id: Option<String>,
}

fn setting_in<T: serde::de::DeserializeOwned>(
    tx: &rusqlite::Transaction<'_>,
    key: &str,
) -> anyhow::Result<Option<T>> {
    Ok(tx
        .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
            r.get::<_, String>(0)
        })
        .optional()?
        .and_then(|j| serde_json::from_str(&j).ok()))
}

fn put_setting_in(
    tx: &rusqlite::Transaction<'_>,
    key: &str,
    value: &impl Serialize,
) -> anyhow::Result<()> {
    tx.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, serde_json::to_string(value)?],
    )?;
    Ok(())
}

/// The id a local row has on the computer: always the same for the same phone, computer, list
/// and row.
fn entry_id(client_id: &str, host_id: &str, list: i64, row: &str) -> String {
    uuid_v5(
        &MIG_NS,
        &format!("{client_id}:{host_id}:entry:{list}:{row}"),
    )
}

/// Bytes an op takes in the outbox (its envelope included).
fn op_size(op: &LibraryOp) -> usize {
    serde_json::to_string(op).map_or(usize::MAX, |s| s.len().saturating_add(256))
}

/// Whether the song fits an add of its own.
fn fits_alone(list: &str, track: &OpTrack) -> bool {
    op_size(&LibraryOp::EntriesAdd {
        playlist_id: list.to_string(),
        items: vec![OpEntryAdd {
            entry_uid: "00000000-0000-4000-8000-000000000000".to_string(),
            track: track.clone(),
        }],
        anchor: Anchor::End,
    }) <= MAX_SINGLE_OP_BYTES
}

/// The local rows ([`row_key`]) the computer's list already holds: a row that was sent before is
/// known by its id; any other song counts once for every copy the computer has beyond those, so
/// the second copy of a song the computer has once is still sent.
fn rows_already_there(
    local: &[crate::PlaylistEntry],
    there: &[crate::EffectiveEntry],
    id_of: &dyn Fn(&str) -> String,
    op_of: &dyn Fn(&Track) -> Option<OpTrack>,
) -> Vec<String> {
    let ids: HashSet<&str> = there.iter().filter_map(|e| e.uid.as_deref()).collect();
    let mut copies: HashMap<String, usize> = HashMap::new();
    for e in there {
        if let Some(song) = entry_identity(&e.json) {
            *copies.entry(song).or_default() += 1;
        }
    }
    let rows: Vec<(String, String, bool)> = local
        .iter()
        .filter_map(|e| {
            let song = track_identity(&op_of(&e.track)?);
            let key = row_key(e.entry_uid.as_deref(), e.position);
            let sent = ids.contains(id_of(&key).as_str());
            Some((key, song, sent))
        })
        .collect();
    let mut take = |song: &str| match copies.get_mut(song) {
        Some(n) if *n > 0 => {
            *n -= 1;
            true
        }
        _ => false,
    };
    for (_, song, _) in rows.iter().filter(|r| r.2) {
        take(song);
    }
    rows.iter()
        .filter(|(_, song, sent)| *sent || take(song))
        .map(|(key, _, _)| key.clone())
        .collect()
}

/// The job is done: the phone-wide flag is written, and the lists that were sent whole become
/// hiding candidates. A list is hidden only later (`lan_migration_sweep`), once the computer's
/// account really holds what was sent; until then it stays visible, so nothing is lost when an
/// op is refused, dropped or the pairing is gone.
fn finish_in(
    tx: &rusqlite::Transaction<'_>,
    host_id: &str,
    plan: &[PlanList],
    client_id: &str,
    env: &MigEnv,
) -> anyhow::Result<()> {
    put_setting_in(tx, SETTING_MIGRATED, &"1")?;
    put_setting_in(tx, SETTING_MIGRATED_HOST, &host_id)?;
    let mut cands: Vec<Cand> = setting_in(tx, SETTING_MIGRATED_CANDS)?.unwrap_or_default();
    for p in plan {
        // A list whose positional plan could not be re-derived is never hidden automatically.
        if !p.skip.is_empty() {
            continue;
        }
        let skip_keys: HashSet<&str> = p.skip_keys.iter().map(String::as_str).collect();
        let mut total = 0i64;
        let mut left = 0i64;
        let mut uids = Vec::new();
        {
            let mut stmt = tx.prepare(
                "SELECT position, json, entry_uid FROM playlist_tracks WHERE playlist_id = ?1",
            )?;
            let rows = stmt.query_map([p.id], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            })?;
            for r in rows {
                let (pos, json, uid) = r?;
                total += 1;
                let sendable = crate::library::track_from_json(json)
                    .ok()
                    .and_then(|t| op_track_for(host_id, &t, env))
                    .is_some_and(|op| fits_alone(&p.target, &op));
                if !sendable {
                    left += 1;
                } else {
                    let key = row_key(uid.as_deref(), pos);
                    if !skip_keys.contains(key.as_str()) {
                        uids.push(entry_id(client_id, host_id, p.id, &key));
                    }
                }
            }
        }
        if total > 0 && left == 0 {
            // The last move of a list counts (it may have gone to another computer before).
            cands.retain(|c| c.id != p.id);
            cands.push(Cand {
                id: p.id,
                target: p.target.clone(),
                uids,
                host_id: Some(host_id.to_string()),
            });
        }
    }
    put_setting_in(tx, SETTING_MIGRATED_CANDS, &cands)
}

impl Store {
    /// Hides the migrated local lists the computer has acknowledged: a candidate goes when its
    /// list is in the computer's active mirror with every entry that was sent AND every song the
    /// local list holds now. The second half covers songs that were not sent because the computer
    /// seemed to have them (it may only have been a waiting add that was refused or dropped
    /// since), and candidates written by an older build. Copies count: a song twice in the local
    /// list is there only when the computer has it twice. Pending ops never count. A candidate
    /// whose local list is empty or gone is dropped. Everything is read and written in one write
    /// transaction, so [`Store::lan_migration_unhide`] can never be undone by a sweep that began
    /// before it. Returns how many were hidden now.
    pub fn lan_migration_sweep(&self, host_id: &str) -> anyhow::Result<usize> {
        // Cheap when there is nothing to do (no write lock).
        if self
            .get::<Vec<Cand>>(SETTING_MIGRATED_CANDS)
            .is_none_or(|c| c.is_empty())
        {
            return Ok(0);
        }
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let cands: Vec<Cand> = setting_in(&tx, SETTING_MIGRATED_CANDS)?.unwrap_or_default();
        let migrated_host: Option<String> = setting_in(&tx, SETTING_MIGRATED_HOST)?;
        let before = cands.len();
        let mut hidden: Vec<i64> = setting_in(&tx, SETTING_MIGRATED_LISTS)?.unwrap_or_default();
        let mut rest: Vec<Cand> = Vec::new();
        let mut done = 0usize;
        for c in cands {
            let local: Vec<String> = tx
                .prepare_cached("SELECT json FROM playlist_tracks WHERE playlist_id = ?1")?
                .query_map([c.id], |r| r.get(0))?
                .collect::<Result<_, _>>()?;
            if local.is_empty() {
                continue;
            }
            let its_host = c.host_id.as_deref().or(migrated_host.as_deref());
            if its_host != Some(host_id) || !arrived_whole_in(&tx, host_id, &c, local)? {
                rest.push(c);
                continue;
            }
            if !hidden.contains(&c.id) {
                hidden.push(c.id);
            }
            done += 1;
        }
        if rest.len() != before {
            put_setting_in(&tx, SETTING_MIGRATED_LISTS, &hidden)?;
            put_setting_in(&tx, SETTING_MIGRATED_CANDS, &rest)?;
            tx.commit()?;
        }
        Ok(done)
    }

    /// How many migrated local lists are hidden now.
    pub fn lan_migration_hidden_count(&self) -> usize {
        self.get::<Vec<i64>>(SETTING_MIGRATED_LISTS)
            .map_or(0, |v| v.len())
    }

    /// "Yeniden göster": the hidden lists come back and nothing is hidden by the migration
    /// again. Returns how many were hidden.
    pub fn lan_migration_unhide(&self) -> anyhow::Result<usize> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let n = setting_in::<Vec<i64>>(&tx, SETTING_MIGRATED_LISTS)?.map_or(0, |v| v.len());
        put_setting_in(&tx, SETTING_MIGRATED_LISTS, &Vec::<i64>::new())?;
        put_setting_in(&tx, SETTING_MIGRATED_CANDS, &Vec::<Cand>::new())?;
        tx.commit()?;
        Ok(n)
    }
}

/// Whether the computer's active mirror holds the candidate's list with everything that was sent
/// and every song (`local`, as stored) of the local list, copy by copy.
fn arrived_whole_in(
    tx: &rusqlite::Transaction<'_>,
    host_id: &str,
    c: &Cand,
    local: Vec<String>,
) -> anyhow::Result<bool> {
    let present: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM lan_mirror_playlists
         WHERE host_id = ?1 AND playlist_id = ?2
           AND snapshot_id IS (SELECT active_snapshot FROM lan_hosts WHERE host_id = ?1))",
        params![host_id, c.target],
        |r| r.get(0),
    )?;
    if !present {
        return Ok(false);
    }
    let mut have: HashSet<String> = HashSet::new();
    let mut copies: HashMap<String, usize> = HashMap::new();
    let mut stmt = tx.prepare(
        "SELECT entry_uid, entry_json FROM lan_mirror_entries
         WHERE host_id = ?1 AND playlist_id = ?2
           AND snapshot_id IS (SELECT active_snapshot FROM lan_hosts WHERE host_id = ?1)",
    )?;
    let rows = stmt.query_map(params![host_id, c.target], |r| {
        Ok((r.get::<_, Option<String>>(0)?, r.get::<_, String>(1)?))
    })?;
    for row in rows {
        let (uid, json) = row?;
        have.extend(uid);
        if let Some(song) = entry_identity(&json) {
            *copies.entry(song).or_default() += 1;
        }
    }
    if !c.uids.iter().all(|u| have.contains(u)) {
        return Ok(false);
    }
    let any_id = MigEnv {
        valid_video_id: |_| true,
    };
    Ok(local.into_iter().all(|json| {
        crate::library::track_from_json(json)
            .ok()
            .and_then(|t| op_track_for(host_id, &t, &any_id))
            .and_then(|t| copies.get_mut(&track_identity(&t)))
            .is_some_and(|n| {
                let there = *n > 0;
                *n = n.saturating_sub(1);
                there
            })
    }))
}

fn mirror_name(mirror: &[crate::MirrorPlaylist], id: &str) -> String {
    mirror
        .iter()
        .find(|m| m.playlist_id == id)
        .map(|m| m.name.clone())
        .unwrap_or_default()
}

/// A track's identity for the "already in the computer's list" test.
fn track_identity(t: &OpTrack) -> String {
    match t {
        OpTrack::Ytmusic { id, .. } => format!("yt:{id}"),
        OpTrack::HostLocal { track_id } => format!("hl:{track_id}"),
    }
}

fn entry_identity(json: &str) -> Option<String> {
    match serde_json::from_str::<crate::LanEntry>(json).ok()? {
        crate::LanEntry::Local { track_id } => Some(format!("hl:{track_id}")),
        crate::LanEntry::Ref { provider, id, .. } => {
            (provider == "ytmusic").then(|| format!("yt:{id}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 0.5.2 emulator note: "Şimdi değil" is remembered per computer; it survives a restart and
    /// does not silence another computer or a manual start.
    #[test]
    fn not_now_is_remembered_per_host() {
        let s = Store::open_in_memory().unwrap();
        s.like(&Track {
            provider: "ytmusic".into(),
            id: "ytvideo0001".into(),
            title: "T".into(),
            artists: Vec::new(),
            album: None,
            duration_ms: None,
            thumbnails: Vec::new(),
            explicit: false,
            view_count: None,
        })
        .unwrap();
        assert!(s.lan_migration_due_for("a"));
        s.lan_migration_dismiss("a").unwrap();
        assert!(!s.lan_migration_due_for("a"));
        assert!(s.lan_migration_due_for("b"), "another computer still asks");
        assert!(s.lan_migration_due(), "the manual path is not silenced");
    }

    #[test]
    fn uuid_v5_matches_the_rfc_vector() {
        // Python's uuid.uuid5(NAMESPACE_DNS, "www.example.com").
        let dns = [
            0x6b, 0xa7, 0xb8, 0x10, 0x9d, 0xad, 0x11, 0xd1, 0x80, 0xb4, 0x00, 0xc0, 0x4f, 0xd4,
            0x30, 0xc8,
        ];
        assert_eq!(
            uuid_v5(&dns, "www.example.com"),
            "2ed6657d-e927-568b-95e1-2665a8aea6a2"
        );
    }

    #[test]
    fn unique_names_get_telefon_suffixes_within_the_limit() {
        let mut taken: HashSet<String> = HashSet::new();
        assert_eq!(unique_name("Yol", &taken), "Yol");
        taken.insert("yol".into());
        assert_eq!(unique_name("Yol", &taken), "Yol (Telefon)");
        taken.insert("yol (telefon)".into());
        assert_eq!(unique_name(" YOL ", &taken), "YOL (Telefon 2)");
        let long = "a".repeat(100);
        taken.insert(long.clone());
        let n = unique_name(&long, &taken);
        assert_eq!(n.chars().count(), 100);
        assert!(n.ends_with(" (Telefon)"));
    }

    const HOST: &str = "11111111-1111-4111-8111-111111111111";
    const OTHER: &str = "33333333-3333-4333-8333-333333333333";
    const LIST: &str = "22222222-2222-4222-8222-222222222222";

    fn env() -> MigEnv {
        MigEnv {
            valid_video_id: |id| id.starts_with('v'),
        }
    }

    fn song(n: u32) -> Track {
        Track {
            provider: "ytmusic".into(),
            id: format!("v{n}"),
            title: format!("Şarkı {n}"),
            artists: vec![],
            album: None,
            duration_ms: None,
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        }
    }

    fn with_hosts() -> Store {
        let s = Store::open_in_memory().unwrap();
        for h in [HOST, OTHER] {
            s.lan_host_put(&crate::LanHostRecord {
                host_id: h.into(),
                label: "PC".into(),
                address: "10.0.0.2".into(),
                port: 1,
                fingerprint: String::new(),
                device_id: "dev".into(),
                paired_at: 0,
                active_snapshot: None,
                catalog_revision: 0,
                refreshed_at: None,
                stale: false,
            })
            .unwrap();
        }
        s.lan_set_account_home(HOST).unwrap();
        s
    }

    /// The computer's list `LIST`: songs with the ids they have there.
    fn mirror(s: &Store, host: &str, rows: &[(u32, String)]) {
        let snap = s.lan_mirror_begin(host).unwrap();
        s.lan_mirror_put_playlist(
            host,
            snap,
            &crate::MirrorPlaylist {
                playlist_id: LIST.into(),
                name: "Orta".into(),
                track_count: rows.len() as u32,
            },
        )
        .unwrap();
        for (i, (n, uid)) in rows.iter().enumerate() {
            let json = serde_json::json!({
                "kind": "ref", "provider": "ytmusic", "id": song(*n).id, "title": "t",
                "artists": [], "album": null, "duration_ms": null
            });
            s.lan_mirror_put_entry_uid(host, snap, LIST, i as i64, &json.to_string(), Some(uid))
                .unwrap();
        }
        s.lan_mirror_activate(host, snap, 1, "dev").unwrap();
    }

    fn start(s: &Store, local: i64, merge: bool) {
        s.lan_migration_start(
            HOST,
            &MigSelection {
                include_likes: false,
                playlists: vec![(local, merge)],
            },
            &env(),
        )
        .unwrap();
    }

    /// The entries the job queued: `(song id, entry id)`.
    fn queued(s: &Store) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for o in s.lan_outbox_list(HOST).unwrap() {
            for i in o.raw.op["items"].as_array().into_iter().flatten() {
                out.push((
                    i["track"]["id"].as_str().unwrap().to_string(),
                    i["entry_uid"].as_str().unwrap().to_string(),
                ));
            }
        }
        out
    }

    /// D8c: a song twice in the phone's list and once in the computer's: the second copy is sent,
    /// and the list goes out of sight only when the computer has both.
    #[test]
    fn a_merge_counts_the_copies_of_a_song() {
        let s = with_hosts();
        let local = s
            .create_playlist_with_tracks("Orta", None, &[song(1), song(2)])
            .unwrap();
        // (adding the same song again is refused by the list itself, an import is not)
        s.conn()
            .execute(
                "INSERT INTO playlist_tracks (playlist_id, position, provider, id, json, added_at)
                 SELECT playlist_id, 2, provider, id, json, added_at FROM playlist_tracks
                 WHERE playlist_id = ?1 AND position = 0",
                [local],
            )
            .unwrap();
        mirror(&s, HOST, &[(1, "pc".into())]);
        start(&s, local, true);
        assert!(s.lan_migration_pump(&env()).unwrap().finished);
        let sent = queued(&s);
        let mut ids: Vec<&str> = sent.iter().map(|(t, _)| t.as_str()).collect();
        ids.sort_unstable();
        assert_eq!(ids, ["v1", "v2"]);
        // An older build sent only song 2 and wrote the candidate for it: one copy is missing.
        let two = sent.iter().find(|(t, _)| t == "v2").unwrap().1.clone();
        let one = sent.iter().find(|(t, _)| t == "v1").unwrap().1.clone();
        s.set(
            SETTING_MIGRATED_CANDS,
            &serde_json::json!([{ "id": local, "target": LIST, "uids": [two] }]),
        )
        .unwrap();
        mirror(&s, HOST, &[(1, "pc".into()), (2, two.clone())]);
        assert_eq!(s.lan_migration_sweep(HOST).unwrap(), 0);
        mirror(&s, HOST, &[(1, "pc".into()), (2, two), (1, one)]);
        assert_eq!(s.lan_migration_sweep(HOST).unwrap(), 1);
    }

    /// D8a: a song too big for an op of its own is left out; the job goes on and ends, and the
    /// list stays on the phone.
    #[test]
    fn a_song_too_big_to_send_does_not_block_the_job() {
        let s = with_hosts();
        let mut big = song(2);
        // (200 characters are kept of the id's neighbours; the id itself is not cut)
        big.id = format!("v{}", "x".repeat(MAX_SINGLE_OP_BYTES));
        let local = s
            .create_playlist_with_tracks("Uzun", None, &[song(1), big, song(3)])
            .unwrap();
        start(&s, local, false);
        assert!(s.lan_migration_pump(&env()).unwrap().finished);
        let sent = queued(&s);
        assert_eq!(sent.len(), 2);
        mirror(&s, HOST, &[(1, sent[0].1.clone()), (3, sent[1].1.clone())]);
        assert_eq!(s.lan_migration_sweep(HOST).unwrap(), 0);
        assert_eq!(s.playlists().unwrap().len(), 1);
    }

    /// D-1: the list with the big song is no candidate for hiding (it could never be complete),
    /// and one of which nothing can be sent is not made on the computer at all.
    #[test]
    fn a_list_that_cannot_be_sent_whole_leaves_no_loose_ends() {
        let s = with_hosts();
        let mut big = song(2);
        big.id = format!("v{}", "x".repeat(MAX_SINGLE_OP_BYTES));
        let mixed = s
            .create_playlist_with_tracks("Uzun", None, &[song(1), big.clone()])
            .unwrap();
        start(&s, mixed, false);
        assert!(s.lan_migration_pump(&env()).unwrap().finished);
        assert_eq!(s.lan_outbox_list(HOST).unwrap().len(), 2);
        assert!(
            s.get::<Vec<Cand>>(SETTING_MIGRATED_CANDS)
                .unwrap()
                .is_empty()
        );
        let s = with_hosts();
        let only = s.create_playlist_with_tracks("Tek", None, &[big]).unwrap();
        start(&s, only, false);
        assert!(s.lan_migration_pump(&env()).unwrap().finished);
        assert!(s.lan_outbox_list(HOST).unwrap().is_empty());
    }

    /// O-7: stopped and started again within the same second: the second run's ops are its own.
    #[test]
    fn a_run_started_in_the_same_second_has_its_own_op_ids() {
        let s = with_hosts().with_clock(std::sync::Arc::new(|| 1_700_000_000));
        let a = s
            .create_playlist_with_tracks("Orta", None, &[song(1)])
            .unwrap();
        start(&s, a, false);
        assert!(s.lan_migration_pump(&env()).unwrap().finished);
        s.add_to_playlist(a, &[song(2)]).unwrap();
        start(&s, a, false);
        assert!(s.lan_migration_pump(&env()).unwrap().finished);
        let ids: HashSet<String> = s
            .lan_outbox_list(HOST)
            .unwrap()
            .into_iter()
            .map(|o| o.op_id)
            .collect();
        assert_eq!(ids.len(), 4, "a create and an add of each run");
        assert_eq!(queued(&s).len(), 3);
    }

    /// G6: only the computer a list was sent to can make it go out of sight; D8d: a candidate
    /// whose list is gone is dropped without counting as hidden, and "show again" is final.
    #[test]
    fn a_candidate_belongs_to_its_computer_and_to_a_list_that_exists() {
        let s = with_hosts();
        let local = s
            .create_playlist_with_tracks("Orta", None, &[song(1)])
            .unwrap();
        start(&s, local, false);
        assert!(s.lan_migration_pump(&env()).unwrap().finished);
        let mut cands: Vec<Cand> = s.get(SETTING_MIGRATED_CANDS).unwrap();
        assert_eq!(cands[0].host_id.as_deref(), Some(HOST));
        cands[0].target = LIST.into();
        s.set(SETTING_MIGRATED_CANDS, &cands).unwrap();
        let there = [(1, cands[0].uids[0].clone())];
        mirror(&s, OTHER, &there);
        assert_eq!(s.lan_migration_sweep(OTHER).unwrap(), 0);
        mirror(&s, HOST, &there);
        assert_eq!(s.lan_migration_sweep(HOST).unwrap(), 1);
        assert_eq!(s.lan_migration_unhide().unwrap(), 1);
        assert_eq!(s.lan_migration_sweep(HOST).unwrap(), 0);
        assert_eq!(s.lan_migration_hidden_count(), 0);
        // The list was deleted while it waited.
        s.set(SETTING_MIGRATED_CANDS, &cands).unwrap();
        s.delete_playlist(local).unwrap();
        assert_eq!(s.lan_migration_sweep(HOST).unwrap(), 0);
        assert_eq!(s.lan_migration_hidden_count(), 0);
        let left: Vec<Cand> = s.get(SETTING_MIGRATED_CANDS).unwrap();
        assert!(left.is_empty());
    }
}
