//! Yakalamanın kurulması: yedek, tetikleyiciler, var olan satırlara kayıt açma ve onarım.
//!
//! Tablolar her açılışta vardır (boş ve zararsız). Tetikleyiciler ancak cihaz bir eşle
//! eşleşmişse ve veritabanının yedeği yazılabildiyse kurulur: hiç eşleşmeyen kullanıcı ne yedek
//! ne de fazladan yazma bedeli öder.

use std::path::{Path, PathBuf};

use anyhow::Context;
use rusqlite::{Connection, Transaction, params};

use super::{KEEP_BACKUP_SECS, KEEP_OVERWRITTEN_SECS, KINDS, Kind, MAX_TOMBSTONES};
use super::{last_seq, put_row, row_in, self_in, take_seq, wall_ms};
use crate::Store;

const BACKUP_SUFFIX: &str = ".esitleme-oncesi";
/// Son yedeğin zamanı (duvar saati, saniye).
const SETTING_BACKUP_AT: &str = "sync.backup_at";

fn with_suffix(db: &Path, suffix: &str) -> PathBuf {
    let mut p = db.as_os_str().to_owned();
    p.push(suffix);
    PathBuf::from(p)
}

fn triggers_ready(conn: &Connection) -> anyhow::Result<bool> {
    let wanted = KINDS
        .iter()
        .map(|k| k.triggers.matches("CREATE TRIGGER").count())
        .sum::<usize>();
    let have: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger' AND name GLOB 'sync1_*'",
        [],
        |r| r.get(0),
    )?;
    Ok(usize::try_from(have)? >= wanted)
}

/// Yakalama kurulu ve sağlam mı.
pub(super) fn ready_in(conn: &Connection) -> anyhow::Result<bool> {
    Ok(self_in(conn)?.is_some() && triggers_ready(conn)?)
}

/// Kaydı olmayan canlı satırlara kayıt açar; zamanı satırın kendi zamanıdır.
fn backfill_in(tx: &Transaction<'_>, k: &Kind, uid: &str, now: i64) -> anyhow::Result<()> {
    let base = last_seq(tx)?;
    tx.execute(
        &format!(
            "INSERT INTO sync_record (kind, key, stamp, origin, deleted, seq, shared)
             SELECT ?1, l.key, min(max(l.stamp, 0), ?2), ?3, 0,
                    ?4 + row_number() OVER (ORDER BY l.stamp, l.key), 0
             FROM ({}) l
             WHERE NOT EXISTS (SELECT 1 FROM sync_record r WHERE r.kind = ?1 AND r.key = l.key)",
            k.live
        ),
        params![k.name, now, uid, base],
    )?;
    let added = i64::try_from(tx.changes())?;
    tx.execute(
        "UPDATE sync_self SET next_seq = next_seq + ?1 WHERE id = 1",
        [added],
    )?;
    Ok(())
}

/// Tetikleyicilerin görmediği değişiklikler (ör. elle düzeltilmiş veritabanı). Hiçbir satır
/// silinmez: mezar taşı olan canlı satır yeniden canlı kaydedilir, satırı kaybolmuş canlı kayıt
/// unutulur ve eşlerden baştan okunur.
fn heal_in(tx: &Transaction<'_>, k: &Kind, uid: &str, now: i64) -> anyhow::Result<()> {
    backfill_in(tx, k, uid, now)?;
    let alive_again: Vec<String> = tx
        .prepare(&format!(
            "SELECT l.key FROM ({}) l JOIN sync_record r ON r.kind = ?1 AND r.key = l.key
             WHERE coalesce(r.deleted, 0) != 0",
            k.live
        ))?
        .query_map([k.name], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for key in alive_again {
        let Some(mut row) = row_in(tx, k.name, &key)? else {
            continue;
        };
        row.stamp = now.max(row.stamp.saturating_add(1));
        row.origin = uid.to_string();
        row.deleted = false;
        row.shared = false;
        row.held = None;
        row.seq = take_seq(tx)?;
        put_row(tx, k.name, &key, &row)?;
    }
    let lost = tx.execute(
        &format!(
            "DELETE FROM sync_record WHERE kind = ?1 AND coalesce(deleted, 0) = 0
               AND (held IS NULL OR held = '-') AND key NOT IN (SELECT key FROM ({}))",
            k.live
        ),
        [k.name],
    )?;
    if lost > 0 {
        tx.execute("UPDATE sync_peer SET pulled_seq = 0", [])?;
    }
    Ok(())
}

impl Store {
    fn sync_has_pairing(&self) -> anyhow::Result<bool> {
        Ok(self.conn().query_row(
            "SELECT EXISTS (SELECT 1 FROM lan_hosts)
                 OR EXISTS (SELECT 1 FROM lan_devices WHERE state = 'active')",
            [],
            |r| r.get(0),
        )?)
    }

    /// Eşitlemeyi kullanıma hazırlar: önce yedek, sonra tetikleyiciler ve ilk kayıtlar; kuruluysa
    /// onarım. Uzun sürebilir (yedek): arayüz iş parçacığında çağrılmaz. `false`: eşleşme yok ya
    /// da yedek yazılamadı; eşitleme kapalı kalır, uygulama eskisi gibi çalışır.
    pub fn sync_prepare(&self) -> anyhow::Result<bool> {
        if !self.sync_has_pairing()? {
            return Ok(false);
        }
        let ready = ready_in(&self.conn())?;
        if !ready && !self.sync_backup(0) {
            return Ok(false);
        }
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if self_in(&tx)?.is_none() {
            // İlk kurulum ya da bozulmuş durum: baştan. Sonraki ilk birleştirme hiçbir şey silmez.
            tx.execute_batch(
                "DELETE FROM sync_record; DELETE FROM sync_peer; DELETE FROM sync_self;",
            )?;
            let uid = crate::lan_outbox::uuid_in(&tx)?;
            tx.execute(
                "INSERT INTO sync_self (id, device_uid, next_seq, clock_offset_ms, applying)
                 VALUES (1, ?1, 1, 0, 0)",
                [uid],
            )?;
        }
        tx.execute("UPDATE sync_self SET applying = 0 WHERE id = 1", [])?;
        let me = self_in(&tx)?.context("eşitleme durumu kurulamadı")?;
        for k in KINDS {
            tx.execute_batch(k.triggers)?;
            heal_in(&tx, k, &me.uid, me.now())?;
        }
        tx.commit()?;
        drop(conn);
        self.sync_tidy()?;
        Ok(true)
    }

    pub(super) fn sync_is_ready(&self) -> anyhow::Result<bool> {
        ready_in(&self.conn())
    }

    /// Veritabanının kopyası (`<dosya>.esitleme-oncesi`). `max_age_secs` içinde alınmış bir kopya
    /// yeter. `false`: yazılamadı. Bellek içi veritabanında yedeklenecek dosya yoktur.
    pub(super) fn sync_backup(&self, max_age_secs: i64) -> bool {
        let Some(db) = self.database_path() else {
            return true;
        };
        let target = with_suffix(&db, BACKUP_SUFFIX);
        let now = wall_ms() / 1000;
        if target.exists()
            && self
                .get::<i64>(SETTING_BACKUP_AT)
                .is_some_and(|at| (0..max_age_secs).contains(&(now - at)))
        {
            return true;
        }
        let fresh = with_suffix(&db, ".esitleme-oncesi.yeni");
        let write = || -> anyhow::Result<()> {
            if fresh.exists() {
                std::fs::remove_file(&fresh)?;
            }
            // Ayrı bağlantı: kopya sürerken uygulama veritabanını kullanmaya devam eder.
            let conn = Connection::open(&db)?;
            conn.busy_timeout(std::time::Duration::from_secs(5))?;
            conn.execute(
                "VACUUM INTO ?1",
                [fresh.to_str().context("yedek yolu okunamadı")?],
            )?;
            std::fs::rename(&fresh, &target)?;
            Ok(())
        };
        if write().is_err() {
            let _ = std::fs::remove_file(&fresh);
            return false;
        }
        self.set(SETTING_BACKUP_AT, &now).is_ok()
    }

    /// Yedeği siler: süresi doldu ya da kullanıcı geçmişini temizledi (yedek onu saklamamalı).
    pub(crate) fn sync_drop_backup(&self) {
        if let Some(db) = self.database_path() {
            let _ = std::fs::remove_file(with_suffix(&db, BACKUP_SUFFIX));
            let _ = std::fs::remove_file(with_suffix(&db, ".esitleme-oncesi.yeni"));
        }
    }

    /// Süresi dolanları siler: yedek, geri alma kayıtları, sınırı aşan en eski mezar taşları.
    pub(super) fn sync_tidy(&self) -> anyhow::Result<()> {
        let now = wall_ms() / 1000;
        {
            let conn = self.conn();
            conn.execute(
                "DELETE FROM sync_overwritten WHERE at < ?1",
                [now - KEEP_OVERWRITTEN_SECS],
            )?;
            let dead: i64 = conn.query_row(
                "SELECT COUNT(*) FROM sync_record WHERE deleted = 1",
                [],
                |r| r.get(0),
            )?;
            if dead > MAX_TOMBSTONES {
                conn.execute(
                    "DELETE FROM sync_record WHERE (kind, key) IN
                       (SELECT kind, key FROM sync_record WHERE deleted = 1
                        ORDER BY stamp LIMIT ?1)",
                    [dead - MAX_TOMBSTONES],
                )?;
            }
        }
        if self
            .get::<i64>(SETTING_BACKUP_AT)
            .is_some_and(|at| now - at > KEEP_BACKUP_SECS)
        {
            self.sync_drop_backup();
        }
        Ok(())
    }
}
