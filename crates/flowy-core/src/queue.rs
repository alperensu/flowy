//! The play queue: a context (album, playlist, ...) plus manually added tracks ("Sıradakiler").

use std::collections::{HashSet, VecDeque};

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
    manual: VecDeque<Track>,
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
        self.removed.clear();
        self.source = Some(source);
        if start >= tracks.len() {
            self.tracks.clear();
            self.order.clear();
            self.next_ctx = 0;
            self.cur = None;
            self.cur_idx = None;
            return;
        }
        self.tracks = tracks;
        self.cur = Some(self.tracks[start].clone());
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

    pub fn add_next(&mut self, t: Track) {
        self.manual.push_front(t);
    }

    pub fn add_last(&mut self, t: Track) {
        self.manual.push_back(t);
    }

    fn pos_of(&self, idx: usize) -> Option<usize> {
        self.order.iter().position(|&i| i == idx)
    }

    /// Track that `next()` would return, without advancing.
    pub fn peek_next(&self) -> Option<Track> {
        self.peek_ahead(0)
    }

    /// Zero-based lookahead in playback order, including repeat and manual entries.
    pub(crate) fn peek_ahead(&self, offset: usize) -> Option<Track> {
        if self.repeat == RepeatMode::One && self.cur.is_some() {
            return self.cur.clone();
        }
        if let Some(t) = self.manual.get(offset) {
            return Some(t.clone());
        }
        let mut pos = self.next_ctx + offset - self.manual.len();
        if self.repeat == RepeatMode::All && !self.order.is_empty() {
            pos %= self.order.len();
        }
        self.order.get(pos).map(|&i| self.tracks[i].clone())
    }

    #[allow(clippy::should_implement_trait)]
    /// Advances to the next track. `None` at the end of the queue (current stays as is).
    pub fn next(&mut self) -> Option<Track> {
        if self.repeat == RepeatMode::One
            && let Some(c) = &self.cur
        {
            return Some(c.clone());
        }
        let (track, idx) = if let Some(t) = self.manual.pop_front() {
            (t, None)
        } else if let Some(&i) = self.order.get(self.next_ctx) {
            self.next_ctx += 1;
            (self.tracks[i].clone(), Some(i))
        } else if self.repeat == RepeatMode::All && !self.order.is_empty() {
            let i = self.order[0];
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
                None => self.manual.push_front(left),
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
            .cloned()
            .chain(
                self.order
                    .iter()
                    .skip(self.next_ctx)
                    .map(|&i| self.tracks[i].clone()),
            )
            .collect()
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

    /// Moves upcoming item `from` so that it ends up at index `to` of the upcoming list.
    pub fn move_upcoming(&mut self, from: usize, to: usize) {
        let total = self.manual.len() + self.order.len().saturating_sub(self.next_ctx);
        if from >= total || to >= total || from == to {
            return;
        }
        let m = self.manual.len();
        // Either a manual track or an index into `tracks`.
        let (manual_track, ctx_idx) = if from < m {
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
            let t = manual_track.unwrap_or_else(|| self.tracks[ctx_idx.expect("ctx")].clone());
            self.manual.insert(to, t);
        } else {
            let idx = match (manual_track, ctx_idx) {
                (_, Some(i)) => i,
                (Some(t), None) => {
                    self.tracks.push(t);
                    self.tracks.len() - 1
                }
                (None, None) => return,
            };
            let at = (self.next_ctx + (to - m)).min(self.order.len());
            self.order.insert(at, idx);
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
