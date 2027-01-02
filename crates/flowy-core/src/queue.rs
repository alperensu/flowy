//! The play queue: a context (album, playlist, ...) plus manually added tracks ("Sıradakiler").

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};

use flowy_plugin_api::Track;
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};

use crate::shuffle::{shuffle_spread, shuffle_weighted};
use crate::smart::{ARTIST_SPACING, artist_keys};

const MAX_HISTORY: usize = 200;
/// Smart shuffle: one recommended track after this many playlist tracks.
pub const SMART_EVERY: usize = 3;
/// Recommendations are placed only this many playlist tracks ahead (batches, not the whole list).
const SMART_WINDOW: usize = 3 * SMART_EVERY;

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
    /// A generated list, including the period for an archived weekly discovery.
    Automatic(String),
    Artist(String),
    Liked,
    History,
    Search,
    Radio,
    Single,
}

impl QueueSource {
    /// The `(kind, key)` under which a play from this source is kept
    /// (`flowy_store::PlayedSource`): albums, artists and the user's or YouTube playlists.
    /// Liked songs, the local music library, smart and generated lists and another computer's
    /// lists are none of these. The one place that decides it.
    pub fn played_key(&self) -> Option<(&'static str, String)> {
        let (kind, key) = match self {
            QueueSource::Album(id) => ("album", id.clone()),
            QueueSource::Artist(id) => ("artist", id.clone()),
            QueueSource::Playlist(id) => match crate::local_playlist_id(id) {
                Some(n) => ("local", n.to_string()),
                None if ["smart:", "automatic:", "lan:", "local:"]
                    .iter()
                    .any(|p| id.starts_with(p))
                    || id == "liked"
                    || id == "yerel-muzik" =>
                {
                    return None;
                }
                None => ("playlist", id.clone()),
            },
            _ => return None,
        };
        (!key.is_empty()).then_some((kind, key))
    }

    /// Public YouTube Music sources that another account can resolve.
    pub fn from_shared_id(id: &str) -> Option<Self> {
        if id.len() > 40
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            return None;
        }
        if id
            .strip_prefix("MPREb_")
            .is_some_and(|rest| !rest.is_empty())
        {
            Some(Self::Album(id.into()))
        } else if ["PL", "OLAK5uy_"]
            .iter()
            .any(|prefix| id.strip_prefix(prefix).is_some_and(|rest| !rest.is_empty()))
        {
            Some(Self::Playlist(id.into()))
        } else {
            None
        }
    }

    fn shared_id(&self) -> Option<&str> {
        let (Self::Album(id) | Self::Playlist(id)) = self else {
            return None;
        };
        (Self::from_shared_id(id).as_ref() == Some(self)).then_some(id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedContext {
    pub id: String,
    pub seed: Option<u64>,
    pub index: u32,
}

// The lower bits record the track that was at the front when the order was shuffled.
const SHARE_PIVOT_BITS: u32 = 12;
const SHARE_MAX_TRACKS: usize = 1 << SHARE_PIVOT_BITS;

fn share_pivot(seed: u64) -> usize {
    (seed as usize) & (SHARE_MAX_TRACKS - 1)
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
    /// Context indices the user removed from the upcoming list; kept out of rebuilt orders.
    removed: HashSet<usize>,
    /// Structural revision: bumped by every mutation (including track changes).
    rev: u64,
    /// Played track, original index (if any), whether it played as a suggestion and whether it
    /// came with the source (see `own`).
    history: Vec<(Track, Option<usize>, bool, bool)>,
    /// Entry ids that came with the context (the album, artist or list played): not the ones
    /// queued by hand or recommended, wherever they were moved since.
    own: HashSet<u64>,
    /// The current track is one of them.
    cur_own: bool,
    repeat: RepeatMode,
    shuffle: bool,
    share_seed: Option<u64>,
    context_edited: bool,
    recent: HashSet<String>,
    /// Add-recency rank (0 oldest .. 1 newest) by track key for the current context; absent
    /// keys are unknown. Only the normal shuffle reads it.
    recency: HashMap<String, f32>,
    /// Handed in by `set_context_with_recency`, taken over by the next context.
    recency_next: HashMap<String, f32>,
    source: Option<QueueSource>,
    rng: StdRng,
    /// Smart shuffle on for the playing playlist (recommendations only while shuffling).
    smart: bool,
    /// Entry ids of recommended tracks (they live in `tracks` like context entries).
    rec: HashSet<u64>,
    /// The current track is a recommended one.
    cur_rec: bool,
    /// The current track was purged (its artist was blocked): it may finish once, but neither
    /// Repeat One nor history brings it back.
    cur_purged: bool,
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
            rev: 0,
            removed: HashSet::new(),
            history: vec![],
            own: HashSet::new(),
            cur_own: false,
            repeat: RepeatMode::Off,
            shuffle: false,
            share_seed: None,
            context_edited: false,
            recent: HashSet::new(),
            recency: HashMap::new(),
            recency_next: HashMap::new(),
            source: None,
            rng,
            smart: false,
            rec: HashSet::new(),
            cur_rec: false,
            cur_purged: false,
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

    pub(crate) fn shared_context(&self) -> Option<SharedContext> {
        let id = self.source.as_ref()?.shared_id()?;
        if self.context_edited
            || !self.manual.is_empty()
            || !self.removed.is_empty()
            || self.smart_active()
            || self.repeat != RepeatMode::Off
            || (self.shuffle && self.share_seed.is_none())
        {
            return None;
        }
        Some(SharedContext {
            id: id.into(),
            seed: self.share_seed,
            index: u32::try_from(self.cur_idx?).ok()?,
        })
    }

    /// Replaces the context and makes `tracks[start]` current. Manually added tracks are kept.
    pub fn set_context(&mut self, tracks: Vec<Track>, start: usize, source: QueueSource) {
        self.set_context_order(tracks, start, source, None);
    }

    /// Like [`Queue::set_context`], with add-recency ranks (see `recency_ranks`) that make a
    /// shuffle lean slightly towards recently added tracks. Tracks missing from the map count
    /// as unknown.
    pub fn set_context_with_recency(
        &mut self,
        tracks: Vec<Track>,
        start: usize,
        source: QueueSource,
        recency: HashMap<String, f32>,
    ) {
        self.recency_next = recency;
        self.set_context_order(tracks, start, source, None);
    }

    pub(crate) fn set_shared_context(
        &mut self,
        tracks: Vec<Track>,
        start: usize,
        source: QueueSource,
        seed: Option<u64>,
    ) {
        self.manual.clear();
        self.repeat = RepeatMode::Off;
        self.shuffle = seed.is_some();
        self.set_context_order(tracks, start, source, seed);
    }

    fn set_context_order(
        &mut self,
        tracks: Vec<Track>,
        start: usize,
        source: QueueSource,
        seed: Option<u64>,
    ) {
        self.touch();
        self.recency = std::mem::take(&mut self.recency_next);
        self.history.clear();
        self.drop_recommendations();
        self.removed.clear();
        self.context_edited = false;
        self.share_seed = None;
        self.cur_rec = false;
        self.cur_purged = false;
        self.cur_own = false;
        self.own.clear();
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
        self.own = self.ids.iter().copied().collect();
        self.cur_own = true;

        self.cur_idx = Some(start);
        self.rebuild_order(Some(start), seed);
    }

    fn rebuild_order(&mut self, first: Option<usize>, seed: Option<u64>) {
        self.drop_recommendations();
        self.share_seed = None;
        let n = self.tracks.len();
        if !self.shuffle {
            self.order = (0..n).filter(|i| !self.removed.contains(i)).collect();
            self.next_ctx = first
                .and_then(|f| self.pos_of(f))
                .or_else(|| self.last_played_context_pos())
                .map_or(0, |p| p + 1);
            return;
        }
        let ids: Vec<String> = self.tracks.iter().map(track_key).collect();
        let artists: Vec<Option<String>> = self
            .tracks
            .iter()
            .map(|t| t.artists.first().map(|a| a.name.clone()))
            .collect();
        if n <= SHARE_MAX_TRACKS
            && let Some(start) = first
            && self
                .source
                .as_ref()
                .and_then(QueueSource::shared_id)
                .is_some()
        {
            let seed = seed
                .filter(|seed| share_pivot(*seed) < n)
                .unwrap_or_else(|| {
                    let random = self.rng.random_range(0..1u64 << 20);
                    (random << SHARE_PIVOT_BITS) | start as u64
                });
            let pivot = share_pivot(seed);
            let mut rng = StdRng::seed_from_u64(seed);
            let mut order = shuffle_spread(&ids, &artists, &HashSet::new(), &mut rng);
            order.retain(|&i| i != pivot && !self.removed.contains(&i));
            if !self.removed.contains(&pivot) {
                order.insert(0, pivot);
            }
            self.order = order;
            self.next_ctx = self.pos_of(start).map_or(0, |pos| pos + 1);
            self.share_seed = Some(seed);
            return;
        }
        let recency: Vec<Option<f32>> = ids.iter().map(|k| self.recency.get(k).copied()).collect();
        let mut perm = shuffle_weighted(&ids, &artists, &recency, &self.recent, &mut self.rng);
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

    /// Structural revision; changes on every mutation of the queue or the playing track.
    pub fn revision(&self) -> u64 {
        self.rev
    }

    pub(crate) fn restore_edit(&mut self, mut snapshot: Self) {
        snapshot.rev = self.rev.wrapping_add(1);
        snapshot.next_id = snapshot.next_id.max(self.next_id);
        *self = snapshot;
    }

    fn touch(&mut self) {
        self.rev += 1;
    }

    fn fresh_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    pub fn add_next(&mut self, t: Track) {
        self.touch();
        let id = self.fresh_id();
        self.manual.push_front((id, t));
    }

    pub fn add_last(&mut self, t: Track) {
        self.touch();
        let id = self.fresh_id();
        self.manual.push_back((id, t));
    }

    /// `tracks` go to the front of the manual part, in the given order (one revision bump).
    pub fn add_next_many(&mut self, tracks: Vec<Track>) {
        if tracks.is_empty() {
            return;
        }
        self.touch();
        for t in tracks.into_iter().rev() {
            let id = self.fresh_id();
            self.manual.push_front((id, t));
        }
    }

    /// `tracks` go to the end of the manual part, in the given order (one revision bump).
    pub fn add_last_many(&mut self, tracks: Vec<Track>) {
        if tracks.is_empty() {
            return;
        }
        self.touch();
        for t in tracks {
            let id = self.fresh_id();
            self.manual.push_back((id, t));
        }
    }

    /// Puts `tracks`, in the given order, in front of row `gap` of [`Queue::upcoming`]
    /// (a gap past the end appends to the context). A gap inside the manual part, or right
    /// after it, joins the manual part; a later one becomes part of the context.
    pub fn add_at(&mut self, gap: usize, tracks: Vec<Track>) {
        if tracks.is_empty() {
            return;
        }
        self.touch();
        let manual = self.manual.len();
        if gap <= manual {
            for (k, t) in tracks.into_iter().enumerate() {
                let id = self.fresh_id();
                self.manual.insert(gap + k, (id, t));
            }
            return;
        }
        self.context_edited = true;
        let at = (self.next_ctx + (gap - manual)).min(self.order.len());
        // Özgün sıradaki yeri: karıştırma kapanınca da sonraki şarkının önünde durur ve
        // çalma ondan sonra sürer. O şarkı özgün sırada çalanın gerisindeyse yeni şarkı
        // çalanın hemen ardına yazılır (geride kalmasın).
        let here = self
            .cur_idx
            .or_else(|| self.history.iter().rev().find_map(|(_, i, _, _)| *i));
        let ins = match self.order.get(at) {
            None => self.tracks.len(),
            Some(&next) if here.is_none_or(|h| next > h) => next,
            Some(_) => here.map_or(0, |h| h + 1),
        };
        let n = tracks.len();
        let shift = |i: usize| if i >= ins { i + n } else { i };
        self.order.iter_mut().for_each(|i| *i = shift(*i));
        self.removed = self.removed.drain().map(shift).collect();
        self.cur_idx = self.cur_idx.map(shift);
        for (_, idx, _, _) in &mut self.history {
            *idx = idx.map(shift);
        }
        let ids: Vec<u64> = tracks.iter().map(|_| self.fresh_id()).collect();
        self.ids.splice(ins..ins, ids);
        self.tracks.splice(ins..ins, tracks);
        self.order.splice(at..at, ins..ins + n);
    }

    /// Position in `order` of the most recently played context track that is still in the
    /// order. A playing recommendation (or manual track) has no place of its own there, so the
    /// original sequence continues after the track played before it.
    fn last_played_context_pos(&self) -> Option<usize> {
        self.history
            .iter()
            .rev()
            .filter_map(|(_, idx, _, _)| *idx)
            .find_map(|i| self.pos_of(i))
    }

    fn pos_of(&self, idx: usize) -> Option<usize> {
        self.order.iter().position(|&i| i == idx)
    }

    /// The entry id of the upcoming row `next()` would move to; `None` when it would repeat
    /// the current track or there is no next one.
    pub fn next_entry(&self) -> Option<u64> {
        if self.repeat == RepeatMode::One && self.cur.is_some() && !self.cur_purged {
            return None;
        }
        if let Some((id, _)) = self.manual.front() {
            return Some(*id);
        }
        let wrap = (self.repeat == RepeatMode::All).then_some(0);
        let pos = Some(self.next_ctx)
            .filter(|p| *p < self.order.len())
            .or(wrap)?;
        self.order.get(pos).map(|&i| self.ids[i])
    }

    /// Makes the upcoming row `entry` current, wherever it stands; the other rows keep their
    /// order. False when that row is no longer upcoming.
    pub fn advance_to_entry(&mut self, entry: u64) -> bool {
        if let Some(at) = self.manual.iter().position(|(id, _)| *id == entry) {
            let Some(row) = self.manual.remove(at) else {
                return false;
            };
            self.manual.push_front(row);
            self.skip();
            return true;
        }
        let Some(at) = self
            .order
            .iter()
            .skip(self.next_ctx)
            .position(|&i| self.ids[i] == entry)
        else {
            return false;
        };
        if at > 0 {
            self.context_edited = true;
            let idx = self.order.remove(self.next_ctx + at);
            self.order.insert(self.next_ctx, idx);
        }
        // The queued rows wait: this one was already playing when they were added.
        let manual = std::mem::take(&mut self.manual);
        self.skip();
        self.manual = manual;
        true
    }

    /// Track that `next()` would return, without advancing.
    pub fn peek_next(&self) -> Option<Track> {
        self.peek_ahead(0)
    }

    /// Zero-based lookahead in playback order, including repeat and manual entries.
    pub(crate) fn peek_ahead(&self, offset: usize) -> Option<Track> {
        if self.repeat == RepeatMode::One && self.cur.is_some() && !self.cur_purged {
            return self.cur.clone();
        }
        if let Some((_, t)) = self.manual.get(offset) {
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
            && !self.cur_purged
            && let Some(c) = &self.cur
        {
            return Some(c.clone());
        }
        let (track, idx, rec, own) = if let Some((id, t)) = self.manual.pop_front() {
            (t, None, self.rec.contains(&id), self.own.contains(&id))
        } else if let Some(&i) = self.order.get(self.next_ctx) {
            self.next_ctx += 1;
            (
                self.tracks[i].clone(),
                Some(i),
                self.rec.contains(&self.ids[i]),
                self.own.contains(&self.ids[i]),
            )
        } else if self.repeat == RepeatMode::All && !self.order.is_empty() {
            let i = self.order[0];
            self.next_ctx = 1;
            (
                self.tracks[i].clone(),
                Some(i),
                self.rec.contains(&self.ids[i]),
                self.own.contains(&self.ids[i]),
            )
        } else {
            return None;
        };
        self.touch();
        if let Some(prev) = self.cur.take()
            && !self.cur_purged
        {
            self.history
                .push((prev, self.cur_idx, self.cur_rec, self.cur_own));
            if self.history.len() > MAX_HISTORY {
                self.history.remove(0);
            }
        }
        self.cur_purged = false;
        self.cur = Some(track.clone());
        self.cur_idx = idx;
        self.cur_rec = rec;
        self.cur_own = own;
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
        let (track, idx, _, own) = self.history.pop()?;
        self.touch();
        let purged = std::mem::take(&mut self.cur_purged);
        if let Some(left) = self.cur.take()
            && !purged
        {
            match self.cur_idx {
                // Manual track: it plays again when the user skips forward.
                None => {
                    let id = self.fresh_id();
                    if self.cur_own {
                        self.own.insert(id);
                    }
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
        self.cur_rec = idx.is_some_and(|i| self.rec.contains(&self.ids[i]));
        self.cur_own = own;
        Some(track)
    }

    /// Entries of the context in play order: one full Repeat All pass.
    pub fn cycle_len(&self) -> usize {
        self.order.len()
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
    /// [`Queue::undo_removal`] can undo their removal. Out-of-range and repeated indices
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
        let mut out = Vec::new();
        for (i, track) in upcoming.into_iter().enumerate() {
            if removed.contains(&i) {
                out.push(RemovedUpcoming {
                    index: i,
                    manual: i < manual,
                    id: ids[i],
                    track,
                });
            }
        }
        out
    }

    pub fn remove_upcoming(&mut self, i: usize) {
        let before = self.upcoming_len();
        let m = self.manual.len();
        if i < m {
            self.manual.remove(i);
        } else if self.next_ctx + (i - m) < self.order.len() {
            let idx = self.order.remove(self.next_ctx + (i - m));
            self.removed.insert(idx);
        }
        if self.upcoming_len() != before {
            self.touch();
        }
    }

    fn upcoming_len(&self) -> usize {
        self.manual.len() + self.order.len().saturating_sub(self.next_ctx)
    }

    /// Removes indices from a single upcoming snapshot, preserving playback and relative order.
    pub fn remove_upcoming_group(&mut self, indices: &[usize]) {
        let before = self.upcoming_len();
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
        if self.upcoming_len() != before {
            self.touch();
        }
    }

    /// Undoes a removal: puts `items` (from [`Queue::describe_removal`]) back at their old
    /// indices under their old entry ids, but only if the queue is still exactly as the removal
    /// left it, i.e. [`Queue::revision`] equals `revision_after_removal`. A successful undo
    /// changes the revision, so the same record can never be applied twice. Returns whether
    /// anything was restored.
    pub fn undo_removal(&mut self, items: &[RemovedUpcoming], revision_after_removal: u64) -> bool {
        if self.rev != revision_after_removal || items.is_empty() {
            return false;
        }
        self.restore_upcoming(items);
        true
    }

    /// `items` must be in ascending index order.
    fn restore_upcoming(&mut self, items: &[RemovedUpcoming]) {
        self.touch();
        self.context_edited = true;
        for item in items {
            if self.upcoming_ids().contains(&item.id) {
                continue;
            }
            let manual_len = self.manual.len();
            let total = manual_len + self.order.len().saturating_sub(self.next_ctx);
            let at = item.index.min(total);
            if item.manual {
                self.manual
                    .insert(at.min(manual_len), (item.id, item.track.clone()));
            } else {
                let at = at.max(manual_len);
                self.tracks.push(item.track.clone());
                self.ids.push(item.id);
                let new = self.tracks.len() - 1;
                let slot = (self.next_ctx + (at - manual_len)).min(self.order.len());
                self.order.insert(slot, new);
            }
        }
    }

    /// Moves upcoming item `from` so that it ends up at index `to` of the upcoming list.
    pub fn move_upcoming(&mut self, from: usize, to: usize) {
        let total = self.manual.len() + self.order.len().saturating_sub(self.next_ctx);
        if from >= total || to >= total || from == to {
            return;
        }
        self.touch();
        self.context_edited = true;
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
        // A lone row dropped where it is stays put; a block can still move when `to == from`
        // (the other selected rows gather around the grabbed one).
        if (indices.len() == 1 && from == to)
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
        self.touch();
        self.context_edited = true;

        #[allow(clippy::large_enum_variant)] // short-lived local, boxing would only add allocations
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

    // ---- smart shuffle ------------------------------------------------------------------

    /// Smart shuffle is switched on for the playing playlist.
    pub fn smart(&self) -> bool {
        self.smart
    }

    /// Switching it off also removes the pending recommendations (the playing track stays).
    pub fn set_smart(&mut self, on: bool) -> usize {
        let turning_off = self.smart && !on;
        self.smart = on;
        if on {
            return 0;
        }
        let removed = self.remove_recommended();
        // A removal undo must not resurrect recommendations after smart shuffle is off.
        if turning_off && removed == 0 {
            self.touch();
        }
        removed
    }

    /// Recommendations are inserted only while smart shuffle and shuffle are both on.
    pub fn smart_active(&self) -> bool {
        self.smart && self.shuffle
    }

    /// Whether the playing track comes from the queue's context (not queued by hand and not
    /// a recommendation): the only plays that count as "started from" the context's playlist.
    pub fn current_from_context(&self) -> bool {
        self.cur_idx.is_some() && !self.cur_rec
    }

    /// The playing track came with the source it is played from (see `own`): only then does a
    /// listen count for that album, artist or list.
    pub fn current_from_source(&self) -> bool {
        self.cur_own && !self.cur_rec
    }

    /// [`Queue::current_from_source`] of the current track followed by the rows of
    /// [`Queue::upcoming`], for saving the queue.
    pub fn from_source_flags(&self) -> (bool, Vec<bool>) {
        let upcoming = self
            .upcoming_ids()
            .iter()
            .map(|id| self.own.contains(id))
            .collect();
        (self.current_from_source(), upcoming)
    }

    /// After a saved queue was made the context: `flags` says, track by track in the order
    /// given to `set_context`, which ones came with the source. Anything that does not line up
    /// counts for no source.
    pub fn restore_from_source(&mut self, flags: &[bool]) {
        let fits = flags.len() == self.ids.len();
        self.own = self
            .ids
            .iter()
            .zip(flags)
            .filter(|(_, own)| fits && **own)
            .map(|(id, _)| *id)
            .collect();
        self.cur_own = self
            .cur_idx
            .is_some_and(|i| self.own.contains(&self.ids[i]));
    }

    /// Whether the playing track was a recommendation.
    pub fn current_recommended(&self) -> bool {
        self.cur_rec
    }

    /// For each row of [`Queue::upcoming`]: is it a recommendation?
    pub fn upcoming_recommended(&self) -> Vec<bool> {
        self.manual
            .iter()
            .map(|(id, _)| self.rec.contains(id))
            .chain(
                self.order
                    .iter()
                    .skip(self.next_ctx)
                    .map(|&i| self.rec.contains(&self.ids[i])),
            )
            .collect()
    }

    /// The pending recommendation at `index` in the upcoming list, if any.
    pub(crate) fn upcoming_recommendation(&self, index: usize) -> Option<&Track> {
        let (id, track) = if index < self.manual.len() {
            let (id, track) = &self.manual[index];
            (*id, track)
        } else {
            let &i =
                self.order[self.next_ctx.min(self.order.len())..].get(index - self.manual.len())?;
            (self.ids[i], &self.tracks[i])
        };
        self.rec.contains(&id).then_some(track)
    }

    /// `provider:id` keys of the recommendations in the queue (upcoming or in play order).
    pub fn recommendation_keys(&self) -> HashSet<String> {
        self.manual
            .iter()
            .filter(|(id, _)| self.rec.contains(id))
            .map(|(_, t)| track_key(t))
            .chain(
                self.order
                    .iter()
                    .filter(|&&i| self.rec.contains(&self.ids[i]))
                    .map(|&i| track_key(&self.tracks[i])),
            )
            .collect()
    }

    /// Whether the track `key` is still in the queue (playing, manual or in the play order).
    pub fn holds_track(&self, key: &str) -> bool {
        self.cur.iter().any(|t| track_key(t) == key)
            || self.manual.iter().any(|(_, t)| track_key(t) == key)
            || self
                .order
                .iter()
                .any(|&i| track_key(&self.tracks[i]) == key)
    }

    /// Artists that a new recommendation may not share with the tracks just played or queued
    /// within the artist spacing.
    fn blocked_artists(&self) -> HashSet<String> {
        let just_played: HashSet<String> = self
            .cur
            .iter()
            .map(|track| (track, self.cur_rec))
            .chain(
                self.history
                    .iter()
                    .rev()
                    .map(|(track, _, rec, _)| (track, *rec)),
            )
            .take(ARTIST_SPACING - 1)
            .filter(|(_, rec)| *rec)
            .flat_map(|(track, _)| artist_keys(track))
            .collect();
        let queued: HashSet<String> = (0..ARTIST_SPACING - 1)
            .map_while(|i| self.upcoming_entry_at(i))
            .filter(|(_, rec)| *rec)
            .flat_map(|(track, _)| artist_keys(track))
            .collect();
        just_played.union(&queued).cloned().collect()
    }

    /// How many pool tracks could be placed now. Each artist counts once: two pooled tracks by
    /// the same artist can still only be placed one after the other.
    pub fn placeable_count(&self, pool: &VecDeque<Track>) -> usize {
        if !self.smart_active() {
            return 0;
        }
        let blocked = self.blocked_artists();
        let mut taken: HashSet<String> = HashSet::new();
        let mut count = 0;
        for track in pool {
            let artists: Vec<String> = artist_keys(track).collect();
            if artists
                .iter()
                .all(|a| !blocked.contains(a) && !taken.contains(a))
            {
                taken.extend(artists);
                count += 1;
            }
        }
        count
    }

    /// Keeps only the pool tracks that can be placed now, at most one per artist (the first
    /// one wins). The others do not use up the pool's room; dropped ones are fetched again
    /// later if they are still wanted.
    pub fn retain_placeable(&self, pool: &mut VecDeque<Track>) {
        if !self.smart_active() {
            return;
        }
        let blocked = self.blocked_artists();
        let mut taken: HashSet<String> = HashSet::new();
        pool.retain(|track| {
            let artists: Vec<String> = artist_keys(track).collect();
            if artists
                .iter()
                .any(|a| blocked.contains(a) || taken.contains(a))
            {
                return false;
            }
            taken.extend(artists);
            true
        });
    }

    /// Recommendations still waiting in the upcoming list.
    pub fn pending_recommendations(&self) -> usize {
        self.upcoming_recommended()
            .into_iter()
            .filter(|r| *r)
            .count()
    }

    /// `provider:id` keys of what is playing or queued, recommendations excluded: the
    /// playlist's own tracks, the manual queue and the current track.
    pub fn context_keys(&self) -> HashSet<String> {
        self.tracks
            .iter()
            .zip(&self.ids)
            .filter(|(_, id)| !self.rec.contains(id))
            .map(|(t, _)| track_key(t))
            .chain(
                self.manual
                    .iter()
                    .filter(|(id, _)| !self.rec.contains(id))
                    .map(|(_, t)| track_key(t)),
            )
            .chain(self.cur.iter().map(track_key))
            .collect()
    }

    /// The playing context in playlist order, with the nearest played context track
    /// as anchor while a manual track or a recommendation plays.
    pub(crate) fn smart_context(&self) -> (Vec<&Track>, usize) {
        let is_context = |i: usize| !self.removed.contains(&i) && !self.rec.contains(&self.ids[i]);
        let anchor = self
            .cur_idx
            .filter(|&i| is_context(i))
            .or_else(|| {
                self.history
                    .iter()
                    .rev()
                    .filter_map(|(_, idx, _, _)| *idx)
                    .find(|&i| is_context(i))
            })
            .unwrap_or(0);
        let mut current = 0;
        let mut playlist = Vec::new();
        for (i, track) in self
            .tracks
            .iter()
            .enumerate()
            .filter(|(i, _)| is_context(*i))
        {
            if i <= anchor {
                current = playlist.len();
            }
            playlist.push(track);
        }
        (playlist, current)
    }

    /// Up to `n` playlist tracks played most recently (the playing one first), as seeds.
    pub fn recent_seeds(&self, n: usize) -> Vec<Track> {
        let mut out = Vec::new();
        if let Some(c) = &self.cur
            && !self.cur_rec
        {
            out.push(c.clone());
        }
        for (t, idx, _, _) in self.history.iter().rev() {
            if out.len() >= n {
                break;
            }
            if idx.is_some_and(|i| !self.rec.contains(&self.ids[i])) {
                out.push(t.clone());
            }
        }
        out.truncate(n);
        out
    }

    /// Playlist tracks played in a row right before the upcoming list (capped at
    /// [`SMART_EVERY`]); a recommendation (or the start of the queue) ends the run.
    fn played_run(&self) -> usize {
        let mut run = 0;
        // Manual ("Sıradakiler") tracks are listened to like playlist tracks; only a
        // recommendation (or the start of the queue) ends the run.
        let mut it = std::iter::once((self.cur.is_some(), self.cur_rec)).chain(
            self.history
                .iter()
                .rev()
                .map(|(_, _, recommended, _)| (true, *recommended)),
        );
        while run < SMART_EVERY {
            match it.next() {
                Some((true, false)) => run += 1,
                _ => break,
            }
        }
        run
    }

    fn upcoming_entry_at(&self, pos: usize) -> Option<(&Track, bool)> {
        if let Some((id, track)) = self.manual.get(pos) {
            return Some((track, self.rec.contains(id)));
        }
        let base = self.next_ctx.min(self.order.len());
        self.order
            .get(base + pos - self.manual.len())
            .map(|&i| (&self.tracks[i], self.rec.contains(&self.ids[i])))
    }

    /// Takes recommendations from `pool` and inserts one after every [`SMART_EVERY`] playlist
    /// tracks of the upcoming list, a few tracks ahead only. The count runs over the real
    /// playback order: manually added tracks come first and count like playlist tracks.
    /// Returns how many were placed.
    pub fn place_recommendations(&mut self, pool: &mut VecDeque<Track>) -> usize {
        if !self.smart_active() || pool.is_empty() {
            return 0;
        }
        // Whatever is already playing or queued is never recommended again.
        let mut present: HashSet<String> = self.manual.iter().map(|(_, t)| track_key(t)).collect();
        present.extend(self.cur.iter().map(track_key));
        present.extend(self.order.iter().map(|&i| track_key(&self.tracks[i])));
        pool.retain(|track| present.insert(track_key(track)));

        let mut previous: VecDeque<Vec<String>> = self
            .cur
            .iter()
            .map(|track| (track, self.cur_rec))
            .chain(
                self.history
                    .iter()
                    .rev()
                    .map(|(track, _, rec, _)| (track, *rec)),
            )
            .take(ARTIST_SPACING - 1)
            .map(|(track, rec)| {
                if rec {
                    artist_keys(track).collect()
                } else {
                    Vec::new()
                }
            })
            .collect();
        let mut run = self.played_run();
        // Virtual position in the upcoming list: manual entries, then `order` from `next_ctx`.
        let mut pos = 0;
        let (mut scanned, mut placed) = (0, 0);
        while !pool.is_empty() {
            if run >= SMART_EVERY {
                if !self.upcoming_entry_at(pos).is_some_and(|(_, rec)| rec) {
                    let nearby: HashSet<_> = previous
                        .iter()
                        .flatten()
                        .cloned()
                        .chain(
                            (pos..pos + ARTIST_SPACING - 1)
                                .map_while(|i| self.upcoming_entry_at(i))
                                .filter(|(_, rec)| *rec)
                                .flat_map(|(track, _)| artist_keys(track)),
                        )
                        .collect();
                    if let Some(i) = pool
                        .iter()
                        .position(|t| artist_keys(t).all(|a| !nearby.contains(&a)))
                        && let Some(t) = pool.remove(i)
                    {
                        previous.push_front(artist_keys(&t).collect());
                        previous.truncate(ARTIST_SPACING - 1);
                        let id = self.fresh_id();
                        self.rec.insert(id);
                        let manual = self.manual.len();
                        if pos < manual {
                            self.manual.insert(pos, (id, t));
                        } else {
                            self.tracks.push(t);
                            self.ids.push(id);
                            let at = (self.next_ctx.min(self.order.len()) + pos - manual)
                                .min(self.order.len());
                            self.order.insert(at, self.tracks.len() - 1);
                        }
                        pos += 1;
                        placed += 1;
                    }
                }
                run = 0;
            }
            let Some((track, is_rec)) = self.upcoming_entry_at(pos) else {
                break;
            };
            if scanned >= SMART_WINDOW {
                break;
            }
            previous.push_front(if is_rec {
                artist_keys(track).collect()
            } else {
                Vec::new()
            });
            previous.truncate(ARTIST_SPACING - 1);
            if is_rec {
                run = 0;
            } else {
                run += 1;
                scanned += 1;
            }
            pos += 1;
        }
        if placed > 0 {
            self.touch();
        }
        placed
    }

    /// Removes the recommendations from the upcoming list; returns how many went.
    pub fn remove_recommended(&mut self) -> usize {
        self.remove_upcoming_matching(true, |_| true)
    }

    /// Removes every upcoming track (recommended or not) the predicate selects; the playing
    /// track stays. Returns how many rows went.
    pub fn remove_upcoming_where(&mut self, matches: impl Fn(&Track) -> bool) -> usize {
        self.remove_upcoming_matching(false, matches)
    }

    /// Like [`Queue::remove_upcoming_where`], and the tracks already played (history, the play
    /// order behind the cursor) and the playing one are dropped too, so Repeat All, Repeat One
    /// and "previous" never bring them back. The playing track itself keeps playing once.
    pub fn purge_where(&mut self, matches: impl Fn(&Track) -> bool) -> usize {
        let mut gone = self.remove_manual_matching(false, &matches);
        gone += self.purge_order_and_history(false, &matches);
        if !self.cur_purged && self.cur.as_ref().is_some_and(&matches) {
            self.cur_purged = true;
            gone += 1;
        }
        if gone > 0 {
            self.touch();
        }
        gone
    }

    fn remove_recommended_matching(&mut self, matches: impl Fn(&Track) -> bool) -> usize {
        self.remove_upcoming_matching(true, matches)
    }

    fn remove_upcoming_matching(
        &mut self,
        only_recommended: bool,
        matches: impl Fn(&Track) -> bool,
    ) -> usize {
        let gone = self.remove_manual_matching(only_recommended, &matches)
            + self.remove_order_matching(self.next_ctx, only_recommended, matches);
        if gone > 0 {
            self.touch();
        }
        gone
    }

    fn remove_manual_matching(
        &mut self,
        only_recommended: bool,
        matches: impl Fn(&Track) -> bool,
    ) -> usize {
        let before = self.manual.len();
        self.manual
            .retain(|(id, t)| (only_recommended && !self.rec.contains(id)) || !matches(t));
        before - self.manual.len()
    }

    fn remove_order_matching(
        &mut self,
        from: usize,
        only_recommended: bool,
        matches: impl Fn(&Track) -> bool,
    ) -> usize {
        let before = self.order.len();
        let mut pos = 0;
        let mut removed_before_next = 0;
        let (rec, ids, tracks, removed) = (&self.rec, &self.ids, &self.tracks, &mut self.removed);
        self.order.retain(|&i| {
            let at = pos;
            pos += 1;
            if at >= from && (!only_recommended || rec.contains(&ids[i])) && matches(&tracks[i]) {
                removed.insert(i);
                removed_before_next += usize::from(at < self.next_ctx);
                false
            } else {
                true
            }
        });
        self.next_ctx -= removed_before_next;
        before - self.order.len()
    }

    fn purge_order_and_history(
        &mut self,
        only_recommended: bool,
        matches: impl Fn(&Track) -> bool,
    ) -> usize {
        let before = self.history.len();
        self.history.retain(|(t, _, _, _)| !matches(t));
        before - self.history.len() + self.remove_order_matching(0, only_recommended, matches)
    }

    /// Recommendations leave the play order on a reshuffle or when shuffle goes off; the
    /// playing one only keeps its mark.
    fn drop_recommendations(&mut self) {
        if self.rec.is_empty() {
            return;
        }
        self.manual.retain(|(id, _)| !self.rec.contains(id));
        for (i, id) in self.ids.iter().enumerate() {
            if self.rec.contains(id) {
                self.removed.insert(i);
            }
        }
        self.rec.clear();
    }

    /// The track `key` stops being a recommendation (it was added to the playlist).
    pub fn adopt_recommended(&mut self, key: &str) -> bool {
        let ids: Vec<u64> = self
            .tracks
            .iter()
            .zip(&self.ids)
            .filter(|(t, id)| self.rec.contains(id) && track_key(t) == key)
            .map(|(_, id)| *id)
            .collect();
        // Added to the playlist: from now on it is one of its tracks.
        for id in &ids {
            self.rec.remove(id);
            self.own.insert(*id);
        }
        let current = self.cur.as_ref().is_some_and(|c| track_key(c) == key);
        if current && self.cur_rec {
            self.cur_rec = false;
            self.cur_own = true;
        }
        if !ids.is_empty() || current {
            self.touch();
        }
        !ids.is_empty()
    }

    /// Removes the upcoming recommendation `key` from the queue; returns how many rows went.
    pub fn remove_recommended_key(&mut self, key: &str) -> usize {
        let gone = self.remove_recommended_matching(|t| track_key(t) == key);
        if gone == 0 {
            // Reddedilen öneri zaten kuyrukta değilse (örn. toplu silmeyle gitti) bile
            // revizyon değişir; eski bir geri alma kaydı engellenen öneriyi geri getiremez.
            self.touch();
        }
        gone
    }

    /// Prunes a blocked identity from upcoming, repeat order and back history.
    /// Returns whether the current engine track also has this identity.
    pub(crate) fn prune_track(&mut self, key: &str) -> bool {
        let matches = |t: &Track| track_key(t) == key;
        self.remove_manual_matching(false, matches);
        self.purge_order_and_history(false, matches);
        self.touch();
        self.cur
            .as_ref()
            .is_some_and(|track| track_key(track) == key)
    }

    /// A rejected recommendation leaves no trace: not in the played history (Prev), not in
    /// the play order (a wrapped Repeat All), and the playing copy loses its mark.
    pub fn forget_rejected(&mut self, key: &str) {
        self.purge_order_and_history(true, |t| track_key(t) == key);
        if self.cur.as_ref().is_some_and(|c| track_key(c) == key) {
            self.cur_rec = false;
        }
        self.touch();
    }

    /// The playing track is dropped (the queue ran out at a rejected recommendation), so Play
    /// has nothing to replay.
    pub fn clear_current(&mut self) {
        self.cur = None;
        self.cur_idx = None;
        self.cur_rec = false;
        self.cur_own = false;
        self.touch();
    }

    pub fn clear_manual(&mut self) {
        if !self.manual.is_empty() {
            self.touch();
            self.manual.clear();
        }
    }

    pub fn clear_upcoming(&mut self) {
        if self.upcoming_len() == 0 {
            return;
        }
        self.touch();
        self.manual.clear();
        self.removed
            .extend(self.order.iter().skip(self.next_ctx).copied());
        self.next_ctx = self.order.len();
    }

    /// Keys of recently played tracks, pushed to the end of the next shuffled order.
    pub fn set_recent(&mut self, recent: &HashSet<String>) {
        self.recent = recent.clone();
    }

    /// Sets the shuffle flag without touching the play order: used when a saved queue (already in
    /// its saved play order) is restored, so it is not shuffled again.
    pub fn set_shuffle_flag(&mut self, on: bool) {
        self.shuffle = on;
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
        self.touch();
        self.rebuild_order(self.cur_idx, None);
        if !on && self.cur_idx.is_none() {
            self.next_ctx = resume
                .and_then(|r| self.pos_of(r))
                .unwrap_or(self.order.len());
        }
    }
}
