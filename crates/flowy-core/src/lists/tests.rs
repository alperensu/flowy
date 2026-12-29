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

#[derive(Default)]
struct Fake {
    calls: AtomicUsize,
    running: AtomicUsize,
    peak: AtomicUsize,
    fail: AtomicBool,
    /// Releases an artist has beyond the first one.
    extra_releases: AtomicUsize,
    asked: Mutex<Vec<String>>,
}

impl Fake {
    async fn request(&self, what: String) -> ProviderResult<()> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.asked.lock().unwrap().push(what);
        let running = self.running.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(running, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(3)).await;
        self.running.fetch_sub(1, Ordering::SeqCst);
        if self.fail.load(Ordering::SeqCst) {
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
}
