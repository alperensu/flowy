//! Şarkı kırpma: çekirdeğin motora söyledikleri.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use crossbeam_channel::{Receiver, Sender};
use flowy_audio::{PlaybackState, PlayerCommand, PlayerEvent};
use flowy_core::{
    AppCommand, Controller, ControllerHandle, CoreEvent, QueueSource, RepeatMode, SleepTimer,
};
use flowy_store::{SongTrim, Store};

struct Rig {
    handle: ControllerHandle,
    events: Receiver<CoreEvent>,
    player: Sender<PlayerEvent>,
    sink: Arc<RecordingSink>,
    store: Store,
}

fn rig(trims: &[(&str, u64, Option<u64>)]) -> Rig {
    let store = Store::open_in_memory().unwrap();
    for (id, start_ms, end_ms) in trims {
        let trim = SongTrim {
            start_ms: *start_ms,
            end_ms: *end_ms,
        };
        store.set_song_trim("fake", id, trim).unwrap();
    }
    let sink = Arc::new(RecordingSink::default());
    let (player, player_rx) = crossbeam_channel::unbounded();
    sink.set_auto_ack(Some(player.clone()));
    let (handle, events) = Controller::new_with_sink(
        Arc::new(FakeMeta),
        FakeAudio::new(),
        Arc::new(FakeLyrics),
        sink.clone(),
        player_rx,
        store.clone(),
    );
    Rig {
        handle,
        events,
        player,
        sink,
        store,
    }
}

/// The controller runs on its own thread: give it time to act.
fn settle() {
    std::thread::sleep(Duration::from_millis(300));
}

impl Rig {
    fn play(&self, ids: &[&str]) {
        self.handle.send(AppCommand::PlayContext {
            tracks: ids.iter().map(|i| track(i)).collect(),
            start: 0,
            source: QueueSource::Search,
        });
        self.sink
            .wait_for("load", |c| matches!(c, PlayerCommand::Load { .. }));
        settle();
    }

    fn send(&self, cmd: AppCommand) {
        self.handle.send(cmd);
        settle();
    }

    fn hear(&self, ev: PlayerEvent) {
        self.player.send(ev).unwrap();
        settle();
    }

    fn position(&self, ms: u64) {
        self.hear(PlayerEvent::Position {
            ms,
            duration_ms: Some(100_000),
            seek_gen: 0,
        });
    }

    /// `start_ms` of every load, in order.
    fn starts(&self) -> Vec<u64> {
        self.sink
            .snapshot()
            .iter()
            .filter_map(|c| match c {
                PlayerCommand::Load { start_ms, .. } => Some(*start_ms),
                _ => None,
            })
            .collect()
    }

    fn end_cuts(&self) -> Vec<Option<u64>> {
        self.sink
            .snapshot()
            .iter()
            .filter_map(|c| match c {
                PlayerCommand::SetTrim { end_ms, .. } => Some(*end_ms),
                _ => None,
            })
            .collect()
    }

    fn next_trims(&self) -> Vec<(u64, Option<u64>)> {
        self.sink
            .snapshot()
            .iter()
            .filter_map(|c| match c {
                PlayerCommand::SetNextTrim {
                    start_ms, end_ms, ..
                } => Some((*start_ms, *end_ms)),
                _ => None,
            })
            .collect()
    }

    fn toasts(&self) -> Vec<String> {
        self.events
            .try_iter()
            .filter_map(|e| match e {
                CoreEvent::Toast(m) => Some(m),
                _ => None,
            })
            .collect()
    }
}

#[test]
fn a_stored_trim_starts_at_the_cut_and_names_the_end_after_the_load() {
    let r = rig(&[("a", 12_000, Some(80_000))]);
    r.play(&["a"]);
    assert_eq!(r.starts(), [12_000]);
    let cmds = r.sink.snapshot();
    let load = cmds
        .iter()
        .position(|c| matches!(c, PlayerCommand::Load { .. }))
        .unwrap();
    assert!(
        matches!(cmds[load + 1], PlayerCommand::SetTrim { load: id, end_ms: Some(80_000) }
            if id == r.sink.last_load_id()),
        "{cmds:?}"
    );
}

#[test]
fn a_song_without_a_trim_sends_nothing_new() {
    let r = rig(&[]);
    r.play(&["a", "b"]);
    r.hear(PlayerEvent::NearEnd { remaining_ms: 1 });
    r.sink
        .wait_for("preload", |c| matches!(c, PlayerCommand::Preload { .. }));
    assert_eq!(r.starts(), [0]);
    assert!(r.end_cuts().is_empty());
    assert!(r.next_trims().is_empty());
}

#[test]
fn broken_stored_trims_are_ignored() {
    // Less than ten seconds left, past the end, backwards.
    for (start, end) in [
        (95_000, None),
        (0, Some(9_000)),
        (10_000, Some(200_000)),
        (50_000, Some(20_000)),
    ] {
        let r = rig(&[("a", start, end)]);
        r.play(&["a"]);
        assert_eq!(r.starts(), [0], "{start} {end:?}");
        assert!(r.end_cuts().is_empty(), "{start} {end:?}");
    }
}

#[test]
fn set_to_now_stores_the_trim_and_refuses_less_than_ten_seconds() {
    let r = rig(&[]);
    r.play(&["a"]);
    r.position(20_000);
    r.send(AppCommand::SetSongTrimStartNow);
    r.position(25_000);
    r.toasts();
    r.send(AppCommand::SetSongTrimEndNow);
    assert_eq!(r.toasts(), ["Kırpmada en az 10 saniye müzik kalmalı"]);
    let stored = |r: &Rig| r.store.song_trim("fake", "a").unwrap();
    let start_only = SongTrim {
        start_ms: 20_000,
        end_ms: None,
    };
    assert_eq!(stored(&r), Some(start_only));

    r.position(70_000);
    r.send(AppCommand::SetSongTrimEndNow);
    let both = SongTrim {
        start_ms: 20_000,
        end_ms: Some(70_000),
    };
    assert_eq!(stored(&r), Some(both));
    assert_eq!(r.end_cuts().last(), Some(&Some(70_000)));

    r.send(AppCommand::ListenToSongTrim);
    assert!(
        r.sink
            .snapshot()
            .iter()
            .any(|c| matches!(c, PlayerCommand::SeekTracked { ms: 20_000, .. }))
    );

    r.send(AppCommand::ResetSongTrim);
    assert_eq!(stored(&r), None);
    assert_eq!(r.end_cuts().last(), Some(&None));
}

#[test]
fn a_shared_session_plays_the_whole_song_and_leaving_it_restores_the_trim() {
    let r = rig(&[("a", 12_000, Some(80_000))]);
    r.send(AppCommand::SetHosting(true));
    r.play(&["a"]);
    assert_eq!(r.starts(), [0]);
    assert!(r.end_cuts().is_empty());
    r.send(AppCommand::SetSongTrimStartNow);
    assert_eq!(
        r.store.song_trim("fake", "a").unwrap().unwrap().start_ms,
        12_000
    );
    r.send(AppCommand::SetHosting(false));
    assert_eq!(r.end_cuts(), [Some(80_000)]);
    r.send(AppCommand::SetHosting(true));
    assert_eq!(r.end_cuts(), [Some(80_000), None]);
}

#[test]
fn the_preloaded_song_carries_its_own_trim() {
    let r = rig(&[("b", 15_000, Some(60_000))]);
    r.play(&["a", "b"]);
    r.hear(PlayerEvent::NearEnd { remaining_ms: 1 });
    r.sink.wait_for("next trim", |c| {
        matches!(c, PlayerCommand::SetNextTrim { .. })
    });
    assert_eq!(r.next_trims(), [(15_000, Some(60_000))]);
}

#[test]
fn repeat_one_and_previous_go_back_to_the_trimmed_start() {
    let r = rig(&[("a", 12_000, Some(80_000))]);
    r.play(&["a"]);
    r.send(AppCommand::SetRepeat(RepeatMode::One));
    r.hear(PlayerEvent::TrackEnded);
    assert_eq!(r.starts(), [12_000, 12_000]);
    r.position(40_000);
    r.send(AppCommand::Prev);
    // A seek into the cut intro is the listener's own: it is not moved.
    r.send(AppCommand::Seek(3_000));
    let seeks: Vec<u64> = r
        .sink
        .snapshot()
        .iter()
        .filter_map(|c| match c {
            PlayerCommand::SeekTracked { ms, .. } => Some(*ms),
            _ => None,
        })
        .collect();
    assert_eq!(seeks, [12_000, 3_000]);
}

#[test]
fn the_cut_part_does_not_count_as_listened() {
    let r = rig(&[("a", 60_000, None)]);
    r.play(&["a"]);
    r.hear(PlayerEvent::State(PlaybackState::Playing));
    // 20 s of the song are heard; the skipped first minute is not listening.
    for ms in (60_000..=80_000).step_by(1_000) {
        r.position(ms);
    }
    assert!(r.store.played_since(0).unwrap().is_empty());
}

#[test]
fn the_end_of_song_sleep_timer_fades_before_the_trimmed_end() {
    let r = rig(&[("a", 0, Some(60_000))]);
    r.play(&["a"]);
    r.hear(PlayerEvent::State(PlaybackState::Playing));
    r.position(58_000);
    r.send(AppCommand::SetSleepTimer(Some(SleepTimer::EndOfTrack)));
    let fades: Vec<u32> = r
        .sink
        .snapshot()
        .iter()
        .filter_map(|c| match c {
            PlayerCommand::FadeOut { left_ms, .. } => Some(*left_ms),
            _ => None,
        })
        .collect();
    assert_eq!(fades, [2_000]);
}
