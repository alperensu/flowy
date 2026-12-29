//! Birleştirme: gelen bir kaydın yereldekiyle karşılaştırılması, toplu silme freni ve geri alma.

use std::cmp::Ordering;

use rusqlite::{Connection, OptionalExtension, Transaction, params};

use super::{
    BRAKE_LIMIT, BRAKE_WINDOW_SECS, Ctx, Kind, PEND_BRAKE, Role, Row, SyncRecord, Written,
    applying, kind, last_seq, put_row, row_in, self_in, take_seq, touch, wall_ms,
};
use crate::Store;

/// Çözülmüş ve doğrulanmış bir kayıt; `key` yerel anahtardır.
pub(super) struct Incoming {
    pub kind: &'static Kind,
    pub key: String,
    pub rec: SyncRecord,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Merged {
    /// İki taraf artık aynı; `changed`: yereldeki tablo değişti.
    Same { changed: bool },
    /// Yereldeki sürüm (ya da bir parçası) daha iyi: eşe gönderilmeli.
    Resend { changed: bool },
    /// Tablo dolu, uygulanmadı.
    Full,
}

impl Merged {
    pub fn changed(self) -> bool {
        matches!(
            self,
            Merged::Same { changed: true } | Merged::Resend { changed: true }
        )
    }
}

pub(super) fn is_live(conn: &Connection, k: &Kind, key: &str) -> anyhow::Result<bool> {
    Ok((k.backup)(conn, key)?.is_some())
}

/// Saat düzeltilirken bir cihazın iki sözü aynı saniyeye düşebilir (`restamp_future`): o zaman
/// silme kazanır, yoksa iki taraf "aynı sürüm" deyip ayrı kalırdı.
fn newer(rec: &SyncRecord, row: Option<&Row>) -> Ordering {
    row.map_or(Ordering::Greater, |r| {
        (rec.stamp, rec.origin.as_str(), rec.deleted).cmp(&(r.stamp, r.origin.as_str(), r.deleted))
    })
}

/// Bu kayıt burada canlı bir satırı siler mi.
pub(super) fn would_delete(tx: &Transaction<'_>, i: &Incoming) -> anyhow::Result<bool> {
    Ok(i.rec.deleted
        && newer(&i.rec, row_in(tx, i.kind.name, &i.key)?.as_ref()) == Ordering::Greater
        && is_live(tx, i.kind, &i.key)?)
}

/// Bir kaydı uygular. Tetikleyiciler susturulmuş olmalıdır ([`applying`]). Aynı sürümü ikinci kez
/// uygulamak hiçbir şey yazmaz.
pub(super) fn merge_in(
    tx: &Transaction<'_>,
    ctx: &Ctx<'_>,
    peer: &str,
    i: &Incoming,
) -> anyhow::Result<Merged> {
    let (k, key, rec) = (i.kind, i.key.as_str(), &i.rec);
    let row = row_in(tx, k.name, key)?;
    let order = newer(rec, row.as_ref());
    if order == Ordering::Greater {
        // Eşin daha yeni sözü, onay bekleyen eski silmenin yerini alır.
        tx.prepare_cached(
            "DELETE FROM sync_pending WHERE reason = 'brake' AND kind = ?1 AND key = ?2
               AND stamp < ?3",
        )?
        .execute(params![k.name, key, rec.stamp])?;
    }
    let mut next = Row {
        stamp: rec.stamp,
        origin: rec.origin.clone(),
        deleted: rec.deleted,
        seq: 0,
        shared: true,
        from_computer: row.as_ref().is_some_and(|r| r.from_computer),
        held: None,
    };
    match (order, &rec.value) {
        (Ordering::Greater, _) if rec.deleted => {
            let saved = (k.backup)(tx, key)?;
            if let Some(json) = &saved {
                tx.prepare_cached(
                    "INSERT INTO sync_overwritten (at, peer, kind, key, value_json)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                )?
                .execute(params![wall_ms() / 1000, peer, k.name, key, json])?;
                (k.remove)(tx, key)?;
            }
            next.seq = take_seq(tx)?;
            put_row(tx, k.name, key, &next)?;
            Ok(Merged::Same {
                changed: saved.is_some(),
            })
        }
        (Ordering::Greater, Some(value)) => {
            let was = is_live(tx, k, key)?;
            if !was {
                next.from_computer = matches!(ctx.role, Role::Client { .. });
            }
            let wrote = (k.write)(tx, ctx, key, value)?;
            match wrote {
                Written::Full => return Ok(Merged::Full),
                Written::Held => next.held = Some(value.to_string()),
                Written::Kept => next.shared = false,
                Written::Exact | Written::Better => {}
            }
            next.seq = take_seq(tx)?;
            put_row(tx, k.name, key, &next)?;
            let changed = !was && wrote != Written::Held || wrote == Written::Better;
            Ok(if wrote == Written::Kept {
                Merged::Resend { changed }
            } else {
                Merged::Same { changed }
            })
        }
        (order, value) => {
            // Eşit ya da eski sürüm. Canlı iki değerin iyi parçaları (en eski `liked_at`) yine
            // birleşir; yoksa sonuç varış sırasına bağlı olurdu.
            let live = row.as_ref().is_some_and(|r| !r.deleted && r.held.is_none());
            let wrote = match value {
                Some(v) if live && !rec.deleted && is_live(tx, k, key)? => {
                    (k.write)(tx, ctx, key, v)?
                }
                _ => Written::Exact,
            };
            let resend = order == Ordering::Less || wrote == Written::Kept;
            if resend || wrote == Written::Better {
                touch(tx, k.name, key)?;
            }
            tx.prepare_cached("UPDATE sync_record SET shared = ?3 WHERE kind = ?1 AND key = ?2")?
                .execute(params![k.name, key, !resend])?;
            let changed = wrote == Written::Better;
            Ok(if resend {
                Merged::Resend { changed }
            } else {
                Merged::Same { changed }
            })
        }
    }
}

fn pending_brakes(conn: &Connection, peer: &str) -> anyhow::Result<usize> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sync_pending WHERE peer = ?1 AND reason = 'brake'",
        [peer],
        |r| r.get(0),
    )?;
    Ok(usize::try_from(n)?)
}

/// Bir partide olanlar.
#[derive(Debug, Default)]
pub(super) struct Batch {
    /// Kayıt başına sonuç (gelen sırayla); `None`: silme onay bekliyor.
    pub results: Vec<Option<Merged>>,
    pub added: usize,
    pub removed: usize,
    /// Bu partide frene takılan silme sayısı.
    pub held: usize,
}

/// Bir partiyi uygular. Bir turda (son [`BRAKE_WINDOW_SECS`] içinde, sayfalar birlikte)
/// [`BRAKE_LIMIT`]'ten fazla silme olursa bu partinin silmeleri uygulanmaz, kullanıcıya sorulur;
/// yanıt gelene kadar o eşin sonraki silmeleri de bekler.
pub(super) fn apply_batch(
    tx: &Transaction<'_>,
    ctx: &Ctx<'_>,
    peer: &str,
    items: &[Incoming],
) -> anyhow::Result<Batch> {
    let mut out = Batch::default();
    if items.is_empty() {
        return Ok(out);
    }
    let now = wall_ms() / 1000;
    let mut deletions = 0usize;
    for i in items {
        deletions += usize::from(would_delete(tx, i)?);
    }
    let brake = deletions > 0 && {
        let recent: i64 = tx.query_row(
            "SELECT COUNT(*) FROM sync_overwritten WHERE peer = ?1 AND at > ?2",
            params![peer, now - BRAKE_WINDOW_SECS],
            |r| r.get(0),
        )?;
        pending_brakes(tx, peer)? > 0 || deletions + usize::try_from(recent)? > BRAKE_LIMIT
    };
    applying(tx, true)?;
    for i in items {
        if brake && would_delete(tx, i)? {
            tx.prepare_cached(
                "INSERT OR REPLACE INTO sync_pending
                     (peer, reason, kind, key, seq, stamp, record_json, at)
                 VALUES (?1, 'brake', ?2, ?3, 0, ?4, ?5, ?6)",
            )?
            .execute(params![
                peer,
                i.kind.name,
                i.key,
                i.rec.stamp,
                serde_json::to_string(&i.rec)?,
                now
            ])?;
            out.held += 1;
            out.results.push(None);
            continue;
        }
        let m = merge_in(tx, ctx, peer, i)?;
        if m.changed() {
            if i.rec.deleted {
                out.removed += 1;
            } else {
                out.added += 1;
            }
        }
        out.results.push(Some(m));
    }
    applying(tx, false)?;
    Ok(out)
}

/// Bir kaydı bu cihazın yeni sözü yapar (canlı); damga `after`'dan büyük olur.
pub(super) fn assert_live(
    tx: &Transaction<'_>,
    k: &Kind,
    key: &str,
    after: i64,
) -> anyhow::Result<()> {
    let Some(me) = self_in(tx)? else {
        return Ok(());
    };
    let cur = row_in(tx, k.name, key)?;
    let stamp = me
        .now()
        .max(after.saturating_add(1))
        .max(cur.as_ref().map_or(0, |r| r.stamp.saturating_add(1)));
    put_row(
        tx,
        k.name,
        key,
        &Row {
            stamp,
            origin: me.uid,
            deleted: false,
            seq: take_seq(tx)?,
            shared: false,
            from_computer: cur.as_ref().is_some_and(|r| r.from_computer),
            held: cur.and_then(|r| r.held),
        },
    )
}

fn restore_in(
    tx: &Transaction<'_>,
    rows: Vec<(i64, String, String, String)>,
) -> anyhow::Result<usize> {
    let mut n = 0;
    for (id, kind_name, key, json) in rows {
        // Tetikleyiciler açık: geri alma kullanıcının yeni sözüdür ve öbür cihazlara da gider.
        let was = row_in(tx, &kind_name, &key)?.is_some_and(|r| r.from_computer);
        if let Some(k) = kind(&kind_name)
            && (k.restore)(tx, &key, &json)?
        {
            tx.execute(
                "UPDATE sync_record SET from_computer = ?3 WHERE kind = ?1 AND key = ?2",
                params![kind_name, key, was],
            )?;
            n += 1;
        }
        tx.execute("DELETE FROM sync_overwritten WHERE id = ?1", [id])?;
    }
    Ok(n)
}

/// Bir eşin son turda sildikleri.
fn last_deleted_in(
    conn: &Connection,
    peer: &str,
) -> anyhow::Result<Vec<(i64, String, String, String)>> {
    let last: Option<i64> = conn
        .query_row(
            "SELECT MAX(at) FROM sync_overwritten WHERE peer = ?1",
            [peer],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let Some(last) = last else {
        return Ok(Vec::new());
    };
    Ok(conn
        .prepare(
            "SELECT id, kind, key, value_json FROM sync_overwritten
             WHERE peer = ?1 AND at > ?2 ORDER BY id",
        )?
        .query_map(params![peer, last - BRAKE_WINDOW_SECS], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<Result<_, _>>()?)
}

pub(super) fn undoable_in(conn: &Connection, peer: &str) -> anyhow::Result<usize> {
    Ok(last_deleted_in(conn, peer)?.len())
}

impl Store {
    /// Kullanıcının frene yanıtı. `apply`: bekleyen silmeler uygulanır. Değilse hiçbiri
    /// uygulanmaz, aynı turda frenden önce silinenler de geri gelir ve öbür cihazda da geri yüklenir.
    /// Değişen şarkı sayısını döndürür.
    pub fn sync_answer_brake(&self, peer: &str, apply: bool) -> anyhow::Result<usize> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let rows: Vec<(String, String, String)> = tx
            .prepare(
                "SELECT kind, key, record_json FROM sync_pending
                 WHERE peer = ?1 AND reason = ?2",
            )?
            .query_map([peer, PEND_BRAKE], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?
            .collect::<Result<_, _>>()?;
        if rows.is_empty() {
            return Ok(0);
        }
        tx.execute(
            "DELETE FROM sync_pending WHERE peer = ?1 AND reason = ?2",
            [peer, PEND_BRAKE],
        )?;
        let mut n = 0;
        if !apply {
            n += restore_in(&tx, last_deleted_in(&tx, peer)?)?;
        }
        applying(&tx, true)?;
        for (kind_name, key, json) in rows {
            let (Some(k), Ok(rec)) = (kind(&kind_name), serde_json::from_str::<SyncRecord>(&json))
            else {
                continue;
            };
            let i = Incoming { kind: k, key, rec };
            // Beklerken burada değişmiş bir şarkı artık bu silmenin konusu değildir.
            if !would_delete(&tx, &i)? {
                continue;
            }
            n += 1;
            if apply {
                merge_deletion_in(&tx, peer, &i)?;
            } else {
                assert_live(&tx, k, &i.key, i.rec.stamp)?;
            }
        }
        applying(&tx, false)?;
        // Bilgisayarda: cihazın düzenleme geçmişi. Telefonda böyle bir cihaz satırı yoktur.
        let device: Option<(String, String)> = tx
            .query_row(
                "SELECT coalesce(client_id, device_id), label FROM lan_devices
                 WHERE device_id = ?1",
                [peer],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((key, label)) = device.filter(|_| apply && n > 0) {
            crate::library_ops::audit_sync_in(&tx, self.now(), &key, &label, n)?;
        }
        tx.commit()?;
        drop(conn);
        self.invalidate_taste();
        Ok(n)
    }

    /// Bu eşin son turda sildiklerini geri yükler; kaç şarkının döndüğünü söyler.
    pub fn sync_undo_deletions(&self, peer: &str) -> anyhow::Result<usize> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let n = restore_in(&tx, last_deleted_in(&tx, peer)?)?;
        tx.commit()?;
        drop(conn);
        self.invalidate_taste();
        Ok(n)
    }
}

fn merge_deletion_in(tx: &Transaction<'_>, peer: &str, i: &Incoming) -> anyhow::Result<()> {
    // Silme değeri okumaz; rol ve ortam yalnız değer yazarken gerekir.
    let env = crate::OpEnv {
        valid_video_id: |_| false,
        video_thumbnails: |_| Vec::new(),
    };
    let ctx = Ctx {
        role: super::Role::Client {
            host: String::new(),
        },
        env: &env,
        now: 0,
    };
    merge_in(tx, &ctx, peer, i)?;
    debug_assert!(last_seq(tx)? > 0);
    Ok(())
}
