//! Bir eşitleme turunun iki ucu. Telefon (istemci) turu başlatır: bekleyenlerini gönderir, aynı
//! yanıtta bilgisayardaki yenileri alır ve ikisi de bitene kadar yineler. Yarıda kalan tur zararsızdır:
//! imleçler yalnız uygulanmış olanı geçer ve her kayıt ikinci kez uygulanabilir.

use std::collections::{HashMap, HashSet};

use anyhow::{Context, bail};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::Value;

use super::merge::{Batch, Incoming, Merged, apply_batch, assert_live, is_live, undoable_in};
use super::{
    CHAIN_AHEAD, Ctx, HELD_PRIVATE, KINDS, Kind, MAX_AHEAD_SECS, MAX_CLOCK_BYTES,
    MAX_CLOCK_WAITING, MAX_STAMP, MAX_SYNC_RECORDS, MIN_SERVER_MS, Needs, PEND_BRAKE, PEND_CLOCK,
    PEND_GHOST, PEND_GONE, PEND_LATE, PEND_SEEN, RECORDS_BUDGET, Read, Role, Row, SelfRow,
    SyncRecord, SyncRejected, SyncRequest, SyncResponse, SyncSince, SyncStatus, applying, events,
    kind, last_seq, like, like_records_in, merge, put_row, row_in, self_in, take_batch, take_seq,
    touch, wall_ms,
};
use crate::Store;
use crate::lan::{is_uuid_like, lan_track_id};
use crate::library_ops::{LibraryEditSummary, OpEnv, OpsError};

/// Tek bir kaydın en çok baytı.
const MAX_RECORD_BYTES: usize = 8 * 1024;
/// Bir istekte en çok bu kadar kayıt satırına bakılır (gönderilmeyen türler de sayılır).
const MAX_SCAN: usize = 20_000;
/// Yedek bundan eskiyse ilk birleştirmeden önce yenilenir.
const BACKUP_FRESH_SECS: i64 = 3600;
const WARN_CLOCK: &str = "clock";

/// Bilgisayarın isteği neden hiç işlemediği.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncRefused {
    Unauthorized,
    /// Bu cihazın eşitleme izni yok.
    Off,
    ClientConflict,
    ClientMismatch,
    /// Yedek yazılamadı ya da kurulum bitmedi.
    NotReady,
}

/// Bilgisayarın bir isteğe yanıtı ve yaptıkları.
#[derive(Debug, Clone, Default)]
pub struct HubOutcome {
    pub response: SyncResponse,
    pub summary: LibraryEditSummary,
}

/// Gönderilen istek ve içindekilerin yerel karşılığı.
pub struct ClientRequest {
    pub body: SyncRequest,
    sent: Vec<Sent>,
    merged: bool,
    /// İstek kurulurken `sync_peer.pushed_seq`.
    from: i64,
    /// İstek kurulurken zamanı gelen bekleyenler uygulandı: beğeniler değişti / silmeler onay
    /// bekliyor. Tur yarıda kalsa da geçerlidir.
    pub changed: bool,
    pub held: usize,
    streams: Vec<events::Asked>,
}

struct Sent {
    kind: &'static str,
    key: String,
    seq: i64,
    stamp: i64,
}

/// Telefonun bir yanıtla yaptıkları.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ClientStep {
    /// Tur bitmedi: hemen yeni istek.
    pub again: bool,
    /// `again`, yalnız dinleme olayları için: kayıtlar bitti, kalanlar ertelenebilir.
    pub only_events: bool,
    /// Beğeniler değişti.
    pub changed: bool,
    /// Geçmiş ya da istatistik değişti.
    pub history: bool,
    /// İlk birleştirme bu yanıtla bitti.
    pub merged_now: bool,
    /// Yeni silmeler onay bekliyor.
    pub held: usize,
    /// Bilgisayar geçmişi / istatistikleri temizledi ya da çok satır sildi: soruluyor.
    pub history_held: usize,
    pub clock_warning: bool,
    /// Bu adım bir şey ilerletti: gönderilenler alındı, dolu bir sayfa okundu ya da bir şey
    /// uygulandı. Yalnız "dahası var" diyen ya da her şeyi geri çeviren bir yanıt ilerleme değildir.
    pub moved: bool,
}

#[derive(Debug, Clone, Default)]
struct PeerRow {
    pushed: i64,
    acked: i64,
    pulled: i64,
    generation: String,
    merged: bool,
    scope: String,
}

fn peer_in(conn: &Connection, peer: &str) -> anyhow::Result<Option<PeerRow>> {
    Ok(conn
        .query_row(
            "SELECT coalesce(pushed_seq, 0), coalesce(pulled_seq, 0), coalesce(gen, ''),
                    coalesce(merged, 0) != 0, coalesce(scope, ''), coalesce(acked_seq, 0)
             FROM sync_peer WHERE peer = ?1",
            [peer],
            |r| {
                Ok(PeerRow {
                    pushed: r.get(0)?,
                    pulled: r.get(1)?,
                    generation: r.get(2)?,
                    merged: r.get(3)?,
                    scope: r.get(4)?,
                    acked: r.get(5)?,
                })
            },
        )
        .optional()?)
}

fn put_peer(tx: &Transaction<'_>, peer: &str, p: &PeerRow) -> anyhow::Result<()> {
    tx.execute(
        "INSERT INTO sync_peer (peer, pushed_seq, pulled_seq, gen, merged, scope, acked_seq)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT (peer) DO UPDATE SET pushed_seq = excluded.pushed_seq,
             pulled_seq = excluded.pulled_seq, gen = excluded.gen, merged = excluded.merged,
             scope = excluded.scope, acked_seq = excluded.acked_seq",
        params![
            peer,
            p.pushed,
            p.pulled,
            p.generation,
            p.merged,
            p.scope,
            p.acked
        ],
    )?;
    Ok(())
}

fn note_ok(tx: &Transaction<'_>, peer: &str, warning: Option<&str>) -> anyhow::Result<()> {
    tx.execute(
        "UPDATE sync_peer SET last_ok = ?2, warning = ?3 WHERE peer = ?1",
        params![peer, wall_ms() / 1000, warning],
    )?;
    Ok(())
}

/// Baştan okunuyor: sınır yüzünden eşitlenmeyen olup olmadığı yeniden belli olacak.
fn clear_full(tx: &Transaction<'_>, peer: &str) -> anyhow::Result<()> {
    tx.execute(
        "UPDATE sync_peer SET full = 0, full_at = NULL WHERE peer = ?1",
        [peer],
    )?;
    Ok(())
}

/// Beğeni sınırı yüzünden eşitlenmeyen var. `here`: dolu olan bu cihaz; bu partiden önceki `seq`.
fn note_full(tx: &Transaction<'_>, peer: &str, here: Option<i64>) -> anyhow::Result<()> {
    tx.execute(
        "UPDATE sync_peer SET full = 1, full_at = coalesce(full_at, ?2) WHERE peer = ?1",
        params![peer, here],
    )?;
    Ok(())
}

/// Bu cihaz dolu olduğu için reddedilenler vardı ve o zamandan beri bir şey silinip yer açıldı.
/// Reddedilenler tutulmaz: baştan okunur. Yeni bir silme olmadıkça yinelenmez.
fn room_opened(conn: &Connection, peer: &str) -> anyhow::Result<bool> {
    let at: Option<i64> = conn
        .query_row(
            "SELECT full_at FROM sync_peer WHERE peer = ?1",
            [peer],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let Some(at) = at else { return Ok(false) };
    let removed: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sync_record WHERE seq > ?1 AND edit > ?1 AND deleted = 1)",
        [at],
        |r| r.get(0),
    )?;
    if !removed {
        return Ok(false);
    }
    let n: i64 = conn.query_row("SELECT COUNT(*) FROM liked", [], |r| r.get(0))?;
    Ok(n < i64::try_from(Store::MAX_MIRROR_LIKES)?)
}

fn is_full(conn: &Connection, peer: &str) -> anyhow::Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sync_peer WHERE peer = ?1 AND full = 1)",
        [peer],
        |r| r.get(0),
    )?)
}

/// Gelen bir öğeyi çözer ve doğrular. Hata kodu yalnız o öğeyi düşürür.
fn decode(
    conn: &Connection,
    ctx: &Ctx<'_>,
    raw: &Value,
    allowed: &[&'static Kind],
) -> Result<Incoming, &'static str> {
    if serde_json::to_string(raw).map_or(usize::MAX, |s| s.len()) > MAX_RECORD_BYTES {
        return Err("too_large");
    }
    let mut rec: SyncRecord = serde_json::from_value(raw.clone()).map_err(|_| "bad_record")?;
    let k = kind(&rec.kind).ok_or("unsupported_kind")?;
    if !allowed.iter().any(|a| a.name == k.name) {
        return Err("forbidden");
    }
    if rec.key.len() > 200 || !is_uuid_like(&rec.origin) || !(0..=MAX_STAMP).contains(&rec.stamp) {
        return Err("bad_record");
    }
    let key = (k.to_local)(ctx, &rec.key).ok_or("bad_record")?;
    if rec.stamp > ctx.now.saturating_add(MAX_AHEAD_SECS) {
        // Saat düzeltildikten sonra, ileri damgalı bir kaydın düzenlemesi: eldekinin ardılıdır.
        let mine = row_in(conn, k.name, &key).map_err(|_| "bad_record")?;
        if mine.is_none_or(|r| rec.stamp > r.stamp.saturating_add(CHAIN_AHEAD)) {
            return Err("clock_skew");
        }
    }
    if rec.deleted {
        rec.value = None;
    } else if !rec.value.as_ref().is_some_and(k.valid) {
        return Err("bad_record");
    }
    Ok(Incoming { kind: k, key, rec })
}

/// Gelen (alınmayan) bir kaydın buradaki damgası.
fn stamp_here(conn: &Connection, ctx: &Ctx<'_>, raw: &Value) -> anyhow::Result<i64> {
    let text = |name: &str| raw.get(name).and_then(Value::as_str);
    let (Some(k), Some(wire)) = (text("kind").and_then(kind), text("key")) else {
        return Ok(0);
    };
    let Some(key) = (k.to_local)(ctx, wire) else {
        return Ok(0);
    };
    Ok(row_in(conn, k.name, &key)?.map_or(0, |r| r.stamp))
}

struct Page {
    records: Vec<Value>,
    sent: Vec<Sent>,
    next: i64,
    more: bool,
}

/// `since`'ten sonraki kayıtlar, bir gövdeye sığdığı kadar. `skip`: gönderilmeyecek anahtarlar
/// (eş az önce aynısını yolladı ya da kullanıcının yanıtı bekleniyor).
fn collect(
    tx: &Transaction<'_>,
    ctx: &Ctx<'_>,
    since: i64,
    allowed: &[&'static Kind],
    skip: &HashSet<(&'static str, String)>,
) -> anyhow::Result<Page> {
    let mut page = Page {
        records: Vec::new(),
        sent: Vec::new(),
        next: since,
        more: false,
    };
    let rows: Vec<(String, String, i64)> = tx
        .prepare_cached(
            "SELECT kind, key, CAST(seq AS INTEGER) FROM sync_record WHERE seq > ?1
             ORDER BY seq LIMIT ?2",
        )?
        .query_map(params![since, i64::try_from(MAX_SCAN)?], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<Result<_, _>>()?;
    page.more = rows.len() == MAX_SCAN;
    let mut used = 0usize;
    for (kind_name, key, seq) in rows {
        if page.records.len() >= MAX_SYNC_RECORDS {
            page.more = true;
            break;
        }
        let known = allowed.iter().find(|k| k.name == kind_name);
        if let Some(k) = known
            && !skip.contains(&(k.name, key.clone()))
            && let Some(wire) = (k.to_wire)(ctx, &key)
            && let Some((rec, sent)) = record_of(tx, ctx, k, &key, wire)?
        {
            let v = serde_json::to_value(&rec)?;
            let len = v.to_string().len() + 1;
            if used + len > RECORDS_BUDGET {
                page.more = true;
                break;
            }
            used += len;
            page.records.push(v);
            if sent < rec.stamp {
                tx.prepare_cached("UPDATE sync_record SET sent = ?3 WHERE kind = ?1 AND key = ?2")?
                    .execute(params![k.name, key, rec.stamp])?;
            }
            page.sent.push(Sent {
                kind: k.name,
                key,
                seq,
                stamp: rec.stamp,
            });
        }
        page.next = seq;
    }
    if !page.more {
        // Son numaranın satırı artık olmayabilir (yeniden numaralandı, süresi doldu).
        page.next = page.next.max(last_seq(tx)?);
    }
    Ok(page)
}

/// Gönderilecek kayıt ve daha önce gönderilmiş en büyük damgası.
fn record_of(
    tx: &Transaction<'_>,
    ctx: &Ctx<'_>,
    k: &Kind,
    key: &str,
    wire: String,
) -> anyhow::Result<Option<(SyncRecord, i64)>> {
    let Some(row) = row_in(tx, k.name, key)? else {
        return Ok(None);
    };
    let value = if row.deleted {
        None
    } else if let Some(held) = row.held.as_deref().filter(|h| *h != HELD_PRIVATE) {
        match serde_json::from_str(held) {
            Ok(v) => Some(v),
            Err(_) => return Ok(None),
        }
    } else {
        match (k.read)(tx, ctx, key)? {
            Read::Value(v) => Some(v),
            Read::Gone => return Ok(None),
            Read::Private => {
                tx.prepare_cached("UPDATE sync_record SET held = ?3 WHERE kind = ?1 AND key = ?2")?
                    .execute(params![k.name, key, HELD_PRIVATE])?;
                return Ok(None);
            }
        }
    };
    let rec = SyncRecord {
        kind: k.name.to_string(),
        key: wire,
        stamp: row.stamp,
        origin: row.origin,
        deleted: row.deleted,
        value,
    };
    Ok(Some((rec, row.sent)))
}

impl Store {
    /// Daha önce gösterilemeyen (paylaşılmayan) kayıtlardan artık gösterilebilenler yeniden
    /// gönderilir ve sıra ilerler: bağlı telefonlar olay yanıtından öğrenir.
    pub fn sync_release_private(&self) -> anyhow::Result<usize> {
        let mut conn = self.conn();
        let any: bool = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM sync_record WHERE held = '-')",
            [],
            |r| r.get(0),
        )?;
        if !any {
            return Ok(0);
        }
        let env = OpEnv {
            valid_video_id: |_| false,
            video_thumbnails: |_| Vec::new(),
        };
        // Yalnız "bilgisayar mıyım" sorulur; kimlik okumada kullanılmaz.
        let ctx = Ctx::new(
            Role::Hub {
                host: String::new(),
            },
            &env,
            0,
        );
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let rows: Vec<(String, String)> = tx
            .prepare_cached("SELECT kind, key FROM sync_record WHERE held = '-'")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        let mut n = 0;
        for (kind_name, key) in rows {
            if let Some(k) = kind(&kind_name)
                && matches!((k.read)(&tx, &ctx, &key)?, Read::Value(_))
            {
                tx.execute(
                    "UPDATE sync_record SET held = NULL WHERE kind = ?1 AND key = ?2",
                    params![k.name, key],
                )?;
                touch(&tx, k.name, &key)?;
                n += 1;
            }
        }
        tx.commit()?;
        Ok(n)
    }
}

/// Saat düzeltilince ileri bir damganın çekildiği değer. Bir eşte bulunabilecek damganın altına inmez:
/// yoksa eski sürüm sonradan bizimkini yener ve kaldırılan beğeni geri gelirdi. O damga da ilerideyse
/// ondan sonraki düzenlemelerin sırası korunur (`CHAIN_AHEAD`'e kadar, eş o kadarını kabul eder):
/// iki cihazın aynı sürümden sonraki sözleri eşitlenip kimliğe göre seçilmez, sonuncusu kazanır.
fn lowered(row: &Row, now: i64) -> i64 {
    let base = row.known.max(row.sent);
    if base < now {
        now
    } else {
        row.stamp
            .clamp(base.saturating_add(1), base.saturating_add(CHAIN_AHEAD))
    }
}

/// Eksi damga (saat 1970'ten geriydi) hiçbir eşin almayacağı bir damgadır; düzeltilir. `future`: kendi
/// ileri damgalarımız da çekilir ([`lowered`]). Bunu bilgisayar gelenleri birleştirdikten sonra yapar,
/// telefon ise yalnız bilgisayarın almadığı kayıtta: ikisinde de karşılaştırma özgün damgalarladır.
fn restamp(tx: &Transaction<'_>, me: &SelfRow, future: bool) -> anyhow::Result<()> {
    let now = me.now();
    let limit = if future {
        now.saturating_add(MAX_AHEAD_SECS)
    } else {
        i64::MAX
    };
    let mut rows: Vec<(i64, String, String)> = tx
        .prepare_cached(
            // İki ayrı aralık, sıralama dışarıda: `OR` ya da `ORDER BY seq` ile damga dizini kullanılmaz
            // ve her istekte bütün kayıtlar okunurdu.
            "SELECT CAST(coalesce(seq, 0) AS INTEGER), kind, key FROM sync_record
             WHERE stamp > ?1 AND origin = ?2
               AND stamp > max(coalesce(known, 0), coalesce(sent, 0)) + ?3
             UNION ALL
             SELECT CAST(coalesce(seq, 0) AS INTEGER), kind, key FROM sync_record
             WHERE stamp < 0 AND origin = ?2",
        )?
        .query_map(params![limit, me.uid, CHAIN_AHEAD], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<Result<_, _>>()?;
    rows.sort_unstable();
    for (_, kind_name, key) in rows {
        if let Some(mut row) = row_in(tx, &kind_name, &key)? {
            row.stamp = lowered(&row, now);
            row.seq = take_seq(tx)?;
            put_row(tx, &kind_name, &key, &row)?;
        }
    }
    Ok(())
}

// ----- bilgisayar -----

impl Store {
    /// Bir cihazın isteği. Kimlik ve izin yazma işleminin İÇİNDE yeniden okunur: istek yoldayken
    /// kaldırılan bir izin hiçbir şey yazdırmaz ve hiçbir şey göstermez.
    pub fn sync_hub(
        &self,
        device_id: &str,
        own_host_id: &str,
        req: &SyncRequest,
        env: &OpEnv,
    ) -> anyhow::Result<Result<HubOutcome, SyncRefused>> {
        if !self.sync_is_ready()? && !self.sync_prepare()? {
            return Ok(Err(SyncRefused::NotReady));
        }
        let first_contact = peer_in(&self.conn(), device_id)?.is_none();
        if first_contact && !self.sync_backup(BACKUP_FRESH_SECS) {
            return Ok(Err(SyncRefused::NotReady));
        }
        let wall = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let client_key =
            match crate::library_ops::bind_client_in(&tx, device_id, Some(&req.client_id), wall) {
                Ok(k) => k,
                Err(OpsError::ClientConflict) => return Ok(Err(SyncRefused::ClientConflict)),
                Err(OpsError::ClientMismatch) => return Ok(Err(SyncRefused::ClientMismatch)),
                Err(OpsError::Unauthorized) => return Ok(Err(SyncRefused::Unauthorized)),
                Err(e) => bail!("cihaz kimliği okunamadı: {e:?}"),
            };
        let (edit, sync, label): (bool, bool, String) = tx.query_row(
            "SELECT allow_edit != 0, allow_sync != 0, label FROM lan_devices
             WHERE device_id = ?1 AND state = 'active' AND token_digest IS NOT NULL",
            [device_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let allowed: Vec<&'static Kind> = KINDS
            .iter()
            .filter(|k| match k.needs {
                Needs::EditOrSync => edit || sync,
                Needs::Sync => sync,
            })
            .collect();
        if allowed.is_empty() {
            return Ok(Err(SyncRefused::Off));
        }
        let me = self_in(&tx)?.context("eşitleme durumu yok")?;
        // Yanıttaki saat bu işlemin kullandığı andır: telefon ileride kalmış kayıtlarını aynı ana çeker.
        let at_ms = wall_ms().saturating_add(me.offset_ms).max(0);
        let ctx = Ctx::new(
            Role::Hub {
                host: own_host_id.to_string(),
            },
            env,
            at_ms / 1000,
        );
        let scope = allowed.iter().map(|k| k.name).collect::<Vec<_>>().join(",");
        let known = peer_in(&tx, device_id)?;
        let mut peer = known.clone().unwrap_or_default();
        let mut response = SyncResponse {
            generation: me.uid.clone(),
            ..Default::default()
        };
        // Telefon bu bilgisayarın bildiğinden ilerideyse burada eski bir yedek açılmıştır; kuşak
        // başkaysa eşitleme durumu yeniden kurulmuştur; kapsam değiştiyse daha önce atlanan türler
        // vardır; bu bilgisayar doluyken reddettikleri için yer açılmıştır. Hepsinde baştan okunur
        // (birleştirme yinelenebilir).
        let fresh = req.since.state == 0 && req.pushed == 0;
        let fits = known.is_some()
            && peer.scope == scope
            && req.generation == me.uid
            && (0..=peer.pushed).contains(&req.since.state)
            && (0..=peer.pulled).contains(&req.pushed);
        if !fresh && (!fits || room_opened(&tx, device_id)?) {
            peer = PeerRow {
                scope,
                ..Default::default()
            };
            put_peer(&tx, device_id, &peer)?;
            clear_full(&tx, device_id)?;
            tx.commit()?;
            response.reset = true;
            response.server_now_ms = at_ms;
            return Ok(Ok(HubOutcome {
                response,
                ..Default::default()
            }));
        }
        peer.scope = scope;
        let before = last_seq(&tx)?;
        let mut items = Vec::new();
        let mut index = Vec::new();
        let mut skewed = Vec::new();
        for (i, raw) in req.records.iter().enumerate().take(MAX_SYNC_RECORDS) {
            match decode(&tx, &ctx, raw, &allowed) {
                Ok(item) => {
                    items.push(item);
                    index.push(i);
                }
                Err("clock_skew") => skewed.push((i, raw)),
                Err(code) => response.rejected.push(SyncRejected {
                    i,
                    code: code.to_string(),
                    stamp: 0,
                }),
            }
        }
        let batch = apply_batch(&tx, &ctx, device_id, &items)?;
        restamp(&tx, &me, true)?;
        for (i, raw) in skewed {
            response.rejected.push(SyncRejected {
                i,
                code: "clock_skew".into(),
                stamp: stamp_here(&tx, &ctx, raw)?,
            });
        }
        response.rejected.sort_by_key(|r| r.i);
        let mut echo = HashSet::new();
        for ((item, i), result) in items.iter().zip(index).zip(&batch.results) {
            match result {
                Some(Merged::Full) => response.rejected.push(SyncRejected {
                    i,
                    code: "quota".into(),
                    stamp: 0,
                }),
                // Telefon silmesini kendinde tutar: şarkı buraya başka bir cihazdan gelirse
                // telefon ilk turda silmeyi yeniden yollar.
                Some(Merged::Refused) => response.rejected.push(SyncRejected {
                    i,
                    code: "limit".into(),
                    stamp: 0,
                }),
                Some(Merged::Same { .. }) | None => {
                    echo.insert((item.kind.name, item.key.clone()));
                }
                Some(Merged::Resend { .. }) => {}
            }
        }
        peer.pulled = peer.pulled.max(req.upto);
        let page = collect(&tx, &ctx, req.since.state, &allowed, &echo)?;
        peer.pushed = peer.pushed.max(page.next);
        put_peer(&tx, device_id, &peer)?;
        note_ok(&tx, device_id, None)?;
        if fresh {
            clear_full(&tx, device_id)?;
        }
        if batch.full() {
            note_full(&tx, device_id, Some(before))?;
        }
        let changed = batch.added + batch.removed;
        // İzin bu işlemin başında okundu; olaylar yalnız `allow_sync` ile.
        let (streams, done) = events::hub_answer(
            &tx,
            &ctx,
            &me,
            device_id,
            &req.streams,
            sync,
            events::budget_left(&page.records),
        )?;
        let audited = changed + usize::try_from(done.erased)?;
        if audited > 0 {
            crate::library_ops::audit_sync_in(&tx, wall, &client_key, &label, audited)?;
        }
        response.streams = streams;
        response.again = room_opened(&tx, device_id)?;
        response.next = page.next;
        response.more = page.more;
        response.records = page.records;
        response.server_now_ms = at_ms;
        tx.commit()?;
        drop(conn);
        if changed > 0 || done.changed {
            self.invalidate_taste();
        }
        self.sync_upkeep()?;
        Ok(Ok(HubOutcome {
            response,
            summary: LibraryEditSummary {
                device_label: crate::text::safe_text(&label, 48),
                likes_changed: changed > 0,
                deletions_held: batch.held,
                history_held: done.held,
                history_changed: done.changed,
                ..Default::default()
            },
        }))
    }

    /// Bu cihaz için bekleyen bir şey olup olmadığını söyleyen sayı (`events.sync_seq`); izin yoksa
    /// `None`.
    pub fn sync_seq_for(&self, device_id: &str) -> Option<i64> {
        let conn = self.conn();
        let may: bool = conn
            .query_row(
                "SELECT allow_edit != 0 OR allow_sync != 0 FROM lan_devices
                 WHERE device_id = ?1 AND state = 'active'",
                [device_id],
                |r| r.get(0),
            )
            .ok()?;
        may.then(|| last_seq(&conn).ok()).flatten()
    }
}

// ----- telefon -----

fn is_home(conn: &Connection, host: &str) -> anyhow::Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM lan_hosts WHERE host_id = ?1 AND account_home = 1)",
        [host],
        |r| r.get(0),
    )?)
}

/// Kayıt modundan çıkar: kalp yine "yerel ya da ayna"dır, aynanın beğenileri bir sonraki yenilemede
/// gelir. Yerel beğenilere dokunulmaz; yeniden açılınca ilk birleştirme kuralları uygulanır.
pub(crate) fn leave_in(tx: &Transaction<'_>, host: &str) -> anyhow::Result<bool> {
    let Some(p) = peer_in(tx, host)? else {
        return Ok(false);
    };
    if !p.merged && p.pulled == 0 {
        return Ok(false);
    }
    put_peer(tx, host, &PeerRow::default())?;
    tx.execute("DELETE FROM sync_stream WHERE peer = ?1", [host])?;
    super::drop_questions_in(tx, host)?;
    tx.execute(
        "UPDATE sync_peer SET warning = NULL, full = 0, full_at = NULL WHERE peer = ?1",
        [host],
    )?;
    tx.execute(
        "DELETE FROM sync_pending WHERE peer = ?1 AND reason != ?2",
        [host, PEND_GHOST],
    )?;
    if p.merged {
        tx.execute(
            "UPDATE lan_hosts SET catalog_revision = -1 WHERE host_id = ?1",
            [host],
        )?;
    }
    Ok(p.merged)
}

fn put_pending(tx: &Transaction<'_>, host: &str, reason: &str, w: &Waiting) -> anyhow::Result<()> {
    tx.prepare_cached(
        "INSERT OR REPLACE INTO sync_pending
             (peer, reason, kind, key, seq, stamp, record_json, at, batch)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
    )?
    .execute(params![
        host,
        reason,
        w.kind,
        w.key,
        w.version,
        w.stamp,
        w.record,
        wall_ms() / 1000,
        w.batch
    ])?;
    Ok(())
}

fn drop_pending(
    tx: &Transaction<'_>,
    host: &str,
    reason: &str,
    kind: &str,
    key: &str,
) -> anyhow::Result<()> {
    tx.prepare_cached(
        "DELETE FROM sync_pending WHERE peer = ?1 AND reason = ?2 AND kind = ?3 AND key = ?4",
    )?
    .execute([host, reason, kind, key])?;
    Ok(())
}

#[derive(Default)]
struct Waiting {
    kind: String,
    key: String,
    /// Beklemeye alındığı anda kaydın kimliği (`Row::edit`).
    version: i64,
    stamp: i64,
    record: Option<String>,
    /// Kullanıcıya gösterilen kümenin kimliği (yalnız sorular).
    batch: i64,
}

fn pending_in(conn: &Connection, host: &str, reason: &str) -> anyhow::Result<Vec<Waiting>> {
    Ok(conn
        .prepare_cached(
            "SELECT kind, key, coalesce(seq, 0), coalesce(stamp, 0), record_json,
                    coalesce(batch, 0)
             FROM sync_pending WHERE peer = ?1 AND reason = ?2 ORDER BY key",
        )?
        .query_map([host, reason], |r| {
            Ok(Waiting {
                kind: r.get(0)?,
                key: r.get(1)?,
                version: r.get(2)?,
                stamp: r.get(3)?,
                record: r.get(4)?,
                batch: r.get(5)?,
            })
        })?
        .collect::<Result<_, _>>()?)
}

/// Yanıt bekleyen hayalet beğeniler. Kullanıcı bu arada şarkıyı kendisi değiştirdiyse (kaldırdı,
/// yeniden beğendi) artık soru konusu değildir; yeniden beğendiyse bu, bilgisayardaki silmeden sonraki
/// sözüdür (silmenin damgası daha büyük olsa da).
fn ghosts_in(tx: &Transaction<'_>, host: &str) -> anyhow::Result<Vec<Waiting>> {
    let mut out = Vec::new();
    for g in pending_in(tx, host, PEND_GHOST)? {
        let live = row_in(tx, &g.kind, &g.key)?.filter(|r| !r.deleted);
        if live.as_ref().is_some_and(|r| r.edit == g.version) {
            out.push(g);
            continue;
        }
        drop_pending(tx, host, PEND_GHOST, &g.kind, &g.key)?;
        if live.is_some_and(|r| r.stamp <= g.stamp)
            && let Some(k) = kind(&g.kind)
        {
            assert_live(tx, k, &g.key, g.stamp)?;
        }
    }
    Ok(out)
}

/// Bilgisayarın ileri damgalı bir kaydı beklerken burada düzenlenen şarkılar: kullanıcının sözü
/// bekleyen kayıttan sonradır, o yüzden damgası onu geçer ve bekleyen kalkar. Yoksa zamanı gelen
/// kayıt, burada kaldırılmış bir beğeniyi geri getirirdi.
fn outrun_clock(tx: &Transaction<'_>, host: &str, me: &SelfRow) -> anyhow::Result<()> {
    for w in pending_in(tx, host, PEND_CLOCK)? {
        let Some(mut row) =
            row_in(tx, &w.kind, &w.key)?.filter(|r| r.edit != w.version && r.origin == me.uid)
        else {
            continue;
        };
        drop_pending(tx, host, PEND_CLOCK, &w.kind, &w.key)?;
        if row.stamp <= w.stamp {
            row.known = row.known.max(w.stamp);
            row.stamp = w.stamp.saturating_add(1);
            row.shared = false;
            row.seq = take_seq(tx)?;
            put_row(tx, &w.kind, &w.key, &row)?;
        }
    }
    Ok(())
}

/// Bekleyenlerden zamanı gelen var mı.
fn has_due(conn: &Connection, host: &str, now: i64) -> anyhow::Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sync_pending
                        WHERE peer = ?1 AND reason IN (?2, ?3) AND stamp <= ?4)",
        params![
            host,
            PEND_CLOCK,
            PEND_LATE,
            now.saturating_add(MAX_AHEAD_SECS)
        ],
        |r| r.get(0),
    )?)
}

/// Saati gelen bekleyenler: bilgisayarın ileri damgalı kayıtları uygulanır, bilgisayarın almadığı
/// kayıtlar yeniden sıraya girer.
fn due_in(tx: &Transaction<'_>, ctx: &Ctx<'_>, host: &str) -> anyhow::Result<Batch> {
    let mut items = Vec::new();
    if has_due(tx, host, ctx.now)? {
        let limit = ctx.now.saturating_add(MAX_AHEAD_SECS);
        let all: Vec<&'static Kind> = KINDS.iter().collect();
        for w in pending_in(tx, host, PEND_CLOCK)? {
            if w.stamp > limit {
                continue;
            }
            drop_pending(tx, host, PEND_CLOCK, &w.kind, &w.key)?;
            if let Some(raw) = w.record.and_then(|r| serde_json::from_str(&r).ok())
                && let Ok(i) = decode(tx, ctx, &raw, &all)
            {
                items.push(i);
            }
        }
        for w in pending_in(tx, host, PEND_LATE)? {
            if w.stamp <= limit {
                drop_pending(tx, host, PEND_LATE, &w.kind, &w.key)?;
                touch(tx, &w.kind, &w.key)?;
            }
        }
        items = ghost_filter(tx, host, items)?;
    }
    apply_batch(tx, ctx, host, &items)
}

/// Bilgisayarın ileri damgalı kaydı zamanını bekler. Yeri doluysa düşer.
fn park_clock(
    tx: &Transaction<'_>,
    ctx: &Ctx<'_>,
    host: &str,
    raw: &Value,
    used: &mut Option<(i64, i64)>,
) -> anyhow::Result<()> {
    let Ok(rec) = serde_json::from_value::<SyncRecord>(raw.clone()) else {
        return Ok(());
    };
    let Some(k) = kind(&rec.kind) else {
        return Ok(());
    };
    let Some(key) = (k.to_local)(ctx, &rec.key) else {
        return Ok(());
    };
    // Yalnız bilinen alanlar saklanır.
    let text = serde_json::to_string(&rec)?;
    let same: bool = tx
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM sync_pending WHERE peer = ?1 AND reason = ?2
                            AND kind = ?3 AND key = ?4 AND record_json = ?5)",
        )?
        .query_row(params![host, PEND_CLOCK, k.name, key, text], |r| r.get(0))?;
    if same {
        return Ok(());
    }
    let (n, bytes) = match *used {
        Some(u) => u,
        None => tx.query_row(
            "SELECT COUNT(*), coalesce(SUM(length(CAST(record_json AS BLOB))), 0)
             FROM sync_pending WHERE peer = ?1 AND reason = ?2",
            [host, PEND_CLOCK],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?,
    };
    let after = (n + 1, bytes.saturating_add(i64::try_from(text.len())?));
    if after.0 > MAX_CLOCK_WAITING || after.1 > MAX_CLOCK_BYTES {
        *used = Some((n, bytes));
        return Ok(());
    }
    *used = Some(after);
    let version = row_in(tx, k.name, &key)?.map_or(0, |r| r.edit);
    put_pending(
        tx,
        host,
        PEND_CLOCK,
        &Waiting {
            kind: k.name.to_string(),
            key,
            version,
            stamp: rec.stamp,
            record: Some(text),
            batch: 0,
        },
    )
}

impl Store {
    /// Telefonun bir sonraki isteği. `None`: bu bilgisayar ev değil ya da eşitleme hazır değil
    /// (yedek yazılamadı). `hub_now_ms`: bilgisayarın saati, biliniyorsa.
    pub fn sync_client_request(
        &self,
        host: &str,
        env: &OpEnv,
    ) -> anyhow::Result<Option<ClientRequest>> {
        if !is_home(&self.conn(), host)? {
            return Ok(None);
        }
        if !self.sync_is_ready()? && !self.sync_prepare()? {
            return Ok(None);
        }
        let started = peer_in(&self.conn(), host)?.is_some_and(|p| p.merged || p.pulled > 0);
        if !started && !self.sync_backup(BACKUP_FRESH_SECS) {
            return Ok(None);
        }
        let client_id = self.lan_client_id(host)?;
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if !is_home(&tx, host)? {
            return Ok(None);
        }
        // Eski ev artık ev değil: yeniden ev olursa baştan birleşir.
        let others: Vec<String> = tx
            .prepare(
                "SELECT p.peer FROM sync_peer p JOIN lan_hosts h ON h.host_id = p.peer
                 WHERE p.peer != ?1",
            )?
            .query_map([host], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        for o in others {
            leave_in(&tx, &o)?;
        }
        let me = self_in(&tx)?.context("eşitleme durumu yok")?;
        restamp(&tx, &me, false)?;
        let mut peer = peer_in(&tx, host)?.unwrap_or_default();
        if peer.merged && room_opened(&tx, host)? {
            (peer.pulled, peer.pushed, peer.acked) = (0, 0, 0);
            clear_full(&tx, host)?;
        }
        put_peer(&tx, host, &peer)?;
        let ctx = Ctx::new(
            Role::Client {
                host: host.to_string(),
            },
            env,
            me.now(),
        );
        let mut body = SyncRequest {
            client_id,
            generation: peer.generation.clone(),
            since: SyncSince { state: peer.pulled },
            pushed: peer.acked,
            upto: peer.pushed.max(peer.acked),
            records: Vec::new(),
            streams: Vec::new(),
        };
        let mut streams = Vec::new();
        let mut sent = Vec::new();
        let mut due = Batch::default();
        // İlk birleştirmede önce bilgisayardakilerin hepsi okunur; hiçbir şey gönderilmez.
        if peer.merged {
            outrun_clock(&tx, host, &me)?;
            due = due_in(&tx, &ctx, host)?;
            // Bekleyen bir kayıt bu arada düzenlendiyse yeni hali hemen gider.
            let mut skip: HashSet<(&'static str, String)> = HashSet::new();
            for w in pending_in(&tx, host, PEND_LATE)? {
                if row_in(&tx, &w.kind, &w.key)?.is_some_and(|r| r.edit == w.version) {
                    skip.extend(kind(&w.kind).map(|k| (k.name, w.key)));
                } else {
                    drop_pending(&tx, host, PEND_LATE, &w.kind, &w.key)?;
                }
            }
            skip.extend(
                ghosts_in(&tx, host)?
                    .into_iter()
                    .filter_map(|w| Some((kind(&w.kind)?.name, w.key))),
            );
            let page = collect(
                &tx,
                &ctx,
                peer.pushed,
                &KINDS.iter().collect::<Vec<_>>(),
                &skip,
            )?;
            body.upto = page.next.max(peer.acked);
            body.records = page.records;
            sent = page.sent;
            let left = events::budget_left(&body.records);
            streams = events::client_ask(&tx, &ctx, &me, host, left)?;
            body.streams = streams.iter().map(|s| s.ask.clone()).collect();
        }
        tx.commit()?;
        drop(conn);
        if due.changed() {
            self.invalidate_taste();
        }
        Ok(Some(ClientRequest {
            body,
            sent,
            merged: peer.merged,
            from: peer.pushed,
            changed: due.changed(),
            held: due.held,
            streams,
        }))
    }

    /// Bilgisayarın yanıtını uygular. Yanıt da bir eşten gelir: isteklerle aynı kurallarla
    /// doğrulanır. Kayıtlar, imleçler ve (bittiyse) kayıt moduna geçiş tek işlemdedir.
    pub fn sync_client_response(
        &self,
        host: &str,
        req: &ClientRequest,
        resp: &SyncResponse,
        env: &OpEnv,
    ) -> anyhow::Result<ClientStep> {
        if !is_uuid_like(&resp.generation)
            || resp.records.len() > MAX_SYNC_RECORDS
            || resp.rejected.len() > req.sent.len()
            || resp.streams.len() > req.streams.len()
            || !resp.reset
                && (resp.next < req.body.since.state
                    || resp.more && resp.next == req.body.since.state)
        {
            bail!("eşitleme yanıtı geçersiz");
        }
        let wall = self.now();
        let mut step = ClientStep::default();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let Some(mut peer) = peer_in(&tx, host)?.filter(|p| p.merged == req.merged) else {
            bail!("eşleşme bu arada değişti");
        };
        if !is_home(&tx, host)? || peer.pushed != req.from || peer.pulled != req.body.since.state {
            bail!("eşleşme bu arada değişti");
        }
        let mut me = self_in(&tx)?.context("eşitleme durumu yok")?;
        // Referans saat bilgisayarınki. Küçük oynamalar yazılmaz.
        // Ayarlanmamış bir saat (1970) alınmaz: yeni beğeniler hiçbir eşin almayacağı bir damga taşırdı.
        let offset = resp.server_now_ms.saturating_sub(wall_ms());
        let plausible = (MIN_SERVER_MS..=MAX_STAMP * 1000).contains(&resp.server_now_ms);
        let clock_moved = plausible && (offset - me.offset_ms).abs() > 2_000;
        if clock_moved {
            me.offset_ms = offset;
            tx.execute(
                "UPDATE sync_self SET clock_offset_ms = ?1 WHERE id = 1",
                [offset],
            )?;
        }
        if resp.reset {
            if req.body.since.state == 0 && req.body.pushed == 0 {
                bail!("bilgisayar eşitlemeyi baştan başlatmıyor");
            }
            peer.pulled = 0;
            peer.pushed = 0;
            peer.acked = 0;
            peer.generation = resp.generation.clone();
            put_peer(&tx, host, &peer)?;
            clear_full(&tx, host)?;
            tx.commit()?;
            step.again = true;
            return Ok(step);
        }
        peer.generation = resp.generation.clone();
        let ctx = Ctx::new(
            Role::Client {
                host: host.to_string(),
            },
            env,
            me.now(),
        );

        // Gönderdiklerimiz.
        let mut full = false;
        let refused: HashMap<usize, (&str, i64)> = resp
            .rejected
            .iter()
            .map(|r| (r.i, (r.code.as_str(), r.stamp.clamp(0, MAX_STAMP))))
            .collect();
        for (i, s) in req.sent.iter().enumerate() {
            let Some(mut row) = row_in(&tx, s.kind, &s.key)? else {
                continue;
            };
            match refused.get(&i) {
                None => row.known = row.known.max(s.stamp),
                // Bilgisayar bu damgayı almadı; elindeki de belli: saat düzeltmesi ona kadar inebilir.
                Some(&("clock_skew", theirs)) => {
                    row.known = row.known.max(theirs);
                    row.sent = 0;
                }
                Some(_) => {}
            }
            put_row(&tx, s.kind, &s.key, &row)?;
            if row.seq != s.seq {
                continue; // bu arada yine değişti; yeni hali ayrıca gidecek
            }
            match refused.get(&i) {
                None => {
                    row.shared = true;
                    put_row(&tx, s.kind, &s.key, &row)?;
                }
                Some(&("clock_skew", theirs)) => {
                    step.clock_warning = true;
                    let lower = lowered(&row, ctx.now);
                    let taken = ctx
                        .now
                        .saturating_add(MAX_AHEAD_SECS)
                        .max(theirs.saturating_add(CHAIN_AHEAD));
                    if row.origin != me.uid || lower > taken || lower >= row.stamp {
                        put_pending(
                            &tx,
                            host,
                            PEND_LATE,
                            &Waiting {
                                kind: s.kind.to_string(),
                                key: s.key.clone(),
                                version: row.edit,
                                stamp: row.stamp,
                                ..Default::default()
                            },
                        )?;
                    } else {
                        row.stamp = lower;
                        row.seq = take_seq(&tx)?;
                        put_row(&tx, s.kind, &s.key, &row)?;
                    }
                }
                Some(&("quota", _)) => full = true,
                Some(_) => {}
            }
        }
        // Saat yüzünden geri çevrilen kayıt yeniden gönderilir; o sayılmaz.
        let late = refused.values().filter(|(c, _)| *c == "clock_skew").count();
        step.moved =
            req.sent.len() > late || resp.next > req.body.since.state && !resp.records.is_empty();
        peer.pushed = req.body.upto;
        peer.acked = req.body.upto;

        // Gelenler.
        let all: Vec<&'static Kind> = KINDS.iter().collect();
        let mut items = Vec::new();
        let mut parked = None;
        for raw in &resp.records {
            match decode(&tx, &ctx, raw, &all) {
                Ok(i) => items.push(i),
                Err("clock_skew") => {
                    step.clock_warning = true;
                    park_clock(&tx, &ctx, host, raw, &mut parked)?;
                }
                Err(_) => {}
            }
        }
        let nothing_waits = last_seq(&tx)? <= peer.pushed;
        if !req.merged {
            items = first_merge_filter(&tx, host, items)?;
        } else {
            items = ghost_filter(&tx, host, items)?;
        }
        let before = last_seq(&tx)?;
        let batch = apply_batch(&tx, &ctx, host, &items)?;
        step.held = batch.held;
        step.changed = batch.changed();
        if !req.merged {
            // Sığmayan bir kayıt burada canlı değildir; notu da kalmaz.
            for (item, r) in items.iter().zip(&batch.results) {
                if *r == Some(Merged::Full) {
                    drop_pending(&tx, host, PEND_SEEN, item.kind.name, &item.key)?;
                }
            }
        }
        peer.pulled = resp.next;
        if req.merged && nothing_waits {
            // Az önce alınanlar geri gönderilmez; yalnız bizde daha iyi olanlar gider.
            peer.pushed = last_seq(&tx)?;
            for (item, r) in items.iter().zip(&batch.results) {
                if matches!(r, Some(Merged::Resend { .. })) {
                    touch(&tx, item.kind.name, &item.key)?;
                }
            }
        }
        put_peer(&tx, host, &peer)?;
        if !req.merged && !resp.more {
            step.changed |= finish_first_merge(&tx, &ctx, host, wall)?;
            step.merged_now = true;
        }
        if full {
            note_full(&tx, host, None)?;
        }
        if batch.full() {
            note_full(&tx, host, Some(before))?;
        }
        let pushed = peer_in(&tx, host)?.map_or(0, |p| p.pushed);
        step.again = resp.more
            || step.merged_now
            || last_seq(&tx)? > pushed
            || resp.again
            || peer.merged && room_opened(&tx, host)?;
        let done = events::client_take(
            &tx,
            &ctx,
            &me,
            host,
            &req.streams,
            &resp.streams,
            (clock_moved, resp.server_now_ms / 1000),
        )?;
        step.only_events = !step.again && done.again;
        step.again |= done.again;
        step.moved |= step.changed || step.merged_now || done.moved;
        step.history = done.changed;
        step.history_held = done.held;
        step.clock_warning |= done.skewed && !clock_moved;
        let warn = step.clock_warning
            || !pending_in(&tx, host, PEND_CLOCK)?.is_empty()
            || !pending_in(&tx, host, PEND_LATE)?.is_empty();
        note_ok(&tx, host, warn.then_some(WARN_CLOCK))?;
        tx.commit()?;
        drop(conn);
        if step.changed || step.history {
            self.invalidate_taste();
        }
        if !step.again {
            self.sync_upkeep()?;
        }
        Ok(step)
    }

    /// Bilgisayar artık eşitlemiyor (izin kapandı, eski sürüme dönüldü): eski yola dönülür. `true`:
    /// kayıt modundaydı, ayna yeniden okunmalı.
    pub fn sync_client_off(&self, host: &str) -> anyhow::Result<bool> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let left = leave_in(&tx, host)?;
        tx.commit()?;
        Ok(left)
    }

    /// Bu ev kayıt modunda mı (bkz. [`like_records_in`]).
    pub fn sync_likes_by_records(&self, host: &str) -> bool {
        like_records_in(&self.conn(), host).unwrap_or(false)
    }

    /// Gönderilmemiş yerel değişiklik, zamanı gelmiş bekleyen ya da reddedilmiş bir beğeniye açılan yer
    /// var mı. Ağ gerektirmez.
    pub fn sync_client_dirty(&self, host: &str) -> bool {
        let conn = self.conn();
        let Ok(Some(p)) = peer_in(&conn, host) else {
            return false;
        };
        p.merged
            && (last_seq(&conn).is_ok_and(|s| s > p.pushed)
                || self_in(&conn)
                    .ok()
                    .flatten()
                    .is_some_and(|me| has_due(&conn, host, me.now()).unwrap_or(false))
                || room_opened(&conn, host).unwrap_or(false))
    }

    /// Bilgisayar `hub_seq`'e gelmiş; bu telefonun okuyacağı bir şey var mı (ilk birleştirme dahil).
    pub fn sync_client_behind(&self, host: &str, hub_seq: i64) -> bool {
        let conn = self.conn();
        is_home(&conn, host).unwrap_or(false)
            && peer_in(&conn, host)
                .is_ok_and(|p| p.is_none_or(|p| !p.merged || p.pulled != hub_seq))
    }

    /// Bir eşin (telefonda ev bilgisayarı, bilgisayarda cihaz) arayüzde gösterilen durumu.
    pub fn sync_status(&self, peer: &str) -> SyncStatus {
        self.sync_status_of(peer).unwrap_or_default()
    }

    fn sync_status_of(&self, peer: &str) -> anyhow::Result<SyncStatus> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        // Eski sürüm bir telefonun `sync_peer` satırı yoktur, ama kaldırdıkları geri alınabilir.
        let p = peer_in(&tx, peer)?.unwrap_or_default();
        let (last_ok, warning): (Option<i64>, Option<String>) = tx
            .query_row(
                "SELECT last_ok, warning FROM sync_peer WHERE peer = ?1",
                [peer],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .unwrap_or_default();
        let client = is_home(&tx, peer)?;
        let allowed: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM lan_devices WHERE device_id = ?1 AND state = 'active'
                            AND (allow_edit != 0 OR allow_sync != 0))",
            [peer],
            |r| r.get(0),
        )?;
        let asked = ghosts_in(&tx, peer)?;
        let waiting: i64 = if client && p.merged {
            tx.query_row(
                "SELECT COUNT(*) FROM sync_record WHERE seq > ?1",
                [p.pushed],
                |r| r.get(0),
            )?
        } else {
            0
        };
        // Bu arada burada düzenlenenler sorulmaz (`merge::settle_edited`).
        let (brake, brake_id): (i64, i64) = tx.query_row(
            "SELECT COUNT(*), coalesce(MAX(p.batch), 0) FROM sync_pending p
             LEFT JOIN sync_record r ON r.kind = p.kind AND r.key = p.key
             WHERE p.peer = ?1 AND p.reason = ?2
               AND r.edit IS p.seq AND coalesce(r.deleted, 0) = 0",
            [peer, PEND_BRAKE],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let (undoable, undo_id) = undoable_in(&tx, peer)?;
        let full = is_full(&tx, peer)?;
        let events = events::status_in(&tx, peer)?;
        tx.commit()?;
        Ok(SyncStatus {
            on: p.merged || allowed,
            last_ok,
            waiting: usize::try_from(waiting)?,
            ghosts: asked.len(),
            ghosts_id: asked.iter().map(|g| g.batch).max().unwrap_or(0),
            brake: usize::try_from(brake)?,
            brake_id,
            undoable,
            undo_id,
            full,
            clock_warning: warning.as_deref() == Some(WARN_CLOCK),
            events,
        })
    }

    /// Yanıt bekleyen hayalet beğeniler ("Listeyi gör").
    pub fn sync_ghosts(&self, host: &str) -> anyhow::Result<Vec<flowy_plugin_api::Track>> {
        self.pending_tracks(host, PEND_GHOST)
    }

    /// Onay bekleyen silmelerin şarkıları.
    pub fn sync_brake_tracks(&self, peer: &str) -> anyhow::Result<Vec<flowy_plugin_api::Track>> {
        self.pending_tracks(peer, super::PEND_BRAKE)
    }

    fn pending_tracks(
        &self,
        peer: &str,
        reason: &str,
    ) -> anyhow::Result<Vec<flowy_plugin_api::Track>> {
        let conn = self.conn();
        let rows: Vec<String> = conn
            .prepare(
                "SELECT l.json FROM sync_pending p
                 JOIN liked l ON l.provider || ':' || l.id = p.key
                 LEFT JOIN sync_record r ON r.kind = p.kind AND r.key = p.key
                 WHERE p.peer = ?1 AND p.reason = ?2 AND p.kind = 'like'
                   AND r.edit IS p.seq ORDER BY l.seq DESC",
            )?
            .query_map([peer, reason], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        Ok(rows
            .iter()
            .filter_map(|j| serde_json::from_str(j).ok())
            .collect())
    }

    /// Hayalet beğeni sorusunun yanıtı. `upto`: gösterilen kümenin kimliği (`SyncStatus::ghosts_id`).
    /// `keep`: bilgisayara eklenir; değilse telefondan kaldırılır.
    pub fn sync_answer_ghosts(&self, host: &str, upto: i64, keep: bool) -> anyhow::Result<usize> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut ghosts = ghosts_in(&tx, host)?;
        ghosts.retain(|g| g.batch <= upto);
        for g in &ghosts {
            let Some(k) = kind(&g.kind) else { continue };
            if keep {
                assert_live(&tx, k, &g.key, g.stamp)?;
            } else {
                // Tetikleyici mezar taşını yazar; damgası buradaki kayıttan büyüktür.
                (k.remove)(&tx, &g.key)?;
            }
            drop_pending(&tx, host, PEND_GHOST, &g.kind, &g.key)?;
        }
        tx.commit()?;
        drop(conn);
        if !keep && !ghosts.is_empty() {
            self.invalidate_taste();
        }
        Ok(ghosts.len())
    }

    /// Bu cihazın saatini kaymış gösterir (yalnız testler: tetikleyiciler gerçek saati okur).
    #[doc(hidden)]
    pub fn sync_skew_for_test(&self, ms: i64) {
        let _ = self
            .conn()
            .execute("UPDATE sync_self SET clock_offset_ms = ?1", [ms]);
    }
}

/// İlk birleştirme hiçbir şeyi silmez: bilgisayarda silinmiş ama burada canlı bir şarkı
/// uygulanmaz, bilgisayarda "yok" sayılır. Canlı görülenler not edilir.
fn first_merge_filter(
    tx: &Transaction<'_>,
    host: &str,
    items: Vec<Incoming>,
) -> anyhow::Result<Vec<Incoming>> {
    let mut out = Vec::new();
    for i in items {
        if merge::would_delete(tx, &i)? {
            drop_pending(tx, host, PEND_SEEN, i.kind.name, &i.key)?;
            put_pending(
                tx,
                host,
                PEND_GONE,
                &Waiting {
                    kind: i.kind.name.to_string(),
                    key: i.key.clone(),
                    stamp: i.rec.stamp,
                    ..Default::default()
                },
            )?;
            continue;
        }
        if i.rec.deleted {
            drop_pending(tx, host, PEND_SEEN, i.kind.name, &i.key)?;
        } else {
            drop_pending(tx, host, PEND_GONE, i.kind.name, &i.key)?;
            put_pending(
                tx,
                host,
                PEND_SEEN,
                &Waiting {
                    kind: i.kind.name.to_string(),
                    key: i.key.clone(),
                    stamp: i.rec.stamp,
                    ..Default::default()
                },
            )?;
        }
        out.push(i);
    }
    Ok(out)
}

/// Sorusu bekleyen bir hayalet için bilgisayarın silmesi yeniden gelirse (baştan okuma) yanıtsız
/// uygulanmaz; bilgisayarda yeniden beğenilmişse soru kalkar.
fn ghost_filter(
    tx: &Transaction<'_>,
    host: &str,
    items: Vec<Incoming>,
) -> anyhow::Result<Vec<Incoming>> {
    let mut ghosts: HashMap<(String, String), Waiting> = ghosts_in(tx, host)?
        .into_iter()
        .map(|g| ((g.kind.clone(), g.key.clone()), g))
        .collect();
    let mut out = Vec::new();
    for i in items {
        if let Some(ghost) = ghosts.remove(&(i.kind.name.to_string(), i.key.clone())) {
            if i.rec.deleted {
                put_pending(
                    tx,
                    host,
                    PEND_GHOST,
                    &Waiting {
                        stamp: i.rec.stamp,
                        ..ghost
                    },
                )?;
                continue;
            }
            drop_pending(tx, host, PEND_GHOST, i.kind.name, &i.key)?;
        }
        out.push(i);
    }
    Ok(out)
}

/// Bilgisayardaki her şey okundu: bekleyen eski işlemler ve notlar kayda çevrilir, bilgisayarda
/// olmayan beğeniler ayrılır ve ev kayıt moduna geçer. `true`: yerel beğeniler değişti.
fn finish_first_merge(
    tx: &Transaction<'_>,
    ctx: &Ctx<'_>,
    host: &str,
    wall: i64,
) -> anyhow::Result<bool> {
    let local = |(provider, id): &(String, String)| {
        if provider == "local" {
            format!("{}:{}", crate::lan::LAN_PROVIDER, lan_track_id(host, id))
        } else {
            format!("{provider}:{id}")
        }
    };
    let mut seen: HashSet<String> = pending_in(tx, host, PEND_SEEN)?
        .into_iter()
        .map(|w| w.key)
        .collect();
    let mut gone: HashMap<String, i64> = pending_in(tx, host, PEND_GONE)?
        .into_iter()
        .map(|w| (w.key, w.stamp))
        .collect();
    // İleri damgalı olduğu için bekleyenler de bilgisayarda vardır (ya da orada silinmiştir).
    for w in pending_in(tx, host, PEND_CLOCK)? {
        let deleted = w
            .record
            .as_deref()
            .and_then(|r| serde_json::from_str::<SyncRecord>(r).ok())
            .is_some_and(|r| r.deleted);
        if deleted {
            drop_pending(tx, host, PEND_CLOCK, &w.kind, &w.key)?;
            gone.insert(w.key, w.stamp);
        } else {
            seen.insert(w.key);
        }
    }
    let asked: HashSet<String> = pending_in(tx, host, PEND_GHOST)?
        .into_iter()
        .map(|w| w.key)
        .collect();
    let old = crate::lan_outbox::settle_likes_for_records_in(tx, host, wall)?;
    let told: HashSet<String> = old.told.iter().map(&local).collect();
    let fresh: HashSet<String> = old.fresh.iter().map(&local).collect();
    let moved = crate::lan_migration::likes_were_moved_in(tx, host)?;

    // Bu telefonda beğenilip bilgisayara gönderilmiş şarkılar "yalnız bilgisayardan" sayılmaz.
    for key in told.union(&fresh) {
        tx.execute(
            "UPDATE sync_record SET from_computer = 0 WHERE kind = 'like' AND key = ?1",
            [key],
        )?;
    }

    let k = &like::KIND;
    let rows: Vec<(String, i64, bool)> = tx
        .prepare(
            "SELECT key, CAST(coalesce(edit, 0) AS INTEGER), coalesce(shared, 0) != 0
             FROM sync_record WHERE kind = ?1 AND coalesce(deleted, 0) = 0",
        )?
        .query_map([k.name], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    // Buraya kadar alınanlar geri gönderilmez.
    let mut peer = peer_in(tx, host)?.unwrap_or_default();
    peer.pushed = last_seq(tx)?;
    tx.execute(
        "DELETE FROM sync_pending WHERE peer = ?1 AND reason IN (?2, ?3, ?4)",
        [host, PEND_SEEN, PEND_GONE, PEND_GHOST],
    )?;
    let batch = take_batch(tx)?;
    for (key, edit, shared) in rows {
        if (k.to_wire)(ctx, &key).is_none() || !is_live(tx, k, &key)? {
            continue;
        }
        let missing = !seen.contains(&key);
        let was_there = shared || moved || told.contains(&key) || asked.contains(&key);
        if missing && was_there && !fresh.contains(&key) {
            // Bilgisayara gitmişti, artık orada yok: orada kaldırılmış olabilir. Sorulur.
            let after = gone.get(&key).copied().unwrap_or(0);
            put_pending(
                tx,
                host,
                PEND_GHOST,
                &Waiting {
                    kind: k.name.to_string(),
                    key: key.clone(),
                    version: edit,
                    stamp: after,
                    record: None,
                    batch,
                },
            )?;
        } else if let Some(after) = gone.get(&key).filter(|_| missing) {
            assert_live(tx, k, &key, *after)?;
        }
    }
    // Bilgisayarda bulunmayan her sürüm gider (silmeler de).
    let unsent = tx.execute(
        "UPDATE sync_record SET seq = ?1 + n.i
         FROM (SELECT kind AS k, key AS y, row_number() OVER (ORDER BY seq) AS i
               FROM sync_record WHERE coalesce(shared, 0) = 0 AND seq <= ?1) AS n
         WHERE kind = n.k AND key = n.y",
        [peer.pushed],
    )?;
    tx.execute(
        "UPDATE sync_self SET next_seq = max(next_seq, ?1) WHERE id = 1",
        [peer.pushed + i64::try_from(unsent)? + 1],
    )?;
    peer.merged = true;
    put_peer(tx, host, &peer)?;
    // Tek doğru artık `liked`: aynanın beğenileri ve taşımanın beğeni adımı biter.
    if tx.execute("DELETE FROM lan_mirror_likes WHERE host_id = ?1", [host])? > 0 {
        // Aynanın beğenilerini hiçbir tetikleyici saymaz; arama kitaplığı yeniden okumalı.
        tx.execute(
            "UPDATE library_revision SET n = n + 1 WHERE source = 'mirror'",
            [],
        )?;
    }
    tx.execute(
        "UPDATE lan_migration_jobs SET likes_cursor_seq = -1 WHERE host_id = ?1",
        [host],
    )?;
    applying(tx, false)?;
    Ok(old.changed)
}
