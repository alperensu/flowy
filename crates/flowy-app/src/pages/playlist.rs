use std::{cmp::Reverse, collections::HashMap};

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

fn normalize(value: &str) -> String {
    turkish_fold(value)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn root(parent: &mut [usize], mut i: usize) -> usize {
    while parent[i] != i {
        parent[i] = parent[parent[i]];
        i = parent[i];
    }
    i
}

pub(super) fn duplicate_positions(entries: &[PlaylistEntry]) -> Vec<i64> {
    let ordered = sorted_entries(entries, PlaylistSort::default());
    let mut parent: Vec<_> = (0..ordered.len()).collect();
    let mut ids = HashMap::new();
    let mut metadata = HashMap::new();
    for (i, entry) in ordered.iter().enumerate() {
        let track = &entry.track;
        let title = normalize(&track.title);
        let artist = normalize(&track.artist_line());
        let by_id = (!track.id.is_empty()).then(|| *ids.entry(track.id.as_str()).or_insert(i));
        let by_metadata = (!title.is_empty() && !artist.is_empty())
            .then(|| *metadata.entry((title, artist)).or_insert(i));
        for previous in [by_id, by_metadata].into_iter().flatten() {
            let left = root(&mut parent, i);
            let right = root(&mut parent, previous);
            parent[left.max(right)] = left.min(right);
        }
    }
    ordered
        .iter()
        .enumerate()
        .filter_map(|(i, e)| (parent[i] != i).then_some(e.position))
        .collect()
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
            },
        }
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
        assert_eq!(duplicate_positions(&entries), [7, 20]);
    }
}
