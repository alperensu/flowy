//! The list recipes: pure functions from a loaded [`Profile`] (and provider answers) to songs.
//! No clock, no randomness beyond the given seed and no map iteration order reaches a result.

use std::collections::{HashMap, HashSet};

use flowy_plugin_api::{AlbumSummary, Track};
use flowy_store::{SongHistory, artist_match_name, normalize_name};

use super::gate::Gate;
use super::period::{self, DayPart};
use super::{MAX_DAILY_MIXES, MIN_SONG_LISTENS};
use crate::queue::track_key;
use crate::smart::artist_hidden;

const DAY_MS: i64 = 86_400_000;
const HISTORY_LIST_LIMIT: usize = 50;
const FORGOTTEN_LIMIT: usize = 100;
const DISCOVERY_LIMIT: usize = 30;
const DISCOVERY_PER_ARTIST: usize = 2;
const DISCOVERY_SEEDS: usize = 8;
const MIX_FAMILIAR: usize = 35;
const MIX_NEW: usize = 15;
const MIX_ARTISTS: usize = 5;
const ARTIST_MIX_LIMIT: usize = 50;
const ARTIST_MIX_OWN: usize = 20;
/// Listens further apart than this belong to different sessions.
const SESSION_GAP_MS: i64 = 30 * 60_000;

/// Words that mark a bracketed part or a " - " suffix as another version of the same song, as
/// [`normalize_name`] folds them ("CANLI", "Canli" and "canlı" are one).
const VERSION_WORDS: &[&str] = &[
    "official",
    "resmi",
    "music",
    "video",
    "klip",
    "clip",
    "audio",
    "lyric",
    "lyrics",
    "sozleri",
    "visualizer",
    "visualiser",
    "hd",
    "hq",
    "4k",
    "remaster",
    "remastered",
    "live",
    "canli",
    "akustik",
    "acoustic",
    "remix",
    "mix",
    "edit",
    "version",
    "versiyon",
    "versiyonu",
    "mono",
    "stereo",
    "radio",
    "instrumental",
    "enstrumantal",
    "karaoke",
    "sped",
    "slowed",
    "reverb",
    "feat",
    "ft",
    "deluxe",
];

fn is_version_part(part: &str) -> bool {
    normalize_name(part)
        .split(' ')
        .any(|w| VERSION_WORDS.contains(&w))
}

/// Title and first artist, without what only tells versions apart ("(Remastered 2011)",
/// "- Live", "[Official Video]"): the same song under any of its ids.
pub(super) fn song_key(track: &Track) -> String {
    let mut title = String::new();
    let mut rest = track.title.as_str();
    while let Some(open) = rest.find(['(', '[']) {
        let close = if rest[open..].starts_with('(') {
            ')'
        } else {
            ']'
        };
        let Some(len) = rest[open + 1..].find(close) else {
            break;
        };
        title.push_str(&rest[..open]);
        let inner = &rest[open + 1..open + 1 + len];
        if !is_version_part(inner) {
            title.push_str(inner);
        }
        rest = &rest[open + len + 2..];
    }
    title.push_str(rest);
    let title = match title.rsplit_once(" - ") {
        Some((head, tail)) if is_version_part(tail) => head,
        _ => title.as_str(),
    };
    let title = artist_match_name(title);
    let artist = track
        .artists
        .first()
        .map(|a| artist_match_name(&a.name))
        .unwrap_or_default();
    if title.is_empty() || artist.is_empty() {
        return format!("\n{}", track_key(track));
    }
    format!("{title}\u{1f}{artist}")
}

fn artist_name_key(track: &Track) -> String {
    track
        .artists
        .first()
        .map(|a| artist_match_name(&a.name))
        .unwrap_or_default()
}

/// Small stable generator (SplitMix64): its sequence must not change between builds.
pub(super) struct Rng(u64);

impl Rng {
    pub(super) fn new(list: &str, period: i64, nonce: u32) -> Rng {
        let mut hash = 0xcbf2_9ce4_8422_2325_u64;
        for byte in list
            .bytes()
            .chain(period.to_le_bytes())
            .chain(nonce.to_le_bytes())
        {
            hash = (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
        }
        Rng(hash)
    }

    pub(super) fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }

    pub(super) fn shuffle<T>(&mut self, items: &mut [T]) {
        for i in (1..items.len()).rev() {
            items.swap(i, self.below(i + 1));
        }
    }
}

/// All versions of one song in the history.
#[derive(Debug, Clone)]
pub(super) struct Song {
    /// The most listened version.
    pub track: Track,
    pub key: String,
    /// Counted listens: start (unix ms) and UTC offset (minutes), oldest first.
    pub counted: Vec<(i64, i32)>,
    pub last_ms: i64,
    pub liked: bool,
}

impl Song {
    fn count_between(&self, from: i64, to: i64) -> usize {
        self.counted
            .iter()
            .filter(|(at, _)| (from..to).contains(at))
            .count()
    }
}

/// What the recipes know about the user, loaded once per generation.
pub(super) struct Profile {
    /// In song key order.
    pub songs: Vec<Song>,
    /// Newest like first.
    liked: Vec<Track>,
    gate: Gate,
    /// The clearing count of the history this was loaded from.
    pub generation: i64,
    /// `provider:id` and song keys of everything ever played or liked.
    heard: HashSet<String>,
}

impl Profile {
    pub(super) fn new(
        history: Vec<SongHistory>,
        liked: Vec<Track>,
        played: &[Track],
        gate: Gate,
        generation: i64,
    ) -> Profile {
        let liked_songs: HashSet<String> = liked.iter().map(song_key).collect();
        let mut by_song: HashMap<String, Vec<SongHistory>> = HashMap::new();
        let mut heard: HashSet<String> = HashSet::new();
        for song in history {
            heard.insert(track_key(&song.track));
            by_song.entry(song_key(&song.track)).or_default().push(song);
        }
        for track in liked.iter().chain(played) {
            heard.insert(track_key(track));
            heard.insert(song_key(track));
        }
        let mut songs = Vec::with_capacity(by_song.len());
        for (key, mut versions) in by_song {
            heard.insert(key.clone());
            versions.sort_by(|a, b| {
                (b.counted.len(), b.last_ms, &a.track.id).cmp(&(
                    a.counted.len(),
                    a.last_ms,
                    &b.track.id,
                ))
            });
            let last_ms = versions.iter().map(|v| v.last_ms).max().unwrap_or(0);
            let mut counted: Vec<(i64, i32)> = versions
                .iter()
                .flat_map(|v| v.counted.iter().copied())
                .collect();
            counted.sort_unstable();
            let liked = liked_songs.contains(&key);
            let Some(best) = versions.into_iter().next() else {
                continue;
            };
            songs.push(Song {
                track: best.track,
                key,
                counted,
                last_ms,
                liked,
            });
        }
        songs.sort_by(|a, b| a.key.cmp(&b.key));
        Profile {
            songs,
            liked,
            gate,
            generation,
            heard,
        }
    }

    pub(super) fn admits(&self, track: &Track) -> bool {
        self.gate.admits(track)
    }

    fn never_heard(&self, track: &Track) -> bool {
        !self.heard.contains(&track_key(track)) && !self.heard.contains(&song_key(track))
    }

    /// The songs `score` accepts, best first (higher score, then newer, then key).
    fn ranked(&self, limit: usize, score: impl Fn(&Song) -> Option<usize>) -> Vec<Track> {
        let mut ranked: Vec<(usize, &Song)> = self
            .songs
            .iter()
            .filter(|s| self.admits(&s.track))
            .filter_map(|s| Some((score(s)?, s)))
            .collect();
        ranked.sort_by(|a, b| (b.0, b.1.last_ms, &a.1.key).cmp(&(a.0, a.1.last_ms, &b.1.key)));
        ranked
            .into_iter()
            .take(limit)
            .map(|(_, s)| s.track.clone())
            .collect()
    }

    /// Songs played at least three times at this part of the day in the last 180 days; listens
    /// on the same kind of day (weekday or weekend) count double. `start_ms` is the start of
    /// `day`, the local day of the period.
    pub(super) fn moment(&self, start_ms: i64, day: i64, part: DayPart) -> Vec<Track> {
        let weekend = |d: i64| period::weekday(d) >= 5;
        self.ranked(HISTORY_LIST_LIMIT, |song| {
            let (mut listens, mut score) = (0, 0);
            for &(at, offset) in &song.counted {
                let (listen_day, listen_part) = period::day_part(at, offset);
                if at >= start_ms - 180 * DAY_MS && listen_part == part {
                    listens += 1;
                    score += 1 + usize::from(weekend(listen_day) == weekend(day));
                }
            }
            (listens >= MIN_SONG_LISTENS).then_some(score)
        })
    }

    /// The most played songs of the last 30 days.
    pub(super) fn on_repeat(&self, start_ms: i64) -> Vec<Track> {
        self.ranked(HISTORY_LIST_LIMIT, |song| {
            let n = song.count_between(start_ms - 30 * DAY_MS, i64::MAX);
            (n >= MIN_SONG_LISTENS).then_some(n)
        })
    }

    /// Played a lot more than 60 days ago and not since.
    pub(super) fn once_loved(&self, start_ms: i64) -> Vec<Track> {
        let limit = start_ms - 60 * DAY_MS;
        self.ranked(HISTORY_LIST_LIMIT, |song| {
            let n = song.counted.len();
            (song.last_ms < limit && n >= MIN_SONG_LISTENS).then_some(n)
        })
    }

    /// Likes not played for 90 days, newest like first.
    pub(super) fn forgotten_likes(&self, start_ms: i64) -> Vec<Track> {
        let since = start_ms - 90 * DAY_MS;
        let recent: HashSet<&str> = self
            .songs
            .iter()
            .filter(|s| s.last_ms >= since)
            .map(|s| s.key.as_str())
            .collect();
        let mut seen = HashSet::new();
        self.liked
            .iter()
            .filter(|t| {
                let key = song_key(t);
                self.admits(t) && !recent.contains(key.as_str()) && seen.insert(key)
            })
            .take(FORGOTTEN_LIMIT)
            .cloned()
            .collect()
    }

    /// Familiar songs for the adjustable radio: liked or played at least three times.
    pub(super) fn familiar(&self) -> Vec<Track> {
        self.songs
            .iter()
            .filter(|s| (s.liked || s.counted.len() >= MIN_SONG_LISTENS) && self.admits(&s.track))
            .map(|s| s.track.clone())
            .collect()
    }

    pub(super) fn unheard(&self, track: &Track) -> bool {
        self.admits(track) && self.never_heard(track)
    }

    /// The listened artists of the last 90 days, strongest first (recent listens weigh more).
    pub(super) fn artists(&self, start_ms: i64) -> Vec<Artist> {
        let since = start_ms - 90 * DAY_MS;
        let mut by_name: HashMap<String, Artist> = HashMap::new();
        for (index, song) in self.songs.iter().enumerate() {
            let Some(first) = song.track.artists.first() else {
                continue;
            };
            if artist_hidden(&song.track, &self.gate.hidden) {
                continue;
            }
            let recent: Vec<i64> = song
                .counted
                .iter()
                .map(|(at, _)| *at)
                .filter(|at| *at >= since)
                .collect();
            let key = artist_name_key(&song.track);
            if recent.is_empty() || key.is_empty() {
                continue;
            }
            let artist = by_name.entry(key.clone()).or_insert_with(|| Artist {
                key,
                id: None,
                name: first.name.clone(),
                weight: 0.0,
                listens: 0,
                songs: Vec::new(),
            });
            if artist.id.is_none() {
                artist.id = first.id.clone().filter(|id| !id.is_empty());
            }
            artist.listens += recent.len();
            artist.weight += recent
                .iter()
                .map(|at| {
                    let days = (start_ms - at).max(0) as f64 / DAY_MS as f64;
                    1.0 + 0.5f64.powf(days / 30.0)
                })
                .sum::<f64>();
            artist.songs.push(index);
        }
        let mut artists: Vec<Artist> = by_name.into_values().collect();
        artists.sort_by(|a, b| {
            b.weight
                .total_cmp(&a.weight)
                .then_with(|| a.key.cmp(&b.key))
        });
        for artist in &mut artists {
            artist
                .songs
                .sort_by_key(|&i| (usize::MAX - self.songs[i].counted.len(), i));
        }
        artists
    }

    /// A radio seed of an artist: one of their three most played songs known to `provider`.
    fn seed_of(&self, artist: &Artist, provider: &str, rng: &mut Rng) -> Option<String> {
        let ids: Vec<&str> = artist
            .songs
            .iter()
            .map(|&i| &self.songs[i].track)
            .filter(|t| t.provider == provider && self.admits(t))
            .map(|t| t.id.as_str())
            .take(3)
            .collect();
        (!ids.is_empty()).then(|| ids[rng.below(ids.len())].to_string())
    }

    pub(super) fn discovery_seeds(
        &self,
        artists: &[Artist],
        provider: &str,
        rng: &mut Rng,
    ) -> Vec<String> {
        let mut pool: Vec<&Artist> = artists
            .iter()
            .filter(|a| a.is_habit())
            .take(2 * DISCOVERY_SEEDS)
            .collect();
        rng.shuffle(&mut pool);
        pool.into_iter()
            .filter_map(|a| self.seed_of(a, provider, rng))
            .take(DISCOVERY_SEEDS)
            .collect()
    }

    /// Never heard songs of the radios, at most two per artist. `earlier` are the songs of the
    /// past weeks' discoveries.
    pub(super) fn discovery(
        &self,
        radios: &[&[Track]],
        earlier: &HashSet<String>,
        rng: &mut Rng,
    ) -> Vec<Track> {
        let ranked = self.rank_radios(radios, rng, |t, key| {
            self.unheard(t) && !earlier.contains(key)
        });
        cap_per_artist(ranked, DISCOVERY_PER_ARTIST, DISCOVERY_LIMIT)
    }

    /// The acceptable songs of several radios, once each: those more radios agree on first,
    /// then by their best place; ties by the seed.
    fn rank_radios(
        &self,
        radios: &[&[Track]],
        rng: &mut Rng,
        accept: impl Fn(&Track, &str) -> bool,
    ) -> Vec<Track> {
        let mut index: HashMap<String, usize> = HashMap::new();
        // (radios holding it, best position, track), in first-seen order.
        let mut found: Vec<(usize, usize, Track)> = Vec::new();
        for radio in radios {
            let mut here = HashSet::new();
            for (position, track) in radio.iter().enumerate() {
                let key = song_key(track);
                if !accept(track, &key) || !here.insert(key.clone()) {
                    continue;
                }
                match index.get(&key) {
                    Some(&i) => {
                        found[i].0 += 1;
                        found[i].1 = found[i].1.min(position);
                    }
                    None => {
                        index.insert(key, found.len());
                        found.push((1, position, track.clone()));
                    }
                }
            }
        }
        rng.shuffle(&mut found);
        found.sort_by_key(|(count, position, _)| (usize::MAX - count, *position));
        found.into_iter().map(|(_, _, t)| t).collect()
    }

    /// Up to six disjoint sets of artists that are listened to in the same sessions.
    pub(super) fn clusters<'a>(&self, artists: &'a [Artist]) -> Vec<Vec<&'a Artist>> {
        let top = &artists[..artists.len().min(MAX_DAILY_MIXES as usize * MIX_ARTISTS)];
        let mut timeline: Vec<(i64, usize)> =
            top.iter()
                .enumerate()
                .flat_map(|(a, artist)| {
                    artist.songs.iter().flat_map(move |&s| {
                        self.songs[s].counted.iter().map(move |(at, _)| (*at, a))
                    })
                })
                .collect();
        timeline.sort_unstable();
        let mut together = vec![vec![0usize; top.len()]; top.len()];
        let mut session: Vec<usize> = Vec::new();
        let mut last = i64::MIN;
        for &(at, artist) in &timeline {
            if at.saturating_sub(last) > SESSION_GAP_MS {
                session.clear();
            }
            last = at;
            if !session.contains(&artist) {
                for &other in &session {
                    together[artist][other] += 1;
                    together[other][artist] += 1;
                }
                session.push(artist);
            }
        }
        let mut taken = vec![false; top.len()];
        let mut clusters = Vec::new();
        for anchor in 0..top.len() {
            if clusters.len() == MAX_DAILY_MIXES as usize {
                break;
            }
            if taken[anchor] || !top[anchor].is_habit() {
                continue;
            }
            taken[anchor] = true;
            let mut near: Vec<usize> = (0..top.len())
                .filter(|&i| !taken[i] && together[anchor][i] > 0 && top[i].is_habit())
                .collect();
            near.sort_by_key(|&i| (usize::MAX - together[anchor][i], i));
            near.truncate(MIX_ARTISTS - 1);
            for &i in &near {
                taken[i] = true;
            }
            let cluster: Vec<&Artist> = std::iter::once(anchor)
                .chain(near)
                .map(|i| &top[i])
                .collect();
            if self.familiar_of(&cluster).len() >= MIN_SONG_LISTENS {
                clusters.push(cluster);
            }
        }
        clusters
    }

    fn familiar_of(&self, artists: &[&Artist]) -> Vec<Track> {
        artists
            .iter()
            .flat_map(|a| a.songs.iter())
            .map(|&i| &self.songs[i])
            .filter(|s| (s.liked || s.counted.len() >= MIN_SONG_LISTENS) && self.admits(&s.track))
            .map(|s| s.track.clone())
            .collect()
    }

    /// Two radio seeds of a mix, from different artists of its cluster where possible.
    pub(super) fn mix_seeds(
        &self,
        cluster: &[&Artist],
        provider: &str,
        rng: &mut Rng,
    ) -> Vec<String> {
        let mut order = cluster.to_vec();
        rng.shuffle(&mut order);
        order
            .iter()
            .filter_map(|a| self.seed_of(a, provider, rng))
            .take(2)
            .collect()
    }

    /// About 70 % songs the user knows and 30 % new ones by artists outside the other mixes.
    pub(super) fn daily_mix(
        &self,
        cluster: &[&Artist],
        others: &HashSet<&str>,
        radios: &[&[Track]],
        rng: &mut Rng,
    ) -> Vec<Track> {
        let mut familiar = self.familiar_of(cluster);
        rng.shuffle(&mut familiar);
        familiar.truncate(MIX_FAMILIAR);
        let wanted = (familiar.len() * 3).div_ceil(7).min(MIX_NEW);
        let fresh = self.rank_radios(radios, rng, |t, _| {
            self.unheard(t) && !others.contains(artist_name_key(t).as_str())
        });
        interleave(
            familiar,
            cap_per_artist(fresh, DISCOVERY_PER_ARTIST, wanted),
        )
    }

    /// The artist of today's artist mix: the five strongest take turns.
    pub(super) fn mix_artist<'a>(&self, artists: &'a [Artist], day: i64) -> Option<&'a Artist> {
        let top: Vec<&Artist> = artists
            .iter()
            .filter(|a| a.is_habit())
            .take(MIX_ARTISTS)
            .collect();
        (!top.is_empty()).then(|| top[day.rem_euclid(top.len() as i64) as usize])
    }

    pub(super) fn artist_seed(
        &self,
        artist: &Artist,
        provider: &str,
        rng: &mut Rng,
    ) -> Option<String> {
        self.seed_of(artist, provider, rng)
    }

    /// The artist's songs the user played plus their radio, without any song twice.
    pub(super) fn artist_mix(&self, artist: &Artist, radio: &[Track], rng: &mut Rng) -> Vec<Track> {
        let mut own: Vec<Track> = artist
            .songs
            .iter()
            .map(|&i| &self.songs[i].track)
            .filter(|t| self.admits(t))
            .take(ARTIST_MIX_OWN)
            .cloned()
            .collect();
        rng.shuffle(&mut own);
        let mut seen: HashSet<String> = own.iter().map(song_key).collect();
        let mut own_count = own.len();
        let others: Vec<Track> = radio
            .iter()
            .filter(|t| self.admits(t) && seen.insert(song_key(t)))
            .filter(|t| {
                if artist_name_key(t) != artist.key {
                    return true;
                }
                own_count += 1;
                own_count <= ARTIST_MIX_OWN
            })
            .take(ARTIST_MIX_LIMIT.saturating_sub(own.len()))
            .cloned()
            .collect();
        interleave(own, others)
    }
}

/// An artist the user listens to.
pub(super) struct Artist {
    /// Matching name ([`artist_match_name`]).
    pub key: String,
    pub id: Option<String>,
    pub name: String,
    weight: f64,
    listens: usize,
    /// Indexes into [`Profile::songs`], most played first.
    songs: Vec<usize>,
}

impl Artist {
    /// Listened often enough to build on.
    pub(super) fn is_habit(&self) -> bool {
        self.listens >= MIN_SONG_LISTENS
    }
}

fn cap_per_artist(tracks: Vec<Track>, per_artist: usize, limit: usize) -> Vec<Track> {
    let mut count: HashMap<String, usize> = HashMap::new();
    tracks
        .into_iter()
        .filter(|t| {
            let n = count.entry(artist_name_key(t)).or_default();
            *n += 1;
            *n <= per_artist
        })
        .take(limit)
        .collect()
}

/// Spreads the shorter list evenly through the longer one.
pub(super) fn interleave(first: Vec<Track>, second: Vec<Track>) -> Vec<Track> {
    let (a, b) = (first.len(), second.len());
    let mut first = first.into_iter();
    let mut second = second.into_iter();
    let mut out = Vec::with_capacity(a + b);
    let (mut i, mut j) = (0, 0);
    while i < a || j < b {
        // The side that is further behind its share goes next.
        if j >= b || (i < a && (2 * i + 1) * b <= (2 * j + 1) * a) {
            out.extend(first.next());
            i += 1;
        } else {
            out.extend(second.next());
            j += 1;
        }
    }
    out
}

/// A release that may enter "new releases".
pub(super) struct Release {
    pub album: AlbumSummary,
    /// Unix seconds it was first listed; 0: already there at the first look.
    pub first_seen: i64,
    pub artist_rank: usize,
}

/// Releases that appeared in the last 28 days; when none is known to be that new, this year's.
/// At most two per artist and ten in all. The flag says which of the two it is.
pub(super) fn pick_releases(
    found: Vec<Release>,
    now_s: i64,
    year: i32,
) -> (Vec<AlbumSummary>, bool) {
    let released = |r: &Release| r.album.year.map(i32::from);
    let is_recent = |r: &Release| {
        r.first_seen > 0
            && (-86_400..28 * 86_400).contains(&(now_s - r.first_seen))
            && released(r).is_some_and(|y| y >= year - 1)
    };
    let recent = found.iter().any(is_recent);
    let mut picked: Vec<Release> = found
        .into_iter()
        .filter(|r| {
            if recent {
                is_recent(r)
            } else {
                released(r) == Some(year)
            }
        })
        .collect();
    // Stable: the source's own order inside one artist stays.
    picked.sort_by_key(|r| (i64::MAX - r.first_seen, r.artist_rank));
    let mut per_artist: HashMap<usize, usize> = HashMap::new();
    let mut seen = HashSet::new();
    let albums = picked
        .into_iter()
        .filter(|r| {
            seen.insert(r.album.id.clone()) && {
                let n = per_artist.entry(r.artist_rank).or_default();
                *n += 1;
                *n <= 2
            }
        })
        .map(|r| r.album)
        .take(10)
        .collect();
    (albums, recent)
}

#[cfg(test)]
mod tests {
    use flowy_plugin_api::{AlbumSummary, ArtistRef, Track};

    use super::*;

    fn song(title: &str) -> Track {
        Track {
            provider: "p".into(),
            id: title.into(),
            title: title.into(),
            artists: vec![ArtistRef {
                id: None,
                name: "A".into(),
            }],
            album: None,
            duration_ms: None,
            thumbnails: Vec::new(),
            explicit: false,
            view_count: None,
        }
    }

    #[test]
    fn turkish_version_tags_fold_however_they_are_written() {
        let plain = song_key(&song("Kış Güneşi"));
        for tagged in [
            "Kış Güneşi (CANLI)",
            "Kış Güneşi (Canli)",
            "Kış Güneşi (canlı)",
            "Kış Güneşi - CANLI",
            "Kış Güneşi (Enstrumantal)",
            "Kış Güneşi [Sozleri]",
            "Kış Güneşi (ŞARKI SÖZLERİ)",
        ] {
            assert_eq!(song_key(&song(tagged)), plain, "{tagged}");
        }
        assert_ne!(song_key(&song("Kış Güneşi (Bölüm 2)")), plain);
    }

    #[test]
    fn a_release_dated_ahead_of_the_clock_is_not_new() {
        let release = |first_seen| Release {
            album: AlbumSummary {
                provider: "p".into(),
                id: "r".into(),
                title: "R".into(),
                artists: Vec::new(),
                year: Some(2025),
                thumbnails: Vec::new(),
                kind: None,
            },
            first_seen,
            artist_rank: 0,
        };
        let now = 2_000_000_000;
        assert!(pick_releases(vec![release(now - 86_400)], now, 2026).1);
        assert!(!pick_releases(vec![release(now + 20 * 86_400)], now, 2026).1);
    }
}
