mod common;

use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use common::*;
use crossbeam_channel::Receiver;
use flowy_core::{AppCommand, Controller, ControllerHandle, CoreEvent, QueueSource, lyrics_cache};
use flowy_plugin_api::{
    ErrorKind, LyricWord, Lyrics, LyricsLine, LyricsProvider, ProviderError, ProviderResult, Track,
};
use flowy_store::Store;
use tokio::sync::watch;

fn line_only(tag: &str) -> Lyrics {
    Lyrics::Synced(vec![
        LyricsLine {
            start_ms: 1_000,
            text: format!("First line {tag}"),
            words: Vec::new(),
        },
        LyricsLine {
            start_ms: 3_000,
            text: format!("Second line {tag}"),
            words: Vec::new(),
        },
        LyricsLine {
            start_ms: 5_000,
            text: format!("Third line {tag}"),
            words: Vec::new(),
        },
    ])
}

fn word_timed(tag: &str) -> Lyrics {
    Lyrics::Synced(vec![
        LyricsLine {
            start_ms: 1_000,
            text: format!("First line {tag}"),
            words: vec![LyricWord {
                start_char: 0,
                end_char: 5,
                start_ms: 1_000,
                end_ms: 1_400,
            }],
        },
        LyricsLine {
            start_ms: 3_000,
            text: format!("Second line {tag}"),
            words: vec![LyricWord {
                start_char: 0,
                end_char: 6,
                start_ms: 3_000,
                end_ms: 3_400,
            }],
        },
        LyricsLine {
            start_ms: 5_000,
            text: format!("Third line {tag}"),
            words: vec![LyricWord {
                start_char: 0,
                end_char: 5,
                start_ms: 5_000,
                end_ms: 5_400,
            }],
        },
    ])
}

struct ScriptedLyrics {
    words: Mutex<HashMap<String, ProviderResult<Option<Lyrics>>>>,
    first_gates: Mutex<HashMap<String, watch::Receiver<bool>>>,
    word_gates: Mutex<HashMap<String, watch::Receiver<bool>>>,
    lyrics_calls: Mutex<Vec<String>>,
    word_calls: Mutex<Vec<String>>,
    word_done: Mutex<Vec<String>>,
}

impl ScriptedLyrics {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            words: Mutex::new(HashMap::new()),
            first_gates: Mutex::new(HashMap::new()),
            word_gates: Mutex::new(HashMap::new()),
            lyrics_calls: Mutex::new(Vec::new()),
            word_calls: Mutex::new(Vec::new()),
            word_done: Mutex::new(Vec::new()),
        })
    }

    fn set_words(&self, id: &str, res: ProviderResult<Option<Lyrics>>) {
        self.words.lock().unwrap().insert(id.into(), res);
    }

    fn gate_first(&self, id: &str) -> watch::Sender<bool> {
        let (tx, rx) = watch::channel(false);
        self.first_gates.lock().unwrap().insert(id.into(), rx);
        tx
    }

    fn gate_words(&self, id: &str) -> watch::Sender<bool> {
        let (tx, rx) = watch::channel(false);
        self.word_gates.lock().unwrap().insert(id.into(), rx);
        tx
    }

    fn lyrics_calls_for(&self, id: &str) -> usize {
        self.lyrics_calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| *c == id)
            .count()
    }

    fn word_calls_for(&self, id: &str) -> usize {
        self.word_calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| *c == id)
            .count()
    }

    fn word_done_for(&self, id: &str) -> usize {
        self.word_done
            .lock()
            .unwrap()
            .iter()
            .filter(|c| *c == id)
            .count()
    }
}

async fn wait_gate(gate: Option<watch::Receiver<bool>>) {
    if let Some(mut rx) = gate {
        while !*rx.borrow() {
            if rx.changed().await.is_err() {
                break;
            }
        }
    }
}

#[async_trait]
impl LyricsProvider for ScriptedLyrics {
    fn id(&self) -> &str {
        "scripted"
    }

    async fn lyrics(&self, track: &Track) -> ProviderResult<Option<Lyrics>> {
        self.lyrics_calls.lock().unwrap().push(track.id.clone());
        let gate = self.first_gates.lock().unwrap().get(&track.id).cloned();
        wait_gate(gate).await;
        Ok(Some(line_only(&track.id)))
    }

    async fn word_timed(&self, track: &Track, first: &Lyrics) -> ProviderResult<Option<Lyrics>> {
        if first.has_words() {
            return Ok(None);
        }
        self.word_calls.lock().unwrap().push(track.id.clone());
        let gate = self.word_gates.lock().unwrap().get(&track.id).cloned();
        wait_gate(gate).await;
        let res = self
            .words
            .lock()
            .unwrap()
            .get(&track.id)
            .cloned()
            .unwrap_or(Ok(None));
        self.word_done.lock().unwrap().push(track.id.clone());
        res
    }
}

struct Rig {
    handle: ControllerHandle,
    events: Receiver<CoreEvent>,
    lyrics: Arc<ScriptedLyrics>,
    store: Store,
}

fn rig_with(lyrics: Arc<ScriptedLyrics>, audio: Arc<FakeAudio>, store: Store) -> Rig {
    let sink = Arc::new(RecordingSink::default());
    let (player, player_rx) = crossbeam_channel::unbounded();
    sink.set_auto_ack(Some(player));
    let (handle, events) = Controller::new_with_sink(
        Arc::new(FakeMeta),
        audio,
        lyrics.clone(),
        sink,
        player_rx,
        store.clone(),
    );
    Rig {
        handle,
        events,
        lyrics,
        store,
    }
}

impl Rig {
    fn play(&self, id: &str) {
        self.handle.send(AppCommand::PlayContext {
            tracks: vec![track(id)],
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

    fn wait_until(&self, what: &str, pred: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(5);
        while !pred() {
            assert!(Instant::now() < end, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

#[test]
fn first_result_is_delivered_before_slow_enrichment_ends_and_second_event_is_cached() {
    let lyrics = ScriptedLyrics::new();
    lyrics.set_words("a", Ok(Some(word_timed("a"))));
    let gate = lyrics.gate_words("a");
    let r = rig_with(lyrics, FakeAudio::new(), Store::open_in_memory().unwrap());

    r.play("a");
    let CoreEvent::Lyrics(Some(first)) =
        r.wait_event("first lyrics", |e| matches!(e, CoreEvent::Lyrics(Some(_))))
    else {
        unreachable!()
    };
    assert_eq!(first, line_only("a"));
    assert!(!first.has_words());
    // Enrichment is running in the background while the first result is already shown.
    r.wait_until("enrichment started", || r.lyrics.word_calls_for("a") == 1);
    assert_eq!(r.lyrics.word_done_for("a"), 0);

    let _ = gate.send(true);
    let CoreEvent::Lyrics(Some(enriched)) = r.wait_event("word-timed lyrics", |e| {
        matches!(e, CoreEvent::Lyrics(Some(_)))
    }) else {
        unreachable!()
    };
    assert_eq!(enriched, word_timed("a"));
    assert!(enriched.has_words());
    assert_eq!(
        lyrics_cache::load(&r.store, &track("a")),
        Some(Some(word_timed("a")))
    );

    // Replaying the same track uses the cached word-timed result without asking the provider again.
    r.play("b");
    r.wait_event(
        "b lyrics",
        |e| matches!(e, CoreEvent::Lyrics(Some(l)) if *l == line_only("b")),
    );
    r.play("a");
    r.wait_event(
        "cached word-timed a",
        |e| matches!(e, CoreEvent::Lyrics(Some(l)) if *l == word_timed("a")),
    );
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(r.lyrics.lyrics_calls_for("a"), 1);
    assert_eq!(r.lyrics.word_calls_for("a"), 1);
}

#[test]
fn restarting_a_track_joins_its_late_fetch_and_enrichment() {
    let lyrics = ScriptedLyrics::new();
    lyrics.set_words("a", Ok(Some(word_timed("a"))));
    let first_gate = lyrics.gate_first("a");
    let words_gate = lyrics.gate_words("a");
    let r = rig_with(lyrics, FakeAudio::new(), Store::open_in_memory().unwrap());

    r.play("a");
    r.wait_event("first play", |e| matches!(e, CoreEvent::NowPlaying(_)));
    r.wait_until("first fetch started", || {
        r.lyrics.lyrics_calls_for("a") == 1
    });
    r.play("a");
    r.wait_event("same-track restart", |e| {
        matches!(e, CoreEvent::NowPlaying(_))
    });
    assert_eq!(r.lyrics.lyrics_calls_for("a"), 1);

    let _ = first_gate.send(true);
    r.wait_event(
        "late first lyrics for restarted play",
        |e| matches!(e, CoreEvent::Lyrics(Some(l)) if *l == line_only("a")),
    );
    r.wait_until("one enrichment started", || {
        r.lyrics.word_calls_for("a") == 1
    });
    r.play("a");
    r.wait_event("restart during enrichment", |e| {
        matches!(e, CoreEvent::NowPlaying(_))
    });
    assert_eq!(r.lyrics.word_calls_for("a"), 1);

    let _ = words_gate.send(true);
    r.wait_event(
        "enriched lyrics for current restart",
        |e| matches!(e, CoreEvent::Lyrics(Some(l)) if *l == word_timed("a")),
    );
    assert_eq!(r.lyrics.lyrics_calls_for("a"), 1);
    assert_eq!(r.lyrics.word_calls_for("a"), 1);
}

#[test]
fn cached_line_only_lyrics_are_sent_immediately_and_enriched_when_online() {
    let store = Store::open_in_memory().unwrap();
    lyrics_cache::save(&store, &track("a"), Some(&line_only("a")));
    let lyrics = ScriptedLyrics::new();
    lyrics.set_words("a", Ok(Some(word_timed("a"))));
    let gate = lyrics.gate_words("a");
    let r = rig_with(lyrics, FakeAudio::new(), store);

    r.play("a");
    let CoreEvent::Lyrics(Some(first)) = r.wait_event("cached line-only lyrics", |e| {
        matches!(e, CoreEvent::Lyrics(Some(_)))
    }) else {
        unreachable!()
    };
    assert_eq!(first, line_only("a"));
    r.wait_until("background enrichment started", || {
        r.lyrics.word_calls_for("a") == 1
    });

    let _ = gate.send(true);
    let CoreEvent::Lyrics(Some(enriched)) = r.wait_event("enriched cached lyrics", |e| {
        matches!(e, CoreEvent::Lyrics(Some(_)))
    }) else {
        unreachable!()
    };
    assert_eq!(enriched, word_timed("a"));
    assert_eq!(r.lyrics.lyrics_calls_for("a"), 0);
    assert_eq!(r.lyrics.word_calls_for("a"), 1);
    assert_eq!(
        lyrics_cache::load(&r.store, &track("a")),
        Some(Some(word_timed("a")))
    );
}

#[test]
fn no_timings_mark_prevents_second_search_and_expires() {
    let now = Arc::new(AtomicI64::new(10_000));
    let clock = now.clone();
    let store = Store::open_in_memory()
        .unwrap()
        .with_clock(Arc::new(move || clock.load(Ordering::SeqCst)));
    let lyrics = ScriptedLyrics::new();
    lyrics.set_words("a", Ok(None));
    let r = rig_with(lyrics, FakeAudio::new(), store);

    r.play("a");
    r.wait_event(
        "first lyrics a",
        |e| matches!(e, CoreEvent::Lyrics(Some(l)) if *l == line_only("a")),
    );
    r.wait_until("no-timings mark written", || {
        lyrics_cache::words_checked(&r.store, &track("a"))
    });
    assert_eq!(r.lyrics.word_calls_for("a"), 1);

    // Within 7 days, replaying does not trigger a second word-timed search.
    r.play("b");
    r.wait_event(
        "b lyrics",
        |e| matches!(e, CoreEvent::Lyrics(Some(l)) if *l == line_only("b")),
    );
    r.play("a");
    r.wait_event(
        "cached a",
        |e| matches!(e, CoreEvent::Lyrics(Some(l)) if *l == line_only("a")),
    );
    std::thread::sleep(Duration::from_millis(120));
    assert_eq!(r.lyrics.word_calls_for("a"), 1);

    // After 7 days the mark expires and a new enrichment search is made.
    now.store(10_000 + lyrics_cache::NO_WORDS_TTL_SECS, Ordering::SeqCst);
    assert!(!lyrics_cache::words_checked(&r.store, &track("a")));
    r.play("b");
    r.wait_event(
        "b lyrics again",
        |e| matches!(e, CoreEvent::Lyrics(Some(l)) if *l == line_only("b")),
    );
    r.play("a");
    r.wait_until("second enrichment after expiry", || {
        r.lyrics.word_calls_for("a") == 2
    });
}

#[test]
fn enrichment_error_is_not_remembered_and_preserves_first_lyrics() {
    let lyrics = ScriptedLyrics::new();
    lyrics.set_words("a", Err(ProviderError::new(ErrorKind::Timeout, "slow")));
    let r = rig_with(lyrics, FakeAudio::new(), Store::open_in_memory().unwrap());

    r.play("a");
    r.wait_event(
        "first lyrics",
        |e| matches!(e, CoreEvent::Lyrics(Some(l)) if *l == line_only("a")),
    );
    r.wait_until("failed enrichment finished", || {
        r.lyrics.word_done_for("a") == 1
    });
    std::thread::sleep(Duration::from_millis(100));

    assert!(!lyrics_cache::words_checked(&r.store, &track("a")));
    assert_eq!(
        lyrics_cache::load(&r.store, &track("a")),
        Some(Some(line_only("a")))
    );
    assert!(
        !r.events
            .try_iter()
            .any(|e| matches!(e, CoreEvent::Lyrics(_))),
        "failed enrichment must not replace or clear the first lyrics"
    );

    // A later attempt retries and succeeds.
    r.lyrics.set_words("a", Ok(Some(word_timed("a"))));
    r.play("b");
    r.wait_event(
        "b lyrics",
        |e| matches!(e, CoreEvent::Lyrics(Some(l)) if *l == line_only("b")),
    );
    r.play("a");
    r.wait_event(
        "retried word-timed a",
        |e| matches!(e, CoreEvent::Lyrics(Some(l)) if *l == word_timed("a")),
    );
    assert_eq!(r.lyrics.word_calls_for("a"), 2);
}

#[test]
fn offline_skips_enrichment_for_cached_line_only_lyrics() {
    let store = Store::open_in_memory().unwrap();
    lyrics_cache::save(&store, &track("a"), Some(&line_only("a")));
    let audio = FakeAudio::new();
    audio.fail("net", ErrorKind::Network);
    let lyrics = ScriptedLyrics::new();
    lyrics.set_words("a", Ok(Some(word_timed("a"))));
    let r = rig_with(lyrics, audio, store);

    r.play("net");
    r.wait_event("offline detected", |e| {
        matches!(e, CoreEvent::OfflineChanged(true))
    });
    assert!(r.handle.known_offline());

    r.play("a");
    r.wait_event(
        "cached offline a",
        |e| matches!(e, CoreEvent::Lyrics(Some(l)) if *l == line_only("a")),
    );
    std::thread::sleep(Duration::from_millis(120));
    assert_eq!(r.lyrics.lyrics_calls_for("a"), 0);
    assert_eq!(r.lyrics.word_calls_for("a"), 0);
}

#[test]
fn becoming_offline_while_first_lyrics_are_pending_skips_enrichment() {
    let lyrics = ScriptedLyrics::new();
    let first_gate = lyrics.gate_first("a");
    let audio = FakeAudio::new();
    audio.fail("a", ErrorKind::Network);
    let r = rig_with(lyrics, audio, Store::open_in_memory().unwrap());

    r.play("a");
    r.wait_until("first lyrics request started", || {
        r.lyrics.lyrics_calls_for("a") == 1
    });
    r.wait_event("offline detected during fetch", |e| {
        matches!(e, CoreEvent::OfflineChanged(true))
    });
    assert!(r.handle.known_offline());

    let _ = first_gate.send(true);
    r.wait_event(
        "late line-only lyrics",
        |e| matches!(e, CoreEvent::Lyrics(Some(l)) if *l == line_only("a")),
    );
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(r.lyrics.word_calls_for("a"), 0);
}

#[test]
fn skipped_song_does_not_start_enrichment_and_late_enrichment_is_ignored() {
    let lyrics = ScriptedLyrics::new();
    lyrics.set_words("a", Ok(Some(word_timed("a"))));
    lyrics.set_words("c", Ok(Some(word_timed("c"))));
    let gate_a_first = lyrics.gate_first("a");
    let gate_c_words = lyrics.gate_words("c");
    let r = rig_with(lyrics, FakeAudio::new(), Store::open_in_memory().unwrap());

    // Skip while the first lyrics fetch is still in flight: enrichment is not started.
    r.play("a");
    r.wait_until("a lyrics started", || r.lyrics.lyrics_calls_for("a") == 1);
    r.play("b");
    r.wait_event(
        "b lyrics",
        |e| matches!(e, CoreEvent::Lyrics(Some(l)) if *l == line_only("b")),
    );
    let _ = gate_a_first.send(true);
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(r.lyrics.word_calls_for("a"), 0);
    assert!(!r.events.try_iter().any(
        |e| matches!(e, CoreEvent::Lyrics(Some(l)) if l == line_only("a") || l == word_timed("a"))
    ));

    // Skip while enrichment is already in flight: its late result is ignored by the epoch check.
    r.play("c");
    r.wait_event(
        "c first lyrics",
        |e| matches!(e, CoreEvent::Lyrics(Some(l)) if *l == line_only("c")),
    );
    r.wait_until("c enrichment started", || r.lyrics.word_calls_for("c") == 1);
    r.play("d");
    r.wait_event(
        "d lyrics",
        |e| matches!(e, CoreEvent::Lyrics(Some(l)) if *l == line_only("d")),
    );
    let _ = gate_c_words.send(true);
    r.wait_until("c enrichment finished", || r.lyrics.word_done_for("c") == 1);
    std::thread::sleep(Duration::from_millis(100));
    assert!(
        !r.events
            .try_iter()
            .any(|e| matches!(e, CoreEvent::Lyrics(Some(l)) if l == word_timed("c")))
    );
}
