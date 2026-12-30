//! Yakalamanın kurulması: yedek, tetikleyiciler, var olan satırlara kayıt açma ve onarım.
//!
//! Tablolar her açılışta vardır (boş ve zararsız). Tetikleyiciler ancak cihaz bir eşle
//! eşleşmişse ve veritabanının yedeği yazılabildiyse kurulur: hiç eşleşmeyen kullanıcı ne yedek
//! ne de fazladan yazma bedeli öder.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

use anyhow::Context;
use rusqlite::{Connection, OptionalExtension, Transaction, params};

use super::{
    KEEP_BACKUP_SECS, KEEP_OVERWRITTEN_SECS, KINDS, Kind, MAX_TOMBSTONES, MAX_UNDO, TIDY_EVERY_SECS,
};
use super::{events, last_seq, put_row, row_in, self_in, take_seq, wall_ms};
use crate::Store;

const BACKUP_SUFFIX: &str = ".esitleme-oncesi";
/// Son yedeğin zamanı (duvar saati, saniye).
const SETTING_BACKUP_AT: &str = "sync.backup_at";
/// Yedek silinmeli ama henüz silinmedi (geçmiş temizlendi, süresi doldu). Değer her istekte başkadır:
/// eski bir isteğin silmesi yenisini kapatmaz. Temizlemenin kendi işleminde yazılır; uygulama arada
/// kapansa ya da dosya açık olsa da silme açılışta ve bakımda yeniden denenir.
const SETTING_BACKUP_DROP: &str = "sync.backup_drop";
/// Son bakım (duvar saati, saniye).
const SETTING_TIDY_AT: &str = "sync.tidy_at";

/// Yedeğin yazılması ve silinmesi veritabanı dosyası başına tek kilitten geçer.
fn backup_lock(db: &Path) -> Arc<Mutex<()>> {
    static LOCKS: LazyLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = LazyLock::new(Mutex::default);
    let mut all = LOCKS.lock().unwrap_or_else(|e| e.into_inner());
    all.entry(db.to_path_buf()).or_default().clone()
}

/// Var olan ya da şu an yazılan yedek artık istenmiyor ([`Store::sync_drop_backup`] siler).
pub(crate) fn mark_backup_stale_in(conn: &Connection) -> anyhow::Result<()> {
    conn.execute(
        "INSERT INTO settings (key, value) VALUES (?1, json_quote(lower(hex(randomblob(8)))))
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        [SETTING_BACKUP_DROP],
    )?;
    Ok(())
}

/// Yedeği ve yarım kalmış kopyaları siler. `false`: biri silinemedi.
fn remove_backup_files(db: &Path) -> bool {
    let gone = |p: &Path| match std::fs::remove_file(p) {
        Ok(()) => true,
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    };
    let kept = gone(&with_suffix(db, BACKUP_SUFFIX));
    remove_partial_copies(db) && kept
}

fn remove_partial_copies(db: &Path) -> bool {
    let (Some(dir), Some(name)) = (db.parent(), db.file_name()) else {
        return true;
    };
    let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    let prefix = format!("{}{BACKUP_SUFFIX}.yeni", name.to_string_lossy());
    let Ok(files) = std::fs::read_dir(dir) else {
        return true;
    };
    files
        .flatten()
        .filter(|f| f.file_name().to_string_lossy().starts_with(&prefix))
        .all(|f| std::fs::remove_file(f.path()).is_ok())
}

fn with_suffix(db: &Path, suffix: &str) -> PathBuf {
    let mut p = db.as_os_str().to_owned();
    p.push(suffix);
    PathBuf::from(p)
}

fn triggers_ready(conn: &Connection) -> anyhow::Result<bool> {
    let wanted = KINDS
        .iter()
        .map(|k| k.triggers.matches("CREATE TRIGGER").count())
        .sum::<usize>()
        + events::TRIGGERS.matches("CREATE TRIGGER").count();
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
            "INSERT INTO sync_record (kind, key, stamp, origin, deleted, seq, shared, edit)
             SELECT ?1, l.key, min(max(l.stamp, 0), ?2), ?3, 0,
                    ?4 + row_number() OVER (ORDER BY l.stamp, l.key), 0,
                    ?4 + row_number() OVER (ORDER BY l.stamp, l.key)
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
        row.by_peer = None;
        row.seq = take_seq(tx)?;
        row.edit = row.seq;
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
        // Bakım eşleşmeye bağlı değildir: son eşleşme kaldırılmış olsa da yedeğin süresi dolar.
        self.sync_tidy()?;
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
            // Sorular ve geri almalar eski sıra numaralarına bağlıdır, onlar da biter.
            tx.execute_batch(
                "DELETE FROM sync_record; DELETE FROM sync_peer; DELETE FROM sync_self;
                 DELETE FROM sync_pending; DELETE FROM sync_overwritten;
                 DELETE FROM sync_event; DELETE FROM sync_stream; DELETE FROM sync_clear;",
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
        events::install_in(&tx, me.now())?;
        tx.commit()?;
        drop(conn);
        self.sync_release_private()?;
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
        let lock = backup_lock(&db);
        // Kopya sürerken geçmiş temizlenirse o kopya atılır ve bir kez daha denenir.
        for _ in 0..3 {
            let one_at_a_time = lock.lock().unwrap_or_else(|e| e.into_inner());
            if !self.drop_stale_backup(&db) {
                return false;
            }
            let now = wall_ms() / 1000;
            if target.exists()
                && self
                    .get::<i64>(SETTING_BACKUP_AT)
                    .is_some_and(|at| (0..max_age_secs).contains(&(now - at)))
            {
                return true;
            }
            remove_partial_copies(&db);
            let unique = format!("{BACKUP_SUFFIX}.yeni-{}-{}", std::process::id(), wall_ms());
            let fresh = with_suffix(&db, &unique);
            let write = || -> anyhow::Result<()> {
                // Ayrı bağlantı: kopya sürerken uygulama veritabanını kullanmaya devam eder.
                let conn = Connection::open(&db)?;
                conn.busy_timeout(std::time::Duration::from_secs(5))?;
                conn.execute(
                    "VACUUM INTO ?1",
                    [fresh.to_str().context("yedek yolu okunamadı")?],
                )?;
                Ok(())
            };
            let mut done = write().is_ok();
            let unwanted = self.backup_drop_wanted().is_some();
            if done && !unwanted {
                done = std::fs::rename(&fresh, &target).is_ok()
                    && self.set(SETTING_BACKUP_AT, &now).is_ok();
            }
            if !done || unwanted {
                let _ = std::fs::remove_file(&fresh);
            }
            drop(one_at_a_time);
            if self.backup_drop_wanted().is_some() {
                self.sync_drop_backup();
                continue;
            }
            return done;
        }
        false
    }

    fn backup_drop_wanted(&self) -> Option<String> {
        self.conn()
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                [SETTING_BACKUP_DROP],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten()
    }

    /// İstenmişse yedeği siler (kilit çağırandadır). `false`: dosya silinemedi, istek durur.
    fn drop_stale_backup(&self, db: &Path) -> bool {
        let Some(wanted) = self.backup_drop_wanted() else {
            return true;
        };
        if !remove_backup_files(db) {
            return false;
        }
        self.conn()
            .execute(
                "DELETE FROM settings WHERE key = ?1 AND value = ?2",
                [SETTING_BACKUP_DROP, &wanted],
            )
            .is_ok()
    }

    /// Silinmesi istenen yedeği siler ([`mark_backup_stale_in`]). Beklemez: o sırada kopya yazan
    /// iş parçacığı isteği görür ve kopyasını kendisi atar. `false`: yedek hâlâ duruyor; silme
    /// sonra yeniden denenir.
    pub(crate) fn sync_drop_backup(&self) -> bool {
        let Some(db) = self.database_path() else {
            return true;
        };
        let lock = backup_lock(&db);
        let guard = match lock.try_lock() {
            Ok(g) => g,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return false,
        };
        let done = self.drop_stale_backup(&db);
        drop(guard);
        done
    }

    /// Silinmesi istenmiş ama duran bir yedek var mı (uygulama günlüğe yazar).
    pub fn sync_backup_undeleted(&self) -> bool {
        self.database_path()
            .is_some_and(|db| with_suffix(&db, BACKUP_SUFFIX).exists())
            && self.backup_drop_wanted().is_some()
    }

    /// Bakım, en çok [`TIDY_EVERY_SECS`] arayla. Bilgisayarda her eşitleme isteği de çağırır.
    pub fn sync_upkeep(&self) -> anyhow::Result<()> {
        let now = wall_ms() / 1000;
        if self
            .get::<i64>(SETTING_TIDY_AT)
            .is_some_and(|at| (0..TIDY_EVERY_SECS).contains(&(now - at)))
        {
            return Ok(());
        }
        self.sync_tidy()
    }

    /// Süresi dolanları siler: yedek, geri alma kayıtları, sınırı aşan mezar taşları. Burada hiç
    /// olmamış şarkılarınkiler eş başına ayrıca sınırlıdır (`MAX_FOREIGN`) ve bu sınıra sayılmaz: bir eş
    /// ne gerçek silmeleri ne de başka bir eşin kayıtlarını unutturabilir.
    pub(super) fn sync_tidy(&self) -> anyhow::Result<()> {
        let now = wall_ms() / 1000;
        {
            let conn = self.conn();
            conn.execute(
                "DELETE FROM sync_overwritten WHERE at < ?1",
                [now - KEEP_OVERWRITTEN_SECS],
            )?;
            let dead: i64 = conn.query_row(
                "SELECT COUNT(*) FROM sync_record WHERE deleted = 1 AND by_peer IS NULL",
                [],
                |r| r.get(0),
            )?;
            if dead > MAX_TOMBSTONES {
                conn.execute(
                    "DELETE FROM sync_record WHERE (kind, key) IN
                       (SELECT kind, key FROM sync_record WHERE deleted = 1 AND by_peer IS NULL
                        ORDER BY stamp LIMIT ?1)",
                    [dead - MAX_TOMBSTONES],
                )?;
            }
            // Artık eşleşmemiş cihazlarınkiler birlikte sınırlıdır.
            conn.execute(
                "DELETE FROM sync_record WHERE (kind, key) IN
                   (SELECT kind, key FROM sync_record
                    WHERE by_peer IS NOT NULL
                      AND by_peer NOT IN (SELECT host_id FROM lan_hosts)
                      AND by_peer NOT IN (SELECT device_id FROM lan_devices WHERE state = 'active')
                    ORDER BY stamp DESC LIMIT -1 OFFSET ?1)",
                [MAX_TOMBSTONES],
            )?;
            events::tidy_in(&conn)?;
            conn.execute(
                "DELETE FROM sync_overwritten WHERE id IN
                   (SELECT id FROM (SELECT id, row_number() OVER
                                       (PARTITION BY peer ORDER BY id DESC) AS n
                                    FROM sync_overwritten)
                    WHERE n > ?1)",
                [MAX_UNDO],
            )?;
        }
        // Zamanı bilinmeyen ya da gelecekte görünen bir yedek de süresiz kalmaz.
        let kept = self
            .database_path()
            .map(|db| with_suffix(&db, BACKUP_SUFFIX));
        if kept.is_some_and(|p| p.exists())
            && self
                .get::<i64>(SETTING_BACKUP_AT)
                .is_none_or(|at| !(-86_400..=KEEP_BACKUP_SECS).contains(&(now - at)))
        {
            mark_backup_stale_in(&self.conn())?;
        }
        self.sync_drop_backup();
        self.set(SETTING_TIDY_AT, &now)
    }
}
