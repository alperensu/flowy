//! Ana sayfa kişiselleştirmesi için yerel veriler: son dönemin en çok dinlenen sanatçıları
//! (yalnız bu cihazdaki geçmiş) ve kullanıcının ana sayfada gizlediği sanatçılar.

use std::collections::{HashMap, HashSet};

use rusqlite::{OptionalExtension, params};

use crate::Store;
use crate::library::track_from_json;
use crate::listening::artists_from_json;
use crate::taste::normalize_name;

const MS_PER_DAY: i64 = 86_400_000;
/// Yakınlık ağırlığının yarı ömrü (gün).
const RECENCY_HALF_LIFE_DAYS: f64 = 30.0;
/// Bir hesaplamada okunan en çok kayıt.
const MAX_ROWS_READ: i64 = 20_000;
/// Bir dinlemede sayılan en çok sanatçı (ilki tam, diğerleri yarım ağırlık).
const MAX_ARTISTS_PER_LISTEN: usize = 3;
/// Gizlenen sanatçı sınırı (ayarlar listesi ve süzgeç küçük kalsın).
pub const HIDDEN_ARTISTS_CAP: usize = 500;
/// Saklanan sanatçı adı ve kimliği bu kadar karakterle sınırlı.
const MAX_TEXT_CHARS: usize = 200;
/// "Dinleme geçmişini temizle" anı (Unix ms). Ana sayfa zevk profili bundan önceki
/// dinlemeleri kullanmaz; istatistikler (ayrı ayar) silinmez.
pub const HISTORY_CLEARED_AT_KEY: &str = "home.history_cleared_at";

/// Son dönemde çok dinlenen sanatçı.
#[derive(Debug, Clone, PartialEq)]
pub struct TopArtist {
    pub id: Option<String>,
    pub name: String,
    /// Dinleme sayısı, yakınlıkla ağırlıklı (yalnız sıralama için).
    pub score: f64,
}

/// YouTube'un otomatik kanallarının ad eki; sanatçı adı değildir.
const TOPIC_SUFFIX: &str = " - Topic";

/// Ana sayfada gizlenmiş sanatçı.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HiddenArtist {
    /// `id:<kimlik>` ya da `name:<normalleştirilmiş ad>` (bkz. [`hidden_artist_key`]).
    pub key: String,
    pub id: Option<String>,
    pub name: String,
    pub hidden_at: i64,
}

fn cap(s: &str) -> String {
    s.chars().take(MAX_TEXT_CHARS).collect()
}

/// Otomatik kanal ekini iki tarafta da çıkararak sanatçı adlarını eşleştirir.
pub fn artist_match_name(name: &str) -> String {
    let name = name.trim();
    normalize_name(name.strip_suffix(TOPIC_SUFFIX).unwrap_or(name))
}

/// Sanatçının ana sayfa kimliği: kimlik varsa `id:`, yoksa normalleştirilmiş ad.
pub fn hidden_artist_key(id: Option<&str>, name: &str) -> Option<String> {
    match id.map(str::trim).filter(|i| !i.is_empty()) {
        Some(i) => Some(format!("id:{}", cap(i))),
        None => {
            let n = normalize_name(&cap(name));
            (!n.is_empty()).then(|| format!("name:{n}"))
        }
    }
}

fn recency(age_ms: i64) -> f64 {
    let days = age_ms.max(0) as f64 / MS_PER_DAY as f64;
    0.5f64.powf(days / RECENCY_HALF_LIFE_DAYS)
}

type Ranked = (f64, Option<String>, String, usize);

#[derive(Default)]
struct Ranker {
    /// anahtar → (puan, kimlik, görünen ad, ilk görülme sırası)
    by_key: HashMap<String, Ranked>,
}

impl Ranker {
    fn add(&mut self, artists: &[(Option<String>, String)], age_ms: i64) {
        // Sayım baskın, yakınlık eşitliği bozar: her dinleme 1..2 arası değer.
        let w = 1.0 + recency(age_ms);
        for (i, (id, name)) in artists.iter().take(MAX_ARTISTS_PER_LISTEN).enumerate() {
            let Some(key) = hidden_artist_key(id.as_deref(), name) else {
                continue;
            };
            let share = if i == 0 { w } else { w * 0.5 };
            let order = self.by_key.len();
            let e = self.by_key.entry(key).or_insert_with(|| {
                (
                    0.0,
                    id.as_deref().filter(|i| !i.trim().is_empty()).map(cap),
                    cap(name.trim()),
                    order,
                )
            });
            e.0 += share;
            if e.2.is_empty() && !name.trim().is_empty() {
                e.2 = cap(name.trim());
            }
        }
    }

    fn finish(self, limit: usize) -> Vec<TopArtist> {
        // Kimliksiz kayıtlar aynı adlı kimlikli kayda katılır.
        let mut id_by_name: HashMap<String, (usize, String)> = HashMap::new();
        for (k, (_, id, name, order)) in &self.by_key {
            if id.is_some() {
                let e = id_by_name
                    .entry(normalize_name(name))
                    .or_insert_with(|| (*order, k.clone()));
                if *order < e.0 {
                    *e = (*order, k.clone());
                }
            }
        }
        let mut by_key = self.by_key;
        let mut name_keys: Vec<String> = by_key
            .keys()
            .filter(|k| k.starts_with("name:"))
            .cloned()
            .collect();
        name_keys.sort();
        for k in name_keys {
            if let Some((_, target)) = id_by_name.get(&k["name:".len()..]).cloned()
                && let Some((score, ..)) = by_key.remove(&k)
                && let Some(t) = by_key.get_mut(&target)
            {
                t.0 += score;
            }
        }
        let mut v: Vec<Ranked> = by_key
            .into_values()
            .filter(|(_, _, name, _)| !name.is_empty())
            .collect();
        v.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.3.cmp(&b.3)));
        v.truncate(limit);
        v.into_iter()
            .map(|(score, id, name, _)| TopArtist { id, name, score })
            .collect()
    }
}

fn hidden_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<HiddenArtist> {
    Ok(HiddenArtist {
        key: r.get(0)?,
        id: r.get(1)?,
        name: r.get(2)?,
        hidden_at: r.get(3)?,
    })
}

impl Store {
    /// Son `days` günün en çok dinlenen `limit` sanatçısı (sayım + yakınlık). Önce ayrıntılı
    /// dinleme günlüğü (`listen_events`, yalnız sayılan dinlemeler); istatistikler kapalıysa
    /// ya da günlük bu aralıkta boşsa "Son çalınanlar" geçmişi (`plays`) kullanılır.
    pub fn home_top_artists(
        &self,
        now_ms: i64,
        days: i64,
        limit: usize,
    ) -> anyhow::Result<Vec<TopArtist>> {
        let cleared_ms: i64 = self.get(HISTORY_CLEARED_AT_KEY).unwrap_or(0);
        let since_ms = now_ms
            .saturating_sub(days.saturating_mul(MS_PER_DAY))
            .max(cleared_ms);
        let events: Vec<(String, i64)> = {
            let conn = self.conn();
            let mut stmt = conn.prepare(
                "SELECT artists_json, started_at FROM listen_events
                 WHERE counted = 1 AND taste_off = 0 AND started_at >= ?1
                 ORDER BY started_at DESC LIMIT ?2",
            )?;
            stmt.query_map(params![since_ms, MAX_ROWS_READ], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?
            .collect::<Result<_, _>>()?
        };
        let mut rank = Ranker::default();
        if !events.is_empty() {
            for (json, at) in events {
                let artists: Vec<(Option<String>, String)> = artists_from_json(&json)
                    .into_iter()
                    .map(|a| (a.id, a.name))
                    .collect();
                rank.add(&artists, now_ms.saturating_sub(at));
            }
            return Ok(rank.finish(limit));
        }
        let plays: Vec<(String, i64)> = {
            let conn = self.conn();
            let mut stmt = conn.prepare(
                "SELECT json, at FROM plays WHERE at >= ?1 AND taste_off = 0
                 ORDER BY at DESC, seq DESC LIMIT ?2",
            )?;
            // `plays.at` saniye: temizleme anının saniyesi de dışarıda kalsın.
            stmt.query_map(params![(since_ms + 999) / 1000, MAX_ROWS_READ], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?
            .collect::<Result<_, _>>()?
        };
        for (json, at) in plays {
            if json.len() > 64 * 1024 {
                continue;
            }
            if let Ok(t) = track_from_json(json) {
                let artists: Vec<(Option<String>, String)> =
                    t.artists.into_iter().map(|a| (a.id, a.name)).collect();
                rank.add(&artists, now_ms.saturating_sub(at.saturating_mul(1000)));
            }
        }
        Ok(rank.finish(limit))
    }

    /// Hesaptan aktarılan beğeniler ve çalma listelerindeki en sık `limit` sanatçı. Her şarkı
    /// bir kez sayılır. Kullanıcının sonradan kaldırdığı beğeniler, engellenen şarkılar ve
    /// "zevk profiline katma" denen listeler dışarıda kalır.
    pub fn home_library_artists(&self, limit: usize) -> anyhow::Result<Vec<TopArtist>> {
        let rows: Vec<(String, String, String)> = {
            let conn = self.conn();
            let mut stmt = conn.prepare(
                "SELECT provider, id, json FROM (
                     SELECT l.provider, l.id, l.json, 0 AS src, -l.seq AS ord
                     FROM liked l JOIN yt_imported_likes y
                       ON y.provider = l.provider AND y.id = l.id
                     UNION ALL
                     SELECT p.provider, p.id, p.json, p.playlist_id AS src, p.position AS ord
                     FROM playlist_tracks p
                     WHERE p.playlist_id IN (SELECT playlist_id FROM yt_playlist_map)
                       AND p.playlist_id NOT IN (SELECT playlist_id FROM playlist_taste_off)
                 ) AS t
                 WHERE NOT EXISTS (SELECT 1 FROM blocked_tracks b
                                   WHERE b.provider = t.provider AND b.id = t.id)
                 ORDER BY src, ord LIMIT ?1",
            )?;
            stmt.query_map(params![MAX_ROWS_READ], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?
            .collect::<Result<_, _>>()?
        };
        let mut seen = HashSet::new();
        let mut rank = Ranker::default();
        for (provider, id, json) in rows {
            if json.len() > 64 * 1024 || !seen.insert((provider, id)) {
                continue;
            }
            if let Ok(t) = track_from_json(json) {
                let artists: Vec<(Option<String>, String)> = t
                    .artists
                    .into_iter()
                    .map(|a| {
                        let name = a.name.trim();
                        let name = name.strip_suffix(TOPIC_SUFFIX).unwrap_or(name);
                        (a.id, name.to_string())
                    })
                    .collect();
                rank.add(&artists, 0);
            }
        }
        Ok(rank.finish(limit))
    }

    /// Sanatçıyı ana sayfada gizler. Dönen kayıt "Geri al" için kullanılır; ad ve kimlik
    /// boşsa `None`. Sınır doluysa en eski gizleme düşer.
    pub fn hide_artist(
        &self,
        id: Option<&str>,
        name: &str,
    ) -> anyhow::Result<Option<HiddenArtist>> {
        let Some(key) = hidden_artist_key(id, name) else {
            return Ok(None);
        };
        let row = HiddenArtist {
            key,
            id: id.map(str::trim).filter(|i| !i.is_empty()).map(cap),
            name: cap(name.trim()),
            hidden_at: self.now(),
        };
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO home_hidden_artists (key, id, name, hidden_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(key) DO UPDATE SET name = excluded.name, hidden_at = excluded.hidden_at",
            params![row.key, row.id, row.name, row.hidden_at],
        )?;
        tx.execute(
            "DELETE FROM home_hidden_artists WHERE key NOT IN
             (SELECT key FROM home_hidden_artists ORDER BY hidden_at DESC, rowid DESC LIMIT ?1)",
            params![HIDDEN_ARTISTS_CAP as i64],
        )?;
        tx.commit()?;
        Ok(Some(row))
    }

    /// Gizlemeyi kaldırır: verilen kayıtla birlikte aynı sanatçının (normalleştirilmiş adı
    /// aynı) diğer gizleme kayıtları da silinir; yoksa ada göre eşleşen eski bir kayıt
    /// sanatçıyı gizli tutardı. Silinen anahtarlar döner (kayıt yoksa boş).
    pub fn unhide_artist(&self, key: &str) -> anyhow::Result<Vec<String>> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let name: Option<String> = tx
            .query_row(
                "SELECT name FROM home_hidden_artists WHERE key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()?;
        let Some(name) = name else {
            return Ok(Vec::new());
        };
        let target = artist_match_name(&name);
        let mut keys = vec![key.to_string()];
        if !target.is_empty() {
            let mut stmt = tx.prepare("SELECT key, name FROM home_hidden_artists")?;
            let rows =
                stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            for row in rows {
                let (k, n) = row?;
                if k != key && artist_match_name(&n) == target {
                    keys.push(k);
                }
            }
        }
        for k in &keys {
            tx.execute("DELETE FROM home_hidden_artists WHERE key = ?1", params![k])?;
        }
        tx.commit()?;
        Ok(keys)
    }

    /// Gizlenen sanatçılar, en son gizlenen önce.
    pub fn hidden_artists(&self) -> anyhow::Result<Vec<HiddenArtist>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT key, id, name, hidden_at FROM home_hidden_artists
             ORDER BY hidden_at DESC, rowid DESC",
        )?;
        let v = stmt
            .query_map([], hidden_from_row)?
            .collect::<Result<_, _>>()?;
        Ok(v)
    }

    /// Tek bir gizleme kaydı.
    pub fn hidden_artist(&self, key: &str) -> anyhow::Result<Option<HiddenArtist>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT key, id, name, hidden_at FROM home_hidden_artists WHERE key = ?1",
                params![key],
                hidden_from_row,
            )
            .optional()?)
    }
}

#[cfg(test)]
mod tests {
    use flowy_plugin_api::{ArtistRef, Track};

    use super::*;
    use crate::{EndedReason, ListenEvent};

    const NOW_MS: i64 = 1_800_000_000_000;
    const DAY: i64 = MS_PER_DAY;

    fn store() -> Store {
        Store::open_in_memory()
            .unwrap()
            .with_clock(std::sync::Arc::new(|| NOW_MS / 1000))
    }

    fn track(id: &str, artists: &[(Option<&str>, &str)]) -> Track {
        Track {
            provider: "ytmusic".into(),
            id: id.into(),
            title: format!("t{id}"),
            artists: artists
                .iter()
                .map(|(i, n)| ArtistRef {
                    id: i.map(str::to_string),
                    name: (*n).into(),
                })
                .collect(),
            album: None,
            duration_ms: Some(200_000),
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        }
    }

    fn listen(s: &Store, id: &str, artists: &[(Option<&str>, &str)], at_ms: i64) {
        let ev = ListenEvent::from_track(
            &track(id, artists),
            120_000,
            at_ms,
            EndedReason::Completed,
            180,
        );
        assert!(s.record_listen(ev).unwrap());
    }

    #[test]
    fn top_artists_rank_by_count_then_recency() {
        let s = store();
        for i in 0..3 {
            listen(
                &s,
                &format!("a{i}"),
                &[(Some("UC_A"), "Ahmet")],
                NOW_MS - (i + 1) * DAY,
            );
        }
        // Aynı sayı, biri daha yeni: yeni olan önde.
        listen(&s, "b1", &[(Some("UC_B"), "Bora")], NOW_MS - 60 * DAY);
        listen(&s, "b2", &[(Some("UC_B"), "Bora")], NOW_MS - 61 * DAY);
        listen(&s, "c1", &[(Some("UC_C"), "Cem")], NOW_MS - DAY);
        listen(&s, "c2", &[(Some("UC_C"), "Cem")], NOW_MS - 2 * DAY);
        // 90 günden eski dinleme sayılmaz.
        for i in 0..5 {
            listen(
                &s,
                &format!("o{i}"),
                &[(Some("UC_O"), "Eski")],
                NOW_MS - (100 + i) * DAY,
            );
        }
        let top = s.home_top_artists(NOW_MS, 90, 15).unwrap();
        let names: Vec<&str> = top.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["Ahmet", "Cem", "Bora"]);
        assert_eq!(top[0].id.as_deref(), Some("UC_A"));
    }

    #[test]
    fn top_artists_capped_and_featured_weighs_less() {
        let s = store();
        for i in 0..20 {
            listen(
                &s,
                &format!("x{i}"),
                &[(None, &format!("Sanatçı {i}"))],
                NOW_MS - DAY,
            );
        }
        assert_eq!(s.home_top_artists(NOW_MS, 90, 15).unwrap().len(), 15);
        let s = store();
        listen(
            &s,
            "f1",
            &[(Some("A"), "Ana"), (Some("F"), "Konuk")],
            NOW_MS - DAY,
        );
        listen(
            &s,
            "f2",
            &[(Some("A"), "Ana"), (Some("F"), "Konuk")],
            NOW_MS - DAY,
        );
        let top = s.home_top_artists(NOW_MS, 90, 15).unwrap();
        assert_eq!(top[0].name, "Ana");
        assert!(top[1].score < top[0].score);
    }

    #[test]
    fn name_only_credit_merges_into_id_credit() {
        let s = store();
        listen(&s, "1", &[(Some("UC_S"), "Sezen Aksu")], NOW_MS - DAY);
        listen(&s, "2", &[(None, "SEZEN  AKSU")], NOW_MS - DAY);
        listen(&s, "3", &[(Some("UC_T"), "Tarkan")], NOW_MS - DAY);
        let top = s.home_top_artists(NOW_MS, 90, 15).unwrap();
        assert_eq!(top.len(), 2);
        assert_eq!(top[0].id.as_deref(), Some("UC_S"));
    }

    #[test]
    fn top_artists_fall_back_to_play_history() {
        let s = store();
        s.set(crate::STATS_ENABLED_KEY, &false).unwrap();
        s.record_play(
            &track("p1", &[(Some("UC_P"), "Pinhani")]),
            NOW_MS / 1000 - 3600,
        )
        .unwrap();
        s.record_play(
            &track("p2", &[(Some("UC_P"), "Pinhani")]),
            NOW_MS / 1000 - 7200,
        )
        .unwrap();
        s.record_play(&track("q", &[(None, "Eski")]), (NOW_MS - 200 * DAY) / 1000)
            .unwrap();
        let top = s.home_top_artists(NOW_MS, 90, 15).unwrap();
        assert_eq!(top.len(), 1);
        assert_eq!(top[0].name, "Pinhani");
        assert!(store().home_top_artists(NOW_MS, 90, 15).unwrap().is_empty());
    }

    #[test]
    fn imported_library_ranks_artists_and_leaves_local_choices_out() {
        let s = store();
        let ceza = [(None, "Ceza - Topic")];
        let sezen = [(Some("UC_S"), "Sezen Aksu")];
        s.merge_likes(&[track("l1", &ceza), track("l2", &sezen)])
            .unwrap();
        // Aynı şarkı hem beğenilerde hem listede: bir kez sayılır.
        let list = s
            .merge_yt_playlist(
                "PL_ORNEK",
                "Örnek",
                100,
                &[
                    track("l2", &sezen),
                    track("p1", &ceza),
                    track("p2", &ceza),
                    track("p3", &[(Some("UC_E"), "Engelli")]),
                ],
                true,
            )
            .unwrap();
        s.block_track(&track("p3", &[(Some("UC_E"), "Engelli")]))
            .unwrap();
        // Hesaptan gelmeyen beğeni ve liste bu kaynağa girmez.
        s.like(&track("y1", &[(Some("UC_Y"), "Yerel")])).unwrap();
        s.create_playlist_with_tracks("Yerel", None, &[track("y2", &[(Some("UC_Y"), "Yerel")])])
            .unwrap();
        let names = |s: &Store| -> Vec<String> {
            s.home_library_artists(15)
                .unwrap()
                .into_iter()
                .map(|a| a.name)
                .collect()
        };
        assert_eq!(names(&s), ["Ceza", "Sezen Aksu"]);
        assert_eq!(s.home_library_artists(1).unwrap().len(), 1);
        // Kaldırılan beğeni ve profil dışı bırakılan liste artık sayılmaz.
        s.unlike("ytmusic", "l1").unwrap();
        s.set_playlist_taste_off(list.playlist_id, true).unwrap();
        assert_eq!(names(&s), ["Sezen Aksu"]);
        assert!(store().home_library_artists(15).unwrap().is_empty());
    }

    #[test]
    fn hide_unhide_and_list() {
        let s = store();
        let h = s
            .hide_artist(Some("UC_K"), "Kürtçe Sanatçı")
            .unwrap()
            .unwrap();
        assert_eq!(h.key, "id:UC_K");
        let n = s.hide_artist(None, "  Başka  Biri ").unwrap().unwrap();
        assert_eq!(n.key, "name:baska biri");
        assert!(s.hide_artist(None, "   ").unwrap().is_none());
        // Aynı sanatçı ikinci kez eklenmez.
        s.hide_artist(Some("UC_K"), "Kürtçe Sanatçı").unwrap();
        assert_eq!(s.hidden_artists().unwrap().len(), 2);
        assert_eq!(s.unhide_artist("id:UC_K").unwrap(), ["id:UC_K"]);
        assert!(s.unhide_artist("id:UC_K").unwrap().is_empty());
        assert!(s.hidden_artist("id:UC_K").unwrap().is_none());
        assert_eq!(s.hidden_artists().unwrap().len(), 1);
    }

    #[test]
    fn unhide_removes_every_record_of_the_same_artist() {
        let s = store();
        // Önce kimliksiz kartta ada göre, sonra kimlikli kartta gizlendi.
        s.hide_artist(None, "Ceza").unwrap();
        s.hide_artist(Some("UC_C"), "CEZA").unwrap();
        s.hide_artist(Some("UC_T"), "Ceza - Topic").unwrap();
        s.hide_artist(Some("UC_X"), "Başkası").unwrap();
        let mut gone = s.unhide_artist("id:UC_C").unwrap();
        gone.sort();
        assert_eq!(gone, ["id:UC_C", "id:UC_T", "name:ceza"]);
        let left: Vec<String> = s
            .hidden_artists()
            .unwrap()
            .into_iter()
            .map(|h| h.key)
            .collect();
        assert_eq!(left, ["id:UC_X"]);
    }

    #[test]
    fn cleared_history_is_not_used_for_home_taste() {
        let s = store();
        listen(&s, "1", &[(Some("UC_A"), "Ahmet")], NOW_MS - 2 * DAY);
        s.record_play(
            &track("p", &[(Some("UC_P"), "Pinhani")]),
            (NOW_MS - DAY) / 1000,
        )
        .unwrap();
        s.set(HISTORY_CLEARED_AT_KEY, &(NOW_MS - DAY / 2)).unwrap();
        assert!(s.home_top_artists(NOW_MS, 90, 15).unwrap().is_empty());
        listen(&s, "2", &[(Some("UC_B"), "Bora")], NOW_MS - 1000);
        let top = s.home_top_artists(NOW_MS, 90, 15).unwrap();
        assert_eq!(top.len(), 1);
        assert_eq!(top[0].name, "Bora");
    }

    #[test]
    fn hidden_artists_persist_across_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("flowy.db");
        {
            let s = Store::open(&path).unwrap();
            s.hide_artist(Some("UC_X"), "X").unwrap();
        }
        let s = Store::open(&path).unwrap();
        let all = s.hidden_artists().unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].name, "X");
    }

    #[test]
    fn hidden_artists_are_capped() {
        let s = store();
        for i in 0..(HIDDEN_ARTISTS_CAP + 5) {
            s.hide_artist(Some(&format!("id{i}")), "a").unwrap();
        }
        assert_eq!(s.hidden_artists().unwrap().len(), HIDDEN_ARTISTS_CAP);
    }
}
