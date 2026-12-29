//! Keeps the lists up to date: local ones whenever their period turns, network ones in one
//! background round a day with at most three requests at a time.
//!
//! All database work runs on the blocking pool or in the synchronous methods, which the caller
//! keeps off the UI thread.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use flowy_plugin_api::{MetadataProvider, ProviderResult, Track, with_timeout};
use flowy_store::{Excluded, STATS_ENABLED_KEY, Store, StoredList, local_utc_offset_min};
use tokio::sync::Semaphore;

use super::build::{self, Artist, Profile, Release, Rng, song_key};
use super::period::{self, Cadence, LocalNow};
use super::radio::RadioPool;
use super::{
    DISCOVERY_WEEKS_KEPT, LISTS_ENABLED_KEY, ListContent, ListId, ListState, ListView,
    MAX_DAILY_MIXES, MIN_COUNTED_LISTENS,
};
use crate::queue::track_key;
use crate::smart::{artist_hidden, hidden_artist_set};

/// Requests to the provider at the same time, across everything the lists do.
const PARALLEL_REQUESTS: usize = 3;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
/// Artists whose discography "new releases" looks at.
const RELEASE_ARTISTS: usize = 15;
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
}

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
            }),
        }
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

    /// What is excluded now, including a private session's snoozes. Those are applied only
    /// when songs are shown: generated lists are stored, and nothing of such a session is.
    fn excluded(&self) -> anyhow::Result<Excluded> {
        let mut excluded = self.store().excluded_from_recommendations()?;
        for track in self.private().iter() {
            excluded.keys.insert(track_key(track));
            excluded.tracks.push(track.clone());
        }
        Ok(excluded)
    }

    fn profile(&self) -> anyhow::Result<Profile> {
        let store = self.store();
        let played: Vec<Track> = store
            .recent_plays(10_000)?
            .into_iter()
            .map(|(t, _)| t)
            .collect();
        Ok(Profile::new(
            store.song_history()?,
            store.liked()?,
            &played,
            &store.excluded_from_recommendations()?,
            hidden_artist_set(&store.hidden_artists()?),
        ))
    }

    /// Why personal lists cannot be made now, if they cannot.
    fn shortage(&self) -> anyhow::Result<Option<ListState>> {
        if !self.store().get(STATS_ENABLED_KEY).unwrap_or(true) {
            return Ok(Some(ListState::HistoryOff));
        }
        let counted = self.store().counted_listens()?;
        Ok(
            (counted < MIN_COUNTED_LISTENS).then_some(ListState::NeedMoreHistory {
                counted,
                needed: MIN_COUNTED_LISTENS,
            }),
        )
    }

    fn latest(&self) -> anyhow::Result<HashMap<ListId, StoredList>> {
        Ok(self
            .store()
            .latest_generated_lists()?
            .into_iter()
            .filter_map(|l| Some((ListId::parse(&l.list_id)?, l)))
            .collect())
    }

    fn save(
        &self,
        id: ListId,
        nonce: u32,
        mut content: ListContent,
        now: LocalNow,
    ) -> anyhow::Result<()> {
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
        )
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
        if self.shortage()?.is_some() {
            return Ok(());
        }
        let now = self.now();
        let stored = self.latest()?;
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
            return Ok(());
        }
        let profile = self.profile()?;
        for id in due {
            self.save(id, 0, self.local_content(&profile, id, now), now)?;
        }
        Ok(())
    }

    fn view(
        &self,
        id: ListId,
        stored: Option<&StoredList>,
        shortage: Option<ListState>,
        keep: &dyn Fn(&Track) -> bool,
    ) -> ListView {
        let mut content = stored
            .filter(|_| shortage.is_none())
            .map(|l| parse(&l.content))
            .unwrap_or_default();
        content.tracks.retain(|t| keep(t));
        let refreshed_at_ms = stored.and_then(|l| l.generated_at_ms);
        let state = match shortage {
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

    /// Blocked, hidden and snoozed songs leave a stored list at once, not only at its next
    /// generation.
    fn keeper(&self) -> anyhow::Result<impl Fn(&Track) -> bool + use<>> {
        let excluded = self.excluded()?;
        let songs: HashSet<String> = excluded.tracks.iter().map(song_key).collect();
        let hidden = hidden_artist_set(&self.store().hidden_artists()?);
        Ok(move |t: &Track| {
            !excluded.keys.contains(&track_key(t))
                && !songs.contains(&song_key(t))
                && !artist_hidden(t, &hidden)
        })
    }

    /// Every list with its current songs, in display order. Brings the local ones up to date.
    pub fn lists(&self) -> anyhow::Result<Vec<ListView>> {
        self.refresh_local()?;
        let shortage = self.shortage()?;
        let stored = self.latest()?;
        let keep = self.keeper()?;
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
            .map(|id| self.view(id, stored.get(&id), shortage, &keep))
            .collect())
    }

    /// The weekly discoveries of earlier weeks, newest first.
    pub fn previous_discoveries(&self) -> anyhow::Result<Vec<ListView>> {
        let keep = self.keeper()?;
        let id = ListId::WeeklyDiscovery;
        Ok(self
            .store()
            .generated_list_history(&id.key())?
            .iter()
            .skip(1)
            .filter(|l| l.generated_at_ms.is_some())
            .map(|l| self.view(id, Some(l), None, &keep))
            .collect())
    }

    /// Saves a list (of `period`, or the current one) as an ordinary playlist named `name`.
    pub fn save_copy(&self, id: ListId, period: Option<i64>, name: &str) -> anyhow::Result<i64> {
        let keep = self.keeper()?;
        let history = self.store().generated_list_history(&id.key())?;
        let stored = history
            .iter()
            .find(|l| period.is_none_or(|p| l.period == p))
            .ok_or_else(|| anyhow::anyhow!("liste henüz oluşturulmadı"))?;
        let mut tracks = parse(&stored.content).tracks;
        tracks.retain(|t| keep(t));
        anyhow::ensure!(!tracks.is_empty(), "liste boş");
        self.store()
            .create_playlist_with_tracks(name, None, &tracks)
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

    pub fn unsnooze(&self, track: &Track) -> anyhow::Result<()> {
        self.private().retain(|t| track_key(t) != track_key(track));
        self.store().unsnooze_track(&track.provider, &track.id)
    }

    pub fn end_private_session(&self) {
        self.private().clear();
    }

    /// Songs for [`super::tune_radio`]: what the user knows and the never heard songs of the
    /// network lists. `mood` is one of [`ListEngine::mood_words`] and keeps only songs the user
    /// tagged with it.
    pub fn radio_pool(&self, mood: Option<&str>) -> anyhow::Result<RadioPool> {
        let profile = self.profile()?;
        let mut pool = RadioPool {
            familiar: profile.familiar(),
            fresh: Vec::new(),
        };
        for list in self.store().latest_generated_lists()? {
            if ListId::parse(&list.list_id).is_some_and(ListId::uses_network) {
                pool.fresh.extend(
                    parse(&list.content)
                        .tracks
                        .into_iter()
                        .filter(|t| profile.unheard(t)),
                );
            }
        }
        if let Some(mood) = mood {
            let mut tagged = self.store().tracks_with_tags(&[mood])?;
            tagged.retain(|t| profile.admits(t));
            pool = RadioPool {
                familiar: tagged,
                fresh: Vec::new(),
            };
        }
        let keep = self.keeper()?;
        pool.familiar.retain(&keep);
        pool.fresh.retain(&keep);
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

    /// Asks the provider once per key, at most three at a time; answers in key order. A panic,
    /// an error or a timeout is `None`.
    async fn ask<T, F, Fut>(&self, keys: &[String], call: F) -> HashMap<String, Option<T>>
    where
        T: Send + 'static,
        F: Fn(Arc<dyn MetadataProvider>, String) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ProviderResult<T>> + Send + 'static,
    {
        let call = Arc::new(call);
        let mut asked = HashSet::new();
        let handles: Vec<_> = keys
            .iter()
            .filter(|k| asked.insert(k.as_str()))
            .map(|key| {
                let (call, key) = (call.clone(), key.clone());
                let (meta, slots) = (self.inner.meta.clone(), self.inner.slots.clone());
                let task_key = key.clone();
                let task = tokio::spawn(async move {
                    let _slot = slots.acquire_owned().await.ok()?;
                    with_timeout(REQUEST_TIMEOUT, call(meta, task_key))
                        .await
                        // The kind only: a provider's message may name what was asked for.
                        .inspect_err(|e| warn("sağlayıcı isteği", &format!("{:?}", e.kind)))
                        .ok()
                });
                (key, task)
            })
            .collect();
        let mut out = HashMap::new();
        for (key, task) in handles {
            out.insert(key, task.await.ok().flatten());
        }
        out
    }

    /// The one background round of the day: the local lists always, the network lists that are
    /// due when the device allows it.
    pub async fn run_background(&self, conditions: Conditions) -> anyhow::Result<RoundOutcome> {
        if !self.store().get(LISTS_ENABLED_KEY).unwrap_or(true) {
            return Ok(RoundOutcome::Disabled);
        }
        let _round = self.inner.round.lock().await;
        self.blocking(|e| e.refresh_local()).await?;
        let postponed = if !conditions.online {
            Some(Postponed::Offline)
        } else if conditions.game_mode {
            Some(Postponed::GameMode)
        } else if conditions.metered {
            Some(Postponed::Metered)
        } else {
            None
        };
        if let Some(why) = postponed {
            return Ok(RoundOutcome::Postponed(why));
        }
        if self.shortage()?.is_some() {
            return Ok(RoundOutcome::NothingDue);
        }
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
        .filter(|&id| due(id))
        .collect();
        if targets.is_empty() {
            return Ok(RoundOutcome::NothingDue);
        }
        let last: Option<i64> = self.store().get(ROUND_DAY_KEY);
        if last.is_some_and(|d| d == today || d == today + 1) {
            return Ok(RoundOutcome::AlreadyRan);
        }
        // Noted before asking: a provider that keeps failing is not asked again today.
        self.store().set(ROUND_DAY_KEY, &today)?;
        let (refreshed, failed) = self.generate_network(targets, None).await?;
        Ok(RoundOutcome::Done { refreshed, failed })
    }

    /// The user's "refresh": not bound by the daily round, metered networks or game mode.
    pub async fn refresh_now(
        &self,
        id: ListId,
        conditions: Conditions,
    ) -> anyhow::Result<Refreshed> {
        let _round = self.inner.round.lock().await;
        if self.shortage()?.is_some() {
            return Ok(Refreshed::Unavailable);
        }
        let nonce = self.latest()?.get(&id).map_or(0, |l| l.nonce + 1);
        if !id.uses_network() {
            self.blocking(move |e| {
                let now = e.now();
                let content = e.local_content(&e.profile()?, id, now);
                e.save(id, nonce, content, now)
            })
            .await?;
            return Ok(Refreshed::Updated);
        }
        if !conditions.online {
            return Ok(Refreshed::Offline);
        }
        Ok(match self.generate_network(vec![id], Some(nonce)).await? {
            (0, 0) => Refreshed::Unavailable,
            (_, 0) => Refreshed::Updated,
            _ => Refreshed::Failed,
        })
    }

    /// Makes the given network lists. A [`ListId::DailyMix`] with `nonce == None` stands for
    /// the whole set of mixes. Returns how many were refreshed and how many failed.
    async fn generate_network(
        &self,
        targets: Vec<ListId>,
        nonce: Option<u32>,
    ) -> anyhow::Result<(usize, usize)> {
        let now = self.now();
        let releases = targets.contains(&ListId::NewReleases);
        let provider = self.inner.meta.id().to_string();
        let (profile, plans, release_artists) = self
            .blocking(move |e| e.plan(&targets, nonce, &provider, now))
            .await?;
        let seeds: Vec<String> = plans.iter().flat_map(|p| p.seeds.iter().cloned()).collect();
        let radios = self
            .ask(
                &seeds,
                |meta, id| async move { meta.radio_anonymous(&id).await },
            )
            .await;
        let (profile, (mut refreshed, mut failed)) = self
            .blocking(move |e| {
                let done = e.finish_radio_lists(&profile, plans, &radios, now)?;
                Ok((profile, done))
            })
            .await?;
        if releases {
            let nonce = nonce.unwrap_or(0);
            match self
                .new_releases(profile, release_artists, nonce, now)
                .await?
            {
                true => refreshed += 1,
                false => failed += 1,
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
    ) -> anyhow::Result<(Profile, Vec<Plan>, Vec<(String, usize)>)> {
        let profile = self.profile()?;
        let mut plans = Vec::new();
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
                    for gone in clusters.len() as u8 + 1..=MAX_DAILY_MIXES {
                        self.store()
                            .delete_generated_list(&ListId::DailyMix(gone).key())?;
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
                        .filter_map(|(rank, a)| Some((a.id.clone()?, rank)))
                        .take(RELEASE_ARTISTS)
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
        radios: &HashMap<String, Option<Vec<Track>>>,
        now: LocalNow,
    ) -> anyhow::Result<(usize, usize)> {
        let (mut refreshed, mut failed) = (0, 0);
        for plan in &plans {
            let answered: Vec<&[Track]> = plan
                .seeds
                .iter()
                .filter_map(|s| radios.get(s)?.as_deref())
                .collect();
            let complete = answered.len() == plan.seeds.len();
            let content = self.radio_content(profile, plan, &answered, now)?;
            let has_old = self
                .store()
                .generated_list_history(&plan.id.key())?
                .first()
                .is_some_and(|l| !parse(&l.content).tracks.is_empty());
            // A failed or empty answer never replaces a list the user already has; a first
            // list is made of whatever answered.
            let keep_old = has_old && (!complete || content.tracks.is_empty());
            if keep_old || answered.is_empty() {
                self.store().mark_generated_list_failed(
                    &plan.id.key(),
                    plan.id.cadence().period(now),
                    now.unix_ms,
                )?;
                failed += 1;
            } else {
                self.save(plan.id, plan.nonce, content, now)?;
                refreshed += 1;
            }
        }
        Ok((refreshed, failed))
    }

    /// Discographies of the listened artists, then the songs of the releases picked from them.
    /// `false`: too many requests failed and the old list stays.
    async fn new_releases(
        &self,
        profile: Profile,
        artists: Vec<(String, usize)>,
        nonce: u32,
        now: LocalNow,
    ) -> anyhow::Result<bool> {
        let ids: Vec<String> = artists.iter().map(|(id, _)| id.clone()).collect();
        let pages = self
            .ask(&ids, |meta, id| async move {
                meta.artist_releases(&id, None).await
            })
            .await;
        let year = period::year_of(period::local_day(now.unix_ms, now.utc_offset_min));
        let answered = pages.values().filter(|p| p.is_some()).count();
        let (albums, recent) = self
            .blocking(move |e| {
                let mut found = Vec::new();
                for (artist, rank) in &artists {
                    let Some(Some(page)) = pages.get(artist) else {
                        continue;
                    };
                    let ids: Vec<String> = page.releases.iter().map(|r| r.id.clone()).collect();
                    let seen = e.store().note_releases(artist, &ids)?;
                    found.extend(page.releases.iter().map(|album| Release {
                        album: album.clone(),
                        first_seen: seen.get(&album.id).copied().unwrap_or(0),
                        artist_rank: *rank,
                    }));
                }
                Ok(build::pick_releases(found, now.unix_ms / 1000, year))
            })
            .await?;
        let album_ids: Vec<String> = albums.iter().map(|a| a.id.clone()).collect();
        let songs = self
            .ask(&album_ids, |meta, id| async move { meta.album(&id).await })
            .await;
        let asked = ids.len() + album_ids.len();
        let ok = answered + songs.values().filter(|a| a.is_some()).count();
        self.blocking(move |e| {
            let mut content = ListContent {
                recent_releases: recent,
                ..ListContent::default()
            };
            let mut seen = HashSet::new();
            for id in &album_ids {
                let Some(Some(album)) = songs.get(id) else {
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
            let key = ListId::NewReleases.key();
            let has_old = e
                .store()
                .generated_list_history(&key)?
                .first()
                .is_some_and(|l| !parse(&l.content).tracks.is_empty());
            // With more than a quarter of the requests lost the picture is too thin.
            let failed = ok == 0 || (has_old && (asked - ok) * 4 > asked);
            if asked > 0 && failed {
                e.store().mark_generated_list_failed(
                    &key,
                    ListId::NewReleases.cadence().period(now),
                    now.unix_ms,
                )?;
                return Ok(false);
            }
            e.save(ListId::NewReleases, nonce, content, now)?;
            Ok(true)
        })
        .await
    }
}
