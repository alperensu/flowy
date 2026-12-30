//! Dinleme olayları: son çalınanlar (`plays`) ve istatistik (`listen_events`). Olay değişmez; birleştirme
//! kümelerin birleşimidir ve aynı olay (akış, ortak şarkı anahtarı, başlangıç) bir kez tutulur.
//!
//! - Yalnız `allow_sync` ile ve beğenilerin ilk birleştirmesi bittikten sonra. İstatistik kapalıysa
//!   `listens` akışı ne gönderilir ne alınır. Gizli oturum bu tablolara hiç yazılmaz.
//! - Temizleme bir çizgidir (`sync_clear.mark`), olayın kendi zamanıyla değil kaydedildiği anla (`added`)
//!   karşılaştırılır: temizledikten sonra yapılan eski tarihli bir içe aktarma kalır.
//! - Eşin temizlemesi burada bir satır silecekse her zaman sorulur; tek tek silmeler günde
//!   [`BRAKE_LIMIT`]'e kadar sorulmaz.
//! - Eşten gelen olay yalnız tablolara yazılır: scrobble kuyruğuna ve dinlenme sayacına girmez.

use std::collections::{BTreeMap, HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use flowy_plugin_api::{AlbumRef, ArtistRef, Track};

use super::{
    BRAKE_LIMIT, Ctx, MAX_AHEAD_SECS, MAX_STAMP, MIN_SERVER_MS, RECORDS_BUDGET, Role, SelfRow,
    StreamAnswer, StreamAsk, SyncEvent, applying, self_in, take_batch, wall_ms,
};
use crate::Store;
use crate::history::MAX_PLAYS;
use crate::lan::{LAN_PROVIDER, is_uuid_like, lan_track_id, split_lan_track_id};
use crate::listening::{EndedReason, ListenArtist, ListenEvent};
use crate::local_library::LOCAL_PROVIDER;
use crate::text::safe_text;

pub(super) const TRIGGERS: &str = include_str!("event_triggers.sql");

pub(super) const PLAYS: &str = "plays";
pub(super) const LISTENS: &str = "listens";
const STREAMS: [&str; 2] = [PLAYS, LISTENS];
/// Yalnız sırayı ilerleten satır: bir temizleme çizgisi yükseldi.
const MARK: &str = "mark";

/// Bir istekte / yanıtta, bir akıştan en çok olay.
pub const MAX_SYNC_EVENTS: usize = 1000;
/// Tek bir olayın en çok baytı.
const MAX_EVENT_BYTES: usize = 8 * 1024;
/// Bir sayfada en çok bu kadar satıra bakılır (gönderilmeyenler de sayılır).
const MAX_SCAN: usize = 20_000;
/// Alıcı, gönderenin sınırının iki katına kadar kabul eder: saat farkının küçük oynamaları akışı durdurmaz.
const MAX_EVENT_AHEAD: i64 = 2 * MAX_AHEAD_SECS;
/// Bilgisayarın kendi yazdığı bir an şimdiden bu kadar ileride olabilir (temizleme çizgisiyle aynı
/// saniyede kaydedilen olay çizginin bir saniye sonrasını alır). Eşin gönderdiği anlara pay yoktur.
const OWN_SLACK: i64 = 5;
const ERASE_WINDOW_SECS: i64 = 86_400;
/// `sync_stream.seen`: bilgisayar vermediğini söyledi.
const SEEN_OFF: i64 = -1;
/// `sync_stream.seen`: bu turda henüz izin alınmadı.
const SEEN_UNKNOWN: i64 = -2;
/// `sync_pending.reason`: onay bekleyen tek tek silmeler (`key`: olayın özeti, `seq`: zamanı).
const PEND_ERASE: &str = "erase";

const MAX_TITLE: usize = 200;
const MAX_ARTISTS: usize = 10;
const MAX_ID: usize = 200;
const MAX_DURATION_MS: u64 = 24 * 3_600_000;

// ----- kimlik -----

/// Dosyaların ortak kimliği için bu cihaz: bilgisayarda `host_id`, telefonda `device_uid`.
struct Who {
    owner: String,
    uid: String,
}

fn who_in(conn: &Connection, me: &SelfRow) -> anyhow::Result<Who> {
    let host: Option<String> = conn
        .prepare_cached("SELECT host_id FROM lan_host_state WHERE id = 1")?
        .query_row([], |r| r.get(0))
        .optional()?;
    Ok(Who {
        owner: host
            .filter(|h| is_uuid_like(h))
            .unwrap_or_else(|| me.uid.clone()),
        uid: me.uid.clone(),
    })
}

fn is_plain_id(id: &str) -> bool {
    !id.trim().is_empty() && id.chars().count() <= MAX_ID && !id.chars().any(char::is_control)
}

fn to_wire(who: &Who, provider: &str, id: &str) -> Option<String> {
    if !is_plain_id(id) {
        return None;
    }
    match provider {
        "ytmusic" => Some(format!("yt:{id}")),
        LOCAL_PROVIDER => is_uuid_like(id).then(|| format!("file:{}:{id}", who.owner)),
        LAN_PROVIDER => split_lan_track_id(id).map(|(h, file)| format!("file:{h}:{file}")),
        _ => is_foreign_provider(provider).then(|| format!("x:{provider}:{id}")),
    }
}

fn is_foreign_provider(p: &str) -> bool {
    (1..=32).contains(&p.len())
        && p.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
        && !matches!(p, "ytmusic" | LOCAL_PROVIDER | LAN_PROVIDER)
}

fn to_local(ctx: &Ctx<'_>, who: &Who, key: &str) -> Option<(String, String)> {
    let (space, rest) = key.split_once(':')?;
    match space {
        "yt" => (ctx.env.valid_video_id)(rest).then(|| ("ytmusic".into(), rest.to_string())),
        "file" => {
            let (h, file) = rest.split_once(':')?;
            if !is_uuid_like(h) || !is_uuid_like(file) {
                return None;
            }
            Some(if h == who.owner || h == who.uid {
                (LOCAL_PROVIDER.into(), file.to_string())
            } else {
                (LAN_PROVIDER.into(), lan_track_id(h, file))
            })
        }
        "x" => {
            let (provider, id) = rest.split_once(':')?;
            (is_foreign_provider(provider) && is_plain_id(id))
                .then(|| (provider.to_string(), id.to_string()))
        }
        _ => None,
    }
}

fn uid_of(stream: &str, key: &str, at: i64) -> String {
    let mut h = Sha256::new();
    h.update(format!("{stream}|{key}|{at}"));
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
pub(super) fn uid_for_test(key: &str, at: i64) -> String {
    uid_of(PLAYS, key, at)
}

// ----- değer -----

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct EventValue {
    title: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    artists: Vec<ListenArtist>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    album_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    album: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    duration_ms: Option<u64>,
    /// Yalnız `listens`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    listened_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<EndedReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    offset: Option<i32>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    taste_off: bool,
}

fn text(s: &str) -> String {
    safe_text(s, MAX_TITLE).trim().to_string()
}

/// Sanatçı ya da albüm kimliği; başka biçimde bir metin kimlik sayılmaz.
fn ref_id(id: Option<String>) -> Option<String> {
    id.filter(|i| {
        (1..=MAX_ID).contains(&i.len())
            && i.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
    })
}

impl EventValue {
    /// Giden ve gelen değer aynı sınırlardan geçer; olay iki tarafta aynı görünür.
    fn limited(self) -> Self {
        EventValue {
            title: text(&self.title),
            artists: self
                .artists
                .into_iter()
                .map(|a| ListenArtist {
                    id: ref_id(a.id),
                    name: text(&a.name),
                })
                .filter(|a| !a.name.is_empty() || a.id.is_some())
                .take(MAX_ARTISTS)
                .collect(),
            album_id: ref_id(self.album_id),
            album: self.album.map(|a| text(&a)).filter(|a| !a.is_empty()),
            duration_ms: self.duration_ms.filter(|d| *d <= MAX_DURATION_MS),
            ..self
        }
    }
}

/// Canlı satırın ortak anahtarı, zamanı (akışın birimiyle) ve değeri. `None`: satır yok ya da
/// paylaşılacak bir kimliği yok.
fn read_live(
    conn: &Connection,
    who: &Who,
    stream: &str,
    local_id: i64,
) -> anyhow::Result<Option<(String, i64, EventValue)>> {
    let row = if stream == PLAYS {
        conn.prepare_cached("SELECT provider, id, json, at, taste_off FROM plays WHERE seq = ?1")?
            .query_row([local_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(3)?,
                    serde_json::from_str::<Track>(&r.get::<_, String>(2)?)
                        .ok()
                        .map(|t| EventValue {
                            title: t.title,
                            artists: t
                                .artists
                                .into_iter()
                                .map(|a| ListenArtist {
                                    id: a.id,
                                    name: a.name,
                                })
                                .collect(),
                            album_id: t.album.as_ref().map(|a| a.id.clone()),
                            album: t.album.map(|a| a.name),
                            duration_ms: t.duration_ms,
                            ..Default::default()
                        }),
                    r.get::<_, i64>(4)? != 0,
                ))
            })
            .optional()?
    } else {
        conn.prepare_cached(
            "SELECT provider, track_id, title, started_at, artists_json, album_id, album_name,
                    duration_ms, listened_ms, ended_reason, utc_offset_min, taste_off
             FROM listen_events WHERE id = ?1",
        )?
        .query_row([local_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(3)?,
                Some(EventValue {
                    title: r.get(2)?,
                    artists: crate::listening::artists_from_json(&r.get::<_, String>(4)?),
                    album_id: r.get(5)?,
                    album: r.get(6)?,
                    duration_ms: r
                        .get::<_, Option<i64>>(7)?
                        .and_then(|d| u64::try_from(d).ok()),
                    listened_ms: u64::try_from(r.get::<_, i64>(8)?).ok(),
                    reason: Some(EndedReason::parse(&r.get::<_, String>(9)?)),
                    offset: Some(r.get(10)?),
                    taste_off: false,
                }),
                r.get::<_, i64>(11)? != 0,
            ))
        })
        .optional()?
    };
    Ok(row.and_then(|(provider, id, at, value, taste_off)| {
        let key = to_wire(who, &provider, &id)?;
        let value = EventValue {
            taste_off,
            ..value?.limited()
        };
        Some((key, at, value))
    }))
}

fn secs(stream: &str, at: i64) -> i64 {
    if stream == PLAYS {
        at
    } else {
        at.div_euclid(1000)
    }
}

// ----- sıra -----

pub(super) fn last_event(conn: &Connection) -> anyhow::Result<i64> {
    Ok(conn
        .prepare_cached("SELECT seq FROM sqlite_sequence WHERE name = 'sync_event'")?
        .query_row([], |r| r.get(0))
        .optional()?
        .unwrap_or(0))
}

#[derive(Debug, Clone, Default)]
struct StreamRow {
    pushed: i64,
    acked: i64,
    pulled: i64,
    replay: i64,
    seen: i64,
    refused: bool,
    erased: i64,
    erased_at: i64,
}

fn stream_in(conn: &Connection, peer: &str, stream: &str) -> anyhow::Result<Option<StreamRow>> {
    Ok(conn
        .prepare_cached(
            "SELECT coalesce(pushed, 0), coalesce(acked, 0), coalesce(pulled, 0),
                    coalesce(replay, 0), coalesce(seen, 0), coalesce(refused, 0) != 0,
                    coalesce(erased, 0), coalesce(erased_at, 0)
             FROM sync_stream WHERE peer = ?1 AND stream = ?2",
        )?
        .query_row([peer, stream], |r| {
            Ok(StreamRow {
                pushed: r.get(0)?,
                acked: r.get(1)?,
                pulled: r.get(2)?,
                replay: r.get(3)?,
                seen: r.get(4)?,
                refused: r.get(5)?,
                erased: r.get(6)?,
                erased_at: r.get(7)?,
            })
        })
        .optional()?)
}

fn put_stream(tx: &Transaction<'_>, peer: &str, stream: &str, s: &StreamRow) -> anyhow::Result<()> {
    tx.prepare_cached(
        "INSERT OR REPLACE INTO sync_stream
             (peer, stream, pushed, acked, pulled, replay, seen, refused, erased, erased_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
    )?
    .execute(params![
        peer,
        stream,
        s.pushed,
        s.acked,
        s.pulled,
        s.replay,
        s.seen,
        s.refused,
        s.erased,
        s.erased_at
    ])?;
    Ok(())
}

impl StreamRow {
    /// Baştan: eşin kendi getirdikleri de bir kez gönderilir (yedekten dönmüş olabilir). Sorulmadan
    /// silinenlerin sayısı kalır, yoksa baştan başlamak freni sıfırlardı.
    fn restarted(old: Option<&StreamRow>, last: i64) -> StreamRow {
        StreamRow {
            replay: last,
            erased: old.map_or(0, |o| o.erased),
            erased_at: old.map_or(0, |o| o.erased_at),
            ..Default::default()
        }
    }
}

/// Eşitlenen akışlar: istatistik kapalıysa yalnız son çalınanlar.
fn active_in(conn: &Connection) -> anyhow::Result<Vec<&'static str>> {
    Ok(if stats_off_in(conn)? {
        vec![PLAYS]
    } else {
        STREAMS.to_vec()
    })
}

pub(crate) fn stats_off_in(conn: &Connection) -> anyhow::Result<bool> {
    Ok(conn
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM settings WHERE key = ?1 AND value = 'false')",
        )?
        .query_row([crate::STATS_ENABLED_KEY], |r| r.get(0))?)
}

/// İstatistik yeniden açıldı: sıra ilerler, böylece yeni bir dinleme olmadan da bağlı telefonlar
/// (telefonda bilgisayara giden bakış) yeni bir tur başlatır.
pub(crate) fn note_stats_on_in(tx: &Transaction<'_>) -> anyhow::Result<()> {
    if super::capture::ready_in(tx)? {
        tell_mark(tx, 0)?;
    }
    Ok(())
}

fn host_allows(conn: &Connection, host: &str) -> anyhow::Result<bool> {
    Ok(conn
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM lan_hosts h JOIN sync_peer p ON p.peer = h.host_id
                            WHERE h.host_id = ?1 AND h.account_home = 1 AND h.allow_sync = 1
                              AND p.merged = 1)",
        )?
        .query_row([host], |r| r.get(0))?)
}

// ----- temizleme çizgisi -----

#[derive(Debug, Clone, Default)]
struct Clear {
    mark: i64,
    declined: i64,
    asked: i64,
    asked_by: String,
    batch: i64,
}

fn clear_in(conn: &Connection, stream: &str) -> anyhow::Result<Clear> {
    Ok(conn
        .prepare_cached(
            "SELECT coalesce(mark, 0), coalesce(declined, 0), coalesce(asked, 0),
                    coalesce(asked_by, ''), coalesce(batch, 0)
             FROM sync_clear WHERE stream = ?1",
        )?
        .query_row([stream], |r| {
            Ok(Clear {
                mark: r.get(0)?,
                declined: r.get(1)?,
                asked: r.get(2)?,
                asked_by: r.get(3)?,
                batch: r.get(4)?,
            })
        })
        .optional()?
        .unwrap_or_default())
}

fn put_clear(tx: &Transaction<'_>, stream: &str, c: &Clear) -> anyhow::Result<()> {
    tx.execute(
        "INSERT OR REPLACE INTO sync_clear (stream, mark, declined, asked, asked_by, batch)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![stream, c.mark, c.declined, c.asked, c.asked_by, c.batch],
    )?;
    Ok(())
}

/// Çizgiyi yükseltir ve sırayı ilerletir (bağlı telefonlar öğrenir). Satırları çağıran siler. Çizginin
/// altındaki silme bildirimleri gereksizdir: o olaylar artık zaten alınmaz.
fn raise_mark(tx: &Transaction<'_>, stream: &str, mark: i64) -> anyhow::Result<()> {
    let mut c = clear_in(tx, stream)?;
    if mark <= c.mark {
        return Ok(());
    }
    c.mark = mark;
    if c.asked <= mark {
        (c.asked, c.asked_by) = (0, String::new());
    }
    put_clear(tx, stream, &c)?;
    tx.execute(
        "DELETE FROM sync_event WHERE stream = ?1 AND deleted = 1 AND added <= ?2",
        params![stream, mark],
    )?;
    tell_mark(tx, mark)
}

/// Sırayı ilerletir: çizgi eşlere yeniden gider.
fn tell_mark(tx: &Transaction<'_>, mark: i64) -> anyhow::Result<()> {
    tx.execute("DELETE FROM sync_event WHERE stream = ?1", [MARK])?;
    tx.execute(
        "INSERT INTO sync_event (stream, added, deleted) VALUES (?1, ?2, 0)",
        params![MARK, mark],
    )?;
    Ok(())
}

/// Kullanıcı bu akışı burada temizliyor (satırlar silinmeden ÖNCE çağrılır). Eşitleme kurulu değilse
/// çizgi yoktur: eşleşmeden önceki bir temizleme eşlere gitmez.
pub(crate) fn note_clear_in(tx: &Transaction<'_>, listens: bool) -> anyhow::Result<()> {
    if !super::capture::ready_in(tx)? {
        return Ok(());
    }
    let Some(me) = self_in(tx)? else {
        return Ok(());
    };
    let stream = if listens { LISTENS } else { PLAYS };
    let now = me.now();
    // Buradaki bütün satırları kapsar: saat o zamandan beri geri çekilmiş olabilir.
    let newest: i64 = tx.query_row(
        "SELECT coalesce(MAX(added), 0) FROM sync_event WHERE stream = ?1",
        [stream],
        |r| r.get(0),
    )?;
    let old = clear_in(tx, stream)?.mark;
    raise_mark(tx, stream, now.max(newest).max(old + 1))
}

/// Saat geri çekildiyse ileride kalmış çizgi ve kayıt anları düzeltilir; yoksa yeni olaylar o zamana
/// kadar hiçbir eşe gidemez, sonraki bir temizleme de eskileri kapsamazdı. Bilgisayarın kabul edeceği
/// kadar ileride olan şimdiye çekilir (bilgisayar da alırken öyle yapar); daha ilerisi olayın kendi
/// zamanına iner, o da ilerideyse "bilinmiyor" (en eski) sayılır. Burada duran satır buradaki çizgiden
/// sonradır.
///
/// Yalnız ortak saatle çağrılır (bilgisayarda ya da bilgisayarın yanıtından sonra): saati geri kalmış bir
/// telefon her kaydı "ileride" görür, çizgisini indirir ve bilgisayarın çizgisi ona yeniden sorulurdu.
/// `slack`: bu cihazın kendi yazdıkları için; bilgisayarda [`OWN_SLACK`], telefonda 0 (bilgisayar da
/// telefondan gelene pay tanımaz). Eşten gelen kayıt [`OWN_SLACK`] içinde olduğu gibi kalır: telefon
/// bilgisayarın çizgisinden bir saniye sonraki olayı indirse o temizlemenin altında kalır ve yalnız
/// telefonda silinirdi.
fn settle_ahead(tx: &Transaction<'_>, now: i64, slack: i64) -> anyhow::Result<()> {
    if now < MIN_SERVER_MS / 1000 {
        return Ok(());
    }
    let limit = now.saturating_add(slack);
    let mut marks = [(0, 0); 2];
    for (stream, mark) in STREAMS.into_iter().zip(&mut marks) {
        let mut c = clear_in(tx, stream)?;
        if c.mark > limit {
            c.mark = now;
            put_clear(tx, stream, &c)?;
            tell_mark(tx, now)?;
        }
        *mark = (c.mark, c.asked);
    }
    let rows: Vec<(i64, Option<String>, bool, i64, i64)> = tx
        .prepare_cached(
            "SELECT e.seq, e.stream, coalesce(e.deleted, 0) != 0,
                    coalesce(CASE e.stream
                        WHEN 'plays' THEN (SELECT at FROM plays WHERE seq = e.local_id)
                        ELSE (SELECT started_at / 1000 FROM listen_events WHERE id = e.local_id)
                    END, 0), e.added
             FROM sync_event e
             WHERE e.added > ?1 AND (e.from_peer IS NULL OR e.added > ?2)",
        )?
        .query_map([limit, now.saturating_add(OWN_SLACK)], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })?
        .collect::<Result<_, _>>()?;
    for (seq, stream, deleted, at, was) in rows {
        let mark = STREAMS
            .into_iter()
            .zip(marks)
            .find(|(s, _)| Some(*s) == stream.as_deref())
            .filter(|_| !deleted);
        let added = match mark {
            Some((_, (mark, asked))) => {
                let near = was <= now.saturating_add(MAX_EVENT_AHEAD);
                // Sorulan çizgiden sonra kaydedilen bir olay "burada da sil" denince gitmez.
                let floor = if near && was > asked {
                    mark.max(asked)
                } else {
                    mark
                };
                (if near {
                    now
                } else {
                    Some(at).filter(|a| *a <= now).unwrap_or(1)
                })
                .max(floor + 1)
            }
            None => now,
        };
        tx.prepare_cached("UPDATE sync_event SET added = ?2 WHERE seq = ?1")?
            .execute([seq, added])?;
    }
    Ok(())
}

/// Eşin çizgisi. Burada satır silmeyecekse hemen alınır, silecekse sorulur. `true`: yeni bir soru.
fn take_mark(
    tx: &Transaction<'_>,
    ctx: &Ctx<'_>,
    peer: &str,
    stream: &str,
    mark: i64,
) -> anyhow::Result<bool> {
    let c = clear_in(tx, stream)?;
    if mark > ctx.now + MAX_EVENT_AHEAD {
        return Ok(false);
    }
    // İleride bir çizgi, o zamana kadar öbür telefonların olaylarını da yutardı.
    let mark = match ctx.role {
        Role::Hub { .. } => mark.min(ctx.now),
        Role::Client { .. } => mark,
    };
    if mark <= c.mark.max(c.declined).max(c.asked) {
        return Ok(false);
    }
    let deletes: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM sync_event
                        WHERE stream = ?1 AND coalesce(deleted, 0) = 0 AND added <= ?2)",
        params![stream, mark],
        |r| r.get(0),
    )?;
    if !deletes {
        raise_mark(tx, stream, mark)?;
        return Ok(false);
    }
    let batch = take_batch(tx)?;
    put_clear(
        tx,
        stream,
        &Clear {
            asked: mark,
            asked_by: peer.to_string(),
            batch,
            ..c
        },
    )?;
    Ok(true)
}

/// Bir eşin yanıt bekleyen soruları kalkar (izni kapandı, cihaz kaldırıldı). Yanıtlanmayan silme
/// "Burada kalsın" sayılır: bildirimler yeniden gelince (yeni eşleşme, sıfırlanan sayaç) sorulmadan
/// uygulanamaz.
pub(crate) fn drop_questions_in(conn: &Connection, peer: &str) -> anyhow::Result<()> {
    conn.execute(
        "UPDATE sync_clear SET asked = 0, asked_by = '' WHERE asked_by = ?1",
        [peer],
    )?;
    conn.execute(
        "INSERT OR REPLACE INTO sync_kept (uid, at)
         SELECT key, seq FROM sync_pending WHERE peer = ?1 AND reason = ?2",
        [peer, PEND_ERASE],
    )?;
    conn.execute(
        "DELETE FROM sync_pending WHERE peer = ?1 AND reason = ?2",
        [peer, PEND_ERASE],
    )?;
    Ok(())
}

// ----- tek satır silme -----

/// Kullanıcı geçmişten bir satırı sildi (satır silindikten SONRA çağrılır): eşlere yalnız olayın özeti
/// gider. Aynı şarkının aynı saniyedeki ikizi duruyorsa bildirim yazılmaz, yoksa o da silinirdi.
pub(crate) fn note_removed_play_in(
    tx: &Transaction<'_>,
    provider: &str,
    id: &str,
    at: i64,
) -> anyhow::Result<()> {
    if !super::capture::ready_in(tx)? {
        return Ok(());
    }
    let Some(me) = self_in(tx)? else {
        return Ok(());
    };
    let Some(key) = to_wire(&who_in(tx, &me)?, provider, id) else {
        return Ok(());
    };
    if find_play(tx, provider, id, at)?.is_none() {
        put_tombstone(tx, &uid_of(PLAYS, &key, at), at, me.now(), None)?;
    }
    Ok(())
}

fn find_play(conn: &Connection, provider: &str, id: &str, at: i64) -> anyhow::Result<Option<i64>> {
    Ok(conn
        .prepare_cached("SELECT seq FROM plays WHERE at = ?1 AND provider = ?2 AND id = ?3")?
        .query_row(params![at, provider, id], |r| r.get(0))
        .optional()?)
}

fn is_removed(conn: &Connection, uid: &str) -> anyhow::Result<bool> {
    Ok(conn
        .prepare_cached("SELECT EXISTS (SELECT 1 FROM sync_event WHERE uid = ?1)")?
        .query_row([uid], |r| r.get(0))?)
}

fn put_tombstone(
    tx: &Transaction<'_>,
    uid: &str,
    at: i64,
    now: i64,
    from: Option<&str>,
) -> anyhow::Result<()> {
    if !is_removed(tx, uid)? {
        tx.prepare_cached(
            "INSERT INTO sync_event (stream, uid, at, added, deleted, from_peer)
             VALUES (?1, ?2, ?3, ?4, 1, ?5)",
        )?
        .execute(params![PLAYS, uid, at, now, from])?;
    }
    Ok(())
}

/// Özetleri verilen çalınma satırları. Satırlar zamanlarıyla (dizinle) bulunur; aynı saniyenin satırları
/// kaç silme isterse istesin bir kez okunur ve özetlenir.
fn plays_with_uids(
    conn: &Connection,
    who: &Who,
    wanted: &[(String, i64)],
) -> anyhow::Result<HashMap<String, Vec<i64>>> {
    let mut by_time: BTreeMap<i64, HashSet<&str>> = BTreeMap::new();
    for (uid, at) in wanted {
        by_time.entry(*at).or_default().insert(uid);
    }
    let mut found: HashMap<String, Vec<i64>> = HashMap::new();
    let mut stmt = conn.prepare_cached("SELECT seq, provider, id FROM plays WHERE at = ?1")?;
    for (at, uids) in by_time {
        let mut rows = stmt.query([at])?;
        while let Some(r) = rows.next()? {
            let (provider, id): (String, String) = (r.get(1)?, r.get(2)?);
            let Some(key) = to_wire(who, &provider, &id) else {
                continue;
            };
            let uid = uid_of(PLAYS, &key, at);
            if uids.contains(uid.as_str()) {
                found.entry(uid).or_default().push(r.get(0)?);
            }
        }
    }
    Ok(found)
}

fn remove_plays(tx: &Transaction<'_>, rows: &[i64]) -> anyhow::Result<()> {
    for seq in rows {
        tx.prepare_cached("DELETE FROM plays WHERE seq = ?1")?
            .execute([seq])?;
    }
    Ok(())
}

// ----- gönderme -----

struct Page {
    events: Vec<Value>,
    next: i64,
    more: bool,
}

/// Zamanı gelen olaylar yeniden sıraya girer.
fn requeue_due(tx: &Transaction<'_>, now: i64) -> anyhow::Result<()> {
    let due: Vec<i64> = tx
        .prepare_cached("SELECT seq FROM sync_event WHERE late = 1 AND at <= ?1 ORDER BY at")?
        .query_map([now + MAX_AHEAD_SECS], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for seq in due {
        tx.prepare_cached(
            "INSERT INTO sync_event (stream, local_id, added, deleted, from_peer)
             SELECT stream, local_id, added, deleted, from_peer FROM sync_event WHERE seq = ?1",
        )?
        .execute([seq])?;
        tx.prepare_cached("DELETE FROM sync_event WHERE seq = ?1")?
            .execute([seq])?;
    }
    Ok(())
}

fn due_waits(conn: &Connection, now: i64) -> anyhow::Result<bool> {
    Ok(conn
        .prepare_cached("SELECT EXISTS (SELECT 1 FROM sync_event WHERE late = 1 AND at <= ?1)")?
        .query_row([now + MAX_AHEAD_SECS], |r| r.get(0))?)
}

/// `since`'ten sonraki olaylar, `budget`'e sığdığı kadar. Eşin kendi getirdikleri gönderilmez (`replay`
/// dışında); zamanı ileride olan bekletilir.
fn collect(
    tx: &Transaction<'_>,
    who: &Who,
    peer: &str,
    stream: &str,
    now: i64,
    (since, replay): (i64, i64),
    budget: &mut usize,
) -> anyhow::Result<Page> {
    let mut page = Page {
        events: Vec::new(),
        next: since,
        more: false,
    };
    let mut late = Vec::new();
    let mut looked = 0;
    {
        let mut stmt = tx.prepare_cached(
            "SELECT seq, coalesce(local_id, 0), CAST(uid AS TEXT), coalesce(at, 0),
                    coalesce(added, 0), coalesce(deleted, 0) != 0,
                    coalesce(from_peer = ?3, 0) AND seq > ?4
             FROM sync_event WHERE stream = ?1 AND seq > ?2 ORDER BY seq",
        )?;
        let mut rows = stmt.query(params![stream, since, peer, replay])?;
        while let Some(r) = rows.next()? {
            if looked >= MAX_SCAN || page.events.len() >= MAX_SYNC_EVENTS {
                page.more = true;
                break;
            }
            looked += 1;
            let seq: i64 = r.get(0)?;
            let (local_id, uid): (i64, Option<String>) = (r.get(1)?, r.get(2)?);
            let (at, added): (i64, i64) = (r.get(3)?, r.get(4)?);
            let (deleted, echo): (bool, bool) = (r.get(5)?, r.get(6)?);
            let event = if echo {
                None
            } else if deleted {
                uid.map(|uid| SyncEvent {
                    at,
                    added: added.min(now),
                    uid: Some(uid),
                    ..Default::default()
                })
            } else if let Some((key, at, value)) = read_live(tx, who, stream, local_id)? {
                if secs(stream, at) > now + MAX_AHEAD_SECS {
                    late.push((seq, secs(stream, at)));
                    None
                } else {
                    Some(SyncEvent {
                        key,
                        at,
                        added,
                        uid: None,
                        value: Some(serde_json::to_value(value)?),
                    })
                }
            } else {
                None
            };
            if let Some(e) = event {
                let v = serde_json::to_value(&e)?;
                let len = v.to_string().len() + 1;
                if len <= MAX_EVENT_BYTES {
                    if len > *budget {
                        page.more = true;
                        break;
                    }
                    *budget -= len;
                    page.events.push(v);
                }
            }
            page.next = seq;
        }
    }
    for (seq, at) in late {
        tx.prepare_cached("UPDATE sync_event SET late = 1, at = ?2 WHERE seq = ?1")?
            .execute([seq, at])?;
    }
    if !page.more {
        page.next = page.next.max(last_event(tx)?);
    }
    Ok(page)
}

// ----- alma -----

#[derive(Debug, Clone, Copy, Default)]
struct Applied {
    changed: bool,
    /// Sorulmadan silinenler.
    erased: i64,
    /// Yeni sorulanlar.
    held: usize,
    /// Saat uymuyor: sayfadan hiçbir şey alınmadı.
    skewed: bool,
}

struct Item {
    provider: String,
    id: String,
    key: String,
    at: i64,
    added: i64,
    value: EventValue,
}

enum Decoded {
    Live(Item),
    Removed { uid: String, at: i64 },
    Ahead,
}

fn decode(ctx: &Ctx<'_>, who: &Who, stream: &str, raw: &Value) -> Option<Decoded> {
    if serde_json::to_string(raw).map_or(usize::MAX, |s| s.len()) > MAX_EVENT_BYTES {
        return None;
    }
    let e: SyncEvent = Deserialize::deserialize(raw).ok()?;
    if e.at < 0 || !(0..=MAX_STAMP).contains(&secs(stream, e.at)) {
        return None;
    }
    if let Some(uid) = e.uid {
        let hash = uid.len() == 64
            && uid
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        return (hash && stream == PLAYS).then_some(Decoded::Removed { uid, at: e.at });
    }
    if !(0..=MAX_STAMP).contains(&e.added) {
        return None;
    }
    let (provider, id) = to_local(ctx, who, &e.key)?;
    let value: EventValue = serde_json::from_value(e.value?).ok()?;
    if value.artists.len() > 64 {
        return None;
    }
    if secs(stream, e.at).max(e.added) > ctx.now + MAX_EVENT_AHEAD {
        return Some(Decoded::Ahead);
    }
    let mut value = value.limited();
    if value.title.is_empty() {
        value.title = text(&id);
    }
    Some(Decoded::Live(Item {
        provider,
        id,
        key: e.key,
        at: e.at,
        added: e.added,
        value,
    }))
}

/// Olayın bu cihazdaki şarkısı. Kapak ve adres hiçbir zaman eşten alınmaz.
fn track_of(conn: &Connection, ctx: &Ctx<'_>, i: &Item) -> anyhow::Result<Track> {
    match &ctx.role {
        Role::Hub { .. } if i.provider == LOCAL_PROVIDER => {
            if let Some(r) = crate::lan::published_track_in(conn, &i.id)? {
                return Ok(r.to_track());
            }
        }
        Role::Client { host } if i.provider == LAN_PROVIDER => {
            if let Some((h, file)) = split_lan_track_id(&i.id)
                && h == host
                && let Some(t) = crate::lan::mirror_track_in(conn, host, file)?
            {
                return Ok(t.to_track(host));
            }
        }
        _ => {}
    }
    let v = &i.value;
    Ok(Track {
        provider: i.provider.clone(),
        id: i.id.clone(),
        title: v.title.clone(),
        artists: v
            .artists
            .iter()
            .map(|a| ArtistRef {
                id: a.id.clone(),
                name: a.name.clone(),
            })
            .collect(),
        album: v.album.as_ref().map(|name| AlbumRef {
            id: v.album_id.clone().unwrap_or_default(),
            name: name.clone(),
        }),
        duration_ms: v.duration_ms,
        thumbnails: if i.provider == "ytmusic" {
            (ctx.env.video_thumbnails)(&i.id)
        } else {
            Vec::new()
        },
        explicit: false,
        view_count: None,
    })
}

/// Olay zaten var: kayıt anlarından büyük olan kalır ve yalnız o zaman öbür eşlere gider.
fn raise_added(
    tx: &Transaction<'_>,
    peer: &str,
    stream: &str,
    local_id: i64,
    added: i64,
) -> anyhow::Result<()> {
    let lower = tx
        .prepare_cached(
            "DELETE FROM sync_event WHERE stream = ?1 AND local_id = ?2 AND coalesce(added, 0) < ?3",
        )?
        .execute(params![stream, local_id, added])?;
    if lower > 0 {
        note_live(tx, peer, stream, local_id, added)?;
    }
    Ok(())
}

fn note_live(
    tx: &Transaction<'_>,
    peer: &str,
    stream: &str,
    local_id: i64,
    added: i64,
) -> anyhow::Result<()> {
    tx.prepare_cached(
        "INSERT INTO sync_event (stream, local_id, added, deleted, from_peer)
         VALUES (?1, ?2, ?3, 0, ?4)",
    )?
    .execute(params![stream, local_id, added, peer])?;
    Ok(())
}

fn add_play(
    tx: &Transaction<'_>,
    ctx: &Ctx<'_>,
    peer: &str,
    i: &Item,
    room: &mut (i64, i64),
) -> anyhow::Result<bool> {
    if let Some(seq) = find_play(tx, &i.provider, &i.id, i.at)? {
        raise_added(tx, peer, PLAYS, seq, i.added)?;
        return Ok(false);
    }
    // Dolu listenin sonundan eski olan zaten budanırdı.
    if is_removed(tx, &uid_of(PLAYS, &i.key, i.at))? || room.0 >= MAX_PLAYS && i.at < room.1 {
        return Ok(false);
    }
    // Atlanan bir otomatik indirme "o zamandan beri çalındı mı" diye sorar; başka cihazdaki eski bir
    // çalınma onu geri getirmez.
    let skipped: Option<i64> = tx
        .prepare_cached(
            "SELECT play_seq FROM auto_download_skipped WHERE provider = ?1 AND track_id = ?2",
        )?
        .query_row([&i.provider, &i.id], |r| r.get(0))
        .optional()?;
    let settled = match skipped {
        None => false,
        Some(at) => tx.query_row(
            "SELECT coalesce(MAX(seq), 0) = ?3 FROM plays WHERE provider = ?1 AND id = ?2",
            params![i.provider, i.id, at],
            |r| r.get(0),
        )?,
    };
    let track = serde_json::to_string(&track_of(tx, ctx, i)?)?;
    let seq: i64 = tx
        .prepare_cached(
            "INSERT INTO plays (provider, id, json, at, taste_off) VALUES (?1, ?2, ?3, ?4, ?5)
             RETURNING seq",
        )?
        .query_row(
            params![i.provider, i.id, track, i.at, i.value.taste_off],
            |r| r.get(0),
        )?;
    if settled {
        tx.execute(
            "UPDATE auto_download_skipped SET play_seq = ?3 WHERE provider = ?1 AND track_id = ?2",
            params![i.provider, i.id, seq],
        )?;
    }
    room.0 += 1;
    note_live(tx, peer, PLAYS, seq, i.added)?;
    Ok(true)
}

/// Bir sayfayı uygular. `erased`: bu eşin son bir günde sorulmadan sildikleri. `peer_mark`: eşin
/// aynı iletideki temizleme çizgisi.
#[allow(clippy::too_many_arguments)]
fn apply(
    tx: &Transaction<'_>,
    ctx: &Ctx<'_>,
    who: &Who,
    peer: &str,
    stream: &str,
    raw: &[Value],
    erased: i64,
    peer_mark: i64,
) -> anyhow::Result<Applied> {
    let mut out = Applied::default();
    let mut live = Vec::new();
    let mut removed = Vec::new();
    for d in raw
        .iter()
        .take(MAX_SYNC_EVENTS)
        .filter_map(|r| decode(ctx, who, stream, r))
    {
        match d {
            Decoded::Ahead => {
                out.skewed = true;
                return Ok(out);
            }
            Decoded::Live(mut i) => {
                if matches!(ctx.role, Role::Hub { .. }) && i.added > ctx.now {
                    // Eşin çizgisi de aynı şekilde geri çekilir; ondan sonraki olay sonrası kalır.
                    let after = i.added > peer_mark;
                    i.added = if after {
                        ctx.now.max(peer_mark.min(ctx.now) + 1)
                    } else {
                        ctx.now
                    };
                }
                live.push(i);
            }
            Decoded::Removed { uid, at } => removed.push((uid, at)),
        }
    }
    if live.is_empty() && removed.is_empty() {
        return Ok(out);
    }
    let mark = clear_in(tx, stream)?.mark;
    live.retain(|i| i.added > mark);
    applying(tx, true)?;
    if !live.is_empty() && stream == PLAYS {
        let mut room = tx.query_row(
            "SELECT (SELECT COUNT(*) FROM plays), coalesce((SELECT MIN(at) FROM plays), 0)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        for i in &live {
            out.changed |= add_play(tx, ctx, peer, i, &mut room)?;
        }
        crate::history::prune_plays_in(tx)?;
    } else if !live.is_empty() {
        let listens = live.iter().map(|i| {
            let v = &i.value;
            let event = ListenEvent {
                provider: i.provider.clone(),
                track_id: i.id.clone(),
                title: v.title.clone(),
                artists: v.artists.clone(),
                album_id: v.album_id.clone(),
                album_name: v.album.clone(),
                duration_ms: v.duration_ms,
                listened_ms: v.listened_ms.unwrap_or(0),
                started_at_ms: i.at,
                ended_reason: v.reason.unwrap_or(EndedReason::Stopped),
                utc_offset_min: v.offset.unwrap_or(0),
            };
            (event, v.taste_off, i.added)
        });
        out.changed = crate::listening::merge_listens_in(
            tx,
            listens,
            ctx.now.saturating_mul(1000),
            |id, new, added| {
                if new {
                    note_live(tx, peer, LISTENS, id, added)
                } else {
                    raise_added(tx, peer, LISTENS, id, added)
                }
            },
        )?;
    }
    take_removed(tx, ctx, who, peer, &removed, erased, &mut out)?;
    applying(tx, false)?;
    Ok(out)
}

fn take_removed(
    tx: &Transaction<'_>,
    ctx: &Ctx<'_>,
    who: &Who,
    peer: &str,
    removed: &[(String, i64)],
    erased: i64,
    out: &mut Applied,
) -> anyhow::Result<()> {
    if removed.is_empty() {
        return Ok(());
    }
    let mut hits = plays_with_uids(tx, who, removed)?;
    // "Burada kalsın" denenler ve yanıtı hâlâ beklenenler: aynı bildirim yeniden gelince (yanıt
    // kaybolmuş, sayaç sıfırlanmış olabilir) sorulmadan uygulanmaz.
    let mut settled = HashSet::new();
    for uid in hits.keys() {
        let known: bool = tx
            .prepare_cached(
                "SELECT EXISTS (SELECT 1 FROM sync_kept WHERE uid = ?1)
                     OR EXISTS (SELECT 1 FROM sync_pending
                                WHERE peer = ?2 AND reason = ?3 AND kind = ?4 AND key = ?1)",
            )?
            .query_row([uid.as_str(), peer, PEND_ERASE, PLAYS], |r| r.get(0))?;
        if known {
            settled.insert(uid.clone());
        }
    }
    hits.retain(|uid, _| !settled.contains(uid));
    let would = hits.len();
    let ask = erased + i64::try_from(would)? > i64::try_from(BRAKE_LIMIT)?;
    let batch = if ask && would > 0 { take_batch(tx)? } else { 0 };
    for (uid, at) in removed {
        if settled.contains(uid) {
            continue;
        }
        let rows = hits.remove(uid).unwrap_or_default();
        if ask && !rows.is_empty() {
            let new = tx
                .prepare_cached(
                    "INSERT INTO sync_pending (peer, reason, kind, key, seq, at, batch)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) ON CONFLICT DO NOTHING",
                )?
                .execute(params![
                    peer,
                    PEND_ERASE,
                    PLAYS,
                    uid,
                    at,
                    wall_ms() / 1000,
                    batch
                ])?;
            out.held += new;
            continue;
        }
        if !rows.is_empty() {
            remove_plays(tx, &rows)?;
            out.erased += 1;
            out.changed = true;
        }
        put_tombstone(tx, uid, *at, ctx.now, Some(peer))?;
    }
    trim_notices(tx, peer)
}

/// Bir eşin silme bildirimleri geçmişin boyunu aşarsa en eskileri unutulur, yenisi her zaman kalır:
/// yoksa az önce silinen bir satırı uzakta kalmış başka bir cihaz geri getirirdi.
fn trim_notices(tx: &Transaction<'_>, peer: &str) -> anyhow::Result<()> {
    tx.prepare_cached(
        "DELETE FROM sync_event WHERE seq IN
           (SELECT seq FROM sync_event WHERE uid IS NOT NULL AND from_peer = ?1
            ORDER BY seq DESC LIMIT -1 OFFSET ?2)",
    )?
    .execute(params![peer, MAX_PLAYS])?;
    Ok(())
}

fn count_erased(s: &mut StreamRow, erased: i64, now: i64) {
    if !(0..ERASE_WINDOW_SECS).contains(&(now - s.erased_at)) {
        (s.erased, s.erased_at) = (0, now);
    }
    s.erased += erased;
}

fn erased_lately(s: &StreamRow, now: i64) -> i64 {
    if (0..ERASE_WINDOW_SECS).contains(&(now - s.erased_at)) {
        s.erased
    } else {
        0
    }
}

// ----- tur -----

/// Bir turun olay kısmında yapılanlar.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Done {
    pub changed: bool,
    /// Kullanıcıya yeni sorulan silmeler (bir temizleme bir sayılır).
    pub held: usize,
    /// Telefonda: hemen yeni istek.
    pub again: bool,
    pub skewed: bool,
    pub erased: i64,
    /// Telefonda: gönderilenler alındı, yeni bir sayfa okundu ya da bir şey uygulandı.
    pub moved: bool,
}

/// Kayıtlardan kalan yer.
pub(super) fn budget_left(records: &[Value]) -> usize {
    let used: usize = records.iter().map(|v| v.to_string().len() + 1).sum();
    RECORDS_BUDGET.saturating_sub(used)
}

/// Bilgisayar tarafı. `allowed`: izin, çağıranın aynı işlemde okuduğu.
pub(super) fn hub_answer(
    tx: &Transaction<'_>,
    ctx: &Ctx<'_>,
    me: &SelfRow,
    device: &str,
    asks: &[StreamAsk],
    allowed: bool,
    mut budget: usize,
) -> anyhow::Result<(Vec<StreamAnswer>, Done)> {
    let mut done = Done::default();
    let mut answers: Vec<StreamAnswer> = Vec::new();
    if asks.is_empty() {
        return Ok((answers, done));
    }
    let who = who_in(tx, me)?;
    let active = if allowed { active_in(tx)? } else { Vec::new() };
    if allowed {
        settle_ahead(tx, ctx.now, OWN_SLACK)?;
        requeue_due(tx, ctx.now)?;
    }
    for ask in asks.iter().take(STREAMS.len()) {
        let Some(name) = STREAMS.into_iter().find(|s| *s == ask.name) else {
            continue;
        };
        if answers.iter().any(|a| a.name == name) {
            continue;
        }
        let mut answer = StreamAnswer {
            name: name.to_string(),
            next: ask.since,
            ..Default::default()
        };
        if !active.contains(&name) {
            answer.off = true;
            answers.push(answer);
            continue;
        }
        let known = stream_in(tx, device, name)?;
        let last = last_event(tx)?;
        let fresh = ask.since == 0 && ask.pushed == 0;
        let fits = known.as_ref().is_some_and(|s| {
            (0..=s.pushed).contains(&ask.since) && (0..=s.pulled).contains(&ask.pushed)
        });
        if !fresh && !fits {
            put_stream(
                tx,
                device,
                name,
                &StreamRow::restarted(known.as_ref(), last),
            )?;
            answer.reset = true;
            answers.push(answer);
            continue;
        }
        let mut s = match known {
            Some(s) if !fresh => s,
            old => StreamRow::restarted(old.as_ref(), last),
        };
        if ask.since < s.pushed {
            s.replay = s.replay.max(s.pushed);
        }
        let applied = apply(
            tx,
            ctx,
            &who,
            device,
            name,
            &ask.events,
            erased_lately(&s, ctx.now),
            ask.mark,
        )?;
        answer.skewed = applied.skewed;
        if !applied.skewed {
            s.pulled = s.pulled.max(ask.upto);
        }
        count_erased(&mut s, applied.erased, ctx.now);
        done.changed |= applied.changed;
        done.erased += applied.erased;
        done.held += applied.held + usize::from(take_mark(tx, ctx, device, name, ask.mark)?);
        let page = collect(
            tx,
            &who,
            device,
            name,
            ctx.now,
            (ask.since, s.replay),
            &mut budget,
        )?;
        s.pushed = s.pushed.max(page.next);
        put_stream(tx, device, name, &s)?;
        answer.next = page.next;
        answer.more = page.more;
        answer.events = page.events;
        answer.mark = clear_in(tx, name)?.mark;
        answers.push(answer);
    }
    let last = if allowed { last_event(tx)? } else { -1 };
    for a in &mut answers {
        a.last = last;
    }
    Ok((answers, done))
}

/// Bir akışın isteği ve istek kurulurken `sync_stream`'in durumu.
pub(super) struct Asked {
    pub ask: StreamAsk,
    pushed: i64,
    seen: i64,
}

/// Telefonun isteğinin olay kısmı. İzin (bu telefonda) işlemin içinde okunur. Bilgisayar bu turda "evet"
/// demeden hiçbir olay ve temizleme çizgisi konmaz: bilinmeyen izin kapalı sayılır.
pub(super) fn client_ask(
    tx: &Transaction<'_>,
    ctx: &Ctx<'_>,
    me: &SelfRow,
    host: &str,
    mut budget: usize,
) -> anyhow::Result<Vec<Asked>> {
    if !host_allows(tx, host)? {
        return Ok(Vec::new());
    }
    requeue_due(tx, ctx.now)?;
    let who = who_in(tx, me)?;
    let mut out = Vec::new();
    for name in active_in(tx)? {
        let s = match stream_in(tx, host, name)? {
            Some(s) => s,
            None => {
                let s = StreamRow {
                    refused: true,
                    seen: SEEN_UNKNOWN,
                    ..StreamRow::restarted(None, last_event(tx)?)
                };
                put_stream(tx, host, name, &s)?;
                s
            }
        };
        let mut ask = StreamAsk {
            name: name.to_string(),
            since: s.pulled,
            pushed: s.acked,
            upto: s.pushed.max(s.acked),
            mark: 0,
            events: Vec::new(),
        };
        if !s.refused {
            ask.mark = clear_in(tx, name)?.mark;
            let page = collect(
                tx,
                &who,
                host,
                name,
                ctx.now,
                (s.pushed, s.replay),
                &mut budget,
            )?;
            ask.upto = page.next.max(s.acked);
            ask.events = page.events;
        }
        out.push(Asked {
            ask,
            pushed: s.pushed,
            seen: s.seen,
        });
    }
    Ok(out)
}

/// Bu telefondan gönderilecek bir olay ya da çizgi var mı.
fn waits(conn: &Connection, host: &str, name: &str, s: &StreamRow) -> anyhow::Result<bool> {
    Ok(conn
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM sync_event WHERE stream = ?1 AND seq > ?2
                              AND coalesce(late, 0) = 0
                              AND (from_peer IS NOT ?3 OR seq <= ?4))
                 OR EXISTS (SELECT 1 FROM sync_event WHERE stream = ?5 AND seq > ?2)",
        )?
        .query_row(params![name, s.pushed, host, s.replay, MARK], |r| r.get(0))?)
}

/// Bilgisayarın yanıtının olay kısmı. İzin burada da yeniden okunur: istek yoldayken kapatıldıysa gelen
/// hiçbir olay yazılmaz.
pub(super) fn client_take(
    tx: &Transaction<'_>,
    ctx: &Ctx<'_>,
    me: &SelfRow,
    host: &str,
    asked: &[Asked],
    answers: &[StreamAnswer],
    (clock_moved, server_now): (bool, i64),
) -> anyhow::Result<Done> {
    let mut done = Done::default();
    if asked.is_empty() || !host_allows(tx, host)? {
        return Ok(done);
    }
    // Saat bu yanıtla düzelmiş olabilir. Bilgisayarın bu istekte kullandığı an: o da kendi tarafında
    // aynı ana çekti.
    settle_ahead(tx, server_now, 0)?;
    let who = who_in(tx, me)?;
    let active = active_in(tx)?;
    for Asked { ask, pushed, seen } in asked {
        let Some(name) = active.iter().copied().find(|s| *s == ask.name) else {
            continue;
        };
        let Some(mut s) = stream_in(tx, host, name)?
            .filter(|s| s.pushed == *pushed && s.pulled == ask.since && s.acked == ask.pushed)
        else {
            continue;
        };
        if s.seen == SEEN_OFF && *seen != SEEN_OFF {
            // İzin istek yoldayken geri alındı: bu eski "evet" yeni bir gönderim başlatmaz.
            continue;
        }
        let Some(a) = answers.iter().find(|a| a.name == name && !a.off) else {
            // Bilgisayar yeniden izin verince sırası bundan farklı görünür ve yeniden sorulur.
            s.refused = true;
            s.seen = answers
                .iter()
                .find(|a| a.name == name)
                .map_or(SEEN_OFF, |a| a.last);
            put_stream(tx, host, name, &s)?;
            continue;
        };
        s.refused = false;
        if a.reset {
            // Baştan isteyen bir telefona yeniden "baştan" denmez.
            if ask.since != 0 || ask.pushed != 0 {
                let s = StreamRow {
                    seen: SEEN_UNKNOWN,
                    ..StreamRow::restarted(Some(&s), last_event(tx)?)
                };
                put_stream(tx, host, name, &s)?;
                done.again = true;
            }
            continue;
        }
        let stuck = a.more && a.next == ask.since;
        if a.next < ask.since || stuck || a.events.len() > MAX_SYNC_EVENTS {
            anyhow::bail!("eşitleme yanıtı geçersiz");
        }
        if a.skewed {
            done.skewed = true;
            done.again |= clock_moved;
        } else {
            (s.pushed, s.acked) = (ask.upto, ask.upto);
            done.moved |= ask.upto > ask.pushed && !ask.events.is_empty();
        }
        let applied = apply(
            tx,
            ctx,
            &who,
            host,
            name,
            &a.events,
            erased_lately(&s, ctx.now),
            a.mark,
        )?;
        count_erased(&mut s, applied.erased, ctx.now);
        done.changed |= applied.changed;
        done.moved |= applied.changed;
        done.held += applied.held + usize::from(take_mark(tx, ctx, host, name, a.mark)?);
        if applied.skewed {
            done.skewed = true;
        } else {
            // Boş sayfalarla ilerleyen bir imleç ilerleme değildir: bilgisayar onu sonsuza dek artırabilir.
            done.moved |= a.next > ask.since && !a.events.is_empty();
            s.pulled = a.next;
            if a.more {
                done.again = true;
            }
        }
        s.seen = a.last;
        // İzin sorulurken çizgi gönderilmedi. Bilgisayar onu bilmiyorsa bir istek daha: izin kapatılıp
        // açıldıysa oradaki soru düşmüştür ve yeniden sorulmalıdır.
        done.again |= ask.mark == 0 && clear_in(tx, name)?.mark > a.mark;
        if !a.skewed {
            if waits(tx, host, name, &s)? {
                done.again = true;
            } else {
                // Az önce alınanların üstünden geçilir; bir daha bakılmaz.
                s.pushed = last_event(tx)?;
            }
        }
        put_stream(tx, host, name, &s)?;
    }
    Ok(done)
}

// ----- kurulum ve bakım -----

/// Tetikleyiciler yeni kurulduysa var olan satırlara kayıt açar: önce en yeniler gider.
pub(super) fn install_in(tx: &Transaction<'_>, now: i64) -> anyhow::Result<()> {
    let have: i64 = tx.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger'
           AND (name GLOB 'sync1_plays_*' OR name GLOB 'sync1_listens_*')",
        [],
        |r| r.get(0),
    )?;
    if usize::try_from(have)? >= TRIGGERS.matches("CREATE TRIGGER").count() {
        return Ok(());
    }
    tx.execute_batch(TRIGGERS)?;
    for (stream, table, id, at) in [
        (PLAYS, "plays", "seq", "l.at"),
        (LISTENS, "listen_events", "id", "l.started_at / 1000"),
    ] {
        tx.execute(
            &format!(
                "DELETE FROM sync_event WHERE stream = ?1 AND coalesce(deleted, 0) = 0
                   AND local_id NOT IN (SELECT {id} FROM {table})"
            ),
            [stream],
        )?;
        tx.execute(
            &format!(
                "INSERT INTO sync_event (stream, local_id, added, deleted)
                 SELECT ?1, l.{id}, max(min({at}, ?2), ?3), 0 FROM {table} l
                 WHERE NOT EXISTS (SELECT 1 FROM sync_event e
                                   WHERE e.stream = ?1 AND e.local_id = l.{id})
                 ORDER BY {at} DESC, l.{id} DESC"
            ),
            params![stream, now, clear_in(tx, stream)?.mark + 1],
        )?;
    }
    Ok(())
}

/// Silme bildirimleri eş başına (ve bu cihazınkiler) en çok geçmişin boyu kadar tutulur; artık eşleşmemiş
/// cihazlarınkiler birlikte sınırlıdır.
pub(super) fn tidy_in(conn: &Connection) -> anyhow::Result<()> {
    conn.execute(
        "DELETE FROM sync_event WHERE seq IN
           (SELECT seq FROM (SELECT seq, row_number() OVER
                                (PARTITION BY CASE
                                    WHEN from_peer IS NULL
                                      OR from_peer IN (SELECT host_id FROM lan_hosts)
                                      OR from_peer IN (SELECT device_id FROM lan_devices
                                                       WHERE state = 'active')
                                    THEN from_peer ELSE '' END
                                 ORDER BY seq DESC) AS n
                             FROM sync_event WHERE uid IS NOT NULL)
            WHERE n > ?1)",
        [MAX_PLAYS],
    )?;
    // "Burada kalsın" satır burada durdukça geçerlidir; duran satırlar zaten sınırlıdır.
    conn.execute(
        "DELETE FROM sync_kept WHERE NOT EXISTS (SELECT 1 FROM plays WHERE at = sync_kept.at)",
        [],
    )?;
    conn.execute(
        "DELETE FROM sync_kept WHERE rowid IN
           (SELECT rowid FROM sync_kept ORDER BY rowid DESC LIMIT -1 OFFSET ?1)",
        [2 * MAX_PLAYS],
    )?;
    Ok(())
}

// ----- arayüz -----

/// [`super::SyncStatus`]'un olaylarla ilgili kısmı.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EventStatus {
    /// Bu cihazdaki izin açık (telefonda bu ev, bilgisayarda bu cihaz).
    pub on: bool,
    /// Bilgisayar geçmişi vermiyor (izni kapalı ya da eski sürüm). Yalnız istatistiği kapalıysa `false`.
    pub refused: bool,
    /// Telefonda henüz gitmemiş olaylar.
    pub waiting: usize,
    /// Karşı taraf geçmişi / istatistikleri temizledi; burada da silinsin mi. Yanıt `clear_id` taşır.
    pub clear_history: bool,
    pub clear_stats: bool,
    pub clear_id: i64,
    /// Onay bekleyen tek tek silmeler.
    pub erase: usize,
    pub erase_id: i64,
}

pub(super) fn status_in(conn: &Connection, peer: &str) -> anyhow::Result<EventStatus> {
    let mut st = EventStatus {
        on: conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM lan_hosts WHERE host_id = ?1 AND allow_sync = 1)
                 OR EXISTS (SELECT 1 FROM lan_devices WHERE device_id = ?1 AND state = 'active'
                              AND allow_sync = 1)",
            [peer],
            |r| r.get(0),
        )?,
        ..Default::default()
    };
    if host_allows(conn, peer)? {
        for name in active_in(conn)? {
            let s = stream_in(conn, peer, name)?.unwrap_or_default();
            if s.refused && s.seen != SEEN_UNKNOWN {
                st.refused |= name == PLAYS;
                continue;
            }
            let n: i64 = conn.query_row(
                "SELECT COUNT(*) FROM sync_event WHERE stream = ?1 AND seq > ?2
                   AND (from_peer IS NOT ?3 OR seq <= ?4)",
                params![name, s.pushed, peer, s.replay],
                |r| r.get(0),
            )?;
            st.waiting += usize::try_from(n)?;
        }
    }
    for (stream, flag) in [
        (PLAYS, &mut st.clear_history),
        (LISTENS, &mut st.clear_stats),
    ] {
        let c = clear_in(conn, stream)?;
        if c.asked > 0 && c.asked_by == peer {
            *flag = true;
            st.clear_id = st.clear_id.max(c.batch);
        }
    }
    let (n, id): (i64, i64) = conn.query_row(
        "SELECT COUNT(*), coalesce(MAX(batch), 0) FROM sync_pending p
         WHERE peer = ?1 AND reason = ?2 AND EXISTS (SELECT 1 FROM plays WHERE at = p.seq)",
        [peer, PEND_ERASE],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    (st.erase, st.erase_id) = (usize::try_from(n)?, id);
    Ok(st)
}

impl Store {
    /// Bilgisayarın olay sırası; geçmiş izni olmayan cihaza `None`.
    pub fn sync_events_seq_for(&self, device_id: &str) -> Option<i64> {
        let conn = self.conn();
        let may: bool = conn
            .query_row(
                "SELECT allow_sync != 0 FROM lan_devices WHERE device_id = ?1 AND state = 'active'",
                [device_id],
                |r| r.get(0),
            )
            .ok()?;
        may.then(|| last_event(&conn).ok()).flatten()
    }

    /// Bilgisayarın olay sırası `hub_seq`; bu telefonun okuyacağı var mı.
    pub fn sync_events_behind(&self, host: &str, hub_seq: i64) -> bool {
        let conn = self.conn();
        let behind = || -> anyhow::Result<bool> {
            if !host_allows(&conn, host)? {
                return Ok(false);
            }
            for name in active_in(&conn)? {
                if stream_in(&conn, host, name)?.is_none_or(|s| s.seen != hub_seq) {
                    return Ok(true);
                }
            }
            Ok(false)
        };
        behind().unwrap_or(false)
    }

    /// Yeni bir tur başlıyor: bilgisayarın geçen turdaki "evet"i bu arada geri alınmış olabilir, bu yüzden
    /// ilk istek olaysız gider.
    pub fn sync_events_unsure(&self, host: &str) -> anyhow::Result<()> {
        self.conn().execute(
            "UPDATE sync_stream SET refused = 1, seen = ?2 WHERE peer = ?1",
            params![host, SEEN_UNKNOWN],
        )?;
        Ok(())
    }

    /// Bilgisayar geçmişini bu telefonla paylaşmadığını bildirdi (olay sırası gelmedi): süren tur da başka
    /// olay göndermez. Yeniden açılınca kaldığı yerden sürer.
    pub fn sync_events_off(&self, host: &str) -> anyhow::Result<()> {
        let conn = self.conn();
        let news: bool = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM sync_stream
                            WHERE peer = ?1 AND (refused IS NOT 1 OR seen IS NOT ?2))",
            params![host, SEEN_OFF],
            |r| r.get(0),
        )?;
        if news {
            conn.execute(
                "UPDATE sync_stream SET refused = 1, seen = ?2 WHERE peer = ?1",
                params![host, SEEN_OFF],
            )?;
        }
        Ok(())
    }

    /// Bu telefonda gönderilmemiş bir olay ya da temizleme var mı. Ağ gerektirmez.
    pub fn sync_events_dirty(&self, host: &str) -> bool {
        let conn = self.conn();
        let dirty = || -> anyhow::Result<bool> {
            if !host_allows(&conn, host)? {
                return Ok(false);
            }
            for name in active_in(&conn)? {
                match stream_in(&conn, host, name)? {
                    Some(s) if s.seen == SEEN_UNKNOWN => return Ok(true),
                    Some(s) if s.refused || !waits(&conn, host, name, &s)? => {}
                    _ => return Ok(true),
                }
            }
            let now = self_in(&conn)?.map_or(0, |me| me.now());
            due_waits(&conn, now)
        };
        dirty().unwrap_or(false)
    }

    /// Karşı tarafın temizlemesinin yanıtı. `upto`: gösterilen sorunun kimliği
    /// (`EventStatus::clear_id`). `apply`: burada da silinir ve geri alınamaz; değilse burada kalır.
    /// Yanıtlanan akış sayısını döndürür.
    pub fn sync_answer_clear(&self, peer: &str, upto: i64, apply: bool) -> anyhow::Result<usize> {
        let mut n = 0;
        for stream in STREAMS {
            let wanted = |conn: &Connection| -> anyhow::Result<Option<Clear>> {
                let c = clear_in(conn, stream)?;
                Ok((c.asked > 0 && c.asked_by == peer && c.batch <= upto).then_some(c))
            };
            if !apply {
                let mut conn = self.conn();
                let tx =
                    conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                if let Some(mut c) = wanted(&tx)? {
                    c.declined = c.asked;
                    (c.asked, c.asked_by) = (0, String::new());
                    put_clear(&tx, stream, &c)?;
                    n += 1;
                }
                tx.commit()?;
                continue;
            }
            if wanted(&self.conn())?.is_none() {
                continue;
            }
            let answered = self.erase_securely(|tx| {
                let Some(c) = wanted(tx)? else {
                    return Ok(false);
                };
                if stream == PLAYS {
                    let offset = self_in(tx)?.map_or(0, |me| me.offset_ms);
                    let at_ms = c.asked.saturating_mul(1000).saturating_sub(offset);
                    crate::history::erase_plays_in(tx, Some(c.asked), at_ms)?;
                } else {
                    crate::listening::erase_listens_in(tx, Some(c.asked))?;
                }
                raise_mark(tx, stream, c.asked)?;
                Ok(true)
            })?;
            n += usize::from(answered);
        }
        if apply && n > 0 {
            self.invalidate_taste();
        }
        Ok(n)
    }

    /// Onay bekleyen tek tek silmelerin yanıtı. `upto`: `EventStatus::erase_id`.
    pub fn sync_answer_erase(&self, peer: &str, upto: i64, apply: bool) -> anyhow::Result<usize> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let Some(me) = self_in(&tx)? else {
            return Ok(0);
        };
        let rows: Vec<(String, i64)> = tx
            .prepare(
                "SELECT key, seq FROM sync_pending
                 WHERE peer = ?1 AND reason = ?2 AND coalesce(batch, 0) <= ?3",
            )?
            .query_map(params![peer, PEND_ERASE, upto], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?
            .collect::<Result<_, _>>()?;
        let who = who_in(&tx, &me)?;
        let hits = if apply {
            plays_with_uids(&tx, &who, &rows)?
        } else {
            HashMap::new()
        };
        for (uid, at) in &rows {
            if apply {
                remove_plays(&tx, hits.get(uid).map_or(&[], Vec::as_slice))?;
                put_tombstone(&tx, uid, *at, me.now(), Some(peer))?;
                tx.execute("DELETE FROM sync_kept WHERE uid = ?1", [uid])?;
            } else {
                tx.execute(
                    "INSERT OR REPLACE INTO sync_kept (uid, at) VALUES (?1, ?2)",
                    params![uid, at],
                )?;
            }
            tx.execute(
                "DELETE FROM sync_pending WHERE peer = ?1 AND reason = ?2 AND key = ?3",
                [peer, PEND_ERASE, uid],
            )?;
        }
        if apply {
            trim_notices(&tx, peer)?;
        }
        tx.commit()?;
        drop(conn);
        if apply && !rows.is_empty() {
            self.invalidate_taste();
        }
        Ok(rows.len())
    }
}
