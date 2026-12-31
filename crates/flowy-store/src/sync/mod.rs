//! Ortak hesabın kayıt eşitlemesi: iki cihaz da kendi tablolarını tutar, değişiklikleri SQL
//! tetikleyicileri yakalar (`capture`), birleştirme varış sırasına bağlı değildir (`merge`).
//! Çalma listeleri bu yoldan geçmez; onlar `lan_outbox` / `library_ops` yolundadır.
//!
//! - Bir kaydın sürümü `(stamp, origin, deleted)`; büyük olan kazanır. `stamp` saniyedir: eşitlenmiş duvar
//!   saati, ama her zaman o kaydın önceki damgasından büyük.
//! - `seq` yalnız "nereye kadar gönderdim" imlecidir; kimin kazandığını belirlemez.
//! - Silme bir kayıttır (mezar taşı); uzun süre uzak kalan bir cihaz silineni diriltemez.
//! - İleri bir damga zararsızdır: her düzenleme kaydın kendi damgasını geçer ve öbür cihaz, elindeki
//!   sürümün hemen ardılını saatinden bağımsız kabul eder. Saat düzeltilince damgalar sıraları
//!   bozulmadan geri çekilir (`peer::lowered`).
//! - Eşten gelen kayıt uygulanırken `sync_self.applying = 1`: tetikleyiciler susar.
//!
//! Dinleme olayları ayrı bir yoldan geçer (`events`): değişmezler, damgaları yoktur.
//!
//! Yeni bir tür eklemek: [`KINDS`] tablosuna bir satır.

mod capture;
mod events;
mod like;
mod merge;
mod peer;
#[cfg(test)]
mod tests;

use std::cell::Cell;

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};

pub(crate) use capture::mark_backup_stale_in;
pub use events::{EventStatus, MAX_SYNC_EVENTS};
pub(crate) use events::{
    drop_questions_in, note_clear_in, note_removed_play_in, note_stats_on_in, stats_off_in,
};
pub(crate) use peer::leave_in;
pub use peer::{ClientRequest, ClientStep, HubOutcome, SyncRefused};

/// Eşitleme tabloları (her açılışta `CREATE TABLE IF NOT EXISTS`).
pub(crate) const TABLES: &str = include_str!("tables.sql");

/// Bir istekte / yanıtta en çok kayıt ve en çok bayt.
pub const MAX_SYNC_RECORDS: usize = 500;
pub const MAX_SYNC_BODY: usize = 256 * 1024;
/// Kayıtların bir gövdede tuttuğu yer; kalan zarf içindir.
const RECORDS_BUDGET: usize = 220 * 1024;
/// Alıcının saatinden bu kadar ileri damga reddedilir.
pub const MAX_AHEAD_SECS: i64 = 600;
/// Alıcının elindeki sürümün en çok bu kadar üstündeki damga, saatten ileri olsa da onun ardılıdır.
const CHAIN_AHEAD: i64 = 60;
/// 9999 yılının sonu: bundan büyük damga ve saat hiçbir koşulda alınmaz.
const MAX_STAMP: i64 = 253_402_300_799;
/// Bundan küçük bir bilgisayar saati (1 Ocak 2020) ayarlanmamış demektir.
const MIN_SERVER_MS: i64 = 1_577_836_800_000;
/// Bir turda bundan fazla silme sorulmadan uygulanmaz.
pub const BRAKE_LIMIT: usize = 50;
/// Aynı turun parçaları sayılan süre (parça parça gelen silmeler birlikte sayılır).
const BRAKE_WINDOW_SECS: i64 = 600;
const KEEP_OVERWRITTEN_SECS: i64 = 30 * 86_400;
const KEEP_BACKUP_SECS: i64 = 30 * 86_400;
const MAX_TOMBSTONES: i64 = 100_000;
/// Bir eşten, burada hiç olmamış şarkılar için saklanan en çok kayıt (mezar taşı ve gösterilemeyenler
/// birlikte; biri öbürüne dönüşünce sayı değişmez). `MAX_TOMBSTONES` ile aynı: yeni bir bilgisayara
/// geçen telefonun yıllar içinde biriken bütün silmeleri sığar.
const MAX_FOREIGN: i64 = MAX_TOMBSTONES;
/// Bunlardan gösterilemeyen en çok kayıt (tam bir kitaplık) ve baytı.
const MAX_HELD: i64 = 50_000;
const MAX_HELD_BYTES: i64 = 32 * 1024 * 1024;
/// Bir bilgisayardan, saati bekleyen en çok kayıt ve baytı.
const MAX_CLOCK_WAITING: i64 = 50_000;
const MAX_CLOCK_BYTES: i64 = 32 * 1024 * 1024;
/// Bir eşin silmelerinden geri alınabilir tutulan en çok satır.
const MAX_UNDO: i64 = 50_000;
/// Bakım en çok bu aralıkla çalışır.
const TIDY_EVERY_SECS: i64 = 3600;

/// `sync_pending.reason`.
const PEND_GHOST: &str = "ghost";
const PEND_BRAKE: &str = "brake";
/// Bilgisayarın ileri saatli kaydı; zamanı gelince uygulanır.
const PEND_CLOCK: &str = "clock";
/// Bilgisayarın saati geride olduğu için almadığı kayıt; zamanı gelince yeniden gider.
const PEND_LATE: &str = "late";
/// Yalnız ilk birleştirme sürerken: bilgisayarda canlı görülenler ve orada silinmiş olanlar.
const PEND_SEEN: &str = "seen";
const PEND_GONE: &str = "gone";

/// Telden geçen bir kayıt. Yerel satır kimliği, dosya yolu ya da adres taşımaz.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SyncRecord {
    pub kind: String,
    pub key: String,
    pub stamp: i64,
    pub origin: String,
    #[serde(default)]
    pub deleted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<serde_json::Value>,
}

/// Bir akışta nerede kalındığı. Sonraki dilimlerin akışları buraya eklenir.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncSince {
    #[serde(default)]
    pub state: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SyncRequest {
    pub client_id: String,
    /// Telefonun bildiği bilgisayar kuşağı (ilk istekte boş).
    #[serde(default, rename = "gen")]
    pub generation: String,
    pub since: SyncSince,
    /// Bilgisayarın daha önce aldığını söylediği yer.
    #[serde(default)]
    pub pushed: i64,
    /// Bu istekteki kayıtlarla varılan yer.
    #[serde(default)]
    pub upto: i64,
    /// Her biri ayrı çözülür: bozuk ya da bilinmeyen bir kayıt yalnız kendisi düşer.
    #[serde(default)]
    pub records: Vec<serde_json::Value>,
    /// Dinleme olayları; eski bir bilgisayar bu alanı görmezden gelir.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub streams: Vec<StreamAsk>,
}

/// Bir dinleme olayı (`events`). `uid` varsa tek satır silmedir ve başka bilgi taşımaz.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SyncEvent {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub key: String,
    /// Olayın başlangıcı: `plays` için saniye, `listens` için milisaniye.
    pub at: i64,
    /// Kaydedildiği an (eşitlenmiş saat, saniye).
    pub added: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<serde_json::Value>,
}

/// Telefonun bir olay akışı için isteği. `since`, `pushed`, `upto`: kayıtlarınkiyle aynı anlamda.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StreamAsk {
    pub name: String,
    #[serde(default)]
    pub since: i64,
    #[serde(default)]
    pub pushed: i64,
    #[serde(default)]
    pub upto: i64,
    /// Bu cihazın temizleme çizgisi.
    #[serde(default)]
    pub mark: i64,
    #[serde(default)]
    pub events: Vec<serde_json::Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StreamAnswer {
    pub name: String,
    /// Bu akış verilmiyor (izin yok ya da istatistik kapalı).
    #[serde(default)]
    pub off: bool,
    /// Yalnız bu akış baştan.
    #[serde(default)]
    pub reset: bool,
    /// Telefonun saati uymuyor: gönderdiklerinden hiçbiri alınmadı.
    #[serde(default)]
    pub skewed: bool,
    #[serde(default)]
    pub next: i64,
    #[serde(default)]
    pub more: bool,
    /// Bilgisayarın olay sırası.
    #[serde(default)]
    pub last: i64,
    #[serde(default)]
    pub mark: i64,
    #[serde(default)]
    pub events: Vec<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncRejected {
    /// `records` içindeki sıra.
    pub i: usize,
    pub code: String,
    /// `clock_skew`: bilgisayarın bu kayıt için elindeki damga (yoksa 0). Telefon kendi damgasını
    /// bunun altına indirmeden düzeltir.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub stamp: i64,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_zero(n: &i64) -> bool {
    *n == 0
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SyncResponse {
    #[serde(rename = "gen")]
    pub generation: String,
    /// Telefonun imleçleri bu bilgisayara uymuyor (yedekten dönülmüş, izin genişlemiş): hiçbir
    /// şey uygulanmadı, telefon baştan başlar.
    #[serde(default)]
    pub reset: bool,
    #[serde(default)]
    pub rejected: Vec<SyncRejected>,
    #[serde(default)]
    pub records: Vec<serde_json::Value>,
    pub next: i64,
    #[serde(default)]
    pub more: bool,
    pub server_now_ms: i64,
    /// Bu istek burada yer açtı: bilgisayar dolu olduğu için reddettiklerini bir sonraki istekte
    /// baştan okutur.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub again: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub streams: Vec<StreamAnswer>,
}

/// Bir isteğin hangi izinle ne taşıyabildiği.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Needs {
    /// `allow_edit` ya da `allow_sync`.
    EditOrSync,
    /// Yalnız `allow_sync`. İlk kullanan tür dilim 3-4'te gelir.
    #[allow(dead_code)]
    Sync,
}

/// Bir kayıt türü. Bütün değerler yerel anahtarla çalışır; ortak anahtara çeviri türün işidir.
pub(crate) struct Kind {
    pub name: &'static str,
    pub needs: Needs,
    /// Bu türün tetikleyicileri (`CREATE TRIGGER IF NOT EXISTS sync1_...`).
    pub triggers: &'static str,
    /// Canlı tablonun `(key, stamp)` satırları: geri doldurma ve açılıştaki onarım.
    pub live: &'static str,
    /// Yerel anahtar -> ortak anahtar; `None`: bu eşle paylaşılmaz.
    pub to_wire: fn(&Ctx<'_>, &str) -> Option<String>,
    /// Ortak anahtar -> yerel anahtar; `None`: bu cihazda yeri yok ya da bozuk.
    pub to_local: fn(&Ctx<'_>, &str) -> Option<String>,
    /// Canlı değer; `Read::Private`: var ama bu eşe gösterilemez.
    pub read: fn(&Connection, &Ctx<'_>, &str) -> anyhow::Result<Read>,
    /// Gelen değer bu türün sınırlarına uyuyor mu.
    pub valid: fn(&serde_json::Value) -> bool,
    /// Canlı satır var mı (değeri okumadan).
    pub exists: fn(&Connection, &str) -> anyhow::Result<bool>,
    /// Değeri yazar (satır varsa birleştirir).
    pub write: fn(&Transaction<'_>, &Ctx<'_>, &str, &serde_json::Value) -> anyhow::Result<Written>,
    /// Satırı siler.
    pub remove: fn(&Transaction<'_>, &str) -> anyhow::Result<()>,
    /// Geri alma için satırın tamamı ve ondan geri yazma (tetikleyiciler açıkken).
    pub backup: fn(&Connection, &str) -> anyhow::Result<Option<String>>,
    pub restore: fn(&Transaction<'_>, &str, &str) -> anyhow::Result<bool>,
}

pub(crate) enum Read {
    Gone,
    Private,
    Value(serde_json::Value),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Written {
    /// Tablo gelen değerle aynı.
    Exact,
    /// Gelen değer yereli iyileştirdi (ör. daha eski `liked_at`): öbür eşlere de gitmeli.
    Better,
    /// Yerelde daha iyi bir parça korundu (ör. eski `liked_at`): öbür tarafa da gitmeli.
    Kept,
    /// Bu cihazda gösterilemiyor; değer kayıtta saklanır.
    Held,
    /// Tablo dolu.
    Full,
}

/// Eşitlenen türler. Sıra önemli değildir.
pub(crate) static KINDS: &[Kind] = &[like::KIND];

pub(crate) fn kind(name: &str) -> Option<&'static Kind> {
    KINDS.iter().find(|k| k.name == name)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Role {
    /// Bu cihaz, `host` kimlikli ev bilgisayarının istemcisi.
    Client { host: String },
    /// Bu cihaz bilgisayar; `host`: kendi kimliği.
    Hub { host: String },
}

pub(crate) struct Ctx<'a> {
    pub role: Role,
    pub env: &'a crate::OpEnv,
    /// Eşitlenmiş saat (saniye).
    pub now: i64,
    /// Kullanıcı bu silmeleri onayladı (`sync_answer_brake`).
    pub asked: bool,
    pub counts: Counts,
}

/// Bir eşin, burada hiç olmamış şarkılar için tuttuğu yer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Foreign {
    pub rows: i64,
    pub held: i64,
    pub bytes: i64,
}

/// Bir işlem boyunca bir kez sayılıp elde güncellenen satır sayıları (satır başına COUNT yok).
#[derive(Default)]
pub(crate) struct Counts {
    /// `liked`.
    pub likes: Cell<Option<i64>>,
    /// Bu eşin burada tuttuğu yer.
    pub foreign: Cell<Option<Foreign>>,
}

impl<'a> Ctx<'a> {
    pub fn new(role: Role, env: &'a crate::OpEnv, now: i64) -> Self {
        Ctx {
            role,
            env,
            now,
            asked: false,
            counts: Counts::default(),
        }
    }
}

/// `sync_self` satırı.
#[derive(Debug, Clone)]
pub(crate) struct SelfRow {
    pub uid: String,
    pub offset_ms: i64,
}

pub(crate) fn wall_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

pub(crate) fn self_in(conn: &Connection) -> anyhow::Result<Option<SelfRow>> {
    Ok(conn
        .query_row(
            "SELECT device_uid, clock_offset_ms FROM sync_self
             WHERE id = 1 AND typeof(device_uid) = 'text' AND length(device_uid) = 36
               AND typeof(next_seq) = 'integer' AND next_seq BETWEEN 1 AND 4611686018427387904
               AND typeof(clock_offset_ms) = 'integer'",
            [],
            |r| {
                Ok(SelfRow {
                    uid: r.get(0)?,
                    offset_ms: r.get(1)?,
                })
            },
        )
        .optional()?)
}

impl SelfRow {
    /// Eşitlenmiş saat. `Store` saati değil: tetikleyiciler de duvar saatini yazar.
    pub fn now(&self) -> i64 {
        wall_ms()
            .saturating_add(self.offset_ms)
            .div_euclid(1000)
            .max(0)
    }
}

/// Bir sonraki sıra numarası (ayrılmış olarak).
pub(crate) fn take_seq(tx: &Transaction<'_>) -> anyhow::Result<i64> {
    Ok(tx.query_row(
        "UPDATE sync_self SET next_seq = next_seq + 1 WHERE id = 1 RETURNING next_seq - 1",
        [],
        |r| r.get(0),
    )?)
}

/// Kullanıcıya birlikte sorulacak bir kümenin kimliği; hep artar.
pub(crate) fn take_batch(tx: &Transaction<'_>) -> anyhow::Result<i64> {
    Ok(tx.query_row(
        "UPDATE sync_self SET next_batch = coalesce(next_batch, 0) + 1 WHERE id = 1
         RETURNING next_batch",
        [],
        |r| r.get(0),
    )?)
}

/// Verilmiş son sıra numarası.
pub(crate) fn last_seq(conn: &Connection) -> anyhow::Result<i64> {
    Ok(conn
        .query_row(
            "SELECT CAST(next_seq AS INTEGER) - 1 FROM sync_self WHERE id = 1",
            [],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Row {
    pub stamp: i64,
    pub origin: String,
    pub deleted: bool,
    pub seq: i64,
    pub shared: bool,
    /// Telefonda: bu şarkı yalnız bilgisayardan geldi (`auto_download`).
    pub from_computer: bool,
    pub held: Option<String>,
    /// Bir eşte olduğu bilinen en büyük damga.
    pub known: i64,
    /// Gönderilip yanıtı gelmemiş en büyük damga.
    pub sent: i64,
    /// Burada hiç olmamış bir şarkının kaydını getiren eş.
    pub by_peer: Option<String>,
    /// `held` olmadan önce burada gerçek bir kaydı vardı.
    pub own: bool,
    /// İçeriğin son değiştiği andaki `seq`.
    pub edit: i64,
}

pub(crate) fn row_in(conn: &Connection, kind: &str, key: &str) -> anyhow::Result<Option<Row>> {
    Ok(conn
        .prepare_cached(
            "SELECT CAST(coalesce(stamp, 0) AS INTEGER), CAST(coalesce(origin, '') AS TEXT),
                    coalesce(deleted, 0) != 0, CAST(coalesce(seq, 0) AS INTEGER),
                    coalesce(shared, 0) != 0, CAST(held AS TEXT), coalesce(from_computer, 0) != 0,
                    CAST(coalesce(known, 0) AS INTEGER), CAST(by_peer AS TEXT),
                    CAST(coalesce(sent, 0) AS INTEGER), coalesce(own, 0) != 0,
                    CAST(coalesce(edit, 0) AS INTEGER)
             FROM sync_record WHERE kind = ?1 AND key = ?2",
        )?
        .query_row(params![kind, key], |r| {
            Ok(Row {
                stamp: r.get(0)?,
                origin: r.get(1)?,
                deleted: r.get(2)?,
                seq: r.get(3)?,
                shared: r.get(4)?,
                held: r.get(5)?,
                from_computer: r.get(6)?,
                known: r.get(7)?,
                by_peer: r.get(8)?,
                sent: r.get(9)?,
                own: r.get(10)?,
                edit: r.get(11)?,
            })
        })
        .optional()?)
}

pub(crate) fn put_row(
    tx: &Transaction<'_>,
    kind: &str,
    key: &str,
    row: &Row,
) -> anyhow::Result<()> {
    tx.prepare_cached(
        "INSERT OR REPLACE INTO sync_record (kind, key, stamp, origin, deleted, seq, shared, held,
                                             from_computer, known, by_peer, sent, own,
                                             edit)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
    )?
    .execute(params![
        kind,
        key,
        row.stamp,
        row.origin,
        row.deleted,
        row.seq,
        row.shared,
        row.held,
        row.from_computer,
        row.known,
        row.by_peer,
        row.sent,
        row.own,
        row.edit
    ])?;
    Ok(())
}

/// `held` yerine: canlı satır var ama bu eşe gösterilemez (paylaşılmayan dosya). Paylaşılınca
/// kayıt yeniden gönderilir.
pub(crate) const HELD_PRIVATE: &str = "-";

/// Aynı sürüm yeniden gönderilsin.
pub(crate) fn touch(tx: &Transaction<'_>, kind: &str, key: &str) -> anyhow::Result<()> {
    let seq = take_seq(tx)?;
    tx.prepare_cached("UPDATE sync_record SET seq = ?3 WHERE kind = ?1 AND key = ?2")?
        .execute(params![kind, key, seq])?;
    Ok(())
}

pub(crate) fn applying(tx: &Transaction<'_>, on: bool) -> anyhow::Result<()> {
    tx.execute("UPDATE sync_self SET applying = ?1 WHERE id = 1", [on])?;
    Ok(())
}

/// Bu ev kayıt modunda mı: ilk birleştirme bitti, beğenilerin tek doğrusu bu cihazın `liked`
/// tablosu. BÜTÜN okuyucu ve yazıcılar bunu sorar; ayna beğenileri ve beğeni işlemleri o zaman
/// hesaba katılmaz.
pub(crate) fn like_records_in(conn: &Connection, host_id: &str) -> anyhow::Result<bool> {
    Ok(conn
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM sync_peer p JOIN lan_hosts h ON h.host_id = p.peer
                            WHERE p.peer = ?1 AND p.merged = 1 AND h.account_home = 1)",
        )?
        .query_row([host_id], |r| r.get(0))?)
}

/// [`like_records_in`], hesap evi olan bilgisayar için (yoksa `false`).
pub(crate) fn home_like_records_in(conn: &Connection) -> anyhow::Result<bool> {
    let home: Option<String> = conn
        .query_row(
            "SELECT host_id FROM lan_hosts WHERE account_home = 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    home.map_or(Ok(false), |h| like_records_in(conn, &h))
}

/// Kayıt modundaki evin aynasında beğeni tutulmaz (eski bir yanıt getirmiş olsa da).
pub(crate) fn drop_mirror_likes_in(conn: &Connection, host_id: &str) -> anyhow::Result<()> {
    if like_records_in(conn, host_id)? {
        conn.execute("DELETE FROM lan_mirror_likes WHERE host_id = ?1", [host_id])?;
    }
    Ok(())
}

/// Bir eşle ilgili her şeyi unutur (cihaz ya da bilgisayar kaldırıldı). Kayıtlar kalır: yeniden
/// eşleşince silmeler hâlâ bilinir.
pub(crate) fn forget_peer_in(conn: &Connection, peer: &str) -> anyhow::Result<()> {
    conn.execute("DELETE FROM sync_peer WHERE peer = ?1", [peer])?;
    conn.execute("DELETE FROM sync_stream WHERE peer = ?1", [peer])?;
    drop_questions_in(conn, peer)?;
    conn.execute("DELETE FROM sync_pending WHERE peer = ?1", [peer])?;
    Ok(())
}

/// Eski sürüm bir telefonun `like_unset` işlemi. Fren bu yolda yoktur; silinen satır geri alınabilsin
/// diye saklanır. Yakalama kurulu değilse (eşitleme henüz hazırlanmadı) geri alma sunulmaz: şarkının
/// burada sonradan yeniden kaldırıldığı anlaşılamazdı.
pub(crate) fn remote_unlike_in(
    tx: &Transaction<'_>,
    device_id: &str,
    provider: &str,
    id: &str,
) -> anyhow::Result<bool> {
    let key = format!("{provider}:{id}");
    let saved = (like::KIND.backup)(tx, &key)?;
    if !crate::library::unlike_in(tx, provider, id)? {
        return Ok(false);
    }
    let tombstone = row_in(tx, like::NAME, &key)?.filter(|r| r.deleted);
    if let (Some(saved), Some(tombstone)) = (saved, tombstone) {
        merge::remember_removal_in(
            tx,
            &merge::Removal {
                peer: device_id,
                kind: like::NAME,
                key: &key,
                saved: &saved,
                edit: tombstone.edit,
                asked: false,
            },
        )?;
    }
    Ok(true)
}

/// Arayüzün bir eş için gösterdikleri.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncStatus {
    /// Kayıt modunda (ilk birleştirme bitti).
    pub on: bool,
    pub last_ok: Option<i64>,
    /// Bu cihazdan henüz gitmemiş değişiklikler.
    pub waiting: usize,
    /// Yanıt bekleyen hayalet beğeniler ve gösterilen kümenin kimliği (yanıtla geri verilir).
    pub ghosts: usize,
    pub ghosts_id: i64,
    /// Onay bekleyen silmeler ve kümenin kimliği.
    pub brake: usize,
    pub brake_id: i64,
    /// Son turda silinip geri alınabilecekler (bu eşten) ve kümenin kimliği.
    pub undoable: usize,
    pub undo_id: i64,
    /// Beğeni sınırı dolu: eşitlenmeyen beğeniler var.
    pub full: bool,
    /// Saat ayarı yanlış görünüyor.
    pub clock_warning: bool,
    /// Geçmiş ve istatistik.
    pub events: EventStatus,
}
