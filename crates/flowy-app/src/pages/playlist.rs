use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
};

use flowy_core::track_key;
use flowy_plugin_api::Track;
use flowy_store::PlaylistEntry;
use icu_normalizer::ComposingNormalizer;
use serde::{Deserialize, Serialize};

const TURKISH_ALPHABET: &str = "abcçdefgğhıijklmnoöpqrsştuüvwxyz";

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
pub(super) enum SortField {
    #[default]
    Added,
    Title,
    Artist,
    Album,
    Duration,
}

impl SortField {
    pub fn from_index(index: i32) -> Option<Self> {
        Some(match index {
            0 => Self::Added,
            1 => Self::Title,
            2 => Self::Artist,
            3 => Self::Album,
            4 => Self::Duration,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
pub(super) struct PlaylistSort {
    pub field: SortField,
    pub descending: bool,
}

pub(super) fn sort_setting(id: i64) -> String {
    format!("playlist.sort.{id}")
}

fn turkish_fold(s: &str) -> String {
    let mut folded = String::with_capacity(s.len());
    for c in ComposingNormalizer::new_nfc().normalize(s).chars() {
        match c {
            'I' => folded.push('ı'),
            'İ' => folded.push('i'),
            _ => folded.extend(c.to_lowercase()),
        }
    }
    folded
}

fn text_key(text: &str) -> Vec<u32> {
    turkish_fold(text.trim())
        .chars()
        .map(|ch| {
            let base = match ch {
                'â' => 'a',
                'î' => 'i',
                'û' => 'u',
                _ => ch,
            };
            TURKISH_ALPHABET
                .chars()
                .position(|c| c == base)
                .map_or(ch as u32 + u32::from(ch > '`') * 128, |i| 97 + i as u32)
        })
        .collect()
}

fn sort_by<T: Ord>(
    entries: &mut [&PlaylistEntry],
    descending: bool,
    key: impl Fn(&PlaylistEntry) -> T,
) {
    // The tie-breaker always preserves insertion order, including descending views.
    if descending {
        entries.sort_by_cached_key(|e| (Reverse(key(e)), e.position));
    } else {
        entries.sort_by_cached_key(|e| (key(e), e.position));
    }
}

pub(super) fn sorted_entries(entries: &[PlaylistEntry], sort: PlaylistSort) -> Vec<&PlaylistEntry> {
    let mut rows: Vec<_> = entries.iter().collect();
    let desc = sort.descending;
    match sort.field {
        SortField::Added => sort_by(&mut rows, desc, |e| e.position),
        SortField::Title => sort_by(&mut rows, desc, |e| text_key(&e.track.title)),
        SortField::Artist => sort_by(&mut rows, desc, |e| text_key(&e.track.artist_line())),
        SortField::Album => sort_by(&mut rows, desc, |e| {
            e.track.album.as_ref().map(|a| text_key(&a.name))
        }),
        SortField::Duration => sort_by(&mut rows, desc, |e| e.track.duration_ms),
    }
    rows
}

/// Add-recency ranks of a local playlist for the shuffle (see `flowy_core::recency_ranks`):
/// oldest first by add time, rows without one (older versions) before dated rows and in
/// position order, ties (a bulk add) in position order.
pub(super) fn local_recency(entries: &[PlaylistEntry]) -> HashMap<String, f32> {
    let mut rows: Vec<&PlaylistEntry> = entries.iter().collect();
    rows.sort_by_key(|e| (e.added_at.is_some(), e.added_at, e.position));
    flowy_core::recency_ranks(
        rows.into_iter()
            .map(|e| track_key(&e.track))
            .collect::<Vec<_>>(),
    )
}

/// Same for a list shown in the order its source returned it: `newest_first` says which end
/// holds the newest additions (the likes list: start; a YouTube playlist: end).
pub(super) fn listed_recency(tracks: &[Track], newest_first: bool) -> HashMap<String, f32> {
    let mut keys: Vec<String> = tracks.iter().map(track_key).collect();
    if newest_first {
        keys.reverse();
    }
    flowy_core::recency_ranks(keys)
}

fn normalize(value: &str) -> String {
    turkish_fold(value)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Rows that repeat an earlier kept row, by `(provider, id)` or by normalized title plus
/// primary artist. A row is a duplicate only when it directly matches a kept row; matches are
/// never chained through rows that were themselves dropped or through a different key.
pub(super) fn duplicate_positions(entries: &[PlaylistEntry]) -> Vec<i64> {
    let ordered = sorted_entries(entries, PlaylistSort::default());
    let mut ids = HashSet::new();
    let mut metadata = HashSet::new();
    let mut duplicates = Vec::new();
    for entry in ordered {
        let track = &entry.track;
        let title = normalize(&track.title);
        let artist = normalize(&track.artist_line());
        let by_id = (!track.id.is_empty()).then(|| (track.provider.clone(), track.id.clone()));
        let by_metadata = (!title.is_empty() && !artist.is_empty()).then_some((title, artist));
        let seen = by_id.as_ref().is_some_and(|k| ids.contains(k))
            || by_metadata.as_ref().is_some_and(|k| metadata.contains(k));
        if seen {
            duplicates.push(entry.position);
        } else {
            ids.extend(by_id);
            metadata.extend(by_metadata);
        }
    }
    duplicates
}

#[cfg(test)]
mod tests {
    use flowy_plugin_api::{ArtistRef, Track};

    use super::*;

    fn entry(position: i64, id: &str, title: &str, artist: &str) -> PlaylistEntry {
        PlaylistEntry {
            position,
            track: Track {
                provider: "ytmusic".into(),
                id: id.into(),
                title: title.into(),
                artists: vec![ArtistRef {
                    id: None,
                    name: artist.into(),
                }],
                album: None,
                duration_ms: None,
                thumbnails: Vec::new(),
                explicit: false,
                view_count: None,
            },
            added_at: None,
        }
    }

    #[test]
    fn local_recency_orders_by_add_time_with_undated_rows_oldest() {
        let mut rows = vec![
            entry(0, "a", "A", "x"),
            entry(1, "b", "B", "x"),
            entry(2, "c", "C", "x"),
            entry(3, "d", "D", "x"),
        ];
        // a, b undated (older version); d added before c.
        rows[2].added_at = Some(200);
        rows[3].added_at = Some(100);
        let r = local_recency(&rows);
        let keys: Vec<String> = rows.iter().map(|e| track_key(&e.track)).collect();
        let key = |i: usize| keys[i].clone();
        assert_eq!(
            [r[&key(0)], r[&key(1)], r[&key(3)], r[&key(2)]],
            [0.0, 1.0 / 3.0, 2.0 / 3.0, 1.0]
        );
        // No dates at all: position order, higher position newer.
        rows[2].added_at = None;
        rows[3].added_at = None;
        let r = local_recency(&rows);
        assert_eq!((r[&key(0)], r[&key(3)]), (0.0, 1.0));
    }

    #[test]
    fn listed_recency_follows_the_end_that_holds_the_newest() {
        let rows = [entry(0, "a", "A", "x"), entry(1, "b", "B", "x")];
        let tracks: Vec<Track> = rows.iter().map(|e| e.track.clone()).collect();
        let forward = listed_recency(&tracks, false);
        let reversed = listed_recency(&tracks, true);
        assert_eq!(forward[&track_key(&tracks[1])], 1.0);
        assert_eq!(reversed[&track_key(&tracks[0])], 1.0);
    }

    #[test]
    fn title_and_artist_sort_in_turkish_alphabet_order() {
        let entries = [
            entry(0, "a", "İz", "Ümit"),
            entry(1, "b", "Işık", "Şule"),
            entry(2, "c", "Çınar", "Su"),
            entry(3, "d", "Cem", "Utku"),
            entry(4, "e", "ISLAK", "Ozan"),
            entry(5, "f", "Dağ", "Öykü"),
            entry(6, "g", "C\u{327}ınar", "Su"),
        ];
        let positions = |field, descending| {
            sorted_entries(&entries, PlaylistSort { field, descending })
                .iter()
                .map(|e| e.position)
                .collect::<Vec<_>>()
        };
        assert_eq!(positions(SortField::Title, false), [3, 2, 6, 5, 4, 1, 0]);
        assert_eq!(positions(SortField::Title, true), [0, 1, 4, 5, 2, 6, 3]);
        assert_eq!(positions(SortField::Artist, false), [4, 5, 2, 6, 1, 3, 0]);
        assert_eq!(positions(SortField::Artist, true), [0, 3, 1, 2, 6, 5, 4]);
    }

    #[test]
    fn duplicate_groups_keep_the_earliest_entry_and_use_turkish_case() {
        let entries = [
            entry(20, "ref", " IŞIK   ŞEHİR ", "İPEK"),
            entry(7, "alt", "ışık s\u{327}ehir", "ipek"),
            entry(2, "ref", "Başka başlık", "Başka sanatçı"),
            entry(11, "unique", "işık şehir", "ipek"),
            entry(12, "", "Aynı başlık", ""),
            entry(13, "", "Aynı başlık", ""),
            entry(8, "else", "ışık şehir", "Farklı sanatçı"),
        ];
        assert_eq!(duplicate_positions(&entries), [20]);
    }

    #[test]
    fn duplicates_are_not_chained_through_different_keys() {
        // pos 20 shares its id with pos 2 and its title with pos 7; pos 7 must survive.
        let entries = [
            entry(2, "ref", "Başka başlık", "Başka sanatçı"),
            entry(7, "alt", "Ortak", "Kişi"),
            entry(20, "ref", "Ortak", "Kişi"),
        ];
        assert_eq!(duplicate_positions(&entries), [20]);
        // A dropped row does not register its keys, so later rows only match kept ones.
        let entries = [
            entry(1, "a", "Bir", "X"),
            entry(2, "a", "İki", "Y"),
            entry(3, "b", "İki", "Y"),
        ];
        assert_eq!(duplicate_positions(&entries), [2]);
    }

    #[test]
    fn duplicate_ids_respect_the_provider() {
        let mut other = entry(2, "same", "Farklı", "Kişi");
        other.track.provider = "local".into();
        let entries = [entry(1, "same", "Bir", "X"), other];
        assert!(duplicate_positions(&entries).is_empty());
    }
}
