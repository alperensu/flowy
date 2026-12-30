use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use flowy_plugin_api::*;
use flowy_store::{EndedReason, ListenEvent, SNOOZE_SECS, Store};

use super::*;

/// 2026-12-29 12:30 in Istanbul, a Tuesday.
const DAY: i64 = 20_816;
const NOW_MS: i64 = (DAY * 86_400 + 9 * 3600 + 1800) * 1000;
const DAY_MS: i64 = 86_400_000;
/// Requests the engine has running at once.
const PARALLEL: usize = 3;

#[derive(Default)]
struct Fake {
    calls: AtomicUsize,
    running: AtomicUsize,
    peak: AtomicUsize,
    fail: AtomicBool,
    fail_albums: AtomicBool,
    /// Every second radio request fails.
    flaky: AtomicBool,
    radios: AtomicUsize,
    /// Radios answer with nothing.
    silent: AtomicBool,
    /// Requests never answer.
    hang: AtomicBool,
    /// Runs once, during the next request whose description starts so.
    #[allow(clippy::type_complexity)]
    during: Mutex<Option<(&'static str, Box<dyn FnOnce() + Send>)>>,
    /// Releases an artist has beyond the first one.
    extra_releases: AtomicUsize,
    asked: Mutex<Vec<String>>,
}

/// Counts a request down however it ends, also when it is aborted.
struct Running<'a>(&'a AtomicUsize);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Fake {
    async fn request(&self, what: String) -> ProviderResult<()> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.asked.lock().unwrap().push(what.clone());
        let running = self.running.fetch_add(1, Ordering::SeqCst) + 1;
        let _running = Running(&self.running);
        self.peak.fetch_max(running, Ordering::SeqCst);
        let during = if !self.hang.load(Ordering::SeqCst) || running == PARALLEL {
            let mut slot = self.during.lock().unwrap();
            match slot.take() {
                Some((prefix, run)) if what.starts_with(prefix) => Some(run),
                other => {
                    *slot = other;
                    None
                }
            }
        } else {
            None
        };
        if let Some(run) = during {
            run();
        } else if self.hang.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_secs(600)).await;
        }
        tokio::time::sleep(Duration::from_millis(3)).await;
        let flaky = self.flaky.load(Ordering::SeqCst)
            && what.starts_with("radio")
            && self.radios.fetch_add(1, Ordering::SeqCst) % 2 == 1;
        let albums = self.fail_albums.load(Ordering::SeqCst) && what.starts_with("album");
        if self.fail.load(Ordering::SeqCst) || flaky || albums {
            Err(ProviderError::new(ErrorKind::Network, "yok"))
        } else {
            Ok(())
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

fn unused<T>() -> ProviderResult<T> {
    Err(ProviderError::new(ErrorKind::Other, "kullanılmıyor"))
}

fn release(artist: &str, n: usize) -> AlbumSummary {
    AlbumSummary {
        provider: "ytmusic".into(),
        id: format!("rel-{artist}-{n}"),
        title: format!("Release {n}"),
        artists: Vec::new(),
        year: Some(2026),
        thumbnails: Vec::new(),
        kind: None,
    }
}

#[async_trait]
impl MetadataProvider for Fake {
    fn id(&self) -> &str {
        "ytmusic"
    }
    async fn search(&self, _: &str) -> ProviderResult<SearchResults> {
        unused()
    }
    async fn search_suggestions(&self, _: &str) -> ProviderResult<Vec<String>> {
        unused()
    }
    async fn album(&self, id: &str) -> ProviderResult<Album> {
        self.request(format!("album {id}")).await?;
        let artist = id.split('-').nth(1).unwrap_or_default().to_string();
        Ok(Album {
            summary: release(&artist, 0),
            tracks: (0..5)
                .map(|i| song(&format!("{id}-{i}"), &format!("{id} song {i}"), &artist))
                .collect(),
        })
    }
    async fn artist(&self, _: &str) -> ProviderResult<Artist> {
        unused()
    }
    async fn artist_releases(&self, id: &str, _: Option<&str>) -> ProviderResult<ReleasePage> {
        self.request(format!("releases {id}")).await?;
        let artist = id.trim_start_matches("UC-").to_string();
        let extra = self.extra_releases.load(Ordering::SeqCst);
        Ok(ReleasePage {
            releases: (0..=extra).rev().map(|n| release(&artist, n)).collect(),
            next: None,
            ordered: true,
        })
    }
    async fn playlist(&self, _: &str) -> ProviderResult<Playlist> {
        unused()
    }
    async fn home(&self) -> ProviderResult<Vec<HomeShelf>> {
        unused()
    }
    async fn radio(&self, seed: &str) -> ProviderResult<Vec<Track>> {
        self.request(format!("radio {seed}")).await?;
        if self.silent.load(Ordering::SeqCst) {
            return Ok(Vec::new());
        }
        // Six new songs per seed, then a known one, another version of a known one, and the
        // songs the exclusion tests block.
        let mut tracks: Vec<Track> = (0..6)
            .map(|i| {
                song(
                    &format!("new-{seed}-{i}"),
                    &format!("New {seed} {i}"),
                    &format!("Stranger {seed} {}", i / 2),
                )
            })
            .collect();
        tracks.push(known(0, 0));
        tracks.push(song("other-id", "Song 0-1 (Remastered 2011)", "Artist0"));
        tracks.push(song("bad-blocked", "Blocked", "Nobody"));
        tracks.push(song("bad-blocked-twin", "Blocked - Live", "Nobody"));
        tracks.push(song("bad-rejected", "Rejected", "Nobody"));
        tracks.push(song("bad-snoozed", "Snoozed", "Nobody"));
        tracks.push(song("bad-hidden", "Hidden", "Gizli"));
        Ok(tracks)
    }
}

fn song(id: &str, title: &str, artist: &str) -> Track {
    Track {
        provider: "ytmusic".into(),
        id: id.into(),
        title: title.into(),
        artists: vec![ArtistRef {
            id: Some(format!("UC-{artist}")),
            name: artist.into(),
        }],
        album: None,
        duration_ms: Some(200_000),
        thumbnails: Vec::new(),
        explicit: false,
        view_count: None,
    }
}

/// Song `n` of the known artist `a`.
fn known(a: usize, n: usize) -> Track {
    song(
        &format!("k{a}-{n}"),
        &format!("Song {a}-{n}"),
        &format!("Artist{a}"),
    )
}

struct World {
    store: Store,
    fake: Arc<Fake>,
    engine: ListEngine,
    now: Arc<AtomicI64>,
    offset: Arc<AtomicI32>,
}

impl World {
    fn empty() -> World {
        Self::on(Store::open_in_memory().unwrap())
    }

    fn on(store: Store) -> World {
        let now = Arc::new(AtomicI64::new(NOW_MS));
        let offset = Arc::new(AtomicI32::new(180));
        let (n, m, o) = (now.clone(), now.clone(), offset.clone());
        let store = store.with_clock(Arc::new(move || n.load(Ordering::SeqCst) / 1000));
        let fake = Arc::new(Fake::default());
        let engine = ListEngine::with_clock(
            &store,
            fake.clone(),
            Arc::new(move || LocalNow {
                unix_ms: m.load(Ordering::SeqCst),
                utc_offset_min: o.load(Ordering::SeqCst),
            }),
        );
        World {
            store,
            fake,
            engine,
            now,
            offset,
        }
    }

    /// Six artists with five songs each, heard four times over the last weeks, two artists per
    /// session.
    fn filled() -> World {
        let w = World::empty();
        for a in 0..6 {
            for n in 0..5 {
                for k in 0..4 {
                    let day = 1 + (a / 2 + k * 5) as i64;
                    w.listen(&known(a, n), day, (a % 2 * 5 + n) as i64);
                }
            }
        }
        w
    }

    /// The engine's wall clock.
    fn engine_clock(&self) -> Arc<dyn Fn() -> LocalNow + Send + Sync> {
        let (now, offset) = (self.now.clone(), self.offset.clone());
        Arc::new(move || LocalNow {
            unix_ms: now.load(Ordering::SeqCst),
            utc_offset_min: offset.load(Ordering::SeqCst),
        })
    }

    /// A counted listen `days_ago` days before now, `min` minutes into that hour.
    fn listen(&self, track: &Track, days_ago: i64, min: i64) {
        let at = self.now.load(Ordering::SeqCst) - days_ago * DAY_MS + min * 60_000;
        self.event(track, at, 120_000, EndedReason::Stopped);
    }

    fn event(&self, track: &Track, at_ms: i64, listened_ms: u64, reason: EndedReason) {
        let ev = ListenEvent::from_track(track, listened_ms, at_ms, reason, 180);
        assert!(self.store.record_listen(ev).unwrap());
    }

    fn forward(&self, days: i64) {
        self.now.fetch_add(days * DAY_MS, Ordering::SeqCst);
    }

    fn view(&self, id: ListId) -> ListView {
        self.engine
            .lists()
            .unwrap()
            .into_iter()
            .find(|v| v.id == id)
            .unwrap()
    }

    fn ids(&self, id: ListId) -> Vec<String> {
        self.view(id)
            .content
            .tracks
            .into_iter()
            .map(|t| t.id)
            .collect()
    }

    async fn round(&self) -> RoundOutcome {
        self.engine
            .run_background(Conditions::default())
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn too_little_history_is_said_and_nothing_is_asked() {
    let w = World::empty();
    for n in 0..19 {
        w.listen(&known(0, n % 3), 1, n as i64);
    }
    assert_eq!(w.round().await, RoundOutcome::NothingDue);
    for view in w.engine.lists().unwrap() {
        assert_eq!(
            view.state,
            ListState::NeedMoreHistory {
                counted: 19,
                needed: 20
            },
            "{:?}",
            view.id
        );
        assert!(view.content.tracks.is_empty());
    }
    assert_eq!(
        w.engine
            .refresh_now(ListId::WeeklyDiscovery, Conditions::default())
            .await
            .unwrap(),
        Refreshed::Unavailable
    );
    assert_eq!(w.fake.calls(), 0);
    w.store.set(flowy_store::STATS_ENABLED_KEY, &false).unwrap();
    assert_eq!(w.view(ListId::OnRepeat).state, ListState::HistoryOff);
}

#[tokio::test]
async fn a_round_makes_every_network_list_within_the_budget() {
    let w = World::filled();
    assert_eq!(
        w.view(ListId::WeeklyDiscovery).state,
        ListState::NotGenerated
    );
    for (conditions, why) in [
        ((false, false, false), Postponed::Offline),
        ((true, true, false), Postponed::Metered),
        ((true, false, true), Postponed::GameMode),
    ] {
        let (online, metered, game_mode) = conditions;
        let c = Conditions {
            online,
            metered,
            game_mode,
        };
        assert_eq!(
            w.engine.run_background(c).await.unwrap(),
            RoundOutcome::Postponed(why)
        );
    }
    assert_eq!(w.fake.calls(), 0);
    let RoundOutcome::Done { refreshed, failed } = w.round().await else {
        panic!("tur çalışmadı")
    };
    assert_eq!(failed, 0);
    assert!(refreshed >= 4, "{refreshed}");
    assert!(w.fake.peak.load(Ordering::SeqCst) <= 3);
    let calls = w.fake.calls();
    assert!(calls <= 50, "{calls}");
    // A seed is asked once however many lists want it.
    let mut asked = w.fake.asked.lock().unwrap().clone();
    asked.sort();
    let n = asked.len();
    asked.dedup();
    assert_eq!(asked.len(), n);

    let weekly = w.view(ListId::WeeklyDiscovery).content.tracks;
    assert!(!weekly.is_empty() && weekly.len() <= 30);
    assert!(
        weekly
            .iter()
            .all(|t| t.id.starts_with("new-") || t.id.starts_with("bad-"))
    );
    let mix = w.view(ListId::DailyMix(1)).content;
    let new = mix.tracks.iter().filter(|t| !t.id.starts_with('k')).count();
    assert!(
        new > 0 && new * 10 <= mix.tracks.len() * 4,
        "{new}/{}",
        mix.tracks.len()
    );
    assert!(!mix.artists.is_empty());
    // The mixes are disjoint sets of artists.
    let mut artists = Vec::new();
    for i in 1..=6 {
        if let Some(v) = w
            .engine
            .lists()
            .unwrap()
            .into_iter()
            .find(|v| v.id == ListId::DailyMix(i))
        {
            artists.extend(v.content.artists);
        }
    }
    let n = artists.len();
    artists.sort();
    artists.dedup();
    assert_eq!(artists.len(), n);
    assert_eq!(w.view(ListId::ArtistMix).content.artists.len(), 1);
    let releases = w.view(ListId::NewReleases);
    assert!(!releases.content.recent_releases && releases.state == ListState::Ready);

    // Nothing is due, and tomorrow's daily lists get tomorrow's round only.
    assert_eq!(w.round().await, RoundOutcome::NothingDue);
    assert_eq!(w.fake.calls(), calls);
    w.forward(1);
    assert!(matches!(w.round().await, RoundOutcome::Done { .. }));
    // The weekly list did not change with the day.
    assert_eq!(w.view(ListId::WeeklyDiscovery).content.tracks, weekly);
    w.store.set(LISTS_ENABLED_KEY, &false).unwrap();
    w.forward(1);
    assert_eq!(w.round().await, RoundOutcome::Disabled);
}

#[tokio::test]
async fn same_date_and_history_give_the_same_lists() {
    let a = World::filled();
    let b = World::filled();
    a.round().await;
    b.now.fetch_add(3 * 3_600_000, Ordering::SeqCst);
    b.round().await;
    let content = |w: &World| {
        w.engine
            .lists()
            .unwrap()
            .into_iter()
            .filter(|v| v.id != ListId::Moment)
            .map(|v| (v.id, v.content))
            .collect::<Vec<_>>()
    };
    assert_eq!(content(&a), content(&b));
    assert!(!a.ids(ListId::OnRepeat).is_empty());
}

#[tokio::test]
async fn a_failing_provider_keeps_the_old_lists_and_is_left_alone_until_tomorrow() {
    let w = World::filled();
    w.round().await;
    let before = w.engine.lists().unwrap();
    w.fake.fail.store(true, Ordering::SeqCst);
    w.forward(7);
    let RoundOutcome::Done { refreshed, failed } = w.round().await else {
        panic!("tur çalışmadı")
    };
    assert_eq!(refreshed, 0);
    assert!(failed >= 4);
    let calls = w.fake.calls();
    assert_eq!(w.round().await, RoundOutcome::AlreadyRan);
    assert_eq!(w.fake.calls(), calls);
    for old in before.iter().filter(|v| v.id.uses_network()) {
        let new = w.view(old.id);
        assert_eq!(new.content, old.content, "{:?}", old.id);
        assert_eq!(new.refreshed_at_ms, old.refreshed_at_ms);
        assert!(new.refresh_failed, "{:?}", old.id);
    }
    assert_eq!(
        w.engine
            .refresh_now(ListId::ArtistMix, Conditions::default())
            .await
            .unwrap(),
        Refreshed::Failed
    );
    let offline = Conditions {
        online: false,
        ..Conditions::default()
    };
    assert_eq!(
        w.engine
            .refresh_now(ListId::ArtistMix, offline)
            .await
            .unwrap(),
        Refreshed::Offline
    );
    // Back online, the next day's round replaces them.
    w.fake.fail.store(false, Ordering::SeqCst);
    w.forward(1);
    w.round().await;
    assert!(!w.view(ListId::WeeklyDiscovery).refresh_failed);
}

#[tokio::test]
async fn releases_first_seen_later_are_the_new_ones() {
    let w = World::filled();
    w.round().await;
    w.fake.extra_releases.store(1, Ordering::SeqCst);
    w.forward(3);
    w.round().await;
    let view = w.view(ListId::NewReleases);
    assert!(view.content.recent_releases);
    assert!(!view.content.tracks.is_empty());
    assert!(view.content.tracks.iter().all(|t| t.id.contains("-1-")));
}

#[tokio::test]
async fn excluded_songs_and_other_versions_never_appear() {
    let w = World::filled();
    let listen_all = |t: &Track| (1..6).for_each(|d| w.listen(t, d, 40));
    let blocked = song("bad-blocked", "Blocked", "Nobody");
    let snoozed = song("bad-snoozed", "Snoozed", "Nobody");
    let hidden = song("bad-hidden", "Hidden", "Gizli");
    let skipped = song("bad-skipped", "Skipped", "Artist0");
    for t in [&blocked, &snoozed, &hidden, &skipped] {
        listen_all(t);
        w.store.like(t).unwrap();
    }
    w.event(&skipped, NOW_MS - 1000, 8_000, EndedReason::Skipped);
    // Two versions of one song, two plays each: one entry, counted together.
    for d in [1, 2] {
        w.listen(&song("v1", "Twice", "Artist1"), d, 1);
        w.listen(&song("v2", "Twice (Remastered 2011)", "Artist1"), d, 2);
    }
    let check = |w: &World, stage: &str| {
        for view in w.engine.lists().unwrap() {
            let ids: Vec<&str> = view.content.tracks.iter().map(|t| t.id.as_str()).collect();
            assert!(
                !ids.iter()
                    .any(|i| i.starts_with("bad-") && *i != "bad-rejected"),
                "{stage} {:?} {ids:?}",
                view.id
            );
            let mut keys: Vec<String> = view
                .content
                .tracks
                .iter()
                .map(super::build::song_key)
                .collect();
            let n = keys.len();
            keys.sort();
            keys.dedup();
            assert_eq!(keys.len(), n, "{stage} {:?}", view.id);
        }
    };
    // Lists made before the user excluded anything lose those songs at once.
    w.round().await;
    assert!(w.ids(ListId::OnRepeat).iter().any(|i| i == "bad-blocked"));
    w.store.block_track(&blocked).unwrap();
    w.engine.snooze(&snoozed, false).unwrap();
    w.store.hide_artist(Some("UC-Gizli"), "Gizli").unwrap();
    check(&w, "stored");
    // And new ones never take them in.
    w.store
        .block_recommendation("ytmusic", "bad-rejected")
        .unwrap();
    w.forward(8);
    w.round().await;
    check(&w, "regenerated");
    assert!(
        !w.engine.lists().unwrap().iter().any(|v| v
            .content
            .tracks
            .iter()
            .any(|t| t.id == "bad-rejected"))
    );
    let repeat = w.ids(ListId::OnRepeat);
    assert_eq!(
        repeat.iter().filter(|i| *i == "v1" || *i == "v2").count(),
        1
    );
    let weekly = w.view(ListId::WeeklyDiscovery).content.tracks;
    assert!(!weekly.iter().any(|t| t.title.starts_with("Song ")));
    // After 30 days the snooze is over.
    w.forward(SNOOZE_SECS / 86_400);
    listen_all(&snoozed);
    w.forward(1);
    assert!(w.ids(ListId::OnRepeat).iter().any(|i| i == "bad-snoozed"));
}

#[test]
fn local_lists_follow_their_rules_and_periods() {
    let w = World::filled();
    // Old habit, quiet for more than 60 days.
    let old = song("old", "Old", "Gecmis");
    for d in [70, 75, 80] {
        w.listen(&old, d, 0);
    }
    // Twice only: no habit.
    let twice = song("twice", "Twice", "Iki");
    w.listen(&twice, 2, 0);
    w.listen(&twice, 3, 0);
    // In the evenings only.
    let evening = song("evening", "Evening", "Aksam");
    for d in [3, 10, 17] {
        w.listen(&evening, d, 6 * 60);
    }
    w.store.like(&song("never", "Never", "Uzak")).unwrap();

    assert_eq!(w.ids(ListId::OnceLoved), ["old"]);
    assert_eq!(w.ids(ListId::ForgottenLikes), ["never"]);
    let repeat = w.ids(ListId::OnRepeat);
    assert!(!repeat.contains(&"twice".to_string()) && repeat.contains(&"evening".to_string()));
    let moment = w.view(ListId::Moment);
    assert_eq!(moment.content.day_part, Some(DayPart::Noon));
    assert!(!moment.content.tracks.iter().any(|t| t.id == "evening"));
    // In the evening it is its turn.
    w.now.fetch_add(6 * 3_600_000, Ordering::SeqCst);
    let moment = w.view(ListId::Moment);
    assert_eq!(moment.content.day_part, Some(DayPart::Evening));
    assert!(moment.content.tracks.iter().any(|t| t.id == "evening"));

    // Fixed within the day, renewed the next; a journey west keeps the newer list.
    let third = |w: &World| (1..4).for_each(|d| w.listen(&song("late", "Late", "Gec"), d, 0));
    third(&w);
    assert_eq!(w.ids(ListId::OnRepeat), repeat);
    w.offset.store(-600, Ordering::SeqCst);
    assert_eq!(w.ids(ListId::OnRepeat), repeat);
    w.offset.store(180, Ordering::SeqCst);
    w.forward(1);
    assert!(w.ids(ListId::OnRepeat).contains(&"late".to_string()));
}

#[tokio::test]
async fn copies_earlier_weeks_refresh_and_private_snooze() {
    let w = World::filled();
    w.round().await;
    let first = w.view(ListId::WeeklyDiscovery);
    w.forward(7);
    w.round().await;
    let second = w.ids(ListId::WeeklyDiscovery);
    assert!(first.content.tracks.iter().all(|t| !second.contains(&t.id)));
    let past = w.engine.previous_discoveries().unwrap();
    assert_eq!(past.len(), 1);
    assert_eq!(past[0].content, first.content);
    let copy = w
        .engine
        .save_copy(ListId::WeeklyDiscovery, Some(first.period), "Kopya")
        .unwrap();
    assert_eq!(
        w.store.playlist_tracks(copy).unwrap().len(),
        first.content.tracks.len()
    );
    assert_eq!(
        w.engine
            .refresh_now(ListId::WeeklyDiscovery, Conditions::default())
            .await
            .unwrap(),
        Refreshed::Updated
    );
    let shown = w.ids(ListId::OnRepeat);
    let quiet = known(0, 0);
    w.engine.snooze(&quiet, true).unwrap();
    assert!(!w.ids(ListId::OnRepeat).contains(&quiet.id));
    assert!(w.store.snoozed_tracks().unwrap().is_empty());
    w.engine.end_private_session();
    assert_eq!(w.ids(ListId::OnRepeat), shown);
    w.store.clear_history().unwrap();
    assert!(w.engine.previous_discoveries().unwrap().is_empty());
}

#[test]
fn the_radio_keeps_the_asked_ratio() {
    let w = World::filled();
    for n in 0..5 {
        w.store.toggle_tag(&known(1, n), "sakin", true).unwrap();
    }
    assert_eq!(w.engine.mood_words().unwrap(), ["sakin"]);
    let pool = RadioPool {
        familiar: (0..20).map(|n| known(0, n)).collect(),
        fresh: (0..20)
            .map(|n| song(&format!("f{n}"), &format!("F{n}"), "Yeni"))
            .collect(),
    };
    let tune = |familiar_percent, seed| {
        tune_radio(
            &pool,
            RadioSettings {
                familiar_percent,
                limit: 10,
                seed,
            },
        )
    };
    let familiar = |tracks: &[Track]| tracks.iter().filter(|t| t.id.starts_with('k')).count();
    for percent in [0, 30, 70, 100] {
        let got = tune(percent, 1);
        assert_eq!(got.len(), 10);
        assert_eq!(familiar(&got), usize::from(percent) / 10);
    }
    assert_eq!(tune(50, 7), tune(50, 7));
    assert_ne!(tune(50, 7), tune(50, 8));
    let short = tune_radio(
        &RadioPool {
            familiar: pool.familiar.clone(),
            fresh: Vec::new(),
        },
        RadioSettings {
            familiar_percent: 0,
            limit: 10,
            seed: 0,
        },
    );
    assert_eq!(familiar(&short), 10);
    let mood = w.engine.radio_pool(Some("sakin")).unwrap();
    assert_eq!(mood.familiar.len(), 5);
    assert!(mood.fresh.is_empty());
    assert!(w.engine.radio_pool(None).unwrap().familiar.len() >= 30);
}

/// Finding 1 and 5: what leaves a list at generation leaves a stored one too.
#[tokio::test]
async fn a_skip_or_a_rejection_after_generation_reaches_every_reader() {
    let w = World::filled();
    w.round().await;
    let weekly = w.view(ListId::WeeklyDiscovery).content.tracks;
    let (skipped, rejected) = (weekly[0].clone(), weekly[1].clone());
    let other_version =
        |t: &Track| song("twin", &format!("{} (CANLI)", t.title), &t.artists[0].name);
    w.event(
        &other_version(&skipped),
        NOW_MS - 1000,
        8_000,
        EndedReason::Skipped,
    );
    w.store.block_recommendation_track(&rejected).unwrap();
    let gone = [skipped.id.clone(), rejected.id.clone()];
    let shows = |tracks: &[Track]| tracks.iter().any(|t| gone.contains(&t.id));
    assert!(!shows(&w.view(ListId::WeeklyDiscovery).content.tracks));
    assert!(!shows(&w.engine.radio_pool(None).unwrap().fresh));
    let copy = w
        .engine
        .save_copy(ListId::WeeklyDiscovery, None, "Kopya")
        .unwrap();
    assert!(!shows(&w.store.playlist_tracks(copy).unwrap()));
    w.forward(7);
    w.round().await;
    for past in w.engine.previous_discoveries().unwrap() {
        assert!(!shows(&past.content.tracks));
    }
    // The next listen is the most recent one: no longer skipped.
    w.listen(&other_version(&skipped), 0, 0);
    let past = w.engine.previous_discoveries().unwrap();
    assert!(past[0].content.tracks.iter().any(|t| t.id == skipped.id));
}

#[tokio::test]
async fn undoing_a_rejection_restores_the_list_but_keeps_a_separate_snooze() {
    let w = World::filled();
    w.round().await;
    let id = ListId::WeeklyDiscovery;
    let track = w.view(id).content.tracks[0].clone();
    let visible = || w.view(id).content.tracks.contains(&track);
    let undo = || {
        w.store
            .unblock_recommendation(&track.provider, &track.id)
            .unwrap()
    };
    w.store.block_recommendation_track(&track).unwrap();
    assert!(!visible());
    undo();
    assert!(visible());
    w.engine.snooze(&track, false).unwrap();
    w.store.block_recommendation_track(&track).unwrap();
    undo();
    assert!(!visible());
    w.engine.unsnooze(&track, false).unwrap();
    assert!(visible());
}

#[test]
fn rejecting_one_version_keeps_the_others_out() {
    let w = World::filled();
    let (one, two) = (
        song("one", "Twice", "Artist1"),
        song("two", "Twice (Remastered 2011)", "Artist1"),
    );
    w.listen(&one, 3, 0);
    for d in 1..6 {
        w.listen(&two, d, 0);
    }
    assert!(w.ids(ListId::OnRepeat).contains(&two.id));
    w.store.block_recommendation("ytmusic", "one").unwrap();
    assert!(!w.ids(ListId::OnRepeat).contains(&two.id));
    let pool = w.engine.radio_pool(None).unwrap();
    assert!(!pool.familiar.iter().any(|t| t.id == two.id));
}

/// Finding 2: a release list is replaced only by a successful refresh.
#[tokio::test]
async fn failed_albums_or_no_artist_keep_the_old_releases() {
    let w = World::filled();
    w.round().await;
    let before = w.view(ListId::NewReleases);
    w.fake.fail_albums.store(true, Ordering::SeqCst);
    assert_eq!(
        w.engine
            .refresh_now(ListId::NewReleases, Conditions::default())
            .await
            .unwrap(),
        Refreshed::Failed
    );
    let after = w.view(ListId::NewReleases);
    assert_eq!(after.content, before.content);
    assert!(after.refresh_failed);
    // Four months on, no artist has been listened to lately: nothing to ask about.
    w.fake.fail_albums.store(false, Ordering::SeqCst);
    w.forward(120);
    assert_eq!(
        w.engine
            .refresh_now(ListId::NewReleases, Conditions::default())
            .await
            .unwrap(),
        Refreshed::Unavailable
    );
    assert_eq!(w.view(ListId::NewReleases).content, before.content);
}

/// Finding 13: a partial first list is retried the next day.
#[tokio::test]
async fn a_partial_first_list_is_retried_the_next_day() {
    for silent in [false, true] {
        let w = World::filled();
        w.fake.flaky.store(true, Ordering::SeqCst);
        w.fake.silent.store(silent, Ordering::SeqCst);
        w.round().await;
        let first = w.view(ListId::WeeklyDiscovery);
        assert!(first.refresh_failed, "silent: {silent}");
        let expected = if silent {
            ListState::NotGenerated
        } else {
            ListState::Ready
        };
        assert_eq!(first.state, expected);
        w.fake.flaky.store(false, Ordering::SeqCst);
        w.fake.silent.store(false, Ordering::SeqCst);
        w.forward(1);
        w.round().await;
        let retried = w.view(ListId::WeeklyDiscovery);
        assert!(!retried.refresh_failed && retried.state == ListState::Ready);
    }
}

/// Finding 7: mixes that stopped existing go only when the new set is in place.
#[tokio::test]
async fn old_mixes_stay_until_the_new_set_succeeds() {
    let w = World::filled();
    w.round().await;
    let mixes = |w: &World| {
        w.store
            .latest_generated_lists()
            .unwrap()
            .into_iter()
            .filter(|l| l.list_id.starts_with("daily_mix"))
            .count()
    };
    assert_eq!(mixes(&w), 3);
    for a in ["Artist4", "Artist5"] {
        w.store.hide_artist(Some(&format!("UC-{a}")), a).unwrap();
    }
    w.fake.fail.store(true, Ordering::SeqCst);
    w.forward(1);
    w.round().await;
    assert_eq!(mixes(&w), 3);
    w.fake.fail.store(false, Ordering::SeqCst);
    w.engine
        .refresh_now(ListId::DailyMix(1), Conditions::default())
        .await
        .unwrap();
    assert_eq!(mixes(&w), 3);
    w.forward(1);
    w.round().await;
    assert_eq!(mixes(&w), 2);
}

/// Finding 4: a clearing also discards what is still being asked for.
#[tokio::test]
async fn a_clearing_during_a_round_leaves_nothing_derived() {
    for (statistics, during) in [(false, "radio"), (true, "radio"), (false, "album")] {
        let w = World::filled();
        w.engine.snooze(&known(5, 4), false).unwrap();
        let store = w.store.clone();
        *w.fake.during.lock().unwrap() = Some((
            during,
            Box::new(move || {
                if statistics {
                    store.clear_listen_events().unwrap();
                } else {
                    store.clear_history().unwrap();
                }
            }),
        ));
        w.round().await;
        assert!(w.fake.during.lock().unwrap().is_none());
        let left = w.store.latest_generated_lists().unwrap();
        assert!(left.is_empty(), "{statistics} {during}: {left:?}");
        let generation = w.store.history_generation().unwrap();
        let seen = w
            .store
            .note_releases("UC-Artist0", &["rel-Artist0-0".to_string()], generation)
            .unwrap()
            .unwrap();
        assert_eq!(seen["rel-Artist0-0"], 0);
        assert_eq!(w.store.snoozed_tracks().unwrap().len(), 1);
        for view in w.engine.lists().unwrap() {
            assert!(view.content.tracks.is_empty(), "{:?}", view.id);
        }
    }
}

/// Finding 6: a dropped round takes its requests with it.
#[tokio::test]
async fn a_cancelled_refresh_frees_its_requests() {
    let w = World::filled();
    w.fake.hang.store(true, Ordering::SeqCst);
    let refresh = w
        .engine
        .refresh_now(ListId::WeeklyDiscovery, Conditions::default());
    assert!(
        tokio::time::timeout(Duration::from_millis(500), refresh)
            .await
            .is_err()
    );
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(w.fake.running.load(Ordering::SeqCst), 0);
    w.fake.hang.store(false, Ordering::SeqCst);
    let refresh = w
        .engine
        .refresh_now(ListId::WeeklyDiscovery, Conditions::default());
    let done = tokio::time::timeout(Duration::from_secs(5), refresh).await;
    assert_eq!(done.unwrap().unwrap(), Refreshed::Updated);
}

/// Finding 8: a hidden artist's name does not stay in a title.
#[tokio::test]
async fn hiding_an_artist_removes_the_name_from_stored_mixes() {
    let w = World::filled();
    w.round().await;
    let lead = w.view(ListId::ArtistMix).content.artists[0].clone();
    w.store.hide_artist(None, &lead).unwrap();
    let mix = w.view(ListId::ArtistMix);
    assert!(mix.content.artists.is_empty() && mix.content.tracks.is_empty());
    assert_eq!(mix.state, ListState::Empty);
    assert!(
        w.engine
            .save_copy(ListId::ArtistMix, None, "Kopya")
            .is_err()
    );
    for view in w.engine.lists().unwrap() {
        assert!(!view.content.artists.contains(&lead), "{:?}", view.id);
    }
}

/// Finding 10: one listen is not a habit to build on.
#[tokio::test]
async fn an_artist_heard_once_seeds_nothing() {
    let w = World::filled();
    let once = song("once", "Once", "Passing");
    w.listen(&once, 1, 2);
    w.round().await;
    let asked = w.fake.asked.lock().unwrap().clone();
    assert!(
        !asked
            .iter()
            .any(|a| a == "radio once" || a == "releases UC-Passing")
    );
    for view in w.engine.lists().unwrap() {
        assert!(!view.content.artists.contains(&"Passing".to_string()));
    }
}

/// Finding 9: a read takes only the new listens from the history.
#[test]
fn reading_the_lists_does_not_scan_the_history_again() {
    let w = World::filled();
    w.engine.lists().unwrap();
    let read = w.engine.history_rows_read();
    assert_eq!(read, 120);
    w.engine.lists().unwrap();
    assert_eq!(w.engine.history_rows_read(), read);
    w.listen(&known(0, 0), 0, 0);
    w.engine.lists().unwrap();
    assert_eq!(w.engine.history_rows_read(), read + 1);
}

/// Finding 9: another connection's write lock does not stall the async thread.
#[tokio::test]
async fn a_busy_database_does_not_stall_the_runtime() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("flowy.db");
    let w = World::on(Store::open(&path).unwrap());
    for n in 0..24 {
        w.listen(&known(n % 2, n % 3), 1, n as i64);
    }
    w.engine.lists().unwrap();
    let other = rusqlite::Connection::open(&path).unwrap();
    other
        .execute_batch("BEGIN IMMEDIATE; DELETE FROM settings WHERE key = 'none';")
        .unwrap();
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(700));
        other.execute_batch("COMMIT").unwrap();
    });
    let worst = Arc::new(Mutex::new(Duration::ZERO));
    let seen = worst.clone();
    let ticker = tokio::spawn(async move {
        loop {
            let before = std::time::Instant::now();
            tokio::time::sleep(Duration::from_millis(5)).await;
            let mut worst = seen.lock().unwrap();
            *worst = (*worst).max(before.elapsed());
        }
    });
    tokio::task::yield_now().await;
    w.round().await;
    ticker.abort();
    release.join().unwrap();
    let worst = *worst.lock().unwrap();
    assert!(worst < Duration::from_millis(400), "{worst:?}");
}

/// Finding 14: the user's refresh is not overwritten by an automatic one of the same period.
#[tokio::test]
async fn a_manual_refresh_outranks_the_automatic_one() {
    let w = World::filled();
    assert_eq!(
        w.engine
            .refresh_now(ListId::OnRepeat, Conditions::default())
            .await
            .unwrap(),
        Refreshed::Updated
    );
    let stored = w.store.generated_list_history("on_repeat").unwrap();
    assert!(stored[0].nonce >= 1);
}

/// 50,000 listens over three years: generation runs on the blocking pool while the calling
/// (single) runtime thread stays free. Run with `--nocapture` for the times.
#[tokio::test]
async fn fifty_thousand_listens() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("flowy.db");
    let w = World::on(Store::open(&path).unwrap());
    {
        let mut conn = rusqlite::Connection::open(&path).unwrap();
        let tx = conn.transaction().unwrap();
        {
            let mut insert = tx
                .prepare(
                    "INSERT INTO listen_events (provider, track_id, title, artists_json,
                         duration_ms, listened_ms, started_at, ended_reason, utc_offset_min,
                         counted)
                     VALUES ('ytmusic', ?1, ?2, ?3, 200000, 120000, ?4, 'stopped', 180, 1)",
                )
                .unwrap();
            for i in 0..50_000_i64 {
                let n = (i * 7919) % 4000;
                let artist = n % 300;
                insert
                    .execute(rusqlite::params![
                        format!("s{n}"),
                        format!("Title {n}"),
                        format!(r#"[{{"id":"UC-A{artist}","name":"A{artist}"}}]"#),
                        NOW_MS - DAY_MS - i * 1_800_000,
                    ])
                    .unwrap();
            }
        }
        tx.commit().unwrap();
    }
    let longest = Arc::new(Mutex::new(Duration::ZERO));
    let seen = longest.clone();
    let ticker = tokio::spawn(async move {
        loop {
            let before = std::time::Instant::now();
            tokio::time::sleep(Duration::from_millis(2)).await;
            let mut worst = seen.lock().unwrap();
            *worst = (*worst).max(before.elapsed());
        }
    });
    let start = std::time::Instant::now();
    assert!(matches!(w.round().await, RoundOutcome::Done { .. }));
    let round = start.elapsed();
    ticker.abort();
    let worst = *longest.lock().unwrap();
    let start = std::time::Instant::now();
    let views = w.engine.lists().unwrap();
    let read = start.elapsed();
    // A fresh engine reads the whole history once; after that only the new listens.
    let fresh = ListEngine::with_clock(&w.store, w.fake.clone(), w.engine_clock());
    let start = std::time::Instant::now();
    fresh.lists().unwrap();
    let first = start.elapsed();
    w.listen(&known(0, 0), 0, 0);
    let start = std::time::Instant::now();
    fresh.lists().unwrap();
    let again = start.elapsed();
    println!("50k: ilk okuma {first:?}, bir yeni dinlemeden sonra {again:?}");
    // The next day the local lists are generated again inside this read.
    w.forward(1);
    let start = std::time::Instant::now();
    w.engine.lists().unwrap();
    let cold = start.elapsed();
    println!(
        "50k: tur {round:?}, okuma {read:?}, yeniden üretimli okuma {cold:?}, \
         en uzun iş parçacığı beklemesi {worst:?}"
    );
    assert!(views.iter().any(|v| v.state == ListState::Ready));
    assert!(worst < round / 2, "{worst:?} / {round:?}");
    assert!(read < Duration::from_secs(5) && cold < Duration::from_secs(10));
    // Old plays after a history clear: looked at once, not on every read.
    w.store.clear_history().unwrap();
    let start = std::time::Instant::now();
    fresh.lists().unwrap();
    let cleared = start.elapsed();
    let rows = fresh.history_rows_read();
    let start = std::time::Instant::now();
    fresh.lists().unwrap();
    println!(
        "50k: temizlemeden sonra ilk okuma {cleared:?}, ikinci okuma {:?}",
        start.elapsed()
    );
    assert_eq!(fresh.history_rows_read(), rows);
}

/// What a user can do to take the history away from the lists.
fn withdraw(store: &Store, clear: bool) {
    if clear {
        store.clear_listen_events().unwrap();
    } else {
        store.set(flowy_store::STATS_ENABLED_KEY, &false).unwrap();
    }
}

fn stored(w: &World, id: ListId) -> Vec<(i64, String)> {
    w.store
        .generated_list_history(&id.key())
        .unwrap()
        .into_iter()
        .map(|l| (l.period, l.content))
        .collect()
}

/// Security findings 2 and 3: no request goes out once the history is cleared or the
/// statistics are off, and switching them off deletes no stored list.
#[tokio::test]
async fn clearing_or_switching_statistics_off_ends_the_round() {
    for (clear, during) in [
        (true, "radio"),
        (false, "radio"),
        (true, "releases"),
        (false, "releases"),
    ] {
        let w = World::filled();
        w.round().await;
        w.forward(7);
        let before = [ListId::DailyMix(1), ListId::NewReleases].map(|id| stored(&w, id));
        w.fake.asked.lock().unwrap().clear();
        let store = w.store.clone();
        *w.fake.during.lock().unwrap() = Some((during, Box::new(move || withdraw(&store, clear))));
        w.round().await;
        assert!(w.fake.during.lock().unwrap().is_none());
        let asked = w.fake.asked.lock().unwrap().clone();
        let count = |kind: &str| asked.iter().filter(|a| a.starts_with(kind)).count();
        assert!(
            count(during) <= PARALLEL && count("album") == 0,
            "{clear} {during}: {asked:?}"
        );
        if during == "radio" {
            assert_eq!(count("releases"), 0, "{clear}: {asked:?}");
        }
        if !clear {
            assert_eq!(stored(&w, ListId::NewReleases), before[1], "{during}");
            if during == "radio" {
                assert_eq!(stored(&w, ListId::DailyMix(1)), before[0]);
            }
        }
    }
}

/// Security finding 3: an answer that arrives after the switch is not written.
#[tokio::test]
async fn an_answer_after_statistics_went_off_is_not_written() {
    let w = World::filled();
    w.round().await;
    w.forward(7);
    let before = stored(&w, ListId::ArtistMix);
    let store = w.store.clone();
    *w.fake.during.lock().unwrap() = Some(("radio", Box::new(move || withdraw(&store, false))));
    assert_eq!(
        w.engine
            .refresh_now(ListId::ArtistMix, Conditions::default())
            .await
            .unwrap(),
        Refreshed::Unavailable
    );
    assert_eq!(stored(&w, ListId::ArtistMix), before);
    assert!(!w.store.latest_generated_lists().unwrap()[0].failed);
}

/// Security finding 4: a copy that was on its way does not bring the songs back.
#[tokio::test]
async fn a_copy_started_before_a_clearing_is_not_written() {
    for case in ["history", "statistics", "off"] {
        let w = World::filled();
        w.round().await;
        let store = w.store.clone();
        w.engine.before_copy(move || match case {
            "history" => store.clear_history().unwrap(),
            "statistics" => store.clear_listen_events().unwrap(),
            _ => withdraw(&store, false),
        });
        let playlists = w.store.playlists().unwrap().len();
        assert!(
            w.engine
                .save_copy(ListId::WeeklyDiscovery, None, "Kopya")
                .is_err(),
            "{case}"
        );
        assert_eq!(w.store.playlists().unwrap().len(), playlists, "{case}");
    }
}

/// Security finding 5: rows from before a clearing are skipped via the started_at index.
#[test]
fn a_cleared_history_is_not_scanned_again() {
    let w = World::filled();
    w.engine.lists().unwrap();
    w.forward(1);
    w.store.clear_history().unwrap();
    w.engine.lists().unwrap();
    let read = w.engine.history_rows_read();
    assert_eq!(read, 120);
    w.engine.lists().unwrap();
    assert_eq!(w.engine.history_rows_read(), read);
    let fresh = ListEngine::with_clock(&w.store, w.fake.clone(), w.engine_clock());
    fresh.lists().unwrap();
    assert_eq!(fresh.history_rows_read(), 0);
    w.listen(&known(0, 0), 0, 0);
    fresh.lists().unwrap();
    assert_eq!(fresh.history_rows_read(), 1);
}

/// Security finding 6: a running process forgets what retention deleted, like a new one.
#[test]
fn listens_deleted_by_retention_leave_the_index() {
    let w = World::filled();
    w.engine.lists().unwrap();
    w.forward(6 * 366);
    w.listen(&known(0, 0), 0, 0);
    let fresh = ListEngine::with_clock(&w.store, w.fake.clone(), w.engine_clock());
    for engine in [&w.engine, &fresh] {
        assert_eq!(
            engine.lists().unwrap()[0].state,
            ListState::NeedMoreHistory {
                counted: 1,
                needed: MIN_COUNTED_LISTENS
            }
        );
    }
}

/// Security finding 7: releases are remembered for the listened artists only.
#[tokio::test]
async fn releases_of_artists_no_longer_listened_to_are_forgotten() {
    let w = World::filled();
    let note = |artist: &str, id: &str| {
        let generation = w.store.history_generation().unwrap();
        w.store
            .note_releases(artist, &[id.to_string()], generation)
            .unwrap()
            .unwrap()[id]
    };
    note("UC-Gone", "old");
    w.round().await;
    // Forgotten: looked at as for the first time, so nothing counts as new.
    assert_eq!(note("UC-Gone", "other"), 0);
    // Remembered: what was not there before is new.
    assert!(note("UC-Artist0", "later") > 0);
}

/// Security report: undoing a snooze in a private session leaves lasting ones alone.
#[test]
fn private_reads_do_not_generate_and_undo_restores_every_exclusion() {
    let w = World::filled();
    assert!(
        w.engine
            .cached_lists()
            .unwrap()
            .iter()
            .all(|v| v.state == ListState::NotGenerated)
    );
    assert!(w.store.latest_generated_lists().unwrap().is_empty());
    let song = known(0, 0);
    let key = crate::track_key(&song);
    w.engine.snooze(&song, true).unwrap();
    assert!(
        w.engine
            .recommendation_exclusions()
            .unwrap()
            .keys
            .contains(&key)
    );
    assert!(
        !w.store
            .excluded_from_recommendations()
            .unwrap()
            .keys
            .contains(&key)
    );
    w.engine.unsnooze(&song, true).unwrap();
    assert!(
        !w.engine
            .recommendation_exclusions()
            .unwrap()
            .keys
            .contains(&key)
    );
    w.engine.snooze(&song, false).unwrap();
    assert!(
        w.engine
            .recommendation_exclusions()
            .unwrap()
            .keys
            .contains(&key)
    );
    w.engine.unsnooze(&song, false).unwrap();
    assert!(
        !w.engine
            .recommendation_exclusions()
            .unwrap()
            .keys
            .contains(&key)
    );
    w.store.block_recommendation_track(&song).unwrap();
    assert!(
        w.engine
            .recommendation_exclusions()
            .unwrap()
            .keys
            .contains(&key)
    );
}

#[test]
fn a_private_unsnooze_keeps_the_lasting_snooze() {
    let w = World::filled();
    let song = known(0, 0);
    w.engine.snooze(&song, false).unwrap();
    w.engine.snooze(&song, true).unwrap();
    w.engine.unsnooze(&song, true).unwrap();
    assert_eq!(w.store.snoozed_tracks().unwrap().len(), 1);
    w.engine.unsnooze(&song, false).unwrap();
    assert!(w.store.snoozed_tracks().unwrap().is_empty());
}

/// Second review finding 1: a clearing between shortage() and profile() writes no local lists.
#[tokio::test]
async fn a_clearing_between_shortage_and_profile_writes_no_local_lists() {
    for kind in ["lists", "refresh_local", "refresh_now"] {
        let w = World::filled();
        w.store.like(&song("liked", "Liked", "Artist0")).unwrap();
        let store = w.store.clone();
        w.engine
            .before_profile(move || store.clear_history().unwrap());
        match kind {
            "lists" => {
                w.engine.lists().unwrap();
            }
            "refresh_local" => {
                w.engine.refresh_local().unwrap();
            }
            _ => {
                assert_eq!(
                    w.engine
                        .refresh_now(ListId::OnRepeat, Conditions::default())
                        .await
                        .unwrap(),
                    Refreshed::Unavailable
                );
            }
        }
        assert!(
            w.store.latest_generated_lists().unwrap().is_empty(),
            "{kind}"
        );
    }
}

#[tokio::test]
async fn a_live_network_or_game_change_stops_the_round_at_the_next_slot() {
    for changed in [
        Conditions {
            online: false,
            ..Conditions::default()
        },
        Conditions {
            metered: true,
            ..Conditions::default()
        },
        Conditions {
            game_mode: true,
            ..Conditions::default()
        },
    ] {
        for stage in ["radio", "releases"] {
            let w = World::filled();
            let state = Arc::new(Mutex::new(Conditions::default()));
            let update = state.clone();
            *w.fake.during.lock().unwrap() = Some((
                stage,
                Box::new(move || {
                    *update.lock().unwrap() = changed;
                }),
            ));
            let outcome = w
                .engine
                .run_background_with(move || *state.lock().unwrap())
                .await
                .unwrap();
            assert!(matches!(outcome, RoundOutcome::Postponed(_)), "{outcome:?}");
            let asked = w.fake.asked.lock().unwrap().clone();
            let count = |prefix: &str| asked.iter().filter(|a| a.starts_with(prefix)).count();
            assert!(
                (1..=PARALLEL).contains(&count(stage)),
                "{changed:?} {asked:?}"
            );
            assert_eq!(count("album"), 0);
            if stage == "radio" {
                assert_eq!(count("releases"), 0);
            } else {
                assert!(!w.ids(ListId::WeeklyDiscovery).is_empty());
            }
            // The cut round is still owed today.
            let before = w.fake.calls();
            assert!(matches!(w.round().await, RoundOutcome::Done { .. }));
            assert!(w.fake.calls() > before);
            assert!(!w.ids(ListId::NewReleases).is_empty());
            if changed.online {
                let before = w.fake.calls();
                w.engine
                    .refresh_now(ListId::WeeklyDiscovery, changed)
                    .await
                    .unwrap();
                assert!(w.fake.calls() > before);
            }
        }
    }
}

/// Second review finding 2: ask() aborts its JoinSet as soon as lists_allowed fails.
#[tokio::test]
async fn disabling_statistics_aborts_in_flight_requests_immediately() {
    let w = World::filled();
    w.fake.hang.store(true, Ordering::SeqCst);
    let store = w.store.clone();
    *w.fake.during.lock().unwrap() = Some(("radio", Box::new(move || withdraw(&store, false))));
    let outcome = tokio::time::timeout(
        Duration::from_secs(2),
        w.engine
            .refresh_now(ListId::WeeklyDiscovery, Conditions::default()),
    )
    .await
    .expect("ask() must abort hanging requests instead of waiting");
    assert_eq!(outcome.unwrap(), Refreshed::Unavailable);
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(w.fake.running.load(Ordering::SeqCst), 0);
    assert_eq!(w.fake.calls(), PARALLEL);
}

/// Second review finding 5: a blocked write ends the round and reports Unavailable, not Failed.
#[tokio::test]
async fn a_blocked_write_ends_the_round_as_unavailable() {
    for (id, during, fail) in [
        (ListId::ArtistMix, "radio", false),
        (ListId::ArtistMix, "radio", true),
        (ListId::NewReleases, "album", false),
    ] {
        let w = World::empty();
        for i in 0..20 {
            w.listen(&known(0, i % 4), 1, i as i64);
        }
        w.round().await;
        let before = stored(&w, id);
        w.fake.fail.store(fail, Ordering::SeqCst);
        let store = w.store.clone();
        *w.fake.during.lock().unwrap() = Some((during, Box::new(move || withdraw(&store, false))));
        assert_eq!(
            w.engine
                .refresh_now(id, Conditions::default())
                .await
                .unwrap(),
            Refreshed::Unavailable,
            "{id:?} fail={fail}"
        );
        assert!(w.fake.during.lock().unwrap().is_none(), "{id:?}");
        assert_eq!(stored(&w, id), before, "{id:?} fail={fail}");
        assert!(!w.view(id).refresh_failed, "{id:?} fail={fail}");
    }
}

/// Second review finding 6: retention pruning breaks ties by id, and an older import does
/// not overwrite a track's newer song key.
#[test]
fn history_index_handles_retention_timestamp_ties_and_older_imports() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("flowy.db");
    let store = Store::open(&path)
        .unwrap()
        .with_clock(Arc::new(|| NOW_MS / 1000));
    let t_ms = NOW_MS - DAY_MS;
    let skipped = song("x", "Skipped", "Artist0");
    let kept = song("y", "Kept", "Artist1");
    assert!(
        store
            .record_listen(ListenEvent::from_track(
                &skipped,
                8_000,
                t_ms,
                EndedReason::Skipped,
                180,
            ))
            .unwrap()
    );
    assert!(
        store
            .record_listen(ListenEvent::from_track(
                &kept,
                60_000,
                t_ms,
                EndedReason::Stopped,
                180,
            ))
            .unwrap()
    );
    let mut index = super::gate::HistoryIndex::default();
    index.sync(&store).unwrap();
    let empty = flowy_store::Excluded::default();
    assert!(!super::gate::Gate::new(&empty, &index, Default::default()).admits(&skipped));
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute("DELETE FROM listen_events WHERE track_id = 'x'", [])
        .unwrap();
    index.sync(&store).unwrap();
    assert!(super::gate::Gate::new(&empty, &index, Default::default()).admits(&skipped));

    let w = World::filled();
    let newer = song("meta", "New Title", "Artist0");
    let twin = song("meta-live", "New Title (Live)", "Artist0");
    w.listen(&newer, 1, 0);
    for d in 1..=4 {
        w.listen(&twin, d, 1);
    }
    assert!(w.ids(ListId::OnRepeat).contains(&twin.id));
    w.event(
        &song("meta", "Old Title", "Artist0"),
        NOW_MS - 30 * DAY_MS,
        120_000,
        EndedReason::Stopped,
    );
    w.store.block_recommendation("ytmusic", "meta").unwrap();
    assert!(!w.ids(ListId::OnRepeat).contains(&twin.id));
}
