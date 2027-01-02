use std::collections::HashSet;

use flowy_plugin_api::Track;
use rusqlite::{OptionalExtension, Transaction, params};

use crate::Store;
use crate::library::track_from_json;

const MAX_SEARCHES: i64 = 20;
/// Aramadan açılan sanatçı, albüm ve listeler (kapağıyla son aramalarda durur).
const OPENED_KEY: &str = "search.opened";
const MAX_OPENED: usize = 8;
/// Bundan büyük kayıtlı değer okunmaz (bozuk ya da şişmiş veritabanı belleği doldurmasın).
const MAX_OPENED_BYTES: i64 = 64 * 1024;

/// Türü bilinen, alanları makul boyda kayıt.
fn opened_fits(o: &OpenedSearch) -> bool {
    matches!(o.kind.as_str(), "artist" | "album" | "playlist")
        && o.id.len() <= 256
        && o.title.len() <= 1024
        && o.subtitle.len() <= 1024
        && o.art_url.len() <= 4096
}

/// Bozuk ya da aşırı büyük değer boş sayılır; okuma hatası hata olarak döner (yazan taraf
/// geçmişi ezmesin).
fn read_opened(conn: &rusqlite::Connection) -> rusqlite::Result<Vec<OpenedSearch>> {
    let json: Option<String> = conn
        .query_row(
            "SELECT value FROM settings
             WHERE key = ?1 AND length(CAST(value AS BLOB)) <= ?2",
            params![OPENED_KEY, MAX_OPENED_BYTES],
            |r| r.get(0),
        )
        .optional()?;
    let mut all: Vec<OpenedSearch> = json
        .and_then(|j| serde_json::from_str(&j).ok())
        .unwrap_or_default();
    all.retain(opened_fits);
    all.truncate(MAX_OPENED);
    Ok(all)
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct OpenedSearch {
    /// "artist", "album" ya da "playlist".
    pub kind: String,
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub art_url: String,
}
/// Retention: only the most recent plays are kept.
pub(crate) const MAX_PLAYS: i64 = 10_000;
/// Upper bound for `recent_plays`.
const MAX_RECENT_LIMIT: usize = 10_000;

/// Retention: trims the oldest plays beyond the cap. Oldest by when they were played, not by row
/// number: plays merged from another device arrive late. Ties are broken the same way everywhere.
pub(crate) fn prune_plays_in(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    let over: i64 = tx.query_row("SELECT COUNT(*) - ?1 FROM plays", [MAX_PLAYS], |r| r.get(0))?;
    if over <= 0 {
        return Ok(());
    }
    // Trimming is not a change for the search library, unlike every other deletion
    // (`library_revision_sql`).
    let revision: i64 = tx.query_row(
        "SELECT n FROM library_revision WHERE source = 'plays'",
        [],
        |r| r.get(0),
    )?;
    tx.execute(
        "DELETE FROM plays WHERE seq IN
           (SELECT seq FROM plays ORDER BY at, provider, id, seq LIMIT ?1)",
        [over],
    )?;
    tx.execute(
        "UPDATE library_revision SET n = ?1 WHERE source = 'plays'",
        [revision],
    )?;
    Ok(())
}

/// Deletes the play history and everything made from it. `upto`: only the plays recorded up to
/// this mark (another device was cleared; `sync`). `cleared_ms`: older listens no longer count
/// for the home page.
pub(crate) fn erase_plays_in(
    tx: &Transaction<'_>,
    upto: Option<i64>,
    cleared_ms: i64,
) -> anyhow::Result<()> {
    match upto {
        None => tx.execute("DELETE FROM plays", [])?,
        Some(mark) => tx.execute(
            "DELETE FROM plays WHERE seq IN
               (SELECT local_id FROM sync_event
                WHERE stream = 'plays' AND coalesce(deleted, 0) = 0 AND added <= ?1)",
            [mark],
        )?,
    };
    // The played albums, artists and lists are history too (the lists, follows, pins and saved
    // albums themselves stay). Another device's clear takes only what was played before it.
    match upto {
        None => tx.execute("DELETE FROM played_sources", [])?,
        Some(_) => tx.execute(
            "DELETE FROM played_sources WHERE COALESCE(played_real, played_at) < ?1",
            [cleared_ms / 1000],
        )?,
    };
    // What was picked in searches is listening history too.
    tx.execute("DELETE FROM search_choices", [])?;
    // Generated lists are made of it as well.
    tx.execute("DELETE FROM gen_lists", [])?;
    tx.execute("DELETE FROM gen_release_seen", [])?;
    crate::auto_lists::bump_history_generation(tx)?;
    // Cache metadata left without a complete file (an interrupted prefetch) goes too.
    tx.execute_batch(crate::audio_cache::PRUNE_CACHE_TRACKS)?;
    tx.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value
             WHERE ?3 OR CAST(value AS INTEGER) < CAST(excluded.value AS INTEGER)",
        params![
            crate::home::HISTORY_CLEARED_AT_KEY,
            cleared_ms.to_string(),
            upto.is_none()
        ],
    )?;
    // The copy made before the first sync must not keep what was just cleared. Written with the
    // clearing itself; a copy that cannot be deleted now is deleted later.
    crate::sync::mark_backup_stale_in(tx)
}

impl Store {
    pub fn play_history(
        &self,
        before: Option<(i64, i64)>,
        limit: usize,
    ) -> anyhow::Result<Vec<(i64, Track, i64)>> {
        let conn = self.conn();
        let (at, seq) = before.unwrap_or((i64::MAX, i64::MAX));
        let mut stmt = conn.prepare(
            "SELECT seq, json, at FROM plays WHERE (at, seq) < (?1, ?2)
             ORDER BY at DESC, seq DESC LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![at, seq, limit.min(MAX_RECENT_LIMIT) as i64], |r| {
            Ok((r.get(0)?, track_from_json(r.get(1)?)?, r.get(2)?))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn remove_play(&self, seq: i64) -> anyhow::Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let removed: Option<(String, String, i64)> = tx
            .query_row(
                "DELETE FROM plays WHERE seq = ?1 RETURNING provider, id, at",
                [seq],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        if let Some((provider, id, at)) = removed {
            crate::sync::note_removed_play_in(&tx, &provider, &id, at)?;
        }
        tx.commit()?;
        drop(conn);
        self.invalidate_taste();
        Ok(())
    }

    pub fn block_track(&self, track: &Track) -> anyhow::Result<()> {
        self.conn().execute(
            "INSERT INTO blocked_tracks (provider, id, json) VALUES (?1, ?2, ?3)
             ON CONFLICT(provider, id) DO UPDATE SET json = excluded.json",
            params![track.provider, track.id, serde_json::to_string(track)?],
        )?;
        Ok(())
    }

    pub fn unblock_track(&self, provider: &str, id: &str) -> anyhow::Result<()> {
        self.conn().execute(
            "DELETE FROM blocked_tracks WHERE provider = ?1 AND id = ?2",
            params![provider, id],
        )?;
        Ok(())
    }

    pub fn blocked_tracks(&self) -> anyhow::Result<Vec<Track>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT json FROM blocked_tracks ORDER BY provider, id")?;
        let rows = stmt.query_map([], |r| track_from_json(r.get(0)?))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn record_play(&self, track: &Track, at_unix: i64) -> anyhow::Result<()> {
        self.record_play_with(track, at_unix, false)
    }

    /// Like [`Store::record_play`]; with `taste_off` the play stays in the history but the
    /// taste profile and the home seeds ignore it (a listen from a playlist the user excluded).
    pub fn record_play_with(
        &self,
        track: &Track,
        at_unix: i64,
        taste_off: bool,
    ) -> anyhow::Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO plays (provider, id, json, at, taste_off) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                track.provider,
                track.id,
                serde_json::to_string(track)?,
                at_unix,
                taste_off
            ],
        )?;
        prune_plays_in(&tx)?;
        tx.commit()?;
        drop(conn);
        self.invalidate_taste();
        Ok(())
    }

    /// Deletes the whole play history. The moment is recorded so the home page taste
    /// profile ignores older listens too (statistics are cleared separately).
    pub fn clear_history(&self) -> anyhow::Result<()> {
        {
            let mut conn = self.conn();
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            crate::sync::note_clear_in(&tx, false)?;
            erase_plays_in(&tx, None, self.now().saturating_mul(1000))?;
            tx.commit()?;
        }
        self.sync_drop_backup();
        self.invalidate_taste();
        Ok(())
    }

    pub fn recent_plays(&self, limit: usize) -> anyhow::Result<Vec<(Track, i64)>> {
        let conn = self.conn();
        let mut stmt =
            conn.prepare("SELECT json, at FROM plays ORDER BY at DESC, seq DESC LIMIT ?1")?;
        let rows = stmt.query_map(params![limit.min(MAX_RECENT_LIMIT) as i64], |r| {
            Ok((track_from_json(r.get(0)?)?, r.get::<_, i64>(1)?))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Set of `provider:id` keys played at or after `since_unix`.
    pub fn played_since(&self, since_unix: i64) -> anyhow::Result<HashSet<String>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT DISTINCT provider, id FROM plays WHERE at >= ?1")?;
        let rows = stmt.query_map(params![since_unix], |r| {
            Ok(format!(
                "{}:{}",
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?
            ))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// How often each track was played (`provider:id` to count), in any context. Counts the
    /// retained `plays` rows only (see `MAX_PLAYS`).
    pub fn play_counts(&self) -> anyhow::Result<std::collections::HashMap<String, u32>> {
        let conn = self.conn();
        let mut stmt =
            conn.prepare("SELECT provider, id, COUNT(*) FROM plays GROUP BY provider, id")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                format!("{}:{}", r.get::<_, String>(0)?, r.get::<_, String>(1)?),
                r.get::<_, i64>(2)?.clamp(0, i64::from(u32::MAX)) as u32,
            ))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn add_search(&self, q: &str) -> anyhow::Result<()> {
        self.add_search_with_limit(q, MAX_SEARCHES as usize)
    }

    pub fn add_search_with_limit(&self, q: &str, limit: usize) -> anyhow::Result<()> {
        let q = q.trim();
        if q.is_empty() {
            return Ok(());
        }
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute("DELETE FROM searches WHERE q = ?1", params![q])?;
        tx.execute("INSERT INTO searches (q) VALUES (?1)", params![q])?;
        tx.execute(
            "DELETE FROM searches WHERE seq NOT IN
             (SELECT seq FROM searches ORDER BY seq DESC LIMIT ?1)",
            params![limit.min(MAX_SEARCHES as usize) as i64],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn recent_searches(&self) -> anyhow::Result<Vec<String>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT q FROM searches ORDER BY seq DESC LIMIT ?1")?;
        let rows = stmt.query_map([MAX_SEARCHES], |r| r.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn remove_search(&self, q: &str) -> anyhow::Result<()> {
        self.forget(|tx| {
            tx.execute("DELETE FROM searches WHERE q = ?1", params![q])?;
            tx.execute(
                "DELETE FROM search_choices WHERE q = ?1",
                params![crate::search_library::choice_query(q)],
            )?;
            Ok(())
        })
    }

    pub fn clear_searches(&self) -> anyhow::Result<()> {
        self.forget(|tx| {
            tx.execute("DELETE FROM searches", [])?;
            tx.execute("DELETE FROM search_choices", [])?;
            tx.execute("DELETE FROM settings WHERE key = ?1", [OPENED_KEY])?;
            Ok(())
        })
    }

    /// Kullanıcının sildiği arama verisi: tek işlemde silinir, eşitleme öncesi alınan yerel
    /// kopyada da kalmaz.
    fn forget(
        &self,
        delete: impl FnOnce(&Transaction<'_>) -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        {
            let mut conn = self.conn();
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            delete(&tx)?;
            crate::sync::mark_backup_stale_in(&tx)?;
            tx.commit()?;
        }
        self.sync_drop_backup();
        Ok(())
    }

    /// En yeni başta.
    pub fn opened_searches(&self) -> Vec<OpenedSearch> {
        read_opened(&self.conn()).unwrap_or_default()
    }

    pub fn add_opened_search(&self, item: OpenedSearch) -> anyhow::Result<()> {
        if !opened_fits(&item) {
            return Ok(());
        }
        let mut all = read_opened(&self.conn())?;
        all.retain(|o| (&o.kind, &o.id) != (&item.kind, &item.id));
        all.insert(0, item);
        all.truncate(MAX_OPENED);
        // Kaçışlarla şişen kayıt okunamaz boya varmasın: en eskiler düşer.
        while serde_json::to_string(&all)?.len() as i64 > MAX_OPENED_BYTES && all.len() > 1 {
            all.pop();
        }
        self.set(OPENED_KEY, &all)
    }

    pub fn remove_opened_search(&self, kind: &str, id: &str) -> anyhow::Result<()> {
        self.forget(|tx| {
            let mut all = read_opened(tx)?;
            all.retain(|o| o.kind != kind || o.id != id);
            tx.execute(
                "UPDATE settings SET value = ?2 WHERE key = ?1",
                params![OPENED_KEY, serde_json::to_string(&all)?],
            )?;
            Ok(())
        })
    }
}
