//! Boş/yeni listeye öneri ve "Listeyi zenginleştir" (platformdan bağımsız, test edilebilir).
//!
//! Öneriler var olan radyo kaynağından gelir (tohum şarkıların sağlayıcı radyosu). Burada yalnız
//! seçim yapılır: tohumlar, adayların harmanlanması, tekrar/engellenen/gizlenen sanatçı süzgeci
//! ve önerinin tut/at durumu. Bir öneri hangi listeye ve hangi isteğe ait olduğunu bilir; liste
//! ya da istek değiştiyse (bayat) uygulanmaz.

use std::collections::HashSet;

use flowy_core::track_key;
use flowy_plugin_api::Track;

/// Boş listede satır içinde gösterilen öneri sayısı.
pub const SUGGEST_COUNT: usize = 8;
/// "Listeyi zenginleştir"in önerdiği şarkı sayısı.
pub const ENRICH_COUNT: usize = 10;
/// En çok bu kadar tohum şarkının radyosu istenir.
pub const MAX_SEEDS: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Boş/yeni liste: her öneri tek dokunuşla eklenir.
    Suggest,
    /// Dolu liste: öneriler tutulur/atılır, sonra seçilenler birlikte eklenir.
    Enrich,
}

impl Mode {
    pub fn count(self) -> usize {
        match self {
            Self::Suggest => SUGGEST_COUNT,
            Self::Enrich => ENRICH_COUNT,
        }
    }
}

fn radio_ok(t: &Track) -> bool {
    t.provider == "ytmusic" && flowy_ytmusic::is_valid_video_id(&t.id)
}

/// Tohumlar: radyosu olan (YouTube Music) şarkılardan sona, ortaya ve başa yayılmış en çok
/// `max` farklı şarkı (son eklenenler listenin yönünü en iyi anlatır).
pub fn seeds(tracks: &[Track], max: usize) -> Vec<Track> {
    let usable: Vec<&Track> = tracks.iter().filter(|t| radio_ok(t)).collect();
    if usable.is_empty() || max == 0 {
        return Vec::new();
    }
    let n = usable.len();
    let mut picks = vec![n - 1, n / 2, 0];
    picks.extend((0..n).rev());
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for i in picks {
        if out.len() == max {
            break;
        }
        let t = usable[i];
        if seen.insert(track_key(t)) {
            out.push(t.clone());
        }
    }
    out
}

fn norm(s: &str) -> String {
    flowy_store::normalize_search_text(s)
}

/// Aynı şarkının başka bir kaydı (farklı kimlik) da tekrar sayılır: ad + ilk sanatçı.
fn title_key(t: &Track) -> String {
    format!(
        "{}|{}",
        norm(&t.title),
        t.artists.first().map(|a| norm(&a.name)).unwrap_or_default()
    )
}

/// Şarkının sanatçılarından biri gizlenmiş mi (`hidden`: `hidden_artist_key` anahtarları).
pub fn artist_hidden(t: &Track, hidden: &HashSet<String>) -> bool {
    !hidden.is_empty()
        && t.artists.iter().any(|a| {
            flowy_store::hidden_artist_key(a.id.as_deref(), &a.name)
                .is_some_and(|k| hidden.contains(&k))
                || flowy_store::hidden_artist_key(None, &a.name)
                    .is_some_and(|k| hidden.contains(&k))
        })
}

/// Adaylar (tohum başına bir radyo listesi) sırayla harmanlanır; listede zaten olan (aynı kimlik
/// ya da aynı ad + sanatçı), engellenen (`blocked`: şarkı anahtarları), sanatçısı gizlenen ve
/// radyosu olmayan şarkılar atlanır. En çok `limit` öneri.
pub fn propose(
    existing: &[Track],
    pools: Vec<Vec<Track>>,
    blocked: &HashSet<String>,
    hidden: &HashSet<String>,
    limit: usize,
) -> Vec<Track> {
    let mut keys: HashSet<String> = existing.iter().map(track_key).collect();
    let mut titles: HashSet<String> = existing.iter().map(title_key).collect();
    let mut iters: Vec<_> = pools.into_iter().map(Vec::into_iter).collect();
    let mut out = Vec::new();
    while out.len() < limit && !iters.is_empty() {
        let mut live = Vec::with_capacity(iters.len());
        for mut it in iters {
            if out.len() < limit {
                for t in it.by_ref() {
                    if !radio_ok(&t)
                        || blocked.contains(&track_key(&t))
                        || artist_hidden(&t, hidden)
                        || keys.contains(&track_key(&t))
                        || titles.contains(&title_key(&t))
                    {
                        continue;
                    }
                    keys.insert(track_key(&t));
                    titles.insert(title_key(&t));
                    out.push(t);
                    break;
                }
                if !it.as_slice().is_empty() {
                    live.push(it);
                }
            }
        }
        iters = live;
    }
    out
}

/// Ekrandaki öneri: hangi liste ve hangi istek için olduğu, şarkılar ve tut/at durumu.
#[derive(Debug, Clone, PartialEq)]
pub struct Proposal {
    pub playlist: i64,
    pub request: u64,
    pub mode: Mode,
    pub items: Vec<Track>,
    /// Zenginleştirmede her öneri başta tutulur; kullanıcı atar ya da geri alır.
    pub kept: Vec<bool>,
}

impl Proposal {
    pub fn new(playlist: i64, request: u64, mode: Mode, items: Vec<Track>) -> Self {
        let kept = vec![true; items.len()];
        Self {
            playlist,
            request,
            mode,
            items,
            kept,
        }
    }

    /// Öneri hâlâ ekrandaki liste ve son istek için mi.
    pub fn current(&self, playlist: Option<i64>, request: u64) -> bool {
        playlist == Some(self.playlist) && request == self.request
    }

    /// Zenginleştirme: bir öneriyi tut/at.
    pub fn toggle(&mut self, i: usize) {
        if self.mode == Mode::Enrich
            && let Some(k) = self.kept.get_mut(i)
        {
            *k = !*k;
        }
    }

    /// Satır içi öneri: tek şarkıyı eklemek için çıkarır (satır listeden kalkar).
    pub fn take(&mut self, i: usize) -> Option<Track> {
        if self.mode != Mode::Suggest || i >= self.items.len() {
            return None;
        }
        self.kept.remove(i);
        Some(self.items.remove(i))
    }

    /// Zenginleştirme: tutulanlar (sırası korunur).
    pub fn kept_tracks(&self) -> Vec<Track> {
        self.items
            .iter()
            .zip(&self.kept)
            .filter(|(_, k)| **k)
            .map(|(t, _)| t.clone())
            .collect()
    }

    pub fn kept_count(&self) -> usize {
        self.kept.iter().filter(|k| **k).count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flowy_plugin_api::ArtistRef;

    fn t(id: &str, title: &str, artist: &str) -> Track {
        Track {
            provider: "ytmusic".into(),
            id: id.into(),
            title: title.into(),
            artists: vec![ArtistRef {
                id: Some(format!("UC{artist}")),
                name: artist.into(),
            }],
            album: None,
            duration_ms: None,
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        }
    }

    fn id(n: usize) -> String {
        format!("vid{n:08}")
    }

    #[test]
    fn seeds_spread_over_the_list_and_skip_tracks_without_radio() {
        let mut list: Vec<Track> = (0..9).map(|i| t(&id(i), &format!("Ş{i}"), "A")).collect();
        list.push(Track {
            provider: "local".into(),
            ..t("x", "Yerel", "A")
        });
        let s = seeds(&list, 3);
        let ids: Vec<_> = s.iter().map(|t| t.id.clone()).collect();
        assert_eq!(ids, [id(8), id(4), id(0)]);
        assert_eq!(seeds(&list[..1], 3).len(), 1);
        assert!(seeds(&list[9..], 3).is_empty());
    }

    #[test]
    fn proposals_interleave_sources_and_drop_duplicates_blocked_and_hidden() {
        let existing = vec![t(&id(1), "Var olan", "A")];
        let pools = vec![
            vec![
                t(&id(1), "Var olan", "A"), // already in the list
                t(&id(2), "İki", "B"),      // ok
                t(&id(3), "Üç", "Gizli"),   // hidden artist
                t(&id(4), "Dört", "C"),     // ok
            ],
            vec![
                t(&id(9), "VAR OLAN", "a"), // same song, other upload
                t(&id(5), "Beş", "D"),      // blocked
                t(&id(6), "Altı", "E"),     // ok
                t(&id(2), "İki", "B"),      // duplicate across sources
            ],
        ];
        let blocked: HashSet<String> = [track_key(&t(&id(5), "Beş", "D"))].into();
        let hidden: HashSet<String> =
            [flowy_store::hidden_artist_key(Some("UCGizli"), "Gizli").unwrap()].into();
        let got = propose(&existing, pools, &blocked, &hidden, 10);
        let ids: Vec<_> = got.iter().map(|t| t.id.clone()).collect();
        assert_eq!(ids, [id(2), id(6), id(4)]);
        // The limit holds.
        let pools = vec![(10..40).map(|i| t(&id(i), &format!("S{i}"), "Z")).collect()];
        assert_eq!(
            propose(&[], pools, &HashSet::new(), &HashSet::new(), ENRICH_COUNT).len(),
            ENRICH_COUNT
        );
    }

    #[test]
    fn enrich_keeps_or_discards_each_proposal() {
        let items: Vec<Track> = (0..4).map(|i| t(&id(i), &format!("S{i}"), "Z")).collect();
        let mut p = Proposal::new(7, 3, Mode::Enrich, items.clone());
        assert_eq!(p.kept_count(), 4);
        p.toggle(1);
        p.toggle(3);
        p.toggle(3);
        p.toggle(99);
        let kept: Vec<_> = p.kept_tracks().iter().map(|t| t.id.clone()).collect();
        assert_eq!(kept, [id(0), id(2), id(3)]);
        // Enrich rows are not taken one by one.
        assert!(p.take(0).is_none());
        // Discarding everything adds nothing.
        for i in 0..4 {
            if p.kept[i] {
                p.toggle(i);
            }
        }
        assert!(p.kept_tracks().is_empty());
        // Stale guard: another list or a newer request.
        assert!(p.current(Some(7), 3));
        assert!(!p.current(Some(8), 3));
        assert!(!p.current(Some(7), 4));
        assert!(!p.current(None, 3));
    }

    #[test]
    fn suggestions_are_added_one_tap_at_a_time() {
        let items: Vec<Track> = (0..3).map(|i| t(&id(i), &format!("S{i}"), "Z")).collect();
        let mut p = Proposal::new(1, 1, Mode::Suggest, items);
        assert_eq!(p.take(1).unwrap().id, id(1));
        assert_eq!(p.items.len(), 2);
        assert_eq!(p.kept.len(), 2);
        assert!(p.take(5).is_none());
        p.toggle(0);
        assert_eq!(p.kept_count(), 2);
    }
}
