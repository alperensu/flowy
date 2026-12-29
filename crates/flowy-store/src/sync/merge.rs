//! Birleştirme: gelen bir kaydın yereldekiyle karşılaştırılması, toplu silme freni ve geri alma.

use std::cmp::Ordering;

use rusqlite::{Connection, OptionalExtension, Transaction, params};

use super::{
    BRAKE_LIMIT, BRAKE_WINDOW_SECS, Ctx, Foreign, Kind, MAX_FOREIGN, MAX_HELD, MAX_HELD_BYTES,
    PEND_BRAKE, Role, Row, SyncRecord, Written, applying, kind, last_seq, put_row, row_in, self_in,
    take_batch, take_seq, touch, wall_ms,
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
    /// Beğeni sınırı dolu, uygulanmadı.
    Full,
    /// Burada hiç olmamış bir şarkının mezar taşı ve bu eşin kotası dolu: saklanmadı.
    Refused,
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
    (k.exists)(conn, key)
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

/// Bir eşin sildiği satır, geri alınabilsin diye. Bir şarkının yalnız son silmesi geri alınabilir.
pub(crate) struct Removal<'a> {
    pub peer: &'a str,
    pub kind: &'static str,
    pub key: &'a str,
    pub saved: &'a str,
    /// Silmenin kimliği (`Row::edit`).
    pub edit: i64,
    pub asked: bool,
}

pub(crate) fn remember_removal_in(tx: &Transaction<'_>, r: &Removal<'_>) -> anyhow::Result<()> {
    tx.prepare_cached("DELETE FROM sync_overwritten WHERE kind = ?1 AND key = ?2")?
        .execute([r.kind, r.key])?;
    tx.prepare_cached(
        "INSERT INTO sync_overwritten (at, peer, kind, key, value_json, edit, asked)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )?
    .execute(params![
        wall_ms() / 1000,
        r.peer,
        r.kind,
        r.key,
        r.saved,
        r.edit,
        r.asked
    ])?;
    Ok(())
}

/// Bir kaydın `peer`'in kotasından tuttuğu yer.
fn share(row: Option<&Row>, peer: &str) -> anyhow::Result<Foreign> {
    let Some(r) = row.filter(|r| r.by_peer.as_deref() == Some(peer)) else {
        return Ok(Foreign::default());
    };
    Ok(Foreign {
        rows: 1,
        held: i64::from(r.held.is_some()),
        bytes: i64::try_from(r.held.as_ref().map_or(0, String::len))?,
    })
}

/// `peer`'in bir kaydı `old`'dan `new`'e geçebilir mi. Yabancı kayıt yazan, büyüten ya da mezar taşına
/// çeviren her yol buradan geçer; yer açan bir değişiklik kota dolu olsa da kabul edilir.
fn admit(
    tx: &Transaction<'_>,
    ctx: &Ctx<'_>,
    peer: &str,
    old: Option<&Row>,
    new: &Row,
) -> anyhow::Result<bool> {
    let (old, new) = (share(old, peer)?, share(Some(new), peer)?);
    if old == new {
        return Ok(true);
    }
    let cur = match ctx.counts.foreign.get() {
        Some(c) => c,
        None => tx.query_row(
            "SELECT COUNT(*), COUNT(held), coalesce(SUM(length(CAST(held AS BLOB))), 0)
             FROM sync_record WHERE by_peer = ?1",
            [peer],
            |r| {
                Ok(Foreign {
                    rows: r.get(0)?,
                    held: r.get(1)?,
                    bytes: r.get(2)?,
                })
            },
        )?,
    };
    let after = Foreign {
        rows: cur.rows - old.rows + new.rows,
        held: cur.held - old.held + new.held,
        bytes: cur.bytes - old.bytes + new.bytes,
    };
    let fits = (new.rows <= old.rows || after.rows <= MAX_FOREIGN)
        && (new.held <= old.held || after.held <= MAX_HELD)
        && (new.bytes <= old.bytes || after.bytes <= MAX_HELD_BYTES);
    ctx.counts.foreign.set(Some(if fits { after } else { cur }));
    Ok(fits)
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
               AND (stamp < ?3 OR stamp = ?3 AND
                    (json_extract(record_json, '$.origin') < ?4
                     OR json_extract(record_json, '$.origin') = ?4 AND ?5))",
        )?
        .execute(params![k.name, key, rec.stamp, rec.origin, rec.deleted])?;
    }
    let mut next = Row {
        stamp: rec.stamp,
        origin: rec.origin.clone(),
        deleted: rec.deleted,
        seq: 0,
        shared: true,
        from_computer: row.as_ref().is_some_and(|r| r.from_computer),
        held: None,
        known: row.as_ref().map_or(0, |r| r.known).max(rec.stamp),
        sent: row.as_ref().map_or(0, |r| r.sent),
        by_peer: None,
        own: false,
        edit: 0,
    };
    match (order, &rec.value) {
        (Ordering::Greater, _) if rec.deleted => {
            let saved = (k.backup)(tx, key)?;
            if saved.is_none() {
                next.by_peer = match &row {
                    None => Some(peer.to_string()),
                    // Burada gerçek bir kaydı olmuş şarkının silmesi gerçektir.
                    Some(r) if r.own => None,
                    Some(r) => r.by_peer.clone(),
                };
            }
            if !admit(tx, ctx, peer, row.as_ref(), &next)? {
                return Ok(Merged::Refused);
            }
            next.seq = take_seq(tx)?;
            next.edit = next.seq;
            if let Some(json) = &saved {
                remember_removal_in(
                    tx,
                    &Removal {
                        peer,
                        kind: k.name,
                        key,
                        saved: json,
                        edit: next.edit,
                        asked: ctx.asked,
                    },
                )?;
                (k.remove)(tx, key)?;
                ctx.counts.likes.set(None);
            }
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
                Written::Held => {
                    next.held = Some(value.to_string());
                    next.by_peer = Some(peer.to_string());
                    next.own = row.as_ref().is_some_and(|r| r.own || r.by_peer.is_none());
                }
                Written::Kept => next.shared = false,
                Written::Exact | Written::Better => {}
            }
            if !admit(tx, ctx, peer, row.as_ref(), &next)? {
                return Ok(Merged::Full);
            }
            next.seq = take_seq(tx)?;
            next.edit = next.seq;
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
            tx.prepare_cached(
                "UPDATE sync_record SET shared = ?3, known = max(coalesce(known, 0), ?4)
                 WHERE kind = ?1 AND key = ?2",
            )?
            .execute(params![k.name, key, !resend, rec.stamp])?;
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

/// Soru açıkken burada değişen şarkılar artık sorunun konusu değildir: burada beğeniliyse beğeni
/// kullanıcının sonraki sözüdür (silmenin damgası daha büyük olsa da), kaldırılmışsa soracak bir
/// şey kalmamıştır.
pub(super) fn settle_edited(tx: &Transaction<'_>, peer: &str) -> anyhow::Result<()> {
    let rows: Vec<(String, String, i64)> = tx
        .prepare_cached(
            "SELECT p.kind, p.key, coalesce(p.stamp, 0) FROM sync_pending p
             LEFT JOIN sync_record r ON r.kind = p.kind AND r.key = p.key
             WHERE p.peer = ?1 AND p.reason = 'brake'
               AND (r.edit IS NOT p.seq OR coalesce(r.deleted, 0) != 0)",
        )?
        .query_map([peer], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    for (kind_name, key, stamp) in rows {
        tx.execute(
            "DELETE FROM sync_pending WHERE peer = ?1 AND reason = ?2 AND kind = ?3 AND key = ?4",
            [peer, PEND_BRAKE, &kind_name, &key],
        )?;
        if let Some(k) = kind(&kind_name)
            && is_live(tx, k, &key)?
        {
            assert_live(tx, k, &key, stamp)?;
        }
    }
    Ok(())
}

/// Bir partide olanlar.
#[derive(Debug, Default)]
pub(super) struct Batch {
    /// Kayıt başına sonuç (gelen sırayla); `None`: silme onay bekliyor.
    pub results: Vec<Option<Merged>>,
    pub added: usize,
    pub removed: usize,
    /// Bu partide frene yeni takılan silme sayısı.
    pub held: usize,
}

impl Batch {
    pub fn changed(&self) -> bool {
        self.added + self.removed > 0
    }

    pub fn full(&self) -> bool {
        self.results.contains(&Some(Merged::Full))
    }
}

/// Bir partiyi uygular. Bir turda (son [`BRAKE_WINDOW_SECS`] içinde, sayfalar birlikte)
/// [`BRAKE_LIMIT`]'ten fazla silme olursa bu partinin silmeleri uygulanmaz, kullanıcıya sorulur;
/// yanıt gelene kadar o eşin sonraki silmeleri de bekler. Kullanıcının onayladıkları sayılmaz.
pub(super) fn apply_batch(
    tx: &Transaction<'_>,
    ctx: &Ctx<'_>,
    peer: &str,
    items: &[Incoming],
) -> anyhow::Result<Batch> {
    let mut out = Batch::default();
    settle_edited(tx, peer)?;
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
            "SELECT COUNT(*) FROM sync_overwritten
             WHERE peer = ?1 AND at > ?2 AND coalesce(asked, 0) = 0",
            params![peer, now - BRAKE_WINDOW_SECS],
            |r| r.get(0),
        )?;
        pending_brakes(tx, peer)? > 0 || deletions + usize::try_from(recent)? > BRAKE_LIMIT
    };
    let batch = if brake { take_batch(tx)? } else { 0 };
    applying(tx, true)?;
    for i in items {
        if brake && would_delete(tx, i)? {
            // Aynı silme yeniden gelirse ilk sorulduğu haliyle kalır.
            let new = tx
                .prepare_cached(
                    "INSERT INTO sync_pending
                         (peer, reason, kind, key, seq, stamp, record_json, at, batch)
                     VALUES (?1, 'brake', ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                     ON CONFLICT (peer, reason, kind, key) DO UPDATE SET
                         seq = excluded.seq, stamp = excluded.stamp,
                         record_json = excluded.record_json, at = excluded.at,
                         batch = excluded.batch
                     WHERE excluded.record_json IS NOT sync_pending.record_json",
                )?
                .execute(params![
                    peer,
                    i.kind.name,
                    i.key,
                    row_in(tx, i.kind.name, &i.key)?.map(|r| r.edit),
                    i.rec.stamp,
                    serde_json::to_string(&i.rec)?,
                    now,
                    batch
                ])?;
            out.held += new;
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
    let seq = take_seq(tx)?;
    put_row(
        tx,
        k.name,
        key,
        &Row {
            stamp,
            origin: me.uid,
            deleted: false,
            seq,
            edit: seq,
            shared: false,
            from_computer: cur.as_ref().is_some_and(|r| r.from_computer),
            known: cur.as_ref().map_or(0, |r| r.known).max(after),
            sent: cur.as_ref().map_or(0, |r| r.sent),
            by_peer: None,
            own: false,
            held: cur.and_then(|r| r.held),
        },
    )
}

fn restore_in(tx: &Transaction<'_>, rows: Vec<Removed>) -> anyhow::Result<usize> {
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

/// `sync_overwritten` satırı: sıra, tür, anahtar, saklanan değer.
type Removed = (i64, String, String, String);

/// Bir eşin `from`'dan sonra sildiklerinden hâlâ silinmiş duranlar: kayıt o silmeden beri
/// değişmemiştir. Burada yeniden kaldırılan ya da yeniden beğenilen bir şarkı geri alınmaz.
fn removed_since(
    conn: &Connection,
    peer: &str,
    from: i64,
    asked_too: bool,
) -> anyhow::Result<Vec<Removed>> {
    let rows: Vec<Removed> = conn
        .prepare_cached(
            "SELECT o.id, o.kind, o.key, o.value_json FROM sync_overwritten o
             JOIN sync_record r ON r.kind = o.kind AND r.key = o.key
             WHERE o.peer = ?1 AND o.at > ?2 AND (?3 OR coalesce(o.asked, 0) = 0)
               AND r.deleted = 1 AND r.edit = o.edit
             ORDER BY o.id",
        )?
        .query_map(params![peer, from, asked_too], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<Result<_, _>>()?;
    let mut out = Vec::new();
    for r in rows {
        if let Some(k) = kind(&r.1)
            && !is_live(conn, k, &r.2)?
        {
            out.push(r);
        }
    }
    Ok(out)
}

/// Bir eşin son turda sildikleri.
fn last_deleted_in(conn: &Connection, peer: &str) -> anyhow::Result<Vec<Removed>> {
    let all = removed_since(conn, peer, i64::MIN, true)?;
    let Some(last) = all.last().map(|r| r.0) else {
        return Ok(all);
    };
    let at: i64 = conn.query_row(
        "SELECT coalesce(at, 0) FROM sync_overwritten WHERE id = ?1",
        [last],
        |r| r.get(0),
    )?;
    removed_since(conn, peer, at - BRAKE_WINDOW_SECS, true)
}

/// Geri alınabilecekler: kaç şarkı ve kümenin kimliği.
pub(super) fn undoable_in(conn: &Connection, peer: &str) -> anyhow::Result<(usize, i64)> {
    let rows = last_deleted_in(conn, peer)?;
    Ok((rows.len(), rows.last().map_or(0, |r| r.0)))
}

impl Store {
    /// Kullanıcının frene yanıtı. `upto`: gösterilen kümenin kimliği (`SyncStatus::brake_id`); ondan
    /// sonra gelen silmeler yeniden sorulur. `apply`: bekleyen silmeler uygulanır. Değilse hiçbiri
    /// uygulanmaz, aynı turda frenden önce silinenler de geri gelir ve öbür cihazda da geri yüklenir.
    /// Değişen şarkı sayısını döndürür.
    pub fn sync_answer_brake(&self, peer: &str, upto: i64, apply: bool) -> anyhow::Result<usize> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        settle_edited(&tx, peer)?;
        let rows: Vec<(String, String, String, i64)> = tx
            .prepare(
                "SELECT kind, key, record_json, coalesce(at, 0) FROM sync_pending
                 WHERE peer = ?1 AND reason = ?2 AND coalesce(batch, 0) <= ?3",
            )?
            .query_map(params![peer, PEND_BRAKE, upto], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })?
            .collect::<Result<_, _>>()?;
        let Some(first_at) = rows.iter().map(|r| r.3).min() else {
            tx.commit()?;
            return Ok(0);
        };
        tx.execute(
            "DELETE FROM sync_pending WHERE peer = ?1 AND reason = ?2 AND coalesce(batch, 0) <= ?3",
            params![peer, PEND_BRAKE, upto],
        )?;
        let mut n = 0;
        if !apply {
            // Yalnız bu turun frenden önce silinenleri; daha eskiler kullanıcının sorusu değildir.
            let same_round = removed_since(&tx, peer, first_at - BRAKE_WINDOW_SECS, false)?;
            n += restore_in(&tx, same_round)?;
        }
        applying(&tx, true)?;
        for (kind_name, key, json, _) in rows {
            let (Some(k), Ok(rec)) = (kind(&kind_name), serde_json::from_str::<SyncRecord>(&json))
            else {
                continue;
            };
            let i = Incoming { kind: k, key, rec };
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

    /// Bu eşin son turda sildiklerini geri yükler; kaç şarkının döndüğünü söyler. `shown`:
    /// gösterilen kümenin kimliği (`SyncStatus::undo_id`). O küme geri alınmışsa hiçbir şey olmaz:
    /// ikinci dokunuş daha eski bir kümeyi geri getirmez. Sonradan gelen silmeler yeniden sorulur.
    pub fn sync_undo_deletions(&self, peer: &str, shown: i64) -> anyhow::Result<usize> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut rows = last_deleted_in(&tx, peer)?;
        if !rows.iter().any(|r| r.0 == shown) {
            return Ok(0);
        }
        rows.retain(|r| r.0 <= shown);
        let n = restore_in(&tx, rows)?;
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
    let mut ctx = Ctx::new(
        Role::Client {
            host: String::new(),
        },
        &env,
        0,
    );
    ctx.asked = true;
    merge_in(tx, &ctx, peer, i)?;
    debug_assert!(last_seq(tx)? > 0);
    Ok(())
}
