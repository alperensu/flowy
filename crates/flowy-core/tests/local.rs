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
        .send(PlayerEvent::Error("kaynak çözülemedi".into()))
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
    r.player.send(PlayerEvent::LoadStarted).unwrap();
    r.player
        .send(PlayerEvent::Error("A: dosya açılamadı".into()))
        .unwrap();
    r.player.send(PlayerEvent::LoadStarted).unwrap();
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
