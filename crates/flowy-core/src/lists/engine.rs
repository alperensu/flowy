//! Keeps the lists up to date: local ones whenever their period turns, network ones in one
//! background round a day with at most three requests at a time.
//!
//! All database work runs on the blocking pool or in the synchronous methods, which the caller
//! keeps off the UI thread.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use flowy_plugin_api::{ErrorKind, MetadataProvider, ProviderResult, Track, with_timeout};
use flowy_store::{Excluded, STATS_ENABLED_KEY, Store, StoredList, local_utc_offset_min};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use super::build::{self, Artist, Profile, Release, Rng, song_key};
use super::gate::{Gate, HistoryIndex};
use super::period::{self, Cadence, LocalNow};
use super::radio::RadioPool;
use super::{
    DISCOVERY_WEEKS_KEPT, LISTS_ENABLED_KEY, ListContent, ListId, ListState, ListView,
    MAX_DAILY_MIXES, MIN_COUNTED_LISTENS,
};
use crate::queue::track_key;
use crate::smart::hidden_artist_set;

/// Requests to the provider at the same time, across everything the lists do.
const PARALLEL_REQUESTS: usize = 3;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
/// Artists whose discography "new releases" looks at.
const RELEASE_ARTISTS: usize = 15;
/// Artists whose seen releases are remembered: the listened ones, in rank order.
const RELEASE_ARTISTS_KEPT: usize = 100;
const TRACKS_PER_RELEASE: usize = 3;
/// Local day of the last background round.
const ROUND_DAY_KEY: &str = "lists.round_day";
/// A tag is offered as a mood word once it marks this many songs.
const MOOD_MIN_SONGS: usize = 5;

/// Why no request may go out now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Postponed {
    Offline,
    Metered,
    GameMode,
}

/// The device's state, asked by the caller at the time of the call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Conditions {
    pub online: bool,
    /// See [`crate::network::metered`].
    pub metered: bool,
    pub game_mode: bool,
}

impl Conditions {
    fn postponed(self) -> Option<Postponed> {
        if !self.online {
            Some(Postponed::Offline)
        } else if self.game_mode {
            Some(Postponed::GameMode)
        } else if self.metered {
            Some(Postponed::Metered)
        } else {
            None
        }
    }
}

type ConditionsCheck = Arc<dyn Fn() -> Conditions + Send + Sync>;

impl Default for Conditions {
    fn default() -> Self {
        Conditions {
            online: true,
            metered: false,
            game_mode: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoundOutcome {
    /// Turned off in settings.
    Disabled,
    Postponed(Postponed),
    /// Today's round already ran.
    AlreadyRan,
    NothingDue,
    Done {
        refreshed: usize,
        failed: usize,
    },
}

/// Answer to a "refresh" the user asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refreshed {
    Updated,
    /// The old list is still there.
    Failed,
    Offline,
    /// Too little history, or nothing to build this list from.
    Unavailable,
}

type Clock = Arc<dyn Fn() -> LocalNow + Send + Sync>;

#[derive(Clone)]
pub struct ListEngine {
    inner: Arc<Inner>,
}

struct Inner {
    store: Store,
    meta: Arc<dyn MetadataProvider>,
    clock: Clock,
    slots: Arc<Semaphore>,
    /// One generation over the network at a time.
    round: tokio::sync::Mutex<()>,
    /// Snoozed during a private session: never written to disk.
    private_snoozed: Mutex<Vec<Track>>,
    history: Mutex<HistoryIndex>,
    /// Runs between `save_copy`'s read and its write.
    #[cfg(test)]
    before_copy: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Runs between `shortage()` and `profile()`.
    #[cfg(test)]
    before_profile: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

/// What a read may show now: why personal lists have nothing, and which songs stay out.
struct Visibility {
    shortage: Option<ListState>,
    generation: i64,
    gate: Gate,
}

impl Visibility {
    /// A stored snapshot as it may be shown, copied or played now.
    fn content(&self, id: ListId, stored: &str) -> ListContent {
        if self.shortage.is_some() {
            return ListContent::default();
        }
        let mut content = parse(stored);
        content.tracks.retain(|t| self.gate.admits(t));
        if id == ListId::ArtistMix
            && content
                .artists
                .first()
                .is_some_and(|a| self.gate.hides_name(a))
        {
            // The mix is built around the hidden artist: none of it stays.
            content.tracks.clear();
        }
        content.artists.retain(|a| !self.gate.hides_name(a));
        content
    }
}

/// An answer of the provider; `None` inside: it says there is no such thing.
type Answer<T> = Option<Option<T>>;

/// One list to make and the radios it needs.
struct Plan {
    id: ListId,
    nonce: u32,
    seeds: Vec<String>,
}

fn system_clock() -> Clock {
    Arc::new(|| LocalNow {
        unix_ms: flowy_store::unix_now_ms(),
        utc_offset_min: local_utc_offset_min(),
    })
}

fn parse(content: &str) -> ListContent {
    serde_json::from_str(content).unwrap_or_default()
}

fn warn(what: &str, error: &dyn std::fmt::Display) {
    eprintln!("[uyarı] flowy-core lists: {what}: {error}");
}

impl ListEngine {
    /// Works on its own database connection, so generation never holds up the caller's.
    pub fn new(store: &Store, meta: Arc<dyn MetadataProvider>) -> ListEngine {
        Self::with_clock(store, meta, system_clock())
    }

    /// With an injected clock (tests).
    pub fn with_clock(
        store: &Store,
        meta: Arc<dyn MetadataProvider>,
        clock: Arc<dyn Fn() -> LocalNow + Send + Sync>,
    ) -> ListEngine {
        ListEngine {
            inner: Arc::new(Inner {
                store: store.reopen().unwrap_or_else(|| store.clone()),
                meta,
                clock,
                slots: Arc::new(Semaphore::new(PARALLEL_REQUESTS)),
                round: tokio::sync::Mutex::new(()),
                private_snoozed: Mutex::default(),
                history: Mutex::default(),
                #[cfg(test)]
                before_copy: Mutex::default(),
                #[cfg(test)]
                before_profile: Mutex::default(),
            }),
        }
    }

    #[cfg(test)]
    pub(super) fn history_rows_read(&self) -> usize {
        self.inner
            .history
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .rows_read
    }

    #[cfg(test)]
    pub(super) fn before_copy(&self, run: impl FnOnce() + Send + 'static) {
        *self
            .inner
            .before_copy
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(Box::new(run));
    }

    #[cfg(test)]
    pub(super) fn before_profile(&self, run: impl FnOnce() + Send + 'static) {
        *self
            .inner
            .before_profile
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(Box::new(run));
    }

    fn private(&self) -> MutexGuard<'_, Vec<Track>> {
        self.inner
            .private_snoozed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    fn store(&self) -> &Store {
        &self.inner.store
    }

    fn now(&self) -> LocalNow {
        (self.inner.clock)()
    }

    /// Unix ms the history windows of a list's current period are measured from.
    fn anchor(&self, cadence: Cadence, now: LocalNow) -> (i64, i64) {
        let day = cadence.first_day(cadence.period(now));
        (period::day_start_ms(day, now.utc_offset_min), day)
    }

    /// The history index, brought up to date with the new listens.
    fn history(&self) -> anyhow::Result<MutexGuard<'_, HistoryIndex>> {
        let mut history = self.inner.history.lock().unwrap_or_else(|e| e.into_inner());
        history.sync(self.store())?;
        Ok(history)
    }

    /// The gate over `excluded` as of now.
    fn gate(&self, excluded: Excluded) -> anyhow::Result<Gate> {
        let hidden = hidden_artist_set(&self.store().hidden_artists()?);
        Ok(Gate::new(&excluded, &*self.history()?, hidden))
    }

    fn profile(&self, generation: i64) -> anyhow::Result<Profile> {
        #[cfg(test)]
        if let Some(run) = self
            .inner
            .before_profile
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            run();
        }
        let store = self.store();
        let played: Vec<Track> = store
            .recent_plays(10_000)?
            .into_iter()
            .map(|(t, _)| t)
            .collect();
        // A private session's snoozes are left out here: generated lists are stored, and
        // nothing of such a session is.
        let gate = self.gate(store.excluded_from_recommendations()?)?;
        Ok(Profile::new(
            store.song_history()?,
            store.liked()?,
            &played,
            gate,
            generation,
        ))
    }

    /// The same exclusions for all recommendation surfaces, including temporary snoozes.
    pub fn recommendation_exclusions(&self) -> anyhow::Result<Excluded> {
        let mut excluded = self.store().excluded_from_recommendations()?;
        for track in self.private().iter() {
            excluded.keys.insert(track_key(track));
            excluded.tracks.push(track.clone());
        }
        Ok(excluded)
    }

    fn visibility(&self) -> anyhow::Result<Visibility> {
        let excluded = self.recommendation_exclusions()?;
        let (shortage, generation) = match self.shortage()? {
            Ok(generation) => (None, generation),
            Err(state) => (Some(state), 0),
        };
        Ok(Visibility {
            shortage,
            generation,
            gate: self.gate(excluded)?,
        })
    }

    /// History generation observed alongside the shortage check, or why personal lists cannot
    /// be made now.
    fn shortage(&self) -> anyhow::Result<Result<i64, ListState>> {
        if !self.store().get(STATS_ENABLED_KEY).unwrap_or(true) {
            return Ok(Err(ListState::HistoryOff));
        }
        let history = self.history()?;
        let counted = history.counted();
        if counted < MIN_COUNTED_LISTENS {
            return Ok(Err(ListState::NeedMoreHistory {
                counted,
                needed: MIN_COUNTED_LISTENS,
            }));
        }
        Ok(Ok(history.generation()))
    }

    fn latest(&self) -> anyhow::Result<HashMap<ListId, StoredList>> {
        Ok(self
            .store()
            .latest_generated_lists()?
            .into_iter()
            .filter_map(|l| Some((ListId::parse(&l.list_id)?, l)))
            .collect())
    }

    /// `false`: not written, the history was cleared since `generation`.
    fn save(
        &self,
        id: ListId,
        nonce: u32,
        mut content: ListContent,
        now: LocalNow,
        ok: bool,
        generation: i64,
    ) -> anyhow::Result<bool> {
        self.store().fill_tracks(&mut content.tracks)?;
        let period = id.cadence().period(now);
        let oldest = if id == ListId::WeeklyDiscovery {
            period - 7 * DISCOVERY_WEEKS_KEPT
        } else {
            period
        };
        self.store().save_generated_list(
            &id.key(),
            period,
            nonce,
            now.unix_ms,
            &serde_json::to_string(&content)?,
            oldest,
            ok,
            generation,
        )
    }

    /// The one rule of the network lists: a refresh replaces the stored list only when it
    /// succeeded, that is every request was answered and it did not come out empty over a
    /// list that has songs. A first list may be partial; it stays marked for a retry.
    /// Returns whether it succeeded, or `None` when the write was refused (the history was
    /// cleared or statistics are off).
    fn publish(
        &self,
        id: ListId,
        nonce: u32,
        content: ListContent,
        complete: bool,
        now: LocalNow,
        generation: i64,
    ) -> anyhow::Result<Option<bool>> {
        let has_old = self
            .store()
            .generated_list_history(&id.key())?
            .first()
            .is_some_and(|l| !parse(&l.content).tracks.is_empty());
        let empty = content.tracks.is_empty();
        let success = complete && !(empty && has_old);
        if success || (!has_old && !empty) {
            return Ok(self
                .save(id, nonce, content, now, success, generation)?
                .then_some(success));
        }
        Ok(self
            .store()
            .mark_generated_list_failed(
                &id.key(),
                id.cadence().period(now),
                now.unix_ms,
                generation,
            )?
            .then_some(false))
    }

    fn local_content(&self, profile: &Profile, id: ListId, now: LocalNow) -> ListContent {
        let (start, day) = self.anchor(id.cadence(), now);
        let mut content = ListContent::default();
        content.tracks = match id {
            ListId::Moment => {
                let part = period::day_part(now.unix_ms, now.utc_offset_min).1;
                content.day_part = Some(part);
                profile.moment(start, day, part)
            }
            ListId::OnRepeat => profile.on_repeat(start),
            ListId::OnceLoved => profile.once_loved(start),
            ListId::ForgottenLikes => profile.forgotten_likes(start),
            _ => Vec::new(),
        };
        content
    }

    /// Makes the local-history lists whose period turned. Needs no network.
    pub fn refresh_local(&self) -> anyhow::Result<()> {
        if let Ok(generation) = self.shortage()? {
            self.make_due_local(&self.latest()?, generation)?;
        }
        Ok(())
    }

    /// Whether anything was made.
    fn make_due_local(
        &self,
        stored: &HashMap<ListId, StoredList>,
        generation: i64,
    ) -> anyhow::Result<bool> {
        let now = self.now();
        let due: Vec<ListId> = [
            ListId::Moment,
            ListId::OnRepeat,
            ListId::OnceLoved,
            ListId::ForgottenLikes,
        ]
        .into_iter()
        .filter(|id| {
            stored
                .get(id)
                .is_none_or(|l| id.cadence().is_due(l.period, id.cadence().period(now)))
        })
        .collect();
        if due.is_empty() {
            return Ok(false);
        }
        let profile = self.profile(generation)?;
        for id in due {
            let content = self.local_content(&profile, id, now);
            if !self.save(id, 0, content, now, true, profile.generation)? {
                break;
            }
        }
        Ok(true)
    }

    fn view(&self, id: ListId, stored: Option<&StoredList>, visible: &Visibility) -> ListView {
        let content = stored
            .map(|l| visible.content(id, &l.content))
            .unwrap_or_default();
        let refreshed_at_ms = stored.and_then(|l| l.generated_at_ms);
        let state = match visible.shortage {
            Some(state) => state,
            None if refreshed_at_ms.is_none() => ListState::NotGenerated,
            None if content.tracks.is_empty() => ListState::Empty,
            None => ListState::Ready,
        };
        ListView {
            id,
            title_key: id.title_key(),
            state,
            content,
            period: stored.map_or_else(|| id.cadence().period(self.now()), |l| l.period),
            refreshed_at_ms,
            refresh_failed: stored.is_some_and(|l| l.failed),
        }
    }

    /// Every list with its current songs, in display order. Brings the local ones up to date.
    pub fn lists(&self) -> anyhow::Result<Vec<ListView>> {
        self.list_views(true)
    }

    /// Read without generating new snapshots during a private session.
    pub fn cached_lists(&self) -> anyhow::Result<Vec<ListView>> {
        self.list_views(false)
    }

    fn list_views(&self, generate: bool) -> anyhow::Result<Vec<ListView>> {
        let visible = self.visibility()?;
        let mut stored = self.latest()?;
        if generate
            && visible.shortage.is_none()
            && self.make_due_local(&stored, visible.generation)?
        {
            stored = self.latest()?;
        }
        let mut ids = vec![ListId::Moment, ListId::OnRepeat];
        let mixes: Vec<ListId> = (1..=MAX_DAILY_MIXES)
            .map(ListId::DailyMix)
            .filter(|id| stored.contains_key(id))
            .collect();
        if mixes.is_empty() {
            ids.push(ListId::DailyMix(1));
        }
        ids.extend(mixes);
        ids.extend([
            ListId::WeeklyDiscovery,
            ListId::NewReleases,
            ListId::ArtistMix,
            ListId::OnceLoved,
            ListId::ForgottenLikes,
        ]);
        Ok(ids
            .into_iter()
            .map(|id| self.view(id, stored.get(&id), &visible))
            .collect())
    }

    /// The weekly discoveries of earlier weeks, newest first.
    pub fn previous_discoveries(&self) -> anyhow::Result<Vec<ListView>> {
        let visible = self.visibility()?;
        let id = ListId::WeeklyDiscovery;
        Ok(self
            .store()
            .generated_list_history(&id.key())?
            .iter()
            .skip(1)
            .filter(|l| l.generated_at_ms.is_some())
            .map(|l| self.view(id, Some(l), &visible))
            .collect())
    }

    /// Saves a list (of `period`, or the current one) as an ordinary playlist named `name`.
    pub fn save_copy(&self, id: ListId, period: Option<i64>, name: &str) -> anyhow::Result<i64> {
        // Read first: a clearing from here on makes the copy unwritable.
        let generation = self.store().history_generation()?;
        let visible = self.visibility()?;
        let history = self.store().generated_list_history(&id.key())?;
        let stored = history
            .iter()
            .find(|l| period.is_none_or(|p| l.period == p))
            .ok_or_else(|| anyhow::anyhow!("liste henüz oluşturulmadı"))?;
        let tracks = visible.content(id, &stored.content).tracks;
        anyhow::ensure!(!tracks.is_empty(), "liste boş");
        #[cfg(test)]
        if let Some(run) = self
            .inner
            .before_copy
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            run();
        }
        self.store()
            .create_playlist_from_lists(name, &tracks, generation)?
            .ok_or_else(|| anyhow::anyhow!("geçmiş temizlendi ya da istatistik kapalı"))
    }

    /// Keeps a song out of every recommendation for 30 days. In a private session it is only
    /// remembered until [`ListEngine::end_private_session`].
    pub fn snooze(&self, track: &Track, private_session: bool) -> anyhow::Result<()> {
        if private_session {
            self.private().push(track.clone());
            Ok(())
        } else {
            self.store().snooze_track(track)
        }
    }

    /// Takes a snooze back. In a private session only that session's own snooze is lifted: a
    /// lasting one stays, as the session changes nothing on disk. To end a lasting snooze on
    /// the user's explicit request (a list of snoozed songs), pass `false`.
    pub fn unsnooze(&self, track: &Track, private_session: bool) -> anyhow::Result<()> {
        self.private().retain(|t| track_key(t) != track_key(track));
        if private_session {
            Ok(())
        } else {
            self.store().unsnooze_track(&track.provider, &track.id)
        }
    }

    pub fn end_private_session(&self) {
        self.private().clear();
    }

    /// Songs for [`super::tune_radio`]: what the user knows and the never heard songs of the
    /// network lists. `mood` is one of [`ListEngine::mood_words`] and keeps only songs the user
    /// tagged with it.
    pub fn radio_pool(&self, mood: Option<&str>) -> anyhow::Result<RadioPool> {
        let visible = self.visibility()?;
        let mut pool = RadioPool::default();
        if let Some(mood) = mood {
            // The user's own tags, not history: no shortage applies.
            pool.familiar = self.store().tracks_with_tags(&[mood])?;
        } else if visible.shortage.is_none() {
            let profile = self.profile(visible.generation)?;
            pool.familiar = profile.familiar();
            for list in self.store().latest_generated_lists()? {
                let Some(id) = ListId::parse(&list.list_id).filter(|id| id.uses_network()) else {
                    continue;
                };
                let content = visible.content(id, &list.content);
                pool.fresh
                    .extend(content.tracks.into_iter().filter(|t| profile.unheard(t)));
            }
        }
        pool.familiar.retain(|t| visible.gate.admits(t));
        self.store().fill_tracks(&mut pool.familiar)?;
        Ok(pool)
    }

    /// The user's own tags that mark enough songs to make a radio of.
    pub fn mood_words(&self) -> anyhow::Result<Vec<String>> {
        Ok(self
            .store()
            .all_tags()?
            .into_iter()
            .filter(|t| t.count >= MOOD_MIN_SONGS)
            .map(|t| t.label)
            .collect())
    }

    async fn blocking<T: Send + 'static>(
        &self,
        f: impl FnOnce(&ListEngine) -> anyhow::Result<T> + Send + 'static,
    ) -> anyhow::Result<T> {
        let engine = self.clone();
        tokio::task::spawn_blocking(move || f(&engine)).await?
    }

    /// Asks the provider once per key, at most three at a time. A panic, an error or a
    /// timeout is `None` (or a missing key); "not found" is an answer. Dropping the future
    /// aborts the requests and frees their slots.
    ///
    /// Every request first checks [`Store::lists_allowed`] for `generation`, once it has its
    /// slot. `None`: that failed for one of them and the round is over.
    async fn ask<T, F, Fut>(
        &self,
        keys: &[String],
        generation: i64,
        conditions: Option<&ConditionsCheck>,
        call: F,
    ) -> Option<HashMap<String, Answer<T>>>
    where
        T: Send + 'static,
        F: Fn(Arc<dyn MetadataProvider>, String) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ProviderResult<T>> + Send + 'static,
    {
        let call = Arc::new(call);
        let mut asked = HashSet::new();
        let mut tasks = JoinSet::new();
        for key in keys.iter().filter(|k| asked.insert(k.as_str())) {
            let (call, key) = (call.clone(), key.clone());
            let (meta, slots) = (self.inner.meta.clone(), self.inner.slots.clone());
            let engine = self.clone();
            let conditions = conditions.cloned();
            tasks.spawn(async move {
                let slot = slots.acquire_owned().await;
                let allowed = engine
                    .blocking(move |e| e.store().lists_allowed(generation))
                    .await;
                if !allowed.unwrap_or(false)
                    || conditions.is_some_and(|check| check().postponed().is_some())
                {
                    return (key, None);
                }
                let answer = async {
                    let _slot = slot.ok()?;
                    match with_timeout(REQUEST_TIMEOUT, call(meta, key.clone())).await {
                        Ok(found) => Some(Some(found)),
                        Err(e) => {
                            // The kind only: a provider's message may name what was asked.
                            warn("sağlayıcı isteği", &format!("{:?}", e.kind));
                            (e.kind == ErrorKind::NotFound).then_some(None)
                        }
                    }
                }
                .await;
                (key, Some(answer))
            });
        }
        let mut out = HashMap::new();
        while let Some(done) = tasks.join_next().await {
            match done {
                Ok((key, Some(answer))) => {
                    out.insert(key, answer);
                }
                Ok((_, None)) => return None,
                Err(_) => {}
            }
        }
        Some(out)
    }

    /// The one background round of the day: the local lists always, the network lists that are
    /// due when the device allows it.
    pub async fn run_background(&self, conditions: Conditions) -> anyhow::Result<RoundOutcome> {
        self.run_background_with(move || conditions).await
    }

    /// Recheck the device after each request acquires its slot, including later release batches.
    pub async fn run_background_with(
        &self,
        conditions: impl Fn() -> Conditions + Send + Sync + 'static,
    ) -> anyhow::Result<RoundOutcome> {
        // All database work goes to the blocking pool: another connection may hold the lock.
        if !self
            .blocking(|e| Ok(e.store().get(LISTS_ENABLED_KEY).unwrap_or(true)))
            .await?
        {
            return Ok(RoundOutcome::Disabled);
        }
        let _round = self.inner.round.lock().await;
        self.blocking(|e| e.refresh_local()).await?;
        if let Some(why) = conditions().postponed() {
            return Ok(RoundOutcome::Postponed(why));
        }
        let (targets, generation) = match self.blocking(|e| e.start_round()).await? {
            Ok(plan) => plan,
            Err(outcome) => return Ok(outcome),
        };
        // Remembers the first refusal: the network may be fine again when the round returns.
        let cut = Arc::new(Mutex::new(None));
        let noted = cut.clone();
        let check: ConditionsCheck = Arc::new(move || {
            let now = conditions();
            if let Some(why) = now.postponed() {
                noted
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .get_or_insert(why);
            }
            now
        });
        let (refreshed, failed) = self
            .generate_network(targets, None, generation, Some(&check))
            .await?;
        let cut = *cut.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(why) = cut {
            // The day's round is still owed: the lists that were not made are tried again.
            self.blocking(|e| e.store().set(ROUND_DAY_KEY, &0_i64))
                .await?;
            return Ok(RoundOutcome::Postponed(why));
        }
        Ok(RoundOutcome::Done { refreshed, failed })
    }

    /// The network lists today's round has to make, noting that it runs; or why it does not.
    #[allow(clippy::type_complexity)]
    fn start_round(&self) -> anyhow::Result<Result<(Vec<ListId>, i64), RoundOutcome>> {
        let Ok(generation) = self.shortage()? else {
            return Ok(Err(RoundOutcome::NothingDue));
        };
        let now = self.now();
        let today = period::local_day(now.unix_ms, now.utc_offset_min);
        let stored = self.latest()?;
        let due = |id: ListId| {
            stored
                .get(&id)
                .is_none_or(|l| l.failed || id.cadence().is_due(l.period, id.cadence().period(now)))
        };
        // The mixes are one set: the first stands for all of them.
        let targets: Vec<ListId> = [
            ListId::DailyMix(1),
            ListId::WeeklyDiscovery,
            ListId::NewReleases,
            ListId::ArtistMix,
        ]
        .into_iter()
        .filter(|&id| due(id) || (id == ListId::DailyMix(1) && stored.iter().any(is_failed_mix)))
        .collect();
        if targets.is_empty() {
            return Ok(Err(RoundOutcome::NothingDue));
        }
        let last: Option<i64> = self.store().get(ROUND_DAY_KEY);
        if last.is_some_and(|d| d == today || d == today + 1) {
            return Ok(Err(RoundOutcome::AlreadyRan));
        }
        // Noted before asking: a provider that keeps failing is not asked again today.
        self.store().set(ROUND_DAY_KEY, &today)?;
        Ok(Ok((targets, generation)))
    }

    /// The user's "refresh": not bound by the daily round, metered networks or game mode.
    pub async fn refresh_now(
        &self,
        id: ListId,
        conditions: Conditions,
    ) -> anyhow::Result<Refreshed> {
        let _round = self.inner.round.lock().await;
        let (generation, nonce) = self
            .blocking(move |e| {
                // At least 1, so an automatic refresh (0) never replaces the user's.
                let nonce = e.latest()?.get(&id).map_or(1, |l| l.nonce + 1);
                Ok((e.shortage()?.ok(), nonce))
            })
            .await?;
        let Some(generation) = generation else {
            return Ok(Refreshed::Unavailable);
        };
        if !id.uses_network() {
            let saved = self
                .blocking(move |e| {
                    let now = e.now();
                    let profile = e.profile(generation)?;
                    let content = e.local_content(&profile, id, now);
                    e.save(id, nonce, content, now, true, profile.generation)
                })
                .await?;
            return Ok(if saved {
                Refreshed::Updated
            } else {
                Refreshed::Unavailable
            });
        }
        if !conditions.online {
            return Ok(Refreshed::Offline);
        }
        Ok(
            match self
                .generate_network(vec![id], Some(nonce), generation, None)
                .await?
            {
                (0, 0) => Refreshed::Unavailable,
                (_, 0) => Refreshed::Updated,
                _ => Refreshed::Failed,
            },
        )
    }

    /// Makes the given network lists. A [`ListId::DailyMix`] with `nonce == None` stands for
    /// the whole set of mixes. Returns how many were refreshed and how many failed.
    async fn generate_network(
        &self,
        targets: Vec<ListId>,
        nonce: Option<u32>,
        generation: i64,
        conditions: Option<&ConditionsCheck>,
    ) -> anyhow::Result<(usize, usize)> {
        let now = self.now();
        let releases = targets.contains(&ListId::NewReleases);
        // The whole set of mixes, not one the user asked for.
        let all_mixes = nonce.is_none() && targets.contains(&ListId::DailyMix(1));
        let provider = self.inner.meta.id().to_string();
        let (profile, plans, kept_artists) = self
            .blocking(move |e| e.plan(&targets, nonce, &provider, now, generation))
            .await?;
        let seeds: Vec<String> = plans.iter().flat_map(|p| p.seeds.iter().cloned()).collect();
        let Some(radios) = self
            .ask(
                &seeds,
                profile.generation,
                conditions,
                |meta, id| async move { meta.radio_anonymous(&id).await },
            )
            .await
        else {
            return Ok((0, 0));
        };
        let (profile, done) = self
            .blocking(move |e| {
                let done = e.finish_radio_lists(&profile, plans, &radios, all_mixes, now)?;
                Ok((profile, done))
            })
            .await?;
        let Some((mut refreshed, mut failed)) = done else {
            return Ok((0, 0));
        };
        // Without an artist to ask about there is nothing to replace the list with.
        if releases && !kept_artists.is_empty() {
            let nonce = nonce.unwrap_or(0);
            match self
                .new_releases(profile, kept_artists, nonce, now, conditions)
                .await?
            {
                Some(true) => refreshed += 1,
                Some(false) => failed += 1,
                // The history was cleared or the statistics were switched off meanwhile.
                None => return Ok((0, 0)),
            }
        }
        Ok((refreshed, failed))
    }

    /// Picks the seeds of every target from the history; drops mixes that no longer exist.
    #[allow(clippy::type_complexity)]
    fn plan(
        &self,
        targets: &[ListId],
        nonce: Option<u32>,
        provider: &str,
        now: LocalNow,
        generation: i64,
    ) -> anyhow::Result<(Profile, Vec<Plan>, Vec<(String, usize)>)> {
        let profile = self.profile(generation)?;
        let mut plans = Vec::new();
        // In rank order: the first `RELEASE_ARTISTS` are asked, all are remembered.
        let mut release_artists = Vec::new();
        let n = nonce.unwrap_or(0);
        for &target in targets {
            let cadence = target.cadence();
            let (start, day) = self.anchor(cadence, now);
            let artists = profile.artists(start);
            let rng = |id: ListId| Rng::new(&format!("seed:{}", id.key()), cadence.period(now), n);
            match target {
                ListId::DailyMix(wanted) => {
                    let clusters = profile.clusters(&artists);
                    for (i, cluster) in clusters.iter().enumerate() {
                        let id = ListId::DailyMix(i as u8 + 1);
                        if nonce.is_none() || id == ListId::DailyMix(wanted) {
                            plans.push(Plan {
                                id,
                                nonce: n,
                                seeds: profile.mix_seeds(cluster, provider, &mut rng(id)),
                            });
                        }
                    }
                }
                ListId::WeeklyDiscovery => plans.push(Plan {
                    id: target,
                    nonce: n,
                    seeds: profile.discovery_seeds(&artists, provider, &mut rng(target)),
                }),
                ListId::ArtistMix => {
                    let seed = profile
                        .mix_artist(&artists, day)
                        .and_then(|a| profile.artist_seed(a, provider, &mut rng(target)));
                    plans.push(Plan {
                        id: target,
                        nonce: n,
                        seeds: seed.into_iter().collect(),
                    });
                }
                ListId::NewReleases => {
                    release_artists = artists
                        .iter()
                        .enumerate()
                        .filter(|(_, a)| a.is_habit())
                        .filter_map(|(rank, a)| Some((a.id.clone()?, rank)))
                        .take(RELEASE_ARTISTS_KEPT)
                        .collect();
                }
                _ => {}
            }
        }
        // Without a seed there is nothing to ask: the list is not made.
        plans.retain(|p| !p.seeds.is_empty());
        Ok((profile, plans, release_artists))
    }

    /// The content of one radio-based list from its answered radios.
    fn radio_content(
        &self,
        profile: &Profile,
        plan: &Plan,
        radios: &[&[Track]],
        now: LocalNow,
    ) -> anyhow::Result<ListContent> {
        let cadence = plan.id.cadence();
        let (start, day) = self.anchor(cadence, now);
        let artists = profile.artists(start);
        let mut rng = Rng::new(&plan.id.key(), cadence.period(now), plan.nonce);
        let mut content = ListContent::default();
        let names = |list: &[&Artist]| list.iter().take(5).map(|a| a.name.clone()).collect();
        match plan.id {
            ListId::DailyMix(i) => {
                let clusters = profile.clusters(&artists);
                let index = usize::from(i).saturating_sub(1);
                if let Some(cluster) = clusters.get(index) {
                    let others: HashSet<&str> = clusters
                        .iter()
                        .enumerate()
                        .filter(|(j, _)| *j != index)
                        .flat_map(|(_, c)| c.iter().map(|a| a.key.as_str()))
                        .collect();
                    content.artists = names(cluster);
                    content.tracks = profile.daily_mix(cluster, &others, radios, &mut rng);
                }
            }
            ListId::WeeklyDiscovery => {
                let period = cadence.period(now);
                let earlier: HashSet<String> = self
                    .store()
                    .generated_list_history(&plan.id.key())?
                    .iter()
                    .filter(|l| l.period < period)
                    .flat_map(|l| parse(&l.content).tracks)
                    .map(|t| song_key(&t))
                    .collect();
                content.tracks = profile.discovery(radios, &earlier, &mut rng);
            }
            ListId::ArtistMix => {
                if let Some(artist) = profile.mix_artist(&artists, day) {
                    content.artists = names(&[artist]);
                    let radio = radios.first().copied().unwrap_or_default();
                    content.tracks = profile.artist_mix(artist, radio, &mut rng);
                }
            }
            _ => {}
        }
        Ok(content)
    }

    fn finish_radio_lists(
        &self,
        profile: &Profile,
        plans: Vec<Plan>,
        radios: &HashMap<String, Answer<Vec<Track>>>,
        all_mixes: bool,
        now: LocalNow,
    ) -> anyhow::Result<Option<(usize, usize)>> {
        let (mut refreshed, mut failed, mut mixes_failed) = (0, 0, 0);
        for plan in &plans {
            let mut complete = true;
            let mut answered: Vec<&[Track]> = Vec::new();
            for seed in &plan.seeds {
                match radios.get(seed) {
                    Some(Some(Some(tracks))) => answered.push(tracks),
                    Some(Some(None)) => {}
                    _ => complete = false,
                }
            }
            let content = self.radio_content(profile, plan, &answered, now)?;
            // Songs of the history alone are not a list of a provider that answered nothing.
            let content = if answered.is_empty() && !complete {
                ListContent::default()
            } else {
                content
            };
            match self.publish(
                plan.id,
                plan.nonce,
                content,
                complete,
                now,
                profile.generation,
            )? {
                Some(true) => refreshed += 1,
                Some(false) => {
                    failed += 1;
                    mixes_failed += usize::from(matches!(plan.id, ListId::DailyMix(_)));
                }
                None => return Ok(None),
            }
        }
        // Mixes that no longer exist go only once the new set is in place.
        let mixes = plans
            .iter()
            .filter(|p| matches!(p.id, ListId::DailyMix(_)))
            .count() as u8;
        if all_mixes && mixes > 0 && mixes_failed == 0 {
            let artists = profile.artists(self.anchor(Cadence::Daily, now).0);
            let clusters = profile.clusters(&artists);
            for gone in clusters.len() as u8 + 1..=MAX_DAILY_MIXES {
                self.store()
                    .delete_generated_list(&ListId::DailyMix(gone).key(), profile.generation)?;
            }
        }
        Ok(Some((refreshed, failed)))
    }

    /// Discographies of the listened artists, then the songs of the releases picked from them.
    /// `Some(false)`: it failed and the old list stays. `None`: the round is over, see
    /// [`Store::lists_allowed`].
    async fn new_releases(
        &self,
        profile: Profile,
        mut artists: Vec<(String, usize)>,
        nonce: u32,
        now: LocalNow,
        conditions: Option<&ConditionsCheck>,
    ) -> anyhow::Result<Option<bool>> {
        let kept: Vec<String> = artists.iter().map(|(id, _)| id.clone()).collect();
        artists.truncate(RELEASE_ARTISTS);
        let ids: Vec<String> = artists.iter().map(|(id, _)| id.clone()).collect();
        let generation = profile.generation;
        let Some(pages) = self
            .ask(&ids, generation, conditions, |meta, id| async move {
                meta.artist_releases(&id, None).await
            })
            .await
        else {
            return Ok(None);
        };
        let year = period::year_of(period::local_day(now.unix_ms, now.utc_offset_min));
        let answered = ids.iter().all(|id| matches!(pages.get(id), Some(Some(_))));
        let Some((albums, recent)) = self
            .blocking(move |e| {
                let mut found = Vec::new();
                for (artist, rank) in &artists {
                    let Some(Some(Some(page))) = pages.get(artist) else {
                        continue;
                    };
                    let ids: Vec<String> = page.releases.iter().map(|r| r.id.clone()).collect();
                    let Some(seen) = e.store().note_releases(artist, &ids, generation)? else {
                        return Ok(None);
                    };
                    found.extend(page.releases.iter().map(|album| Release {
                        album: album.clone(),
                        first_seen: seen.get(&album.id).copied().unwrap_or(0),
                        artist_rank: *rank,
                    }));
                }
                e.store().retain_release_artists(&kept, generation)?;
                Ok(Some(build::pick_releases(found, now.unix_ms / 1000, year)))
            })
            .await?
        else {
            return Ok(None);
        };
        let album_ids: Vec<String> = albums.iter().map(|a| a.id.clone()).collect();
        let Some(songs) = self
            .ask(&album_ids, generation, conditions, |meta, id| async move {
                meta.album(&id).await
            })
            .await
        else {
            return Ok(None);
        };
        let complete = answered
            && album_ids
                .iter()
                .all(|id| matches!(songs.get(id), Some(Some(_))));
        self.blocking(move |e| {
            let mut content = ListContent {
                recent_releases: recent,
                ..ListContent::default()
            };
            let mut seen = HashSet::new();
            for id in &album_ids {
                let Some(Some(Some(album))) = songs.get(id) else {
                    continue;
                };
                content.tracks.extend(
                    album
                        .tracks
                        .iter()
                        .filter(|t| profile.admits(t) && seen.insert(song_key(t)))
                        .take(TRACKS_PER_RELEASE)
                        .cloned(),
                );
            }
            e.publish(
                ListId::NewReleases,
                nonce,
                content,
                complete,
                now,
                generation,
            )
        })
        .await
    }
}

fn is_failed_mix((id, list): (&ListId, &StoredList)) -> bool {
    matches!(id, ListId::DailyMix(_)) && list.failed
}
