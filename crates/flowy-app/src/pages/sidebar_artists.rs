//! Kenar çubuğundaki sanatçılar: takip edilenler (kalıcı) ve yakın zamanda ziyaret edilen ya da
//! sık dinlenen sanatçılar (otomatik, en çok 5). Saf sıralama burada; veri `Store` ayarlarında
//! küçük JSON olarak tutulur (şema değişmez).
//!
//! - Ziyaretler: sanatçı sayfası açılınca sayılır (gizli oturumda ve dinleme istatistikleri
//!   kapalıyken yazılmaz).
//! - Otomatik liste: dinleme geçmişinden (yeni dinlenen daha ağır) ve ziyaretlerden puanlanır.
//!   Gizlenen ("Bu sanatçıyı çalma"), kaldırılan, takip edilen ve sabitlenen sanatçı girmez.
//! - "Kitaplıktan kaldır" otomatik sanatçıyı kalıcı gizler; ayar kapatılabilir.

use std::collections::HashSet;

use flowy_plugin_api::Track;
use flowy_store::{Store, hidden_artist_key};
use serde::{Deserialize, Serialize};

/// `bool`, varsayılan açık: son ve sık dinlenen sanatçılar kenar çubuğunda görünür.
pub const SHOW_KEY: &str = "sidebar.auto_artists";
/// Ziyaret kaydı: istatistik sayılır ("İstatistikleri temizle" ve ayarları sıfırlama siler).
pub const VISITS_KEY: &str = "sidebar.artist_visits";
const PREFS_KEY: &str = "sidebar.artist_prefs";
/// Kenar çubuğundaki otomatik sanatçı sayısı üst sınırı.
pub const AUTO_MAX: usize = 5;
const VISITS_MAX: usize = 60;
/// Takip edilen ve kaldırılan sanatçı sayısı üst sınırı (ayar satırı sınırsız büyümesin).
const FOLLOWED_MAX: usize = 300;
const REMOVED_MAX: usize = 500;
const HISTORY_SCAN: usize = 200;

/// Sanatçı sayfası ziyareti.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArtistVisit {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub art_url: String,
    pub visits: u32,
    pub last_ms: i64,
}

/// Takip edilen sanatçı.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Followed {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub art_url: String,
}

/// Takip edilenler ve kenar çubuğundan kaldırılan (otomatik) sanatçı kimlikleri.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ArtistPrefs {
    #[serde(default)]
    pub followed: Vec<Followed>,
    #[serde(default)]
    pub removed: Vec<String>,
}

/// Otomatik listedeki sanatçı.
#[derive(Debug, Clone, PartialEq)]
pub struct AutoArtist {
    pub id: String,
    pub name: String,
    pub art_url: String,
}

/// Ziyareti sayar (yoksa ekler). En çok `VISITS_MAX` kayıt tutulur: en eski ziyaretler düşer.
pub fn record_visit(
    visits: &mut Vec<ArtistVisit>,
    id: &str,
    name: &str,
    art_url: &str,
    now_ms: i64,
) {
    if id.is_empty() || name.trim().is_empty() {
        return;
    }
    match visits.iter_mut().find(|v| v.id == id) {
        Some(v) => {
            v.visits = v.visits.saturating_add(1);
            v.last_ms = now_ms;
            v.name = name.to_string();
            if !art_url.is_empty() {
                v.art_url = art_url.to_string();
            }
        }
        None => visits.push(ArtistVisit {
            id: id.to_string(),
            name: name.to_string(),
            art_url: art_url.to_string(),
            visits: 1,
            last_ms: now_ms,
        }),
    }
    if visits.len() > VISITS_MAX {
        visits.sort_by_key(|v| std::cmp::Reverse(v.last_ms));
        visits.truncate(VISITS_MAX);
    }
}

/// Otomatik sanatçılar: `history` yeniden eskiye çalınan şarkılar (her şarkının ilk sanatçısı
/// sayılır, kimliği olmalı), `visits` sayfa ziyaretleri. `skip(id, ad)` doğruysa sanatçı girmez.
/// Puan: dinleme (yeni olan 1..2 ağırlıkla) + ziyaret × 2 (en çok 10); eşitlikte önce
/// yakın zamanda görülen.
pub fn rank_auto(
    history: &[Track],
    visits: &[ArtistVisit],
    skip: &dyn Fn(&str, &str) -> bool,
    limit: usize,
) -> Vec<AutoArtist> {
    struct Row {
        id: String,
        name: String,
        art_url: String,
        score: f32,
        seen: usize,
    }
    let mut rows: Vec<Row> = Vec::new();
    let n = history.len().max(1) as f32;
    for (i, t) in history.iter().enumerate() {
        let Some(a) = t.artists.first() else { continue };
        let Some(id) = a.id.as_deref().filter(|id| !id.is_empty()) else {
            continue;
        };
        let w = 1.0 + (n - i as f32) / n;
        match rows.iter_mut().find(|r| r.id == id) {
            Some(r) => r.score += w,
            None => rows.push(Row {
                id: id.to_string(),
                name: a.name.clone(),
                art_url: String::new(),
                score: w,
                seen: i,
            }),
        }
    }
    // Ziyaretler: en yeni ziyaret en önce görülmüş sayılır (geçmişle aynı ölçek).
    let mut by_recent: Vec<&ArtistVisit> = visits.iter().collect();
    by_recent.sort_by_key(|v| std::cmp::Reverse(v.last_ms));
    for (rank, v) in by_recent.into_iter().enumerate() {
        let bonus = v.visits.min(10) as f32 * 2.0;
        match rows.iter_mut().find(|r| r.id == v.id) {
            Some(r) => {
                r.score += bonus;
                r.seen = r.seen.min(rank);
                if r.art_url.is_empty() {
                    r.art_url = v.art_url.clone();
                }
            }
            None => rows.push(Row {
                id: v.id.clone(),
                name: v.name.clone(),
                art_url: v.art_url.clone(),
                score: bonus,
                seen: rank,
            }),
        }
    }
    rows.retain(|r| !skip(&r.id, &r.name));
    rows.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.seen.cmp(&b.seen)));
    rows.into_iter()
        .take(limit)
        .map(|r| AutoArtist {
            id: r.id,
            name: r.name,
            art_url: r.art_url,
        })
        .collect()
}

/// Otomatik sanatçılar açık mı (varsayılan açık).
pub fn auto_enabled(st: &Store) -> bool {
    st.get::<bool>(SHOW_KEY).unwrap_or(true)
}

pub fn prefs(st: &Store) -> ArtistPrefs {
    st.get(PREFS_KEY).unwrap_or_default()
}

fn save_prefs(st: &Store, p: &ArtistPrefs) -> anyhow::Result<()> {
    st.set(PREFS_KEY, p)
}

/// Kayıtlı ziyaretler; dinleme istatistikleri kapalıyken okunmaz (boş döner).
pub fn visits(st: &Store) -> Vec<ArtistVisit> {
    if !st.stats_enabled() {
        return Vec::new();
    }
    st.get(VISITS_KEY).unwrap_or_default()
}

/// Sayfa ziyaretini yazar (istatistikler kapalıysa yazmaz).
pub fn visit(st: &Store, id: &str, name: &str, art_url: &str) -> anyhow::Result<()> {
    if !st.stats_enabled() {
        return Ok(());
    }
    let mut v = visits(st);
    record_visit(&mut v, id, name, art_url, flowy_store::unix_now_ms());
    st.set(VISITS_KEY, &v)
}

pub fn is_followed(st: &Store, id: &str) -> bool {
    prefs(st).followed.iter().any(|f| f.id == id)
}

/// Takip eder; kaldırılmış işaretini de siler. Zaten takipteyse adı/görseli günceller.
pub fn follow(st: &Store, id: &str, name: &str, art_url: &str) -> anyhow::Result<()> {
    if id.is_empty() {
        return Ok(());
    }
    let mut p = prefs(st);
    p.removed.retain(|r| r != id);
    let art = if art_url.is_empty() {
        visits(st)
            .into_iter()
            .find(|v| v.id == id)
            .map(|v| v.art_url)
            .unwrap_or_default()
    } else {
        art_url.to_string()
    };
    match p.followed.iter_mut().find(|f| f.id == id) {
        Some(f) => {
            f.name = name.to_string();
            if !art.is_empty() {
                f.art_url = art;
            }
        }
        None => p.followed.push(Followed {
            id: id.to_string(),
            name: name.to_string(),
            art_url: art,
        }),
    }
    // Sınır aşılırsa en eski takipler düşer.
    if p.followed.len() > FOLLOWED_MAX {
        let extra = p.followed.len() - FOLLOWED_MAX;
        p.followed.drain(..extra);
    }
    save_prefs(st, &p)
}

pub fn unfollow(st: &Store, id: &str) -> anyhow::Result<()> {
    let mut p = prefs(st);
    p.followed.retain(|f| f.id != id);
    save_prefs(st, &p)
}

/// Otomatik sanatçıyı kenar çubuğundan kalıcı kaldırır (geri alınabilir: [`restore_auto`]).
pub fn remove_auto(st: &Store, id: &str) -> anyhow::Result<()> {
    if id.is_empty() {
        return Ok(());
    }
    let mut p = prefs(st);
    if !p.removed.iter().any(|r| r == id) {
        p.removed.push(id.to_string());
    }
    if p.removed.len() > REMOVED_MAX {
        let extra = p.removed.len() - REMOVED_MAX;
        p.removed.drain(..extra);
    }
    save_prefs(st, &p)
}

pub fn restore_auto(st: &Store, id: &str) -> anyhow::Result<()> {
    let mut p = prefs(st);
    p.removed.retain(|r| r != id);
    save_prefs(st, &p)
}

/// "Bu sanatçıyı çalma" kayıtları (kimlik ve ad anahtarlarıyla).
pub fn hidden_set(st: &Store) -> HashSet<String> {
    flowy_core::hidden_artist_set(&st.hidden_artists().unwrap_or_default())
}

/// Sanatçı engelli mi (`hidden`: [`hidden_set`]).
pub fn is_hidden(hidden: &HashSet<String>, id: &str, name: &str) -> bool {
    hidden_artist_key(Some(id), name).is_some_and(|k| hidden.contains(&k))
        || hidden_artist_key(None, name).is_some_and(|k| hidden.contains(&k))
}

/// Görünürdeki sanatçı satırları: takip edilenler (eklenme sırasıyla), sonra otomatikler.
/// `pinned`: sabitlenmiş sanatçı kimlikleri (zaten üstte).
pub fn sidebar_artists(st: &Store, pinned: &HashSet<String>) -> (Vec<Followed>, Vec<AutoArtist>) {
    let p = prefs(st);
    let hidden = hidden_set(st);
    let blocked = |id: &str, name: &str| is_hidden(&hidden, id, name);
    let followed: Vec<Followed> = p
        .followed
        .iter()
        .filter(|f| !pinned.contains(&f.id) && !blocked(&f.id, &f.name))
        .cloned()
        .collect();
    if !auto_enabled(st) {
        return (followed, Vec::new());
    }
    let history: Vec<Track> = st
        .recent_plays(HISTORY_SCAN)
        .unwrap_or_default()
        .into_iter()
        .map(|(t, _)| t)
        .collect();
    let taken: HashSet<&str> = p
        .followed
        .iter()
        .map(|f| f.id.as_str())
        .chain(p.removed.iter().map(String::as_str))
        .chain(pinned.iter().map(String::as_str))
        .collect();
    let auto = rank_auto(
        &history,
        &visits(st),
        &|id, name| taken.contains(id) || blocked(id, name),
        AUTO_MAX,
    );
    (followed, auto)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flowy_plugin_api::ArtistRef;

    fn play(artist: Option<&str>, name: &str) -> Track {
        Track {
            provider: "yt".into(),
            id: format!("{name}-{}", artist.unwrap_or("-")),
            title: "Şarkı".into(),
            artists: vec![ArtistRef {
                id: artist.map(str::to_string),
                name: name.into(),
            }],
            album: None,
            duration_ms: None,
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        }
    }

    fn visit_of(id: &str, visits: u32, last_ms: i64) -> ArtistVisit {
        ArtistVisit {
            id: id.into(),
            name: id.to_uppercase(),
            art_url: format!("https://img/{id}"),
            visits,
            last_ms,
        }
    }

    fn ids(v: &[AutoArtist]) -> Vec<&str> {
        v.iter().map(|a| a.id.as_str()).collect()
    }

    #[test]
    fn frequent_and_recent_artists_rank_first_and_the_list_is_capped() {
        // Yeniden eskiye: B iki kez, A bir kez ama en yeni, C eski.
        let history = vec![
            play(Some("a"), "A"),
            play(Some("b"), "B"),
            play(Some("b"), "B"),
            play(Some("c"), "C"),
            play(Some("d"), "D"),
            play(Some("e"), "E"),
            play(Some("f"), "F"),
        ];
        let got = rank_auto(&history, &[], &|_, _| false, 5);
        assert_eq!(got.len(), 5);
        assert_eq!(ids(&got)[..2], ["b", "a"]);
        assert!(!ids(&got).contains(&"f"));
    }

    #[test]
    fn visits_lift_an_artist_and_bring_in_unplayed_ones() {
        let history = vec![play(Some("a"), "A"), play(Some("b"), "B")];
        let visits = [visit_of("z", 3, 100), visit_of("b", 1, 50)];
        let got = rank_auto(&history, &visits, &|_, _| false, 5);
        // Z hiç çalınmadı ama 3 ziyaret (6 puan); B 1 ziyaret (+2) ve çalma.
        assert_eq!(ids(&got), ["z", "b", "a"]);
        assert_eq!(got[0].art_url, "https://img/z");
        // Geçmişten gelen sanatçı ziyaretin görselini alır.
        assert_eq!(got[1].art_url, "https://img/b");
    }

    #[test]
    fn tracks_without_artist_id_and_skipped_artists_are_left_out() {
        let history = vec![
            play(None, "Kimliksiz"),
            play(Some("a"), "A"),
            play(Some("b"), "B"),
        ];
        let got = rank_auto(&history, &[], &|id, _| id == "a", 5);
        assert_eq!(ids(&got), ["b"]);
    }

    #[test]
    fn visit_counter_bumps_and_keeps_the_newest_sixty() {
        let mut v = Vec::new();
        record_visit(&mut v, "a", "A", "", 1);
        record_visit(&mut v, "a", "A", "https://img/a", 2);
        assert_eq!(v.len(), 1);
        assert_eq!((v[0].visits, v[0].last_ms), (2, 2));
        assert_eq!(v[0].art_url, "https://img/a");
        // Boş görsel eskisini silmez; kimliksiz ya da adsız ziyaret yazılmaz.
        record_visit(&mut v, "a", "A", "", 3);
        assert_eq!(v[0].art_url, "https://img/a");
        record_visit(&mut v, "", "X", "", 4);
        record_visit(&mut v, "x", "  ", "", 4);
        assert_eq!(v.len(), 1);
        for i in 0..70 {
            record_visit(&mut v, &format!("id{i}"), "N", "", 10 + i);
        }
        assert_eq!(v.len(), VISITS_MAX);
        assert!(v.iter().all(|x| x.id != "a"), "en eski ziyaret düştü");
    }

    #[test]
    fn follow_remove_and_toggle_are_stored() {
        let st = Store::open_in_memory().unwrap();
        assert!(auto_enabled(&st));
        follow(&st, "a", "A", "").unwrap();
        assert!(is_followed(&st, "a"));
        // Takip edilen otomatik listeye de ayrıca girmez.
        let (f, auto) = sidebar_artists(&st, &HashSet::new());
        assert_eq!(f.len(), 1);
        assert!(auto.is_empty());
        unfollow(&st, "a").unwrap();
        assert!(!is_followed(&st, "a"));
        // Kaldırılan otomatik sanatçı geri alınabilir; takip etmek kaldırmayı siler.
        remove_auto(&st, "b").unwrap();
        remove_auto(&st, "b").unwrap();
        assert_eq!(prefs(&st).removed, ["b"]);
        follow(&st, "b", "B", "").unwrap();
        assert!(prefs(&st).removed.is_empty());
        remove_auto(&st, "c").unwrap();
        restore_auto(&st, "c").unwrap();
        assert!(prefs(&st).removed.is_empty());
    }

    #[test]
    fn hidden_pinned_removed_and_followed_artists_stay_out_of_the_auto_list() {
        let st = Store::open_in_memory().unwrap();
        for (i, (id, name)) in [("a", "A"), ("b", "B"), ("c", "C"), ("d", "D"), ("e", "E")]
            .into_iter()
            .enumerate()
        {
            st.record_play(&play(Some(id), name), 100 + i as i64)
                .unwrap();
        }
        let ids_of = |s: &Store, pinned: &[&str]| {
            let pinned = pinned.iter().map(|p| p.to_string()).collect();
            let (_, auto) = sidebar_artists(s, &pinned);
            auto.into_iter().map(|a| a.id).collect::<Vec<_>>()
        };
        assert_eq!(ids_of(&st, &[]).len(), 5);
        st.hide_artist(Some("a"), "A").unwrap();
        remove_auto(&st, "b").unwrap();
        follow(&st, "c", "C", "").unwrap();
        let got = ids_of(&st, &["d"]);
        assert_eq!(got, ["e"]);
        // Ayar kapalıyken otomatik yok, takip edilenler kalır.
        st.set(SHOW_KEY, &false).unwrap();
        let (f, auto) = sidebar_artists(&st, &HashSet::new());
        assert!(auto.is_empty());
        assert_eq!(f.len(), 1);
    }

    #[test]
    fn visits_are_neither_recorded_nor_read_when_stats_are_off() {
        let st = Store::open_in_memory().unwrap();
        visit(&st, "a", "A", "").unwrap();
        assert_eq!(visits(&st).len(), 1);
        st.set(flowy_store::STATS_ENABLED_KEY, &false).unwrap();
        visit(&st, "b", "B", "").unwrap();
        // Kapalıyken okunmaz: kenar çubuğu eski ziyaretleri göstermez.
        assert!(visits(&st).is_empty());
        let (_, auto) = sidebar_artists(&st, &HashSet::new());
        assert!(auto.is_empty());
        st.set(flowy_store::STATS_ENABLED_KEY, &true).unwrap();
        assert_eq!(visits(&st).len(), 1, "kapalıyken ikinci ziyaret yazılmadı");
    }

    #[test]
    fn clearing_stats_or_resetting_settings_erases_the_visits() {
        let st = Store::open_in_memory().unwrap();
        visit(&st, "a", "A", "").unwrap();
        assert!(crate::keys::RESETTABLE.contains(&VISITS_KEY));
        st.remove_settings(crate::keys::RESETTABLE).unwrap();
        assert!(visits(&st).is_empty());
        visit(&st, "a", "A", "").unwrap();
        st.remove_settings(&[VISITS_KEY]).unwrap();
        assert!(visits(&st).is_empty());
    }

    #[test]
    fn an_artist_blocked_by_id_is_also_caught_by_name() {
        let st = Store::open_in_memory().unwrap();
        st.hide_artist(Some("UC1"), "Ceza").unwrap();
        let hidden = hidden_set(&st);
        assert!(is_hidden(&hidden, "UC1", "Ceza"));
        // Başka kanal kimliği ama aynı ad.
        assert!(is_hidden(&hidden, "UC2", "  CEZA "));
        assert!(!is_hidden(&hidden, "UC3", "Başkası"));
    }

    #[test]
    fn followed_and_removed_lists_are_capped_and_empty_ids_ignored() {
        let st = Store::open_in_memory().unwrap();
        for i in 0..(FOLLOWED_MAX + 5) {
            follow(&st, &format!("f{i}"), "F", "").unwrap();
        }
        for i in 0..(REMOVED_MAX + 5) {
            remove_auto(&st, &format!("r{i}")).unwrap();
        }
        let p = prefs(&st);
        assert_eq!(p.followed.len(), FOLLOWED_MAX);
        assert_eq!(p.removed.len(), REMOVED_MAX);
        // En eskiler düşer, en yeniler kalır.
        assert_eq!(
            p.followed.last().unwrap().id,
            format!("f{}", FOLLOWED_MAX + 4)
        );
        assert!(p.removed.iter().all(|r| r != "r0"));
        follow(&st, "", "Boş", "").unwrap();
        remove_auto(&st, "").unwrap();
        let q = prefs(&st);
        assert_eq!(q.followed.len(), FOLLOWED_MAX);
        assert_eq!(q.removed.len(), REMOVED_MAX);
    }
}
