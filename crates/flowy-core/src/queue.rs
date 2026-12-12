//! The play queue: a context (album, playlist, ...) plus manually added tracks ("Sıradakiler").

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};

use flowy_plugin_api::Track;
use rand::SeedableRng;
use rand::rngs::StdRng;

use crate::shuffle::shuffle_spread;

const MAX_HISTORY: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RepeatMode {
    #[default]
    Off,
    All,
    One,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueueSource {
    Album(String),
    Playlist(String),
    Artist(String),
    Liked,
    History,
    Search,
    Radio,
    Single,
}

/// `provider:id`, the key used for history and liked lookups.
pub fn track_key(t: &Track) -> String {
    format!("{}:{}", t.provider, t.id)
}

/// A row removed from the upcoming list, with what is needed to put it back.
#[derive(Debug, Clone, PartialEq)]
pub struct RemovedUpcoming {
    /// Index in the upcoming list before the removal.
    pub index: usize,
    /// Whether it was a manually added ("Sıradakiler") track.
    pub manual: bool,
    /// Stable entry id (see [`Queue::upcoming_ids`]); the row returns under the same id.
    pub id: u64,
    pub track: Track,
    /// [`Queue`] play sequence when the row was removed; a later play blocks the undo.
    pub seq: u64,
    /// Entry id of the nearest preceding row that survived the removal, if any.
    pub anchor: Option<u64>,
}

#[derive(Clone)]
pub struct Queue {
    /// Context tracks in their original order.
    tracks: Vec<Track>,
    /// Play order: indices into `tracks` (identity unless shuffled).
    order: Vec<usize>,
    /// Position in `order` of the next context track.
    next_ctx: usize,
    cur: Option<Track>,
    /// Index into `tracks` when the current track comes from the context.
    cur_idx: Option<usize>,
    manual: VecDeque<(u64, Track)>,
    /// Entry ids of `tracks`, in step with it.
    ids: Vec<u64>,
    /// Next stable entry id; ids are never reused within a queue.
    next_id: u64,
    /// Last play sequence of entry ids that left the upcoming list by being played; an undo
    /// must not bring back a row played after its removal.
    played: HashMap<u64, u64>,
    /// Counts plays; `played` stores the last play of each entry.
    play_seq: u64,
    /// Records made before the last `set_context` are void (their ids are gone).
    play_floor: u64,
    /// Context indices the user removed from the upcoming list; kept out of rebuilt orders.
    removed: HashSet<usize>,
    history: Vec<(Track, Option<usize>)>,
    repeat: RepeatMode,
    shuffle: bool,
    recent: HashSet<String>,
    source: Option<QueueSource>,
    rng: StdRng,
}

impl Default for Queue {
    fn default() -> Self {
        Self::new()
    }
}

impl Queue {
    pub fn new() -> Queue {
        Self::with_rng(StdRng::from_os_rng())
    }

    /// Deterministic shuffling, for tests.
    pub fn with_seed(seed: u64) -> Queue {
        Self::with_rng(StdRng::seed_from_u64(seed))
    }

    fn with_rng(rng: StdRng) -> Queue {
        Queue {
            tracks: vec![],
            order: vec![],
            next_ctx: 0,
            cur: None,
            cur_idx: None,
            manual: VecDeque::new(),
            ids: vec![],
            next_id: 0,
            played: HashMap::new(),
            play_seq: 0,
            play_floor: 0,
            removed: HashSet::new(),
            history: vec![],
            repeat: RepeatMode::Off,
            shuffle: false,
            recent: HashSet::new(),
            source: None,
            rng,
        }
    }

    pub fn source(&self) -> Option<&QueueSource> {
        self.source.as_ref()
    }

    pub fn repeat(&self) -> RepeatMode {
        self.repeat
    }

    pub fn shuffle(&self) -> bool {
        self.shuffle
    }

    pub fn current(&self) -> Option<&Track> {
        self.cur.as_ref()
    }

    /// Replaces the context and makes `tracks[start]` current. Manually added tracks are kept.
    pub fn set_context(&mut self, tracks: Vec<Track>, start: usize, source: QueueSource) {
        self.history.clear();
        self.played.clear();
        self.play_floor = self.play_seq;
        self.removed.clear();
        self.source = Some(source);
        if start >= tracks.len() {
            self.tracks.clear();
            self.ids.clear();
            self.order.clear();
            self.next_ctx = 0;
            self.cur = None;
            self.cur_idx = None;
            return;
        }
        self.ids = tracks.iter().map(|_| self.fresh_id()).collect();
        self.tracks = tracks;
        self.cur = Some(self.tracks[start].clone());
        self.mark_played(self.ids[start]);
        self.cur_idx = Some(start);
        self.rebuild_order(Some(start));
    }

    fn rebuild_order(&mut self, first: Option<usize>) {
        let n = self.tracks.len();
        if !self.shuffle {
            self.order = (0..n).filter(|i| !self.removed.contains(i)).collect();
            self.next_ctx = first.and_then(|f| self.pos_of(f)).map_or(0, |p| p + 1);
            return;
        }
        let ids: Vec<String> = self.tracks.iter().map(track_key).collect();
        let artists: Vec<Option<String>> = self
            .tracks
            .iter()
            .map(|t| t.artists.first().map(|a| a.name.clone()))
            .collect();
        let mut perm = shuffle_spread(&ids, &artists, &self.recent, &mut self.rng);
        perm.retain(|i| !self.removed.contains(i));
        match first {
            Some(f) => {
                perm.retain(|&i| i != f);
                perm.insert(0, f);
                self.next_ctx = 1;
            }
            None => self.next_ctx = 0,
        }
        self.order = perm;
    }

    /// Next entry id to be handed out.
    pub fn next_entry_id(&self) -> u64 {
        self.next_id
    }

    /// Makes sure ids below `floor` are never handed out again (after swapping in a saved
    /// queue whose counter is behind).
    pub fn raise_entry_id_floor(&mut self, floor: u64) {
        self.next_id = self.next_id.max(floor);
    }

    fn mark_played(&mut self, id: u64) {
        self.play_seq += 1;
        self.played.insert(id, self.play_seq);
    }

    fn fresh_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    pub fn add_next(&mut self, t: Track) {
        let id = self.fresh_id();
        self.manual.push_front((id, t));
    }

    pub fn add_last(&mut self, t: Track) {
        let id = self.fresh_id();
        self.manual.push_back((id, t));
    }

    fn pos_of(&self, idx: usize) -> Option<usize> {
        self.order.iter().position(|&i| i == idx)
    }

    /// Track that `next()` would return, without advancing.
    pub fn peek_next(&self) -> Option<Track> {
        if self.repeat == RepeatMode::One && self.cur.is_some() {
            return self.cur.clone();
        }
        if let Some((_, t)) = self.manual.front() {
            return Some(t.clone());
        }
        if let Some(&i) = self.order.get(self.next_ctx) {
            return Some(self.tracks[i].clone());
        }
        if self.repeat == RepeatMode::All {
            return self.order.first().map(|&i| self.tracks[i].clone());
        }
        None
    }

    #[allow(clippy::should_implement_trait)]
    /// Advances to the next track. `None` at the end of the queue (current stays as is).
    pub fn next(&mut self) -> Option<Track> {
        if self.repeat == RepeatMode::One
            && let Some(c) = &self.cur
        {
            return Some(c.clone());
        }
        let (track, idx) = if let Some((id, t)) = self.manual.pop_front() {
            self.mark_played(id);
            (t, None)
        } else if let Some(&i) = self.order.get(self.next_ctx) {
            self.next_ctx += 1;
            self.mark_played(self.ids[i]);
            (self.tracks[i].clone(), Some(i))
        } else if self.repeat == RepeatMode::All && !self.order.is_empty() {
            let i = self.order[0];
            self.mark_played(self.ids[i]);
            self.next_ctx = 1;
            (self.tracks[i].clone(), Some(i))
        } else {
            return None;
        };
        if let Some(prev) = self.cur.take() {
            self.history.push((prev, self.cur_idx));
            if self.history.len() > MAX_HISTORY {
                self.history.remove(0);
            }
        }
        self.cur = Some(track.clone());
        self.cur_idx = idx;
        Some(track)
    }

    /// Like [`Queue::next`], but a manual skip: Repeat One does not keep the same track.
    pub fn skip(&mut self) -> Option<Track> {
        if self.repeat != RepeatMode::One {
            return self.next();
        }
        self.repeat = RepeatMode::Off;
        let t = self.next();
        self.repeat = RepeatMode::One;
        t
    }

    /// Goes back to the previously played track. Whether to restart the current track instead
    /// (position > 3 s) is the controller's decision.
    pub fn prev(&mut self) -> Option<Track> {
        let (track, idx) = self.history.pop()?;
        if let Some(left) = self.cur.take() {
            match self.cur_idx {
                // Manual track: it plays again when the user skips forward.
                None => {
                    let id = self.fresh_id();
                    self.manual.push_front((id, left));
                }
                Some(q) => {
                    if idx.is_none()
                        && let Some(p) = self.pos_of(q)
                    {
                        self.next_ctx = p;
                    }
                }
            }
        }
        if let Some(i) = idx
            && let Some(p) = self.pos_of(i)
        {
            self.next_ctx = p + 1;
        }
        self.cur = Some(track.clone());
        self.cur_idx = idx;
        Some(track)
    }

    /// Number of user-added tracks at the front of [`Queue::upcoming`].
    pub fn manual_len(&self) -> usize {
        self.manual.len()
    }

    /// Manual tracks first, then the rest of the context in play order.
    pub fn upcoming(&self) -> Vec<Track> {
        self.manual
            .iter()
            .map(|(_, t)| t.clone())
            .chain(
                self.order
                    .iter()
                    .skip(self.next_ctx)
                    .map(|&i| self.tracks[i].clone()),
            )
            .collect()
    }

    /// Stable entry ids of [`Queue::upcoming`], row for row. Unlike `provider:id` keys they
    /// tell duplicate tracks apart; they live only as long as the queue (not persisted).
    pub fn upcoming_ids(&self) -> Vec<u64> {
        self.manual
            .iter()
            .map(|(id, _)| *id)
            .chain(self.order.iter().skip(self.next_ctx).map(|&i| self.ids[i]))
            .collect()
    }

    /// Describes the rows `indices` of the upcoming list so a later
    /// [`Queue::restore_upcoming`] can undo their removal. Out-of-range and repeated indices
    /// are ignored.
    pub fn describe_removal(&self, indices: &[usize]) -> Vec<RemovedUpcoming> {
        let upcoming = self.upcoming();
        let ids = self.upcoming_ids();
        let manual = self.manual.len();
        let removed: BTreeSet<usize> = indices
            .iter()
            .copied()
            .filter(|&i| i < upcoming.len())
            .collect();
        let mut anchor: Option<u64> = None;
        let mut out = Vec::new();
        for (i, track) in upcoming.into_iter().enumerate() {
            if removed.contains(&i) {
                out.push(RemovedUpcoming {
                    index: i,
                    manual: i < manual,
                    id: ids[i],
                    track,
                    seq: self.play_seq,
                    anchor,
                });
            } else {
                anchor = Some(ids[i]);
            }
        }
        out
    }

    pub fn remove_upcoming(&mut self, i: usize) {
        let m = self.manual.len();
        if i < m {
            self.manual.remove(i);
        } else if self.next_ctx + (i - m) < self.order.len() {
            let idx = self.order.remove(self.next_ctx + (i - m));
            self.removed.insert(idx);
        }
    }

    /// Removes indices from a single upcoming snapshot, preserving playback and relative order.
    pub fn remove_upcoming_group(&mut self, indices: &[usize]) {
        let manual = self.manual.len();
        let mut indices: HashSet<_> = indices.iter().copied().collect();
        let mut index = 0;
        self.manual.retain(|_| {
            let keep = !indices.remove(&index);
            index += 1;
            keep
        });
        let mut position = 0;
        self.order.retain(|&track| {
            let current = position;
            position += 1;
            if current >= self.next_ctx && indices.contains(&(manual + current - self.next_ctx)) {
                self.removed.insert(track);
                false
            } else {
                true
            }
        });
    }

    /// Puts rows removed by [`Queue::remove_upcoming_group`] back. With `exact` (the list is
    /// still as the removal left it) every row returns to its old index; otherwise each row
    /// goes right after the surviving neighbour it followed (or at its old index when that
    /// neighbour is gone). `items` must be in ascending index order.
    pub fn restore_upcoming(&mut self, items: &[RemovedUpcoming], exact: bool) {
        let mut last: Option<(Option<u64>, usize)> = None;
        for item in items {
            let ids = self.upcoming_ids();
            if ids.contains(&item.id)
                || item.seq < self.play_floor
                || self.played.get(&item.id).is_some_and(|&p| p > item.seq)
            {
                continue;
            }
            let manual_len = self.manual.len();
            let total = manual_len + self.order.len().saturating_sub(self.next_ctx);
            let mut at = if exact {
                item.index
            } else {
                let after = match &item.anchor {
                    None => Some(0),
                    Some(id) => ids.iter().position(|x| x == id).map(|p| p + 1),
                };
                match (after, &last) {
                    (Some(_), Some((a, p))) if *a == item.anchor => p + 1,
                    (Some(p), _) => p,
                    (None, _) => item.index,
                }
            };
            at = at.min(total);
            if item.manual {
                let at = at.min(manual_len);
                self.manual.insert(at, (item.id, item.track.clone()));
                last = Some((item.anchor, at));
            } else {
                let at = at.max(manual_len);
                self.tracks.push(item.track.clone());
                self.ids.push(item.id);
                let new = self.tracks.len() - 1;
                let slot = (self.next_ctx + (at - manual_len)).min(self.order.len());
                self.order.insert(slot, new);
                last = Some((item.anchor, at));
            }
        }
    }

    /// Moves upcoming item `from` so that it ends up at index `to` of the upcoming list.
    pub fn move_upcoming(&mut self, from: usize, to: usize) {
        let total = self.manual.len() + self.order.len().saturating_sub(self.next_ctx);
        if from >= total || to >= total || from == to {
            return;
        }
        let m = self.manual.len();
        // Either a manual track or an index into `tracks`.
        let (manual_track, ctx_idx): (Option<(u64, Track)>, Option<usize>) = if from < m {
            (self.manual.remove(from), None)
        } else {
            (None, Some(self.order.remove(self.next_ctx + (from - m))))
        };
        let m = self.manual.len();
        if to < m {
            if let Some(i) = ctx_idx {
                // Now a manual entry; the context must not bring it back.
                self.removed.insert(i);
            }
            let entry = manual_track.unwrap_or_else(|| {
                let i = ctx_idx.expect("ctx");
                (self.ids[i], self.tracks[i].clone())
            });
            self.manual.insert(to, entry);
        } else {
            let idx = match (manual_track, ctx_idx) {
                (_, Some(i)) => i,
                (Some((id, t)), None) => {
                    self.tracks.push(t);
                    self.ids.push(id);
                    self.tracks.len() - 1
                }
                (None, None) => return,
            };
            let at = (self.next_ctx + (to - m)).min(self.order.len());
            self.order.insert(at, idx);
        }
    }

    /// Moves sorted distinct upcoming indices as a block, anchoring the grabbed row at `to`
    /// where possible. Crossing the manual/context boundary uses the single-row rules.
    pub fn move_upcoming_group(&mut self, indices: &[usize], from: usize, to: usize) {
        let Ok(grabbed) = indices.binary_search(&from) else {
            return;
        };
        let manual = self.manual.len();
        let context = self.order.len().saturating_sub(self.next_ctx);
        let total = manual + context;
        if from == to
            || to >= total
            || indices.last().is_some_and(|&end| end >= total)
            || indices.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return;
        }
        if indices.len() == 1 {
            self.move_upcoming(from, to);
            return;
        }

        enum Entry {
            Manual(u64, Track),
            Context(usize),
        }
        let remaining_manual = manual - indices.partition_point(|&i| i < manual);
        let start = to.saturating_sub(grabbed).min(total - indices.len());
        let boundary = if start < remaining_manual {
            remaining_manual + indices.len()
        } else {
            remaining_manual
        };
        let entries = self
            .manual
            .drain(..)
            .map(|(id, t)| Entry::Manual(id, t))
            .chain(
                self.order
                    .drain(self.next_ctx.min(self.order.len())..)
                    .map(Entry::Context),
            );
        let selected: HashSet<_> = indices.iter().copied().collect();
        let mut group = Vec::with_capacity(indices.len());
        let mut remainder = Vec::with_capacity(total - indices.len());
        for (i, entry) in entries.enumerate() {
            if selected.contains(&i) {
                group.push(entry);
            } else {
                remainder.push(entry);
            }
        }
        let tail = remainder.split_off(start);
        for (i, entry) in remainder.into_iter().chain(group).chain(tail).enumerate() {
            match (i < boundary, entry) {
                (true, Entry::Manual(id, track)) => self.manual.push_back((id, track)),
                (true, Entry::Context(idx)) => {
                    self.removed.insert(idx);
                    self.manual
                        .push_back((self.ids[idx], self.tracks[idx].clone()));
                }
                (false, Entry::Context(idx)) => self.order.push(idx),
                (false, Entry::Manual(id, track)) => {
                    self.order.push(self.tracks.len());
                    self.tracks.push(track);
                    self.ids.push(id);
                }
            }
        }
    }

    pub fn clear_upcoming(&mut self) {
        self.manual.clear();
        self.removed
            .extend(self.order.iter().skip(self.next_ctx).copied());
        self.next_ctx = self.order.len();
    }

    pub fn set_repeat(&mut self, r: RepeatMode) {
        self.repeat = r;
    }

    /// Turns shuffling on or off. `recent` holds `provider:id` keys of recently played tracks,
    /// which are pushed to the end of the shuffled order.
    pub fn set_shuffle(&mut self, on: bool, recent: &HashSet<String>) {
        self.recent = recent.clone();
        if self.shuffle == on && !on {
            return;
        }
        let resume = self.order.get(self.next_ctx).copied();
        self.shuffle = on;
        if self.tracks.is_empty() {
            return;
        }
        self.rebuild_order(self.cur_idx);
        if !on && self.cur_idx.is_none() {
            self.next_ctx = resume
                .and_then(|r| self.pos_of(r))
                .unwrap_or(self.order.len());
        }
    }
}
