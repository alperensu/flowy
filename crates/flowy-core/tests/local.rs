//! Yerel parçaların (`provider = "local"`) yönlendirmesi: YouTube çözümüne asla gitmezler,
//! eksik dosya bir kez atlanır, karışık kuyruk sırasını korur, geçmişe yazılır ve çevrimiçi
//! özellikler kapalı kalır. Gerçek yerel kitaplık (geçici klasör + bellek içi mağaza) kullanılır.

mod common;

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use common::*;
use crossbeam_channel::{Receiver, Sender};
use flowy_audio::{PlaybackState, PlayerCommand, PlayerEvent};
use flowy_core::{AppCommand, Controller, ControllerHandle, CoreEvent, QueueSource};
use flowy_local::{LocalLibrary, ScanProgress};
use flowy_plugin_api::Track;
use flowy_sponsorblock::{Segment, SegmentSource};
use flowy_store::{StatsRange, Store};

/// 0,1 sn sessiz 8 kHz mono WAV.
fn wav_bytes() -> Vec<u8> {
    let data = vec![0u8; 1600];
    let mut v = Vec::new();
    v.extend(b"RIFF");
    v.extend((36 + data.len() as u32).to_le_bytes());
    v.extend(b"WAVEfmt ");
    v.extend(16u32.to_le_bytes());
    v.extend(1u16.to_le_bytes());
    v.extend(1u16.to_le_bytes());
    v.extend(8000u32.to_le_bytes());
    v.extend(16000u32.to_le_bytes());
    v.extend(2u16.to_le_bytes());
    v.extend(16u16.to_le_bytes());
    v.extend(b"data");
    v.extend((data.len() as u32).to_le_bytes());
    v.extend(data);
    v
}

struct Lib {
    dir: tempfile::TempDir,
    store: Store,
}

impl Lib {
    /// `names` adlı WAV dosyalarını tarar; sıra, ad sırasıdır.
    fn new(names: &[&str]) -> (Lib, Vec<Track>) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("müzik");
        std::fs::create_dir_all(&root).unwrap();
        for n in names {
            std::fs::write(root.join(format!("{n}.wav")), wav_bytes()).unwrap();
        }
        let store = Store::open_in_memory().unwrap();
        let lib = LocalLibrary::new(store.clone(), dir.path().join("kapaklar"));
        let r = lib.add_root(Path::new(&root), None).unwrap();
        lib.scan(&r.id, &lib.scan_options(), &mut |_: &ScanProgress| {})
            .unwrap();
        let tracks: Vec<Track> = names
            .iter()
            .map(|n| {
                store
                    .local_tracks_page(None, 0, 100)
                    .unwrap()
                    .into_iter()
                    .find(|t| t.title == *n)
                    .unwrap_or_else(|| panic!("{n} taranmadı"))
                    .to_track()
            })
            .collect();
        (Lib { dir, store }, tracks)
    }

    fn delete(&self, name: &str) {
        std::fs::remove_file(self.dir.path().join("müzik").join(format!("{name}.wav"))).unwrap();
    }
}

struct Rig {
    handle: ControllerHandle,
    events: Receiver<CoreEvent>,
    player: Sender<PlayerEvent>,
    sink: Arc<RecordingSink>,
    audio: Arc<FakeAudio>,
    store: Store,
    clock: Arc<AtomicU64>,
}

fn rig(store: Store) -> Rig {
    rig_meta(store, Arc::new(FakeMeta))
}

fn rig_meta(store: Store, meta: Arc<dyn flowy_plugin_api::MetadataProvider>) -> Rig {
    let sink = Arc::new(RecordingSink::default());
    let (player, player_rx) = crossbeam_channel::unbounded();
    sink.set_auto_ack(Some(player.clone()));
    let audio = FakeAudio::new();
    let clock = Arc::new(AtomicU64::new(1_000));
    let c = clock.clone();
    let (handle, events) = Controller::new_with_sink_and_clock(
        meta,
        audio.clone(),
        Arc::new(FakeLyrics),
        sink.clone(),
        player_rx,
        store.clone(),
        Arc::new(move || c.load(Ordering::SeqCst)),
    );
    Rig {
        handle,
        events,
        player,
        sink,
        audio,
        store,
        clock,
    }
}

impl Rig {
    fn play(&self, tracks: Vec<Track>) {
        self.handle.send(AppCommand::PlayContext {
            tracks,
            start: 0,
            source: QueueSource::Search,
        });
    }

    fn wait_event(&self, what: &str, pred: impl Fn(&CoreEvent) -> bool) -> CoreEvent {
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            let left = end.saturating_duration_since(Instant::now());
            match self.events.recv_timeout(left) {
                Ok(e) if pred(&e) => return e,
                Ok(_) => {}
                Err(_) => panic!("timed out waiting for {what}"),
            }
        }
    }

    fn wait_loads(&self, n: usize) -> Vec<String> {
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            let l = self.sink.loads();
            if l.len() >= n {
                return l;
            }
            assert!(Instant::now() < end, "yükleme bekleniyor: {l:?}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn state(&self, s: PlaybackState) {
        self.player.send(PlayerEvent::State(s)).unwrap();
        self.wait_event(
            "state",
            |e| matches!(e, CoreEvent::NowPlaying(n) if n.state == s),
        );
        // Denetleyici döngü turunu bitirsin.
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Generation ids of every `Load` sent so far, in order.
fn load_ids(r: &Rig) -> Vec<u64> {
    r.sink
        .snapshot()
        .into_iter()
        .filter_map(|c| match c {
            PlayerCommand::Load { id, .. } | PlayerCommand::LoadCached { id, .. } => Some(id),
            _ => None,
        })
        .collect()
}

fn seek_targets(r: &Rig) -> Vec<(u64, u64)> {
    r.sink
        .snapshot()
        .into_iter()
        .filter_map(|c| match c {
            PlayerCommand::SeekTracked { ms, load, .. } => Some((ms, load)),
            _ => None,
        })
        .collect()
}

fn yt(id: &str) -> Track {
    let mut t = track(id);
    t.provider = "ytmusic".into();
    t
}

#[test]
fn local_track_never_reaches_the_youtube_resolver() {
    let (lib, t) = Lib::new(&["a"]);
    let r = rig(lib.store.clone());
    r.play(t.clone());
    let loads = r.wait_loads(1);
    assert_eq!(loads[0], format!("flowy-local:{}", t[0].id));
    // Akış yalnız kimliği taşır; dosya yolu sızmaz.
    assert!(!loads[0].contains("müzik") && !loads[0].contains(".wav"));
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        r.audio.calls.lock().unwrap().is_empty(),
        "YouTube çözümleyicisi çağrıldı: {:?}",
        r.audio.calls
    );
}

/// Süresi bilinmeyen dosya: motorun okuduğu süre kuyruk kaydına girer, yeniden açılışta görünür.
#[test]
fn snapshot_keeps_the_duration_the_engine_read() {
    let (lib, mut t) = Lib::new(&["a"]);
    t[0].duration_ms = None;
    let r = rig(lib.store.clone());
    r.play(t);
    r.wait_loads(1);
    r.state(PlaybackState::Playing);
    let snapshot = || {
        let (tx, rx) = crossbeam_channel::bounded(1);
        r.handle.send(AppCommand::SnapshotQueue(tx));
        rx.recv_timeout(Duration::from_secs(2))
            .expect("kuyruk yanıtı")
            .expect("kuyruk")
    };
    assert_eq!(snapshot().tracks[0].duration_ms, None);
    r.player
        .send(PlayerEvent::Position {
            ms: 1_000,
            duration_ms: Some(123_000),
            seek_gen: 0,
        })
        .unwrap();
    r.wait_event("süre", |e| {
        matches!(
            e,
            CoreEvent::Position {
                duration_ms: Some(123_000),
                ..
            }
        )
    });
    assert_eq!(snapshot().tracks[0].duration_ms, Some(123_000));
}

#[test]
fn mixed_queue_plays_in_order_and_only_online_tracks_are_resolved_online() {
    let (lib, t) = Lib::new(&["a"]);
    let r = rig(lib.store.clone());
    r.play(vec![yt("y1"), t[0].clone(), yt("y2")]);
    assert_eq!(r.wait_loads(1)[0], "https://fake/y1.m4a");
    r.player.send(PlayerEvent::TrackEnded).unwrap();
    assert_eq!(r.wait_loads(2)[1], format!("flowy-local:{}", t[0].id));
    r.player.send(PlayerEvent::TrackEnded).unwrap();
    assert_eq!(r.wait_loads(3)[2], "https://fake/y2.m4a");
    assert_eq!(
        *r.audio.calls.lock().unwrap(),
        vec!["y1".to_string(), "y2".to_string()],
        "yerel parça çevrimiçi sağlayıcıya sorulmadı"
    );
}

#[test]
fn missing_file_advances_once_with_a_clear_message_and_never_retries() {
    let (lib, t) = Lib::new(&["gone", "here"]);
    lib.delete("gone");
    let r = rig(lib.store.clone());
    r.play(vec![t[0].clone(), yt("y1")]);
    let toast = r.wait_event(
        "toast",
        |e| matches!(e, CoreEvent::Toast(m) if m.contains("bulunamadı")),
    );
    assert!(matches!(toast, CoreEvent::Toast(m) if m.contains("sıradakine geçiliyor")));
    let loads = r.wait_loads(1);
    assert_eq!(loads, vec!["https://fake/y1.m4a".to_string()]);
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(r.sink.loads().len(), 1, "yeniden deneme yok");
    assert_eq!(r.audio.calls_for("y1"), 1);
    assert_eq!(r.audio.calls_for(&t[0].id), 0);
}

#[test]
fn a_queue_with_only_a_missing_file_stops_instead_of_looping() {
    let (lib, t) = Lib::new(&["gone"]);
    lib.delete("gone");
    let r = rig(lib.store.clone());
    r.play(t.clone());
    r.wait_event(
        "stopped",
        |e| matches!(e, CoreEvent::NowPlaying(n) if n.state == PlaybackState::Stopped),
    );
    std::thread::sleep(Duration::from_millis(400));
    assert!(r.sink.loads().is_empty(), "{:?}", r.sink.loads());
    assert!(r.audio.calls.lock().unwrap().is_empty());
}

#[test]
fn engine_failure_on_a_local_file_skips_once_without_resolving_again() {
    let (lib, t) = Lib::new(&["a"]);
    let r = rig(lib.store.clone());
    r.play(vec![t[0].clone(), yt("y1")]);
    r.wait_loads(1);
    r.player
        .send(PlayerEvent::Error {
            id: r.sink.last_load_id(),
            message: "kaynak çözülemedi".into(),
        })
        .unwrap();
    assert_eq!(r.wait_loads(2)[1], "https://fake/y1.m4a");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(r.sink.loads().len(), 2);
    assert!(r.audio.calls_for(&t[0].id) == 0);
}

#[test]
fn local_plays_are_recorded_in_history_like_other_plays() {
    let (lib, t) = Lib::new(&["a"]);
    let r = rig(lib.store.clone());
    r.play(vec![t[0].clone(), yt("y1")]);
    r.wait_loads(1);
    r.state(PlaybackState::Playing);
    r.clock.fetch_add(40_000, Ordering::SeqCst);
    r.handle.send(AppCommand::Next);
    r.wait_loads(2);
    let st = r
        .store
        .listening_stats(StatsRange::all_time(flowy_store::unix_now_ms() + 60_000, 0))
        .unwrap();
    assert_eq!(st.total_events, 1);
    assert_eq!(st.top_tracks[0].track_id, t[0].id);
    // Sürekli sayaç (Flowy genel dinleme sayacı) yerel parça için gönderilmez.
    assert!(
        r.events
            .try_iter()
            .all(|e| !matches!(e, CoreEvent::ListenCounted { .. }))
    );
}

#[test]
fn radio_is_refused_for_a_local_seed() {
    let (lib, t) = Lib::new(&["a"]);
    let r = rig(lib.store.clone());
    r.handle.send(AppCommand::StartRadio(t[0].clone()));
    r.wait_event(
        "toast",
        |e| matches!(e, CoreEvent::Toast(m) if m.contains("radyo yok")),
    );
    std::thread::sleep(Duration::from_millis(200));
    assert!(r.sink.loads().is_empty(), "radyo hiçbir şey başlatmamalı");
}

#[test]
fn likes_and_playlists_stay_local_database_operations() {
    let (lib, t) = Lib::new(&["a", "b"]);
    let pl = lib.store.create_playlist("Yerel liste", None).unwrap();
    lib.store.add_to_playlist(pl, &t).unwrap();
    let got = lib.store.playlist_tracks(pl).unwrap();
    assert_eq!(
        got.iter().map(|x| x.id.as_str()).collect::<Vec<_>>(),
        t.iter().map(|x| x.id.as_str()).collect::<Vec<_>>()
    );
    assert!(got.iter().all(|x| x.provider == "local"));
    // Beğeni yerel veritabanı işlemidir ve sağlayıcı-nitelikli anahtarla çalışır.
    lib.store.like(&t[0]).unwrap();
    assert!(lib.store.is_liked("local", &t[0].id).unwrap());
    lib.store.unlike("local", &t[0].id).unwrap();
    assert!(!lib.store.is_liked("local", &t[0].id).unwrap());
}

struct CountingSegments(std::sync::Mutex<Vec<String>>);

#[async_trait]
impl SegmentSource for CountingSegments {
    async fn segments(&self, id: &str) -> Result<Vec<Segment>, String> {
        self.0.lock().unwrap().push(id.into());
        Ok(vec![])
    }
}

#[test]
fn sponsorblock_is_never_asked_for_a_local_track() {
    let (lib, t) = Lib::new(&["a"]);
    let segs = Arc::new(CountingSegments(Default::default()));
    let sink = Arc::new(RecordingSink::default());
    let (player, player_rx) = crossbeam_channel::unbounded();
    sink.set_auto_ack(Some(player.clone()));
    let (handle, _events) = Controller::new_with_sink_and_segments(
        Arc::new(FakeMeta),
        FakeAudio::new(),
        Arc::new(FakeLyrics),
        sink.clone(),
        player_rx,
        lib.store.clone(),
        segs.clone(),
    );
    handle.send(AppCommand::SetSponsorBlock(true));
    handle.send(AppCommand::PlayContext {
        tracks: t.clone(),
        start: 0,
        source: QueueSource::Search,
    });
    sink.wait_for("load", |c| matches!(c, PlayerCommand::Load { .. }));
    std::thread::sleep(Duration::from_millis(400));
    assert!(segs.0.lock().unwrap().is_empty(), "{:?}", segs.0);
}

fn now_playing_count(r: &Rig, id: &str, wait_ms: u64) -> usize {
    let end = Instant::now() + Duration::from_millis(wait_ms);
    let mut n = 0;
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        match r.events.recv_timeout(left) {
            Ok(CoreEvent::NowPlaying(np)) if np.track.as_ref().is_some_and(|t| t.id == id) => {
                n += 1
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }
    n
}

#[test]
fn a_late_answer_of_an_earlier_load_never_skips_the_newer_track() {
    let (lib, t) = Lib::new(&["a"]);
    let r = rig(lib.store.clone());
    r.sink.set_auto_ack(None);
    r.play(vec![t[0].clone(), yt("b"), yt("c")]);
    r.sink
        .wait_for("load a", |c| matches!(c, PlayerCommand::Load { .. }));
    r.handle.send(AppCommand::Next);
    r.sink.wait_for(
        "load b",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with("/b.m4a")),
    );
    // Engine answers, in order: A's LoadStarted and its (late) failure, then B's LoadStarted.
    let ids = load_ids(&r);
    r.player
        .send(PlayerEvent::LoadStarted { id: ids[0] })
        .unwrap();
    r.player
        .send(PlayerEvent::Error {
            id: ids[0],
            message: "A: dosya açılamadı".into(),
        })
        .unwrap();
    r.player
        .send(PlayerEvent::LoadStarted { id: ids[1] })
        .unwrap();
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(
        r.sink.loads().len(),
        2,
        "B atlanmamalı: {:?}",
        r.sink.loads()
    );
    assert_eq!(r.audio.calls_for("c"), 0);
}

#[test]
fn repeat_all_with_one_missing_file_does_not_reopen_it() {
    let (lib, t) = Lib::new(&["gone"]);
    lib.delete("gone");
    let r = rig(lib.store.clone());
    r.handle
        .send(AppCommand::SetRepeat(flowy_core::RepeatMode::All));
    r.play(t.clone());
    let n = now_playing_count(&r, &t[0].id, 700);
    // Başlangıç duyurusu + durma duyurusu; yeniden deneme olsaydı beşe kadar çıkardı.
    assert!(n <= 2, "kayıp dosya yeniden denendi: {n} duyuru");
    assert!(r.sink.loads().is_empty());
}

#[test]
fn a_failed_preload_is_carried_into_the_transition() {
    let (lib, t) = Lib::new(&["gone"]);
    lib.delete("gone");
    let r = rig(lib.store.clone());
    r.play(vec![yt("y1"), t[0].clone(), yt("y2")]);
    r.wait_loads(1);
    r.player
        .send(PlayerEvent::NearEnd {
            remaining_ms: 10_000,
        })
        .unwrap();
    std::thread::sleep(Duration::from_millis(400)); // preload tried (and failed) for the local entry
    r.player.send(PlayerEvent::TrackEnded).unwrap();
    assert_eq!(r.wait_loads(2)[1], "https://fake/y2.m4a");
    assert_eq!(
        now_playing_count(&r, &t[0].id, 300),
        0,
        "kayıp parça yeniden seçilmedi"
    );
}

#[test]
fn smart_shuffle_seeds_come_from_the_online_tracks_of_a_mixed_queue() {
    let (lib, t) = Lib::new(&["l1", "l2", "l3", "l4", "l5", "l6"]);
    let seeds = Arc::new(std::sync::Mutex::new(Vec::new()));
    let meta = Arc::new(RecordingRadioMeta {
        delay: Duration::from_millis(0),
        seeds: seeds.clone(),
    });
    let r = rig_meta(lib.store.clone(), meta);
    let mut tracks = t.clone();
    tracks.extend(["a", "b", "c", "d"].map(yt));
    r.handle.send(AppCommand::PlayContext {
        tracks,
        start: 0,
        source: QueueSource::Playlist("local:1".into()),
    });
    r.handle
        .send(AppCommand::SetShuffleMode(flowy_core::ShuffleMode::Smart));
    let end = Instant::now() + Duration::from_secs(5);
    while seeds.lock().unwrap().is_empty() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut asked = seeds.lock().unwrap().clone();
    asked.sort_unstable();
    assert_eq!(asked, ["a", "b", "c", "d"], "yalnız çevrimiçi tohumlar");
}

#[test]
fn a_late_ack_and_error_of_a_never_touch_b_while_b_is_still_resolving() {
    let r = rig(Store::open_in_memory().unwrap());
    r.sink.set_auto_ack(None);
    r.audio.delay("b", Duration::from_millis(700));
    r.play(vec![yt("a"), yt("b"), yt("c")]);
    r.sink
        .wait_for("load a", |c| matches!(c, PlayerCommand::Load { .. }));
    let a = load_ids(&r)[0];
    r.player.send(PlayerEvent::LoadStarted { id: a }).unwrap();
    r.handle.send(AppCommand::Next); // B is chosen; its URL is still resolving
    std::thread::sleep(Duration::from_millis(150));
    // A's late failure, then a seek meant for B: neither may reach the wrong stream.
    r.player
        .send(PlayerEvent::Error {
            id: a,
            message: "A: geç hata".into(),
        })
        .unwrap();
    r.player.send(PlayerEvent::LoadStarted { id: a }).unwrap();
    r.handle.send(AppCommand::Seek(5_000));
    std::thread::sleep(Duration::from_millis(150));
    assert!(
        seek_targets(&r).iter().all(|(_, load)| *load != a),
        "B için seek A'ya gitti: {:?}",
        seek_targets(&r)
    );
    r.wait_loads(2);
    let ids = load_ids(&r);
    assert_ne!(ids[0], ids[1], "her yükleme kendi kimliğini taşır");
    // The seek made while B resolved rides on B's own load.
    r.sink.wait_for(
        "seek for b",
        |c| matches!(c, PlayerCommand::SeekTracked { ms: 5_000, load, .. } if *load == ids[1]),
    );
    r.player
        .send(PlayerEvent::LoadStarted { id: ids[1] })
        .unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(r.audio.calls_for("c"), 0, "B atlanmadı");
    assert_eq!(r.sink.loads().len(), 2);
}

#[test]
fn only_the_current_loads_ack_makes_the_engine_ready_and_rapid_skips_stay_ordered() {
    let r = rig(Store::open_in_memory().unwrap());
    r.sink.set_auto_ack(None);
    r.play(vec![yt("a"), yt("b"), yt("c"), yt("d")]);
    r.wait_loads(1);
    r.handle.send(AppCommand::Next);
    r.wait_loads(2);
    r.handle.send(AppCommand::Next);
    r.wait_loads(3);
    let ids = load_ids(&r);
    // The engine answers all three in order; errors of A and B come before C's ack.
    for (n, id) in ids.iter().enumerate() {
        r.player.send(PlayerEvent::LoadStarted { id: *id }).unwrap();
        if n < 2 {
            r.player
                .send(PlayerEvent::Error {
                    id: *id,
                    message: "eski yükleme".into(),
                })
                .unwrap();
        }
    }
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(r.sink.loads().len(), 3, "C atlanmadı: {:?}", r.sink.loads());
    assert_eq!(r.audio.calls_for("d"), 0);
}

#[test]
fn an_error_of_a_successor_that_took_over_in_the_mixer_is_not_the_heard_tracks() {
    let (lib, t) = Lib::new(&["b"]);
    lib.delete("b");
    let r = rig(lib.store.clone());
    r.play(vec![yt("a"), yt("c")]);
    r.wait_loads(1);
    r.player
        .send(PlayerEvent::NearEnd {
            remaining_ms: 10_000,
        })
        .unwrap();
    let PlayerCommand::Preload { id: c_id, .. } = r
        .sink
        .wait_for("preload c", |c| matches!(c, PlayerCommand::Preload { .. }))
    else {
        unreachable!()
    };
    let calls = r.audio.calls_for("a");
    // The mixer already switched to C; its stream expires before the listener hears the
    // boundary. A is the heard track and must not be re-resolved or invalidated.
    r.player
        .send(PlayerEvent::StreamExpired { id: c_id, at_ms: 0 })
        .unwrap();
    r.player
        .send(PlayerEvent::Error {
            id: c_id,
            message: "C: bozuk".into(),
        })
        .unwrap();
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(r.audio.calls_for("a"), calls, "A yeniden çözülmedi");
    assert_eq!(
        r.sink.loads().len(),
        1,
        "yeni yükleme yok: {:?}",
        r.sink.loads()
    );
    let _ = t;
}

#[test]
fn a_local_preload_failure_marks_the_entry_and_the_transition_skips_it() {
    let (lib, t) = Lib::new(&["gone"]);
    let r = rig(lib.store.clone());
    r.play(vec![yt("y1"), t[0].clone(), yt("y2")]);
    r.wait_loads(1);
    r.player
        .send(PlayerEvent::NearEnd {
            remaining_ms: 10_000,
        })
        .unwrap();
    let PlayerCommand::Preload { id, .. } = r.sink.wait_for("preload local", |c| {
        matches!(c, PlayerCommand::Preload { .. })
    }) else {
        unreachable!()
    };
    // The file vanished after it was resolved: the engine fails the preload.
    lib.delete("gone");
    r.player
        .send(PlayerEvent::PreloadFailed {
            id,
            reason: "dosya açılamadı".into(),
        })
        .unwrap();
    r.player.send(PlayerEvent::TrackEnded).unwrap();
    assert_eq!(r.wait_loads(2)[1], "https://fake/y2.m4a");
    assert_eq!(now_playing_count(&r, &t[0].id, 300), 0, "yeniden açılmadı");
}

#[test]
fn an_engine_refusal_of_a_preload_does_not_mark_a_local_file_failed() {
    let (lib, t) = Lib::new(&["l"]);
    let r = rig(lib.store.clone());
    r.play(vec![yt("y1"), t[0].clone()]);
    r.wait_loads(1);
    r.player
        .send(PlayerEvent::NearEnd {
            remaining_ms: 10_000,
        })
        .unwrap();
    let PlayerCommand::Preload { id, .. } = r.sink.wait_for("preload local", |c| {
        matches!(c, PlayerCommand::Preload { .. })
    }) else {
        unreachable!()
    };
    r.player
        .send(PlayerEvent::PreloadFailed {
            id,
            reason: "a crossfade is in progress".into(),
        })
        .unwrap();
    r.player.send(PlayerEvent::TrackEnded).unwrap();
    assert_eq!(r.wait_loads(2)[1], format!("flowy-local:{}", t[0].id));
}

#[test]
fn repeat_all_finds_the_playable_item_after_a_run_of_failed_files() {
    let (lib, t) = Lib::new(&["l1", "l2", "l3"]);
    for n in ["l1", "l2", "l3"] {
        lib.delete(n);
    }
    let r = rig(lib.store.clone());
    r.handle
        .send(AppCommand::SetRepeat(flowy_core::RepeatMode::All));
    // [missing L1, missing L2, YouTube Y, missing L3]: starting at L1 records L1, L2, then
    // plays Y; when Y ends L3 fails and the wrap passes L1 and L2 (failed) back to Y.
    r.play(vec![t[0].clone(), t[1].clone(), yt("y"), t[2].clone()]);
    assert_eq!(r.wait_loads(1)[0], "https://fake/y.m4a");
    r.player.send(PlayerEvent::TrackEnded).unwrap();
    // L3 is tried (and fails), then everything else is failed: the scan reaches Y again.
    assert_eq!(r.wait_loads(2)[1], "https://fake/y.m4a");
}

#[test]
fn failed_files_are_forgotten_when_a_new_context_starts_or_the_file_plays_again() {
    let (lib, t) = Lib::new(&["l1"]);
    lib.delete("l1");
    let r = rig(lib.store.clone());
    r.play(vec![t[0].clone(), yt("y")]);
    assert_eq!(r.wait_loads(1)[0], "https://fake/y.m4a");
    // The file comes back; a new list that contains it starts fresh: it plays.
    let path = lib.dir.path().join("müzik").join("l1.wav");
    std::fs::write(path, wav_bytes()).unwrap();
    r.play(vec![yt("z"), t[0].clone()]);
    r.wait_loads(2);
    r.player.send(PlayerEvent::TrackEnded).unwrap();
    assert_eq!(r.wait_loads(3)[2], format!("flowy-local:{}", t[0].id));
}

fn preload_id(r: &Rig) -> u64 {
    match r
        .sink
        .wait_for("preload", |c| matches!(c, PlayerCommand::Preload { .. }))
    {
        PlayerCommand::Preload { id, .. } => id,
        _ => unreachable!(),
    }
}

#[test]
fn a_device_error_never_marks_a_local_track_failed_or_skips_it() {
    let (lib, t) = Lib::new(&["l"]);
    let r = rig(lib.store.clone());
    r.handle
        .send(AppCommand::SetRepeat(flowy_core::RepeatMode::One));
    r.play(vec![t[0].clone(), yt("y")]);
    r.wait_loads(1);
    r.player
        .send(PlayerEvent::DeviceError {
            message: "audio device unavailable: yok".into(),
        })
        .unwrap();
    std::thread::sleep(Duration::from_millis(300));
    r.player.send(PlayerEvent::TrackEnded).unwrap();
    // Repeat One replays the same (never failed) file.
    assert_eq!(r.wait_loads(2)[1], format!("flowy-local:{}", t[0].id));
}

#[test]
fn an_untagged_or_foreign_engine_event_is_never_taken_for_the_current_track() {
    let r = rig(Store::open_in_memory().unwrap());
    r.play(vec![yt("a"), yt("b")]);
    r.wait_loads(1);
    r.player
        .send(PlayerEvent::Error {
            id: 0,
            message: "etiketsiz".into(),
        })
        .unwrap();
    r.player
        .send(PlayerEvent::StreamExpired {
            id: 0,
            at_ms: 1_000,
        })
        .unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(r.sink.loads().len(), 1);
    assert_eq!(r.audio.calls_for("b"), 0);
}

#[test]
fn a_seek_deferred_at_the_boundary_is_dropped_for_a_different_successor() {
    let r = rig(Store::open_in_memory().unwrap());
    r.play(vec![yt("a"), yt("c")]);
    r.wait_loads(1);
    r.player
        .send(PlayerEvent::NearEnd {
            remaining_ms: 5_000,
        })
        .unwrap();
    let c_id = preload_id(&r);
    r.handle.send(AppCommand::Seek(5_000));
    let PlayerCommand::SeekTracked { id: seek, load, .. } = r.sink.wait_for("seek", |c| {
        matches!(c, PlayerCommand::SeekTracked { ms: 5_000, .. })
    }) else {
        unreachable!()
    };
    // The mixer had already switched to C: the engine could not seek the heard A.
    r.player
        .send(PlayerEvent::SeekDeferred { id: seek, load })
        .unwrap();
    r.player.send(PlayerEvent::TakeOver { id: c_id }).unwrap();
    r.player.send(PlayerEvent::TrackEnded).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    let seeks = seek_targets(&r);
    assert_eq!(seeks.len(), 1, "C'ye eski seek uygulanmadı: {seeks:?}");
}

#[test]
fn a_seek_deferred_at_the_boundary_is_reapplied_when_the_same_track_is_still_shown() {
    let r = rig(Store::open_in_memory().unwrap());
    r.handle
        .send(AppCommand::SetRepeat(flowy_core::RepeatMode::All));
    r.play(vec![yt("a")]);
    r.wait_loads(1);
    r.player
        .send(PlayerEvent::NearEnd {
            remaining_ms: 5_000,
        })
        .unwrap();
    let next = preload_id(&r);
    r.handle.send(AppCommand::Seek(5_000));
    let PlayerCommand::SeekTracked { id: seek, load, .. } = r.sink.wait_for("seek", |c| {
        matches!(c, PlayerCommand::SeekTracked { ms: 5_000, .. })
    }) else {
        unreachable!()
    };
    r.player
        .send(PlayerEvent::SeekDeferred { id: seek, load })
        .unwrap();
    r.player.send(PlayerEvent::TakeOver { id: next }).unwrap();
    r.player.send(PlayerEvent::TrackEnded).unwrap();
    r.sink.wait_for(
        "seek again on the new stream",
        |c| matches!(c, PlayerCommand::SeekTracked { ms: 5_000, load, .. } if *load == next),
    );
}

#[test]
fn an_expired_successor_is_resolved_again_at_the_transition() {
    let r = rig(Store::open_in_memory().unwrap());
    r.play(vec![yt("a"), yt("c")]);
    r.wait_loads(1);
    r.player
        .send(PlayerEvent::NearEnd {
            remaining_ms: 5_000,
        })
        .unwrap();
    let c_id = preload_id(&r);
    assert_eq!(r.audio.calls_for("c"), 1, "önyükleme için çözüldü");
    r.player
        .send(PlayerEvent::StreamExpired { id: c_id, at_ms: 0 })
        .unwrap();
    r.player.send(PlayerEvent::TakeOver { id: c_id }).unwrap();
    r.player.send(PlayerEvent::TrackEnded).unwrap();
    assert_eq!(r.wait_loads(2)[1], "https://fake/c.m4a");
    assert_eq!(
        r.audio.calls_for("c"),
        2,
        "ölü URL yeniden yüklenmedi, yeniden çözüldü"
    );
}

#[test]
fn repeat_one_does_not_reopen_a_failed_local_file_in_a_loop() {
    let (lib, t) = Lib::new(&["gone"]);
    lib.delete("gone");
    let r = rig(lib.store.clone());
    r.handle
        .send(AppCommand::SetRepeat(flowy_core::RepeatMode::One));
    r.play(vec![t[0].clone()]);
    let n = now_playing_count(&r, &t[0].id, 700);
    assert!(n <= 2, "tek parça tekrarı döngüye girdi: {n}");
    assert!(r.sink.loads().is_empty());
}

#[test]
fn a_failed_entry_is_cleared_only_by_the_engine_opening_it() {
    let (lib, t) = Lib::new(&["l"]);
    let r = rig(lib.store.clone());
    r.handle
        .send(AppCommand::SetRepeat(flowy_core::RepeatMode::All));
    r.play(vec![t[0].clone(), yt("y")]);
    r.wait_loads(1);
    let l_load = r.sink.load_id(0);
    r.player
        .send(PlayerEvent::Error {
            id: l_load,
            message: "açılamadı".into(),
        })
        .unwrap();
    assert_eq!(r.wait_loads(2)[1], "https://fake/y.m4a");
    // Back to the file; it opens this time: the engine says so with its load id.
    r.handle.send(AppCommand::Prev);
    r.wait_loads(3);
    r.player
        .send(PlayerEvent::Loaded {
            id: r.sink.load_id(2),
        })
        .unwrap();
    r.player.send(PlayerEvent::TrackEnded).unwrap(); // L -> y
    r.wait_loads(4);
    r.player.send(PlayerEvent::TrackEnded).unwrap(); // y -> wraps to L, no longer failed
    assert_eq!(r.wait_loads(5)[4], format!("flowy-local:{}", t[0].id));
}
